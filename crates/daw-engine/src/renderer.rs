//! The audio-thread half of the engine.

use crate::arrangement::{
    automated_gain, for_each_beat, transport_at, Arrangement, ClickSegment, ParamRef, RtClip,
    RtInsert, RtKind, RtParamAuto, RtStretch, RtTrack,
};
use crate::input::InputShared;
use crate::jam_io::{DeviceClock, FrameRing, JamFlags, PlayoutRing, ScheduledStart};
use crate::processor::AudioBlock;
use daw_model::devices::ParamValues;
use daw_plugin_ipc::{ShmEvent, Transport};
use rtrb::{Consumer, Producer};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

/// Largest block rendered in one pass. Device callbacks larger than this are
/// split, so scratch buffers can be allocated once up front.
pub const MAX_BLOCK: usize = 2048;
/// How much of an audio callback hosted plugins may use, in total.
const PLUGIN_SHARE_OF_CALLBACK: f64 = 0.7;

/// Clicks before recording starts, while the transport waits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CountIn {
    pub frames: u64,
    pub frames_per_beat: f64,
    pub beats_per_bar: u32,
}

pub enum Command {
    Play,
    Pause,
    Seek(u64),
    SetArrangement(Box<Arrangement>),
    /// Start recording: after the count-in if the transport is stopped,
    /// otherwise on the next block (punch in).
    Record(Option<CountIn>),
    /// Stop recording but keep playing (punch out).
    StopRecording,
    SetMetronome {
        enabled: bool,
        gain: f32,
    },
    /// A note played live, for the track receiving MIDI input.
    Midi(MidiEvent),
    /// Start playing from a position at an exact device frame (jamming:
    /// everyone starts together).
    PlayAt(ScheduledStart),
    /// Loop playback between two frames (start, end), or stop looping.
    /// Ignored while recording or jamming.
    SetLoop(Option<(u64, u64)>),
}

/// The renderer's ends of the jam hand-offs (see [`crate::jam_io`]).
pub(crate) struct JamParts {
    pub live: Arc<FrameRing>,
    pub playout: Arc<PlayoutRing>,
    pub clock: Arc<DeviceClock>,
    pub flags: Arc<JamFlags>,
}

/// A live note on or off. Velocity 0 is note-off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiEvent {
    pub pitch: u8,
    pub velocity: u8,
}

/// A live MIDI event that arrived while recording, stamped with the
/// transport frame of the block it was heard in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordedMidi {
    pub frame: u64,
    pub event: MidiEvent,
}

/// State the audio thread publishes for the UI. Plain atomics: readers may
/// see a position one block stale, which is fine for drawing.
#[derive(Debug)]
pub struct Shared {
    position: AtomicU64,
    playing: AtomicBool,
    peak_l: AtomicU32,
    peak_r: AtomicU32,
    /// Output latency the device last reported, in frames.
    pub(crate) output_latency: AtomicU32,
    recording: AtomicBool,
    counting_in: AtomicBool,
    /// Frames of count-in left.
    count_in_left: AtomicU64,
    /// Where the current (or last) take started and stopped. Written before
    /// the matching epoch is bumped with Release ordering.
    rec_start_frame: AtomicU64,
    rec_start_input: AtomicU64,
    rec_stop_frame: AtomicU64,
    /// Bumped each time recording actually starts and stops.
    pub(crate) rec_started: AtomicU64,
    pub(crate) rec_stopped: AtomicU64,
    /// Commands the audio thread has handled.
    pub(crate) processed: AtomicU64,
}

impl Shared {
    pub(crate) fn new() -> Self {
        Self {
            position: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            peak_l: AtomicU32::new(0),
            peak_r: AtomicU32::new(0),
            output_latency: AtomicU32::new(0),
            recording: AtomicBool::new(false),
            counting_in: AtomicBool::new(false),
            count_in_left: AtomicU64::new(0),
            rec_start_frame: AtomicU64::new(0),
            rec_start_input: AtomicU64::new(0),
            rec_stop_frame: AtomicU64::new(0),
            rec_started: AtomicU64::new(0),
            rec_stopped: AtomicU64::new(0),
            processed: AtomicU64::new(0),
        }
    }

    pub fn snapshot(&self, sample_rate: u32) -> TransportState {
        let frame = self.position.load(Ordering::Relaxed);
        let sr = f64::from(sample_rate);
        TransportState {
            playing: self.playing.load(Ordering::Relaxed),
            frame,
            seconds: frame as f64 / sr,
            // Read-and-reset so the UI sees the loudest peak since it last looked.
            peak_l: f32::from_bits(self.peak_l.swap(0, Ordering::Relaxed)),
            peak_r: f32::from_bits(self.peak_r.swap(0, Ordering::Relaxed)),
            recording: self.recording.load(Ordering::Relaxed),
            counting_in: self.counting_in.load(Ordering::Relaxed),
            count_in_seconds: self.count_in_left.load(Ordering::Relaxed) as f64 / sr,
            record_start_seconds: self.rec_start_frame.load(Ordering::Relaxed) as f64 / sr,
        }
    }

    /// The playhead, in frames.
    pub(crate) fn frame(&self) -> u64 {
        self.position.load(Ordering::Relaxed)
    }

