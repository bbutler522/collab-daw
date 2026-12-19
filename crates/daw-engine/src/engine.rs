//! The control-thread half of the engine.

use crate::arrangement::{Arrangement, Meters};
use crate::decode::{self, DecodeError};
use crate::input::InputShared;
use crate::jam_io::{DeviceClock, FrameRing, JamFlags, JamIo, PlayoutRing, ScheduledStart};
use crate::plugins::{PluginEvent, PluginManager};
use crate::recording::RecordMarks;
use crate::renderer::{
    Command, CountIn, JamParts, MidiEvent, RecordedMidi, Renderer, Shared, TransportState,
};
use crate::{AudioData, Peaks};
use daw_model::{Asset, Project};
use rtrb::{Consumer, Producer, RingBuffer};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const QUEUE_DEPTH: usize = 256;
/// Live MIDI events buffered between collections (every ~33 ms).
const MIDI_RECORD_DEPTH: usize = 4096;
/// Source frames summarised by each waveform peak.
pub const SAMPLES_PER_PEAK: u32 = 256;

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error("the audio thread is not keeping up with commands")]
    QueueFull,
    #[error("the audio thread did not respond")]
    Timeout,
}

/// A decoded file ready to be inserted into the engine. Produced off the
/// engine lock because decoding a long file takes a while.
pub struct PreparedAsset {
    /// Metadata for the project document.
    pub asset: Asset,
    /// Audio resampled to the engine rate.
    pub audio: Arc<AudioData>,
    pub peaks: Peaks,
}

pub struct Engine {
    sample_rate: u32,
    commands: Producer<Command>,
    garbage: Consumer<Box<Arrangement>>,
    shared: Arc<Shared>,
    input: Arc<InputShared>,
    /// Commands pushed so far; compared with `Shared::processed`.
    sent: u64,
    assets: HashMap<String, Arc<AudioData>>,
    /// The most recent project, so newly loaded assets can be compiled in.
    project: Option<Project>,
    /// The instrument track that plays live MIDI input.
    midi_target: Option<String>,
    /// Meters of the arrangement most recently sent.
    meters: Arc<Meters>,
    midi_recorded: Consumer<RecordedMidi>,
    /// Live MIDI collected during the current take.
    midi_take: Vec<RecordedMidi>,
    /// Hosted plugins in the project.
    plugins: PluginManager,
    /// Tracks the last compile played from their frozen render.
    frozen: Vec<String>,
    jam: JamIo,
    /// Whether this person has looping on (the range is in the project).
    looping: bool,
    /// The loop range last sent to the audio thread, in frames.
    loop_sent: Option<(u64, u64)>,
}

impl Engine {
    /// Creates the engine and the renderer to run on the audio thread.
    pub fn new(sample_rate: u32) -> (Self, Renderer) {
        let (cmd_tx, cmd_rx) = RingBuffer::new(QUEUE_DEPTH);
        let (gc_tx, gc_rx) = RingBuffer::new(QUEUE_DEPTH);
        let shared = Arc::new(Shared::new());
        let input = Arc::new(InputShared::default());
        let (midi_tx, midi_rx) = RingBuffer::new(MIDI_RECORD_DEPTH);
        let jam = JamIo {
            sample_rate,
            input: Arc::clone(&input.jam_tap),
            live: Arc::new(FrameRing::default()),
            playout: Arc::new(PlayoutRing::new(
                sample_rate as usize * crate::jam_io::PLAYOUT_SECONDS,
            )),
            output_clock: Arc::new(DeviceClock::default()),
            input_clock: Arc::clone(&input.jam_clock),
            shared: Arc::clone(&shared),
            input_shared: Arc::clone(&input),
            jam: Arc::new(JamFlags::default()),
        };
        let renderer = Renderer::new(
            cmd_rx,
            gc_tx,
            Arc::clone(&shared),
            Arc::clone(&input),
            midi_tx,
            JamParts {
                live: Arc::clone(&jam.live),
                playout: Arc::clone(&jam.playout),
                clock: Arc::clone(&jam.output_clock),
                flags: Arc::clone(&jam.jam),
            },
            sample_rate,
        );
        let engine = Self {
            sample_rate,
            commands: cmd_tx,
            garbage: gc_rx,
            shared,
            input,
            sent: 0,
            assets: HashMap::new(),
            project: None,
            midi_target: None,
            meters: Arc::default(),
            midi_recorded: midi_rx,
            midi_take: Vec::new(),
            plugins: PluginManager::new(sample_rate),
            frozen: Vec::new(),
            jam,
            looping: false,
            loop_sent: None,
        };
        (engine, renderer)
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Hashes, decodes and resamples a file, and computes its waveform.
    /// Call without holding the engine lock.
    pub fn prepare_asset(path: &Path, engine_rate: u32) -> Result<PreparedAsset, EngineError> {
        let sha256 = decode::hash_file(path).map_err(DecodeError::from)?;
        let native = decode::decode_file(path)?;
        let asset = Asset {
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| sha256.clone()),
            sha256,
            duration_samples: native.frames() as u64,
            sample_rate: native.sample_rate,
            channels: native.num_channels() as u16,
            storage_key: path.to_string_lossy().into_owned(),
            peaks_key: None,
        };
        // From the native audio, so every machine computes identical peaks.
        let peaks = Peaks::compute(&native, SAMPLES_PER_PEAK);
        let audio = Arc::new(native.resampled(engine_rate));
        Ok(PreparedAsset {
            asset,
            audio,
            peaks,
        })
    }

