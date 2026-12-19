//! The engine's side of live jamming: lock-free hand-offs between the
//! real-time threads and the jam session (`daw-jam`), which encodes,
//! sends, receives and schedules audio on ordinary threads.
//!
//! * [`FrameRing`] carries what this player sends: the input callback writes
//!   every captured frame into one, the renderer writes the live track's
//!   output into another. Both are indexed by a frame counter, and the jam
//!   session reads behind the writer at its own pace.
//! * [`PlayoutRing`] carries what this player hears from others. The jam
//!   session writes remote audio at the *device frame* where it should be
//!   heard; the renderer reads (and clears) each frame as it renders it.
//! * [`DeviceClock`] lets the jam session turn device frames into times and
//!   back: each callback publishes its first frame and when it ran.
//!
//! All of it is plain atomics: no locks, no allocation after creation.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

/// The process-wide reference for jam timestamps.
fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// Microseconds since this process's jam epoch. Monotonic; each machine
/// has its own, and the jam session measures the offset to every peer's.
pub fn clock_micros() -> i64 {
    epoch().elapsed().as_micros() as i64
}

fn clock_nanos() -> u64 {
    epoch().elapsed().as_nanos() as u64
}

/// Stereo frames in a ring, written by one real-time thread at increasing
/// frame indexes and read by one other thread behind it.
pub struct FrameRing {
    /// Interleaved L/R as f32 bits.
    buf: Box<[AtomicU32]>,
    mask: u64,
    /// One past the last frame written. Release-stored after the samples.
    written: AtomicU64,
}

impl FrameRing {
    /// A ring holding at least `frames` frames (rounded up to a power of two).
    pub fn new(frames: usize) -> Self {
        let cap = frames.max(16).next_power_of_two();
        Self {
            buf: (0..cap * 2).map(|_| AtomicU32::new(0)).collect(),
            mask: cap as u64 - 1,
            written: AtomicU64::new(0),
        }
    }

    pub fn capacity(&self) -> u64 {
        self.mask + 1
    }

    /// One past the newest frame written.
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Acquire)
    }

    /// Writes frames starting at `start`, which must not be before the
    /// previous write's end. Real-time safe.
    pub fn write(&self, start: u64, left: &[f32], right: &[f32]) {
        let n = left.len().min(right.len());
        for i in 0..n {
            let slot = ((start + i as u64) & self.mask) as usize * 2;
            self.buf[slot].store(left[i].to_bits(), Ordering::Relaxed);
            self.buf[slot + 1].store(right[i].to_bits(), Ordering::Relaxed);
        }
        self.written.store(start + n as u64, Ordering::Release);
    }

    /// Writes interleaved input: one channel is copied to both sides, two
    /// or more use the first two. Real-time safe.
    pub fn write_interleaved(&self, start: u64, data: &[f32], channels: usize) {
        let channels = channels.max(1);
        let frames = data.len() / channels;
        for (i, frame) in data.chunks_exact(channels).enumerate() {
            let slot = ((start + i as u64) & self.mask) as usize * 2;
            let l = frame[0];
            let r = if channels > 1 { frame[1] } else { l };
            self.buf[slot].store(l.to_bits(), Ordering::Relaxed);
            self.buf[slot + 1].store(r.to_bits(), Ordering::Relaxed);
        }
        self.written.store(start + frames as u64, Ordering::Release);
    }

    /// Copies frames `from..from + left.len()`. Returns false if any of them
    /// hasn't been written yet or was already overwritten.
    pub fn read(&self, from: u64, left: &mut [f32], right: &mut [f32]) -> bool {
        let n = left.len().min(right.len()) as u64;
        let end = self.written();
        if from + n > end || end - from > self.capacity() {
            return false;
        }
        for i in 0..n as usize {
            let slot = ((from + i as u64) & self.mask) as usize * 2;
            left[i] = f32::from_bits(self.buf[slot].load(Ordering::Relaxed));
            right[i] = f32::from_bits(self.buf[slot + 1].load(Ordering::Relaxed));
        }
        // The writer may have lapped us while we copied.
        self.written() - from <= self.capacity()
    }
}

impl Default for FrameRing {
    /// About 2.7 seconds at 48 kHz: the jam session reads every few ms.
    fn default() -> Self {
        Self::new(1 << 17)
    }
}

/// Remote audio waiting to be heard, by the device frame it plays at.
///
/// One writer (the jam session) adds samples ahead of the renderer; the
/// renderer takes each frame once, leaving the slot empty for the next lap.
pub struct PlayoutRing {
    buf: Box<[AtomicU32]>,
    mask: u64,
    /// The device frame the renderer will take next.
    read_pos: AtomicU64,
}