    /// `(start frame, start input frame, stop frame)` of the last take.
    pub(crate) fn marks(&self) -> (u64, u64, u64) {
        (
            self.rec_start_frame.load(Ordering::Relaxed),
            self.rec_start_input.load(Ordering::Relaxed),
            self.rec_stop_frame.load(Ordering::Relaxed),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransportState {
    pub playing: bool,
    pub frame: u64,
    pub seconds: f64,
    pub peak_l: f32,
    pub peak_r: f32,
    pub recording: bool,
    pub counting_in: bool,
    /// Count-in time left.
    pub count_in_seconds: f64,
    /// Where the current take started (meaningful while `recording`).
    pub record_start_seconds: f64,
}

/// Synthesised click sounds and the one currently ringing.
struct Metronome {
    enabled: bool,
    gain: f32,
    accent: Vec<f32>,
    normal: Vec<f32>,
    /// (is accent, next sample index) of the click being played.
    ringing: Option<(bool, usize)>,
}

impl Metronome {
    fn new(sample_rate: u32) -> Self {
        let click = |freq: f64| -> Vec<f32> {
            let sr = f64::from(sample_rate.max(1));
            let len = (sr * 0.03) as usize;
            let attack = (sr * 0.001).max(1.0);
            (0..len)
                .map(|i| {
                    let t = i as f64 / sr;
                    let env = (i as f64 / attack).min(1.0) * (-t * 160.0).exp();
                    (env * (std::f64::consts::TAU * freq * t).sin()) as f32
                })
                .collect()
        };
        Self {
            enabled: false,
            gain: 0.5,
            accent: click(1760.0),
            normal: click(1320.0),
            ringing: None,
        }
    }

    /// Adds clicks for beats of `grid` falling in `[from, from + frames)`
    /// to `out`, continuing a click that rang over from the last block.
    fn render(&mut self, out: &mut [f32], channels: usize, grid: &[ClickSegment], from: u64) {
        let frames = out.len() / channels;
        let mut cursor = 0;
        let mut beats = [(0usize, false); 8];
        let mut n = 0;
        for_each_beat(grid, from, from + frames as u64, |f, down| {
            if n < beats.len() {
                beats[n] = ((f - from) as usize, down);
                n += 1;
            }
        });
        for &(at, down) in &beats[..n] {
            self.ring(out, channels, cursor, at);
            self.ringing = Some((down, 0));
            cursor = at;
        }
        self.ring(out, channels, cursor, frames);
    }

    /// Plays the ringing click into frames `[from, to)` of `out`.
    fn ring(&mut self, out: &mut [f32], channels: usize, from: usize, to: usize) {
        let Some((accent, mut pos)) = self.ringing else {
            return;
        };
        let sound = if accent { &self.accent } else { &self.normal };
        for i in from..to {
            let Some(&s) = sound.get(pos) else {
                self.ringing = None;
                return;
            };
            for o in &mut out[i * channels..(i + 1) * channels] {
                *o += s * self.gain;
            }
            pos += 1;
        }
        self.ringing = Some((accent, pos));
    }
}

struct CountInState {
    grid: [ClickSegment; 1],
    elapsed: u64,
    left: u64,
}

pub struct Renderer {
    commands: Consumer<Command>,
    /// Replaced arrangements go back to the control thread to be freed.
    garbage: Producer<Box<Arrangement>>,
    arrangement: Box<Arrangement>,
    shared: Arc<Shared>,
    input: Arc<InputShared>,
    position: u64,
    playing: bool,
    recording: bool,
    count_in: Option<CountInState>,
    metronome: Metronome,
    /// Live MIDI heard while recording, for the control side to collect.
    midi_recorded: Producer<RecordedMidi>,
    scratch_l: Vec<f32>,
    scratch_r: Vec<f32>,
    master_l: Vec<f32>,
    master_r: Vec<f32>,
    jam: JamParts,
    /// Frames rendered since the stream started, playing or not: the
    /// timeline jam playout is scheduled on.
    device_frame: u64,
    /// A jam start waiting for its device frame.
    pending_start: Option<ScheduledStart>,
    /// Loop range in frames (start < end).
    loop_range: Option<(u64, u64)>,
    /// The live track's output this block (what this player sends).
    live_l: Vec<f32>,
    live_r: Vec<f32>,
    /// Remote audio this block.
    remote_l: Vec<f32>,
    remote_r: Vec<f32>,
}

impl Renderer {
    pub(crate) fn new(
        commands: Consumer<Command>,
        garbage: Producer<Box<Arrangement>>,
        shared: Arc<Shared>,
        input: Arc<InputShared>,
        midi_recorded: Producer<RecordedMidi>,
        jam: JamParts,
        sample_rate: u32,
    ) -> Self {
        Self {
            commands,
            garbage,
            arrangement: Box::new(Arrangement {
                sample_rate,
                ..Default::default()
            }),
            shared,
            input,
            position: 0,
            playing: false,
            recording: false,
            count_in: None,
            metronome: Metronome::new(sample_rate),
            midi_recorded,
            scratch_l: vec![0.0; MAX_BLOCK],
            scratch_r: vec![0.0; MAX_BLOCK],
            master_l: vec![0.0; MAX_BLOCK],
            master_r: vec![0.0; MAX_BLOCK],
            jam,
            device_frame: 0,
            pending_start: None,
            loop_range: None,
            live_l: vec![0.0; MAX_BLOCK],
            live_r: vec![0.0; MAX_BLOCK],
            remote_l: vec![0.0; MAX_BLOCK],
            remote_r: vec![0.0; MAX_BLOCK],
        }
    }

    /// Called by the output stream with the latency the device reports.
    pub fn report_output_latency(&self, frames: u32) {
        self.shared.output_latency.store(frames, Ordering::Relaxed);
    }

    fn drain_commands(&mut self, input_now: u64) {
        while let Ok(cmd) = self.commands.pop() {
            match cmd {
                Command::Play => {
                    if self.count_in.is_none() {
                        self.playing = true;
                    }
                }
                Command::Pause => {
                    self.pending_start = None;
                    self.stop_recording();
                    self.count_in = None;
                    self.playing = false;
                    self.release_sequenced_notes();
                }
                Command::Seek(frame) => {
                    // Moving the playhead mid-take would scramble the take.
                    if !self.recording {
                        self.position = frame;
                        self.release_sequenced_notes();
                    }
                }
                Command::SetArrangement(mut next) => {
                    next.adopt_state(&mut self.arrangement, self.position);
                    let old = std::mem::replace(&mut self.arrangement, next);
                    // The garbage queue is as deep as the command queue, so this
                    // only fails if the control side stopped collecting. Dropping
                    // here then is a last resort, not the normal path.
                    let _ = self.garbage.push(old);
                }
                Command::Record(_) if self.recording || self.count_in.is_some() => {}
                Command::Record(count_in) => match count_in {
                    Some(ci) if !self.playing && ci.frames > 0 => {
                        self.count_in = Some(CountInState {
                            grid: [ClickSegment {
                                start_frame: 0.0,
                                frames_per_beat: ci.frames_per_beat,
                                beats_per_bar: ci.beats_per_bar,
                            }],
                            elapsed: 0,
                            left: ci.frames,
                        });
                        self.metronome.ringing = None;
                    }
                    _ => {
                        self.playing = true;
                        self.start_recording(input_now);
                    }
                },
                Command::StopRecording => self.stop_recording(),
                Command::SetMetronome { enabled, gain } => {
                    self.metronome.enabled = enabled;
                    self.metronome.gain = gain;
                }
                Command::Midi(event) => self.play_live(event),
                Command::PlayAt(start) => {
                    if !self.recording {
                        self.pending_start = Some(start);
                    }
                }
                Command::SetLoop(range) => {
                    self.loop_range = range.filter(|(s, e)| e > s);
                }
            }
            self.shared.processed.fetch_add(1, Ordering::Release);
        }
    }

    fn release_sequenced_notes(&mut self) {
        for t in &mut self.arrangement.tracks {
            if let Some(s) = t.synth.as_mut() {
                s.release_sequenced();
            }
            if t.plugin.is_some() {
                t.release_plugin_notes();
            }
        }
    }

    fn play_live(&mut self, event: MidiEvent) {
        if let Some(track) = self.arrangement.tracks.iter_mut().find(|t| t.live) {
            if track.plugin.is_some() {
                track.queue_event(if event.velocity > 0 {
                    ShmEvent::note_on(0, event.pitch, event.velocity)
                } else {
                    ShmEvent::note_off(0, event.pitch)
                });
            } else if let Some(synth) = track.synth.as_mut() {
                if event.velocity > 0 {
                    synth.note_on(event.pitch, event.velocity, None);
                } else {
                    synth.note_off(event.pitch);
                }
            }
        }
        if self.recording {
            // Only full if the control side stopped collecting; drop then.
            let _ = self.midi_recorded.push(RecordedMidi {
                frame: self.position,
                event,
            });
        }
    }

    /// Marks the take's start at the current position. `input_frame` is the
    /// input frame count matching the start of the block about to render.
    fn start_recording(&mut self, input_frame: u64) {
        self.recording = true;
        let s = &self.shared;
        s.rec_start_frame.store(self.position, Ordering::Relaxed);
        s.rec_start_input.store(input_frame, Ordering::Relaxed);
        s.rec_started.fetch_add(1, Ordering::Release);
        s.recording.store(true, Ordering::Relaxed);
    }

    fn stop_recording(&mut self) {
        if !self.recording {
            return;
        }
        self.recording = false;
        let s = &self.shared;
        s.rec_stop_frame.store(self.position, Ordering::Relaxed);
        s.rec_stopped.fetch_add(1, Ordering::Release);
        s.recording.store(false, Ordering::Relaxed);
    }

    /// Fills `out` (interleaved, `channels` wide) with the next block.
    ///
    /// Real-time safe: no allocation, locking or I/O.
    pub fn process(&mut self, out: &mut [f32], channels: usize) {
        // Input frames that have arrived by the start of this callback.
        let input_now = self.input.captured_frames.load(Ordering::Acquire);
        self.drain_commands(input_now);
        out.fill(0.0);
        if channels == 0 {
            self.publish(0.0, 0.0);
            return;
        }

        let total = out.len() / channels;
        // Plugins share most of the callback's time; past that they're
        // skipped for this callback rather than making the device glitch.
        let rate = f64::from(self.arrangement.sample_rate.max(1));
        crate::plugins::set_block_deadline(Some(
            std::time::Instant::now()
                + std::time::Duration::from_secs_f64(
                    total as f64 / rate * PLUGIN_SHARE_OF_CALLBACK,
                ),
        ));
        let jam = self.jam.flags.active.load(Ordering::Relaxed);
        if jam {
            self.jam.clock.publish(self.device_frame);
        }
        let mut done = 0;
        let mut peak_l = 0.0f32;
        let mut peak_r = 0.0f32;
        while done < total {
            let mut frames = (total - done).min(MAX_BLOCK);
            if let Some(start) = self.pending_start {
                if start.device_frame <= self.device_frame {
                    self.start_scheduled(start);
                } else {
                    // Render up to the start exactly, then start.
                    let until = (start.device_frame - self.device_frame) as usize;
                    frames = frames.min(until);
                }
            }
            let chunk = &mut out[done * channels..(done + frames) * channels];
            if jam {
                self.live_l[..frames].fill(0.0);
                self.live_r[..frames].fill(0.0);
            }

            if let Some(ci) = self.count_in.as_mut() {
                // Clicks only; the transport waits.
                let n = frames.min(ci.left as usize);
                let chunk = &mut chunk[..n * channels];
                self.metronome.render(chunk, channels, &ci.grid, ci.elapsed);
                ci.elapsed += n as u64;
                ci.left -= n as u64;
                let finished = ci.left == 0;
                self.mix_jam(jam, chunk, channels, n);
                done += n;
                if finished {
                    self.count_in = None;
                    self.playing = true;
                    // Frames into this callback count as input already
                    // arrived: they play out that much later.
                    self.start_recording(input_now + done as u64);
                }
                continue;
            }
            if !self.playing {
                // Stopped: no clips, but live notes and effect tails still sound.
                self.render_block(chunk, channels, frames, false, jam);
                for frame in chunk.chunks_exact(channels) {
                    peak_l = peak_l.max(frame[0].abs());
                    peak_r = peak_r.max(frame[channels.min(2) - 1].abs());
                }
                self.mix_jam(jam, chunk, channels, frames);
                done += frames;
                continue;
            }

            // Looping: render up to the loop end, then jump back. Only when
            // the playhead is before the end, so playing on from past it works.
            let loop_end = self
                .loop_range
                .filter(|&(_, end)| !self.recording && !jam && self.position < end);
            if let Some((_, end)) = loop_end {
                frames = frames.min((end - self.position) as usize);
            }
            let chunk = &mut out[done * channels..(done + frames) * channels];
            self.render_block(chunk, channels, frames, true, jam);
            if self.metronome.enabled {
                self.metronome
                    .render(chunk, channels, &self.arrangement.clicks, self.position);
            }
            for frame in chunk.chunks_exact(channels) {
                peak_l = peak_l.max(frame[0].abs());
                peak_r = peak_r.max(frame[channels.min(2) - 1].abs());
            }
            self.mix_jam(jam, chunk, channels, frames);
            self.position += frames as u64;
            done += frames;
            if let Some((start, end)) = loop_end {
                if self.position >= end {
                    self.position = start;
                    self.release_sequenced_notes();
                }
            }
        }
        self.publish(peak_l, peak_r);
    }

    /// Starts the transport for a jam start whose device frame has come
    /// (or passed: then from as far in as the others already are).
    fn start_scheduled(&mut self, start: ScheduledStart) {
        self.pending_start = None;
        self.count_in = None;
        self.position = start.position + (self.device_frame - start.device_frame);
        self.playing = true;
        self.release_sequenced_notes();
    }

    /// Hands this block's live-track output to the jam session, mixes in
    /// remote players, and advances the device clock.
    fn mix_jam(&mut self, jam: bool, chunk: &mut [f32], channels: usize, frames: usize) {
        if jam && frames > 0 {
            let at = self.device_frame;
            self.jam
                .live
                .write(at, &self.live_l[..frames], &self.live_r[..frames]);
            let gain = f32::from_bits(self.jam.flags.gain.load(Ordering::Relaxed));
            let (l, r) = (&mut self.remote_l[..frames], &mut self.remote_r[..frames]);
            l.fill(0.0);
            r.fill(0.0);
            self.jam.playout.take(at, l, r, gain);
            for (i, frame) in chunk.chunks_exact_mut(channels).enumerate() {
                if channels == 1 {
                    frame[0] += 0.5 * (l[i] + r[i]);
                } else {
                    frame[0] += l[i];
                    frame[1] += r[i];
                }
            }
        }
        self.device_frame += frames as u64;
    }

    fn publish(&self, peak_l: f32, peak_r: f32) {
        let s = &self.shared;
        s.position.store(self.position, Ordering::Relaxed);
        s.playing.store(self.playing, Ordering::Relaxed);
        s.counting_in
            .store(self.count_in.is_some(), Ordering::Relaxed);
        s.count_in_left.store(
            self.count_in.as_ref().map_or(0, |c| c.left),
            Ordering::Relaxed,
        );
        s.peak_l.fetch_max(peak_l.to_bits(), Ordering::Relaxed);
        s.peak_r.fetch_max(peak_r.to_bits(), Ordering::Relaxed);
    }

    /// Renders the mix graph for one block into `out`. With `playing`
    /// false, clips and clip notes are skipped but synths and effects still
    /// run, so live playing and reverb tails are heard while stopped.
    fn render_block(
        &mut self,
        out: &mut [f32],
        channels: usize,
        frames: usize,
        playing: bool,
        jam: bool,
    ) {
        let block_start = self.position;
        let block_end = block_start + frames as u64;
        let sample_rate = self.arrangement.sample_rate;
        let Arrangement {
            tracks,
            buses,
            master_inserts,
            master_gain,
            master_auto,
            meters,
            tempo,
            ..
        } = &mut *self.arrangement;
        let transport = transport_at(tempo, sample_rate, block_start, playing);

        for [l, r] in buses.iter_mut() {
            l[..frames].fill(0.0);
            r[..frames].fill(0.0);
        }
        let master_l = &mut self.master_l[..frames];
        let master_r = &mut self.master_r[..frames];
        master_l.fill(0.0);
        master_r.fill(0.0);

        for track in tracks.iter_mut() {
            let left = &mut self.scratch_l[..frames];
            let right = &mut self.scratch_r[..frames];
            let mut active = false;

            if let RtKind::Bus(slot) = track.kind {
                left.copy_from_slice(&buses[slot][0][..frames]);
                right.copy_from_slice(&buses[slot][1][..frames]);
                active = true;
            } else {
                left.fill(0.0);
                right.fill(0.0);
            }

            if playing {
                // Clips are sorted by start; stop once they begin after this block.
                for clip in track.clips.iter_mut().take_while(|c| c.start < block_end) {
                    if clip.end() <= block_start {
                        continue;
                    }
                    if clip.stretch.is_some() {
                        mix_stretched(clip, block_start, left, right);
                    } else {
                        mix_clip(clip, block_start, left, right);
                    }
                    active = true;
                }
            }

            if let Some(synth) = track.synth.as_mut() {
                if automate_params(
                    &track.instrument_autos,
                    &mut track.synth_params,
                    block_start,
                ) {
                    synth.set_params(&track.synth_params);
                }
                let mut next = track.notes.partition_point(|n| n.start < block_start);
                let notes_here =
                    playing && track.notes.get(next).is_some_and(|n| n.start < block_end);
                if notes_here || !synth.is_silent() {
                    active = true;
                    for i in 0..frames {
                        let frame = block_start + i as u64;
                        while playing
                            && next < track.notes.len()
                            && track.notes[next].start == frame
                        {
                            let n = track.notes[next];
                            synth.note_on(n.pitch, n.velocity, Some(n.end));
                            next += 1;
                        }
                        let s = synth.next_sample(frame);
                        left[i] += s;
                        right[i] += s;
                    }
                }
            }

            if track.plugin.is_some() {
                render_plugin_instrument(
                    track,
                    block_start,
                    frames,
                    playing,
                    &transport,
                    left,
                    right,
                );
                active = true;
            }

            if !active && track.inserts.is_empty() {
                continue;
            }
            automate_inserts(&mut track.inserts, block_start);
            run_inserts(&mut track.inserts, left, right, sample_rate, &transport);

            for send in track.sends.iter().filter(|s| s.pre_fader) {
                let [bl, br] = &mut buses[send.bus];
                mix_ramped(
                    left,
                    right,
                    bl,
                    br,
                    send.gain_at(block_start),
                    send.gain_at(block_end),
                );
            }

            let mut peak = 0.0f32;
            if track.gain_automated() {
                let (l0, r0) = track.gains_at(block_start);
                let (l1, r1) = track.gains_at(block_end);
                let step = 1.0 / frames as f32;
                for i in 0..frames {
                    let t = i as f32 * step;
                    left[i] *= l0 + (l1 - l0) * t;
                    right[i] *= r0 + (r1 - r0) * t;
                    peak = peak.max(left[i].abs()).max(right[i].abs());
                }
            } else {
                for i in 0..frames {
                    left[i] *= track.gain_l;
                    right[i] *= track.gain_r;
                    peak = peak.max(left[i].abs()).max(right[i].abs());
                }
            }
            meters.report(track.meter, peak);
            if jam && track.live {
                // What this player sends to a jam: the track they're playing.
                self.live_l[..frames].copy_from_slice(left);
                self.live_r[..frames].copy_from_slice(right);
            }

            for send in track.sends.iter().filter(|s| !s.pre_fader) {
                let [bl, br] = &mut buses[send.bus];
                mix_ramped(
                    left,
                    right,
                    bl,
                    br,
                    send.gain_at(block_start),
                    send.gain_at(block_end),
                );
            }

            let (dl, dr): (&mut [f32], &mut [f32]) = match track.output {
                Some(bus) => {
                    let [bl, br] = &mut buses[bus];
                    (&mut bl[..frames], &mut br[..frames])
                }
                None => (&mut *master_l, &mut *master_r),
            };
            for i in 0..frames {
                dl[i] += left[i];
                dr[i] += right[i];
            }
        }

        automate_inserts(master_inserts, block_start);
        run_inserts(master_inserts, master_l, master_r, sample_rate, &transport);
        let (g0, g1) = match master_auto {
            Some(lane) => (
                automated_gain(lane.value_at(block_start)),
                automated_gain(lane.value_at(block_end)),
            ),
            None => (*master_gain, *master_gain),
        };
        let step = 1.0 / frames as f32;
        let mut peak = 0.0f32;
        for i in 0..frames {
            let g = g0 + (g1 - g0) * (i as f32 * step);
            let l = master_l[i] * g;
            let r = master_r[i] * g;
            peak = peak.max(l.abs()).max(r.abs());
            let frame = &mut out[i * channels..(i + 1) * channels];
            if channels == 1 {
                frame[0] += 0.5 * (l + r);
            } else {
                frame[0] += l;
                frame[1] += r;
            }
        }
        meters.report(meters.ids.len() - 1, peak);
    }
}

/// Adds `left`/`right` into a bus, with the gain moving from `g0` to `g1`
/// across the block.
#[inline]
fn mix_ramped(left: &[f32], right: &[f32], bl: &mut [f32], br: &mut [f32], g0: f32, g1: f32) {
    let frames = left.len();
    if g0 == g1 {
        for i in 0..frames {
            bl[i] += left[i] * g0;
            br[i] += right[i] * g0;
        }
    } else {
        let step = (g1 - g0) / frames as f32;
        for i in 0..frames {
            let g = g0 + step * i as f32;
            bl[i] += left[i] * g;
            br[i] += right[i] * g;
        }
    }
}

/// Moves built-in parameters to their automation's value at `frame`;
/// true if any changed. Plugin parameters are left to the caller.
#[inline]
fn automate_params(autos: &[RtParamAuto], params: &mut ParamValues, frame: u64) -> bool {
    let mut changed = false;
    for a in autos {
        if let ParamRef::Builtin(i) = a.param {
            let v = a.lane.value_at(frame);
            if i < params.len() && params[i] != v {
                params[i] = v;
                changed = true;
            }
        }
    }
    changed
}

/// Applies automation to an insert chain at the start of a block: built-in
/// effects get new parameters, plugins a parameter event.
fn automate_inserts(inserts: &mut [RtInsert], frame: u64) {
    for ins in inserts.iter_mut().filter(|i| !i.autos.is_empty()) {
        let Some(fx) = ins.fx.as_mut() else {
            continue;
        };
        if automate_params(&ins.autos, &mut ins.params, frame) {
            fx.set_params(&ins.params);
        }
        for a in &ins.autos {
            if let ParamRef::Plugin(id) = a.param {
                fx.automate(id, f64::from(a.lane.value_at(frame)));
            }
        }
    }
}

#[inline]
fn run_inserts(
    inserts: &mut [RtInsert],
    left: &mut [f32],
    right: &mut [f32],
    sample_rate: u32,
    transport: &Transport,
) {
    for ins in inserts.iter_mut().filter(|i| !i.bypass) {
        if let Some(fx) = ins.fx.as_mut() {
            fx.process(&mut AudioBlock {
                left: &mut *left,
                right: &mut *right,
                sample_rate,
                transport,
            });
        }
    }
}

/// Runs a hosted instrument for one block: queued live notes, then the
/// sequence's note-offs and note-ons that fall in the block, in time order.
/// `left`/`right` are silent on entry and hold the plugin's output after.
fn render_plugin_instrument(
    track: &mut RtTrack,
    block_start: u64,
    frames: usize,
    playing: bool,
    transport: &Transport,
    left: &mut [f32],
    right: &mut [f32],
) {
    let block_end = block_start + frames as u64;
    let cap = track.events.capacity();
    track.events.clear();
    for e in track.pending.drain(..) {
        if track.events.len() < cap {
            track.events.push(e);
        }
    }
    for a in &track.instrument_autos {
        if let (ParamRef::Plugin(id), true) = (a.param, track.events.len() < cap) {
            let v = f64::from(a.lane.value_at(block_start));
            track.events.push(ShmEvent::param(0, id, v));
        }
    }
    if playing {
        // Offs before ons at the same frame, so a repeated note retriggers.
        let mut i = track.note_offs.partition_point(|n| n.end < block_start);
        while let Some(n) = track.note_offs.get(i).filter(|n| n.end < block_end) {
            let key = n.pitch as usize;
            if track.sounding[key] > 0 && track.events.len() < cap {
                track.sounding[key] -= 1;
                track
                    .events
                    .push(ShmEvent::note_off((n.end - block_start) as u32, n.pitch));
            }
            i += 1;
        }
        let mut j = track.notes.partition_point(|n| n.start < block_start);
        while let Some(n) = track.notes.get(j).filter(|n| n.start < block_end) {
            if track.events.len() < cap {
                track.sounding[n.pitch as usize] =
                    track.sounding[n.pitch as usize].saturating_add(1);
                track.events.push(ShmEvent::note_on(
                    (n.start - block_start) as u32,
                    n.pitch,
                    n.velocity,
                ));
            }
            j += 1;
        }
        // Stable insertion sort by offset: tiny lists, no allocation.
        let ev = &mut track.events;
        for a in 1..ev.len() {
            let mut b = a;
            while b > 0 && ev[b - 1].offset > ev[b].offset {
                ev.swap(b - 1, b);
                b -= 1;
            }
        }
    }
    if let Some(rt) = &track.plugin {
        let _ = crate::plugins::process_plugin(rt, left, right, &track.events, transport);
    }
}

/// Adds the part of `clip` that overlaps the block into `left`/`right`.
#[inline]
fn mix_clip(clip: &RtClip, block_start: u64, left: &mut [f32], right: &mut [f32]) {
    let frames = left.len() as u64;
    let from = clip.start.max(block_start);
    let to = clip.end().min(block_start + frames);
    let fade = clip.declick_frames as f32;
    for t in from..to {
        let in_clip = t - clip.start;
        let src = (clip.src_offset + in_clip) as usize;
        let (l, r) = clip.audio.stereo_frame(src);
        let mut g = clip.gain;
        if clip.declick_frames > 0 {
            let from_edge = in_clip.min(clip.len - 1 - in_clip) as f32;
            if from_edge < fade {
                g *= from_edge / fade;
            }
        }
        let i = (t - block_start) as usize;
        left[i] += l * g;
        right[i] += r * g;
    }
}

/// Mixes a clip that follows the tempo, through its stretcher.
fn mix_stretched(clip: &mut RtClip, block_start: u64, left: &mut [f32], right: &mut [f32]) {
    let frames = left.len() as u64;
    let from = clip.start.max(block_start);
    let to = clip.end().min(block_start + frames);
    if to <= from {
        return;
    }
    let n = (to - from) as usize;
    let Some(st) = clip.stretch.as_mut() else {
        return;
    };
    let map = &st.map;
    st.stretcher
        .render(&clip.audio.channels, &|f| RtStretch::pos(map, f), from, n);
    let (l, r) = (st.stretcher.output(0, n), st.stretcher.output(1, n));
    let fade = clip.declick_frames as f32;
    for i in 0..n {
        let t = from + i as u64;
        let in_clip = t - clip.start;
        let mut g = clip.gain;
        if clip.declick_frames > 0 {
            let from_edge = in_clip.min(clip.len - 1 - in_clip) as f32;
            if from_edge < fade {
                g *= from_edge / fade;
            }
        }
        let o = (t - block_start) as usize;
        left[o] += l[i] * g;
        right[o] += r[i] * g;
    }
}

#[cfg(test)]
mod tests {
    use super::CountIn;
    use crate::arrangement::tests::{project_with_clip, ramp_assets};
    use crate::Engine;

    /// Runs `f` while a thread drives the renderer, the way a device would.
    fn with_audio_thread<T>(r: &mut crate::Renderer, f: impl FnOnce() -> T) -> T {
        use std::sync::atomic::{AtomicBool, Ordering};
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut out = vec![0.0; 50];
                while !stop.load(Ordering::Relaxed) {
                    r.process(&mut out, 1);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            });
            let result = f();
            stop.store(true, Ordering::Relaxed);
            result
        })
    }