    pub fn has_asset(&self, id: &str) -> bool {
        self.assets.contains_key(id)
    }

    /// Adds decoded audio under its asset id and recompiles, so clips that
    /// were waiting for this file start sounding.
    pub fn insert_asset(&mut self, id: String, audio: Arc<AudioData>) {
        self.assets.insert(id, audio);
        if let Some(project) = self.project.take() {
            // Can only fail if the queue is full; the next edit retries.
            let _ = self.compile(&project);
        }
    }

    /// Compiles the project and hands it to the audio thread. Plugins are
    /// started and updated to match first.
    pub fn set_project(&mut self, project: &Project) -> Result<(), EngineError> {
        self.plugins.sync(project);
        self.compile(project)
    }

    fn compile(&mut self, project: &Project) -> Result<(), EngineError> {
        self.collect_garbage();
        let arrangement = Arrangement::compile(
            project,
            &self.assets,
            self.sample_rate,
            self.midi_target.as_deref(),
            &self.plugins,
        );
        self.meters = Arc::clone(&arrangement.meters);
        self.frozen = arrangement
            .frozen_tracks()
            .into_iter()
            .map(String::from)
            .collect();
        self.project = Some(project.clone());
        self.send(Command::SetArrangement(Box::new(arrangement)))?;
        self.sync_loop()
    }

    /// Turns looping over the project's loop range on or off.
    pub fn set_looping(&mut self, on: bool) -> Result<(), EngineError> {
        self.looping = on;
        self.sync_loop()
    }

    /// The loop range in frames, if looping is on and the range is valid.
    pub fn loop_frames(&self) -> Option<(u64, u64)> {
        if !self.looping {
            return None;
        }
        let project = self.project.as_ref()?;
        let range = project.loop_range.and_then(daw_model::LoopRange::valid)?;
        let tempo = project.tempo();
        let rate = f64::from(self.sample_rate);
        let frame = |tick| (tempo.tick_to_seconds(tick) * rate).round() as u64;
        let (start, end) = (frame(range.start_tick), frame(range.end_tick));
        (end > start).then_some((start, end))
    }

    /// Sends the loop range when it changed (the range, the tempo or the
    /// switch).
    fn sync_loop(&mut self) -> Result<(), EngineError> {
        let frames = self.loop_frames();
        if frames == self.loop_sent {
            return Ok(());
        }
        self.loop_sent = frames;
        self.send(Command::SetLoop(frames))
    }

    /// Hands a compiled arrangement straight to the audio thread (offline
    /// rendering).
    pub(crate) fn install(&mut self, arrangement: Arrangement) -> Result<(), EngineError> {
        self.meters = Arc::clone(&arrangement.meters);
        self.send(Command::SetArrangement(Box::new(arrangement)))
    }

    /// The hosted plugins.
    pub fn plugins(&self) -> &PluginManager {
        &self.plugins
    }

    pub fn plugins_mut(&mut self) -> &mut PluginManager {
        &mut self.plugins
    }

    /// Collects plugin loads and events (call regularly). Recompiles when a
    /// plugin became ready or went away.
    pub fn poll_plugins(&mut self) -> Vec<PluginEvent> {
        let (events, recompile) = self.plugins.poll();
        if recompile {
            if let Some(project) = self.project.take() {
                let _ = self.compile(&project);
            }
        }
        events
    }

    /// Restarts a crashed plugin and recompiles once it's back.
    pub fn reload_plugin(&mut self, slot: &str) {
        self.plugins.reload(slot);
    }

    /// Track ids playing their frozen render on this machine.
    pub fn frozen_tracks(&self) -> &[String] {
        &self.frozen
    }

    /// Decoded audio by asset id (cheap: shared buffers).
    pub fn assets(&self) -> &HashMap<String, Arc<AudioData>> {
        &self.assets
    }

    /// Routes live MIDI to `track_id` (an instrument track), or nowhere.
    pub fn set_midi_target(&mut self, track_id: Option<String>) -> Result<(), EngineError> {
        if self.midi_target == track_id {
            return Ok(());
        }
        self.midi_target = track_id;
        match self.project.take() {
            Some(project) => self.compile(&project),
            None => Ok(()),
        }
    }

    /// Plays a live note on the MIDI target (velocity 0 releases it).
    pub fn midi(&mut self, event: MidiEvent) -> Result<(), EngineError> {
        self.send(Command::Midi(event))
    }

    /// Per-track peak levels (and `master`) since the last call.
    pub fn meters(&self) -> Vec<(String, f32)> {
        self.meters.take()
    }

    /// Moves live MIDI heard while recording out of the audio thread's
    /// queue. Call regularly while recording so the queue never fills.
    pub fn collect_midi(&mut self) {
        while let Ok(ev) = self.midi_recorded.pop() {
            self.midi_take.push(ev);
        }
    }