/// Frames ahead of the renderer that the writer leaves alone, so a write
/// never races the read of the same frame.
const PLAYOUT_GUARD: u64 = 64;

impl PlayoutRing {
    pub fn new(frames: usize) -> Self {
        let cap = frames.max(16).next_power_of_two();
        Self {
            buf: (0..cap * 2).map(|_| AtomicU32::new(0)).collect(),
            mask: cap as u64 - 1,
            read_pos: AtomicU64::new(0),
        }
    }

    pub fn capacity(&self) -> u64 {
        self.mask + 1
    }

    /// The next device frame the renderer will play.
    pub fn read_pos(&self) -> u64 {
        self.read_pos.load(Ordering::Acquire)
    }

    /// Mixes frames into the ring to be heard from device frame `at`.
    /// Frames already played (or about to be) and frames too far ahead are
    /// skipped. Returns how many frames were too late.
    pub fn add(&self, at: u64, left: &[f32], right: &[f32]) -> usize {
        let n = left.len().min(right.len());
        let earliest = self.read_pos() + PLAYOUT_GUARD;
        let latest = self.read_pos() + self.capacity() - PLAYOUT_GUARD;
        let mut late = 0;
        for i in 0..n {
            let frame = at + i as u64;
            if frame < earliest {
                late += 1;
                continue;
            }
            if frame >= latest {
                break;
            }
            let slot = (frame & self.mask) as usize * 2;
            for (k, s) in [(0, left[i]), (1, right[i])] {
                let cell = &self.buf[slot + k];
                let v = f32::from_bits(cell.load(Ordering::Relaxed)) + s;
                cell.store(v.to_bits(), Ordering::Relaxed);
            }
        }
        late
    }

    /// Adds the frames from `at` into `left`/`right` times `gain`, clearing
    /// them. Called by the renderer for every frame it renders, in order.
    /// Real-time safe.
    pub fn take(&self, at: u64, left: &mut [f32], right: &mut [f32], gain: f32) {
        let n = left.len().min(right.len());
        for i in 0..n {
            let slot = ((at + i as u64) & self.mask) as usize * 2;
            let l = f32::from_bits(self.buf[slot].swap(0, Ordering::Relaxed));
            let r = f32::from_bits(self.buf[slot + 1].swap(0, Ordering::Relaxed));
            left[i] += l * gain;
            right[i] += r * gain;
        }
        self.read_pos.store(at + n as u64, Ordering::Release);
    }

    /// Advances without reading (when nothing is mixed in), still clearing
    /// the frames passed so nothing stale plays a lap later.
    pub fn skip(&self, at: u64, frames: usize) {
        for i in 0..frames {
            let slot = ((at + i as u64) & self.mask) as usize * 2;
            self.buf[slot].store(0, Ordering::Relaxed);
            self.buf[slot + 1].store(0, Ordering::Relaxed);
        }
        self.read_pos.store(at + frames as u64, Ordering::Release);
    }
}

/// Where a stream's frame counter was at a moment on the jam clock,
/// published by a real-time callback (a seqlock over two atomics).
#[derive(Default)]
pub struct DeviceClock {
    seq: AtomicU64,
    frame: AtomicU64,
    nanos: AtomicU64,
}

impl DeviceClock {
    /// Records that `frame` is being handled now. Real-time safe; one writer.
    pub fn publish(&self, frame: u64) {
        let nanos = clock_nanos();
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Release);
        self.frame.store(frame, Ordering::Relaxed);
        self.nanos.store(nanos, Ordering::Relaxed);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }

    /// The latest `(frame, jam clock micros)`, or `None` before the first
    /// callback.
    pub fn read(&self) -> Option<(u64, i64)> {
        loop {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 == 0 {
                return None;
            }
            if s1 % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let frame = self.frame.load(Ordering::Relaxed);
            let nanos = self.nanos.load(Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) == s1 {
                return Some((frame, (nanos / 1000) as i64));
            }
        }
    }
}

/// A play start scheduled for an exact device frame (jam "play together").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduledStart {
    /// Device frame at which the transport starts.
    pub device_frame: u64,
    /// Transport position at that frame.
    pub position: u64,
}

/// Everything the jam session needs from the engine. Cheap to clone.
#[derive(Clone)]
pub struct JamIo {
    pub sample_rate: u32,
    /// Every input frame, indexed by input frame count.
    pub input: std::sync::Arc<FrameRing>,
    /// The live track's output, indexed by device frame.
    pub live: std::sync::Arc<FrameRing>,
    /// Remote audio by the device frame it's heard at.
    pub playout: std::sync::Arc<PlayoutRing>,
    /// Output callbacks: device frame vs. time.
    pub output_clock: std::sync::Arc<DeviceClock>,
    /// Input callbacks: input frames captured vs. time.
    pub input_clock: std::sync::Arc<DeviceClock>,
    pub(crate) shared: std::sync::Arc<crate::renderer::Shared>,
    pub(crate) input_shared: std::sync::Arc<crate::input::InputShared>,
    pub(crate) jam: std::sync::Arc<JamFlags>,
}