    fn engine_with(project: &daw_model::Project) -> (Engine, crate::Renderer) {
        let (mut engine, renderer) = Engine::new(1000);
        for (id, audio) in ramp_assets(1000, 1000) {
            engine.insert_asset(id, audio);
        }
        engine.set_project(project).unwrap();
        (engine, renderer)
    }

    #[test]
    fn silent_until_play_then_renders_clip_at_its_position() {
        // Clip at 0.5 s (frame 500), offset 50 frames, 250 frames long.
        let (mut engine, mut r) = engine_with(&project_with_clip(960, 480, 96));
        let mut out = vec![1.0; 2 * 8];
        r.process(&mut out, 2);
        assert!(out.iter().all(|&s| s == 0.0), "stopped transport is silent");

        engine.seek_frames(600).unwrap();
        engine.play().unwrap();
        r.process(&mut out, 2);
        // Frame 600 is 100 frames into the clip: source frame 150. Well past
        // the 2-frame declick at 1 kHz, so gain is unity.
        assert_eq!(&out[..4], &[150.0, 150.0, 151.0, 151.0]);
        assert_eq!(engine.transport().frame, 608);
    }

    #[test]
    fn declicks_clip_edges_and_stops_at_clip_end() {
        let (mut engine, mut r) = engine_with(&project_with_clip(960, 480, 96));
        engine.seek_frames(498).unwrap();
        engine.play().unwrap();
        let mut out = vec![0.0; 6];
        r.process(&mut out, 1);
        // Frames 498, 499 are before the clip; 500 is its first (faded to 0);
        // 501 is half way through the 2-frame fade.
        assert_eq!(out[..4], [0.0, 0.0, 0.0, 51.0 * 0.5]);
        assert_eq!(out[4..], [52.0, 53.0]);

        engine.seek_frames(748).unwrap();
        let mut out = vec![0.0; 4];
        r.process(&mut out, 1);
        assert_eq!(out[2..], [0.0, 0.0], "clip ends at frame 750");
    }