    /// The MIDI recorded in the last take, emptied.
    pub fn take_recorded_midi(&mut self) -> Vec<RecordedMidi> {
        self.collect_midi();
        std::mem::take(&mut self.midi_take)
    }

    /// The hand-offs a jam session uses (see [`crate::jam_io`]).
    pub fn jam_io(&self) -> JamIo {
        self.jam.clone()
    }

    /// Starts playing from `position` (frames) exactly at `device_frame`,
    /// the way everyone in a jam starts together.
    pub fn play_at(&mut self, device_frame: u64, position: u64) -> Result<(), EngineError> {
        self.send(Command::PlayAt(ScheduledStart {
            device_frame,
            position,
        }))
    }

    pub fn play(&mut self) -> Result<(), EngineError> {
        self.send(Command::Play)
    }

    pub fn pause(&mut self) -> Result<(), EngineError> {
        self.send(Command::Pause)
    }

    pub fn seek_seconds(&mut self, seconds: f64) -> Result<(), EngineError> {
        let frame = (seconds.max(0.0) * f64::from(self.sample_rate)).round() as u64;
        self.seek_frames(frame)
    }

    pub fn seek_frames(&mut self, frame: u64) -> Result<(), EngineError> {
        self.send(Command::Seek(frame))
    }

    /// The tempo map of the most recent project.
    pub fn tempo(&self) -> daw_model::TempoMap {
        match &self.project {
            Some(p) => p.tempo(),
            None => Project::new("").tempo(),
        }
    }

    /// Input state shared with input streams and the renderer.
    pub fn input(&self) -> &Arc<InputShared> {
        &self.input
    }

    /// Output latency the device reports, in frames.
    pub fn output_latency_frames(&self) -> u32 {
        self.shared.output_latency.load(Ordering::Relaxed)
    }

    /// Output plus input latency the devices report, in frames.
    pub fn measured_latency_frames(&self) -> u32 {
        self.shared.output_latency.load(Ordering::Relaxed)
            + self.input.latency_frames.load(Ordering::Relaxed)
    }

    pub fn set_metronome(&mut self, enabled: bool, gain: f32) -> Result<(), EngineError> {
        self.send(Command::SetMetronome { enabled, gain })
    }

    /// The count-in for `bars` bars at the tempo and meter where the
    /// transport is now.
    pub fn count_in(&self, bars: u32) -> Option<CountIn> {
        if bars == 0 {
            return None;
        }
        let frame = self.shared.frame() as f64;
        let clicks = match &self.project {
            Some(p) => crate::arrangement::click_segments(p, self.sample_rate),
            None => crate::arrangement::click_segments(&Project::new(""), self.sample_rate),
        };
        let seg = clicks
            .iter()
            .rev()
            .find(|s| s.start_frame <= frame)
            .or(clicks.first())?;
        let beats = f64::from(bars * seg.beats_per_bar);
        Some(CountIn {
            frames: (beats * seg.frames_per_beat).round() as u64,
            frames_per_beat: seg.frames_per_beat,
            beats_per_bar: seg.beats_per_bar,
        })
    }

    /// Starts recording at the playhead, after `count_in` if stopped.
    /// Returns the take counter to pass to [`Engine::finish_recording`].
    pub fn record(&mut self, count_in: Option<CountIn>) -> Result<u64, EngineError> {
        let before = self.shared.rec_started.load(Ordering::Acquire);
        self.collect_midi();
        self.midi_take.clear();
        self.send(Command::Record(count_in))?;
        Ok(before)
    }

    /// Stops the transport (`pause`) or just the take, then waits for the
    /// audio thread to publish where the take began and ended. Returns
    /// `None` if recording never started (stopped during the count-in).
    pub fn finish_recording(
        &mut self,
        started_before: u64,
        pause: bool,
    ) -> Result<Option<RecordMarks>, EngineError> {
        self.send(if pause {
            Command::Pause
        } else {
            Command::StopRecording
        })?;
        // Wait until the audio thread has handled everything sent so far.
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.shared.processed.load(Ordering::Acquire) < self.sent {
            if Instant::now() > deadline {
                return Err(EngineError::Timeout);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        if self.shared.rec_started.load(Ordering::Acquire) == started_before {
            return Ok(None);
        }
        let (start_frame, start_input_frame, stop_frame) = self.shared.marks();
        Ok(Some(RecordMarks {
            start_frame,
            start_input_frame,
            stop_frame,
        }))
    }

    pub fn transport(&self) -> TransportState {
        self.shared.snapshot(self.sample_rate)
    }

    /// Frees arrangements the audio thread has finished with.
    pub fn collect_garbage(&mut self) {
        while self.garbage.pop().is_ok() {}
    }

    #[cfg(test)]
    pub(crate) fn pending_garbage(&self) -> usize {
        self.garbage.slots()
    }

    fn send(&mut self, cmd: Command) -> Result<(), EngineError> {
        self.commands
            .push(cmd)
            .map_err(|_| EngineError::QueueFull)?;
        self.sent += 1;
        Ok(())
    }
}