impl JamIo {
    /// Output latency the device reports (render to speaker), in frames.
    pub fn output_latency_frames(&self) -> u32 {
        self.shared.output_latency.load(Ordering::Relaxed)
    }

    /// Input latency the device reports (sound to callback), in frames.
    pub fn input_latency_frames(&self) -> u32 {
        self.input_shared.latency_frames.load(Ordering::Relaxed)
    }

    /// Whether an input stream is running.
    pub fn input_active(&self) -> bool {
        self.input_shared.active.load(Ordering::Relaxed)
    }

    /// Turns the live-track tap and remote playout on or off.
    pub fn set_active(&self, active: bool) {
        self.jam.active.store(active, Ordering::Relaxed);
        self.input_shared
            .jam_active
            .store(active, Ordering::Relaxed);
    }

    /// Volume of everyone else, linear.
    pub fn set_gain(&self, gain: f32) {
        self.jam
            .gain
            .store(gain.max(0.0).to_bits(), Ordering::Relaxed);
    }
}

/// Jam switches the renderer reads each callback.
pub(crate) struct JamFlags {
    pub(crate) active: AtomicBool,
    pub(crate) gain: AtomicU32,
}

impl Default for JamFlags {
    fn default() -> Self {
        Self {
            active: AtomicBool::new(false),
            gain: AtomicU32::new(1.0f32.to_bits()),
        }
    }
}

/// Seconds of remote audio the playout ring holds ahead of the renderer:
/// the longest delay a jam can use (two bars at a slow tempo).
pub const PLAYOUT_SECONDS: usize = 10;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_ring_reads_behind_the_writer_and_detects_overruns() {
        let ring = FrameRing::new(16);
        let mut l = [0.0; 4];
        let mut r = [0.0; 4];
        assert!(!ring.read(0, &mut l, &mut r), "nothing written yet");
        ring.write(0, &[1.0, 2.0, 3.0, 4.0], &[-1.0, -2.0, -3.0, -4.0]);
        assert!(ring.read(0, &mut l, &mut r));
        assert_eq!(l, [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(r, [-1.0, -2.0, -3.0, -4.0]);
        // Mono input goes to both sides.
        ring.write_interleaved(4, &[0.5, 0.25], 1);
        let mut l2 = [0.0; 2];
        let mut r2 = [0.0; 2];
        assert!(ring.read(4, &mut l2, &mut r2));
        assert_eq!((l2, r2), ([0.5, 0.25], [0.5, 0.25]));
        // Lap the reader.
        ring.write(6, &[0.0; 16], &[0.0; 16]);
        assert!(!ring.read(0, &mut l, &mut r), "overwritten");
        assert!(ring.read(18, &mut l, &mut r));
    }

    #[test]
    fn playout_ring_mixes_ahead_and_refuses_the_past() {
        let ring = PlayoutRing::new(1024);
        assert_eq!(ring.add(100, &[0.5; 4], &[0.25; 4]), 0);
        assert_eq!(ring.add(102, &[0.5; 4], &[0.25; 4]), 0, "overlaps sum");
        let mut l = vec![0.0; 110];
        let mut r = vec![0.0; 110];
        ring.take(0, &mut l, &mut r, 2.0);
        assert_eq!(
            &l[98..108],
            &[0.0, 0.0, 1.0, 1.0, 2.0, 2.0, 1.0, 1.0, 0.0, 0.0]
        );
        assert_eq!(r[103], 1.0);
        assert_eq!(ring.read_pos(), 110);
        // Taken frames are cleared.
        let mut again = vec![0.0; 10];
        let mut again_r = vec![0.0; 10];
        ring.take(1124, &mut again, &mut again_r, 1.0);
        assert!(again.iter().all(|&s| s == 0.0));
        // Too close to the read position: late.
        assert_eq!(ring.add(1134, &[1.0; 8], &[1.0; 8]), 8);
    }

    #[test]
    fn device_clock_publishes_frame_and_time() {
        let c = DeviceClock::default();
        assert_eq!(c.read(), None);
        let before = clock_micros();
        c.publish(4800);
        let (frame, t) = c.read().unwrap();
        assert_eq!(frame, 4800);
        assert!(t >= before - 1 && t <= clock_micros());
    }
}