    #[test]
    fn applies_track_volume_and_pan() {
        let mut p = project_with_clip(0, 1920, 0);
        let t = p.tracks.get_mut("t").unwrap();
        t.volume_db = -6.0206;
        t.pan = 1.0;
        let (mut engine, mut r) = engine_with(&p);
        engine.seek_frames(100).unwrap();
        engine.play().unwrap();
        let mut out = vec![0.0; 2];
        r.process(&mut out, 2);
        assert_eq!(out[0], 0.0, "hard right pan silences the left side");
        assert!(
            (out[1] - 50.0).abs() < 0.01,
            "-6 dB halves the level: {}",
            out[1]
        );
    }

    #[test]
    fn swapping_arrangement_returns_old_one_for_cleanup() {
        let (mut engine, mut r) = engine_with(&project_with_clip(0, 960, 0));
        assert_eq!(engine.pending_garbage(), 0);
        let mut out = vec![0.0; 2];
        r.process(&mut out, 2);
        engine.set_project(&project_with_clip(0, 960, 0)).unwrap();
        r.process(&mut out, 2);
        // Two swaps reached the renderer (initial empty -> first, first ->
        // second); set_project collected the first, the second is pending.
        assert_eq!(engine.pending_garbage(), 1);
    }

    #[test]
    fn large_device_buffers_are_split() {
        let (mut engine, mut r) = engine_with(&project_with_clip(0, 1920, 0));
        engine.play().unwrap();
        let frames = super::MAX_BLOCK + 10;
        let mut out = vec![0.0; frames];
        r.process(&mut out, 1);
        // Source is 1000 frames, so this covers the clip and the silence after.
        assert_eq!(out[500], 500.0);
        assert_eq!(out[1500], 0.0);
        assert_eq!(engine.transport().frame, frames as u64);
    }

