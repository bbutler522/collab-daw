//! The audio-thread half of the engine.

use crate::arrangement::{Arrangement, RtClip};
use crate::processor::AudioBlock;
use rtrb::{Consumer, Producer};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

/// Largest block rendered in one pass. Device callbacks larger than this are
/// split, so scratch buffers can be allocated once up front.
pub const MAX_BLOCK: usize = 2048;

pub enum Command {
    Play,
    Pause,
    Seek(u64),
    SetArrangement(Box<Arrangement>),
}

/// State the audio thread publishes for the UI. Plain atomics: readers may
/// see a position one block stale, which is fine for drawing.
#[derive(Debug)]
pub struct Shared {
    position: AtomicU64,
    playing: AtomicBool,
    peak_l: AtomicU32,
    peak_r: AtomicU32,
}

impl Shared {
    pub(crate) fn new() -> Self {
        Self {
            position: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            peak_l: AtomicU32::new(0),
            peak_r: AtomicU32::new(0),
        }
    }

    pub fn snapshot(&self, sample_rate: u32) -> TransportState {
        let frame = self.position.load(Ordering::Relaxed);
        TransportState {
            playing: self.playing.load(Ordering::Relaxed),
            frame,
            seconds: frame as f64 / f64::from(sample_rate),
            // Read-and-reset so the UI sees the loudest peak since it last looked.
            peak_l: f32::from_bits(self.peak_l.swap(0, Ordering::Relaxed)),
            peak_r: f32::from_bits(self.peak_r.swap(0, Ordering::Relaxed)),
        }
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
}

pub struct Renderer {
    commands: Consumer<Command>,
    /// Replaced arrangements go back to the control thread to be freed.
    garbage: Producer<Box<Arrangement>>,
    arrangement: Box<Arrangement>,
    shared: Arc<Shared>,
    position: u64,
    playing: bool,
    scratch_l: Vec<f32>,
    scratch_r: Vec<f32>,
}

impl Renderer {
    pub(crate) fn new(
        commands: Consumer<Command>,
        garbage: Producer<Box<Arrangement>>,
        shared: Arc<Shared>,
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
            position: 0,
            playing: false,
            scratch_l: vec![0.0; MAX_BLOCK],
            scratch_r: vec![0.0; MAX_BLOCK],
        }
    }

    fn drain_commands(&mut self) {
        while let Ok(cmd) = self.commands.pop() {
            match cmd {
                Command::Play => self.playing = true,
                Command::Pause => self.playing = false,
                Command::Seek(frame) => self.position = frame,
                Command::SetArrangement(next) => {
                    let old = std::mem::replace(&mut self.arrangement, next);
                    // The garbage queue is as deep as the command queue, so this
                    // only fails if the control side stopped collecting. Dropping
                    // here then is a last resort, not the normal path.
                    let _ = self.garbage.push(old);
                }
            }
        }
        self.shared.playing.store(self.playing, Ordering::Relaxed);
    }

    /// Fills `out` (interleaved, `channels` wide) with the next block.
    ///
    /// Real-time safe: no allocation, locking or I/O.
    pub fn process(&mut self, out: &mut [f32], channels: usize) {
        self.drain_commands();
        out.fill(0.0);
        if channels == 0 {
            return;
        }
        if !self.playing {
            self.shared.position.store(self.position, Ordering::Relaxed);
            return;
        }

        let mut peak_l = 0.0f32;
        let mut peak_r = 0.0f32;
        for chunk in out.chunks_mut(MAX_BLOCK * channels) {
            let frames = chunk.len() / channels;
            self.render_block(chunk, channels, frames);
            for frame in chunk.chunks_exact(channels) {
                peak_l = peak_l.max(frame[0].abs());
                peak_r = peak_r.max(frame[channels.min(2) - 1].abs());
            }
            self.position += frames as u64;
        }

        self.shared.position.store(self.position, Ordering::Relaxed);
        self.shared
            .peak_l
            .fetch_max(peak_l.to_bits(), Ordering::Relaxed);
        self.shared
            .peak_r
            .fetch_max(peak_r.to_bits(), Ordering::Relaxed);
    }

    fn render_block(&mut self, out: &mut [f32], channels: usize, frames: usize) {
        let block_start = self.position;
        let block_end = block_start + frames as u64;
        let sample_rate = self.arrangement.sample_rate;

        for track in &self.arrangement.tracks {
            let left = &mut self.scratch_l[..frames];
            let right = &mut self.scratch_r[..frames];
            left.fill(0.0);
            right.fill(0.0);

            let mut any = false;
            // Clips are sorted by start; stop once they begin after this block.
            for clip in track.clips.iter().take_while(|c| c.start < block_end) {
                if clip.end() <= block_start {
                    continue;
                }
                mix_clip(clip, block_start, left, right);
                any = true;
            }
            if !any {
                continue;
            }

            // Insert chain goes here: `processor.process(&mut block)` for each
            // insert, in place on the track's scratch buffers.
            let _block = AudioBlock {
                left: &mut *left,
                right: &mut *right,
                sample_rate,
            };

            for i in 0..frames {
                let l = left[i] * track.gain_l;
                let r = right[i] * track.gain_r;
                let frame = &mut out[i * channels..(i + 1) * channels];
                if channels == 1 {
                    frame[0] += 0.5 * (l + r);
                } else {
                    frame[0] += l;
                    frame[1] += r;
                }
            }
        }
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

#[cfg(test)]
mod tests {
    use crate::arrangement::tests::{project_with_clip, ramp_assets};
    use crate::Engine;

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
}