    #[test]
    fn metronome_clicks_on_beats_only_when_enabled() {
        // Empty project at 120 BPM, 1 kHz: a beat every 500 frames.
        let (mut engine, mut r) = Engine::new(1000);
        engine.set_project(&daw_model::Project::new("m")).unwrap();
        engine.play().unwrap();
        let mut out = vec![0.0; 1000];
        r.process(&mut out, 1);
        assert!(out.iter().all(|&s| s == 0.0), "metronome is off by default");

        engine.set_metronome(true, 1.0).unwrap();
        r.process(&mut out, 1); // frames 1000..2000: beats at 1000 and 1500
        assert!(out[1..30].iter().any(|s| s.abs() > 0.1));
        assert!(out[40..500].iter().all(|&s| s == 0.0));
        assert!(out[501..530].iter().any(|s| s.abs() > 0.1));
    }

    #[test]
    fn count_in_clicks_while_waiting_then_records_from_the_playhead() {
        let (mut engine, mut r) = engine_with(&project_with_clip(0, 1920, 0));
        engine.seek_frames(100).unwrap();
        engine
            .input()
            .captured_frames
            .store(5_000, std::sync::atomic::Ordering::Relaxed);
        let count_in = CountIn {
            frames: 1000,
            frames_per_beat: 250.0,
            beats_per_bar: 4,
        };
        let before = engine.record(Some(count_in)).unwrap();

        let mut out = vec![0.0; 600];
        r.process(&mut out, 1);
        let t = engine.transport();
        assert!(t.counting_in && !t.playing && !t.recording);
        assert_eq!(t.frame, 100, "the playhead waits during the count-in");
        assert!((t.count_in_seconds - 0.4).abs() < 1e-9);
        assert!(
            out[251..280].iter().any(|s| s.abs() > 0.05),
            "beat 2 clicks"
        );
        assert_eq!(out[100], 0.0, "no clip audio during the count-in");

        // The count-in ends 400 frames into this callback.
        r.process(&mut out, 1);
        let t = engine.transport();
        assert!(t.playing && t.recording && !t.counting_in);
        assert_eq!(t.frame, 300);
        assert_eq!(out[400 + 50], 150.0, "clip plays from frame 100 on");

        let marks = with_audio_thread(&mut r, || engine.finish_recording(before, true))
            .unwrap()
            .unwrap();
        assert_eq!((marks.start_frame, marks.start_input_frame), (100, 5_400));
        assert!(marks.stop_frame >= 300);
        assert!(!engine.transport().playing);
    }

    #[test]
    fn stopping_during_the_count_in_records_nothing() {
        let (mut engine, mut r) = engine_with(&project_with_clip(0, 960, 0));
        let count_in = CountIn {
            frames: 1000,
            frames_per_beat: 250.0,
            beats_per_bar: 4,
        };
        let before = engine.record(Some(count_in)).unwrap();
        let mut out = vec![0.0; 100];
        r.process(&mut out, 1);
        let marks = with_audio_thread(&mut r, || engine.finish_recording(before, true));
        assert_eq!(marks.unwrap(), None);
        assert!(!engine.transport().counting_in);
    }

    #[test]
    fn punch_in_while_playing_and_seek_is_ignored_mid_take() {
        let (mut engine, mut r) = engine_with(&project_with_clip(0, 960, 0));
        engine.play().unwrap();
        let mut out = vec![0.0; 50];
        r.process(&mut out, 1);
        let before = engine.record(engine.count_in(1)).unwrap();
        engine.seek_frames(0).unwrap();
        r.process(&mut out, 1);
        assert!(
            engine.transport().recording,
            "no count-in when already playing"
        );
        assert_eq!(
            engine.transport().frame,
            100,
            "seek ignored while recording"
        );

        let marks = with_audio_thread(&mut r, || engine.finish_recording(before, false))
            .unwrap()
            .unwrap();
        assert_eq!(marks.start_frame, 50);
        assert!(marks.stop_frame >= 100);
        assert!(engine.transport().playing, "punching out keeps playing");
    }

    #[test]
    fn loops_between_the_range_when_looping_is_on() {
        let mut p = project_with_clip(0, 1920, 0);
        // Ticks 480..960 at 120 bpm and 1 kHz: frames 250..500.
        p.loop_range = Some(daw_model::LoopRange {
            start_tick: 480,
            end_tick: 960,
        });
        let (mut engine, mut r) = engine_with(&p);
        engine.seek_frames(495).unwrap();
        engine.play().unwrap();
        let mut out = vec![0.0; 10];
        r.process(&mut out, 1);
        assert_eq!(
            out,
            [495., 496., 497., 498., 499., 500., 501., 502., 503., 504.]
        );

        engine.set_looping(true).unwrap();
        engine.seek_frames(495).unwrap();
        r.process(&mut out, 1);
        assert_eq!(
            out,
            [495., 496., 497., 498., 499., 250., 251., 252., 253., 254.]
        );
        assert_eq!(engine.transport().frame, 255);

        // Past the end it plays on.
        engine.seek_frames(600).unwrap();
        r.process(&mut out, 1);
        assert_eq!(out[0], 600.0);

        // A tempo change moves the range with the music.
        p.tempo_map[0].bpm = 60.0;
        engine.set_project(&p).unwrap();
        assert_eq!(engine.loop_frames(), Some((500, 1000)));

        engine.set_looping(false).unwrap();
        assert_eq!(engine.loop_frames(), None);
    }

    #[test]
    fn recording_plays_through_the_loop_end() {
        let mut p = project_with_clip(0, 1920, 0);
        p.loop_range = Some(daw_model::LoopRange {
            start_tick: 0,
            end_tick: 96,
        });
        let (mut engine, mut r) = engine_with(&p);
        engine.set_looping(true).unwrap();
        engine.record(None).unwrap();
        let mut out = vec![0.0; 100];
        r.process(&mut out, 1);
        assert_eq!(
            engine.transport().frame,
            100,
            "no jump back while recording"
        );
    }
}
