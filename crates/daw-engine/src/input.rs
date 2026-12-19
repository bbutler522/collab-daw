//! Audio input: the real-time side of recording.
//!
//! An input stream (a device through cpal, or the built-in test tone) calls
//! [`InputFeed::push`] from its own real-time callback. That only copies
//! samples into a lock-free ring buffer and bumps a few atomics. The
//! [`crate::recorder`] thread drains the ring and writes takes to disk.
//!
//! Every frame the input delivers is counted in
//! [`InputShared::captured_frames`], whether or not it is being recorded.
//! The renderer reads that counter on the block where recording starts, so
//! the control side knows which input frame lines up with which timeline
//! frame (see [`crate::recording`] for the latency maths).

use crate::jam_io::{DeviceClock, FrameRing};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// Seconds of input the ring buffer holds before the recorder must drain it.
const RING_SECONDS: usize = 4;

/// Input state shared between the input callback, the renderer and the
/// control side. Lives as long as the engine, across device changes.
#[derive(Default)]
pub struct InputShared {
    /// Total frames delivered by input callbacks since the engine started.
    pub captured_frames: AtomicU64,
    /// Frames the ring had no room for. Non-zero means a take lost audio.
    pub dropped_frames: AtomicU64,
    /// Latest reported input latency (capture to callback), in frames.
    pub latency_frames: AtomicU32,
    /// Loudest input samples since the UI last looked (f32 bits).
    peak_l: AtomicU32,
    peak_r: AtomicU32,
    /// Whether an input stream is running.
    pub active: AtomicBool,
    /// While jamming, every captured frame is also copied here (by captured
    /// frame index) for the jam session to send.
    pub(crate) jam_tap: Arc<FrameRing>,
    /// When each input callback ran, against [`InputShared::captured_frames`].
    pub(crate) jam_clock: Arc<DeviceClock>,
    pub(crate) jam_active: AtomicBool,
}

impl std::fmt::Debug for InputShared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputShared")
            .field("captured_frames", &self.captured_frames)
            .field("active", &self.active)
            .finish_non_exhaustive()
    }
}

impl InputShared {
    /// Read-and-reset input peaks, for meters.
    pub fn take_peaks(&self) -> (f32, f32) {
        (
            f32::from_bits(self.peak_l.swap(0, Ordering::Relaxed)),
            f32::from_bits(self.peak_r.swap(0, Ordering::Relaxed)),
        )
    }
}

/// Creates the ring between an input stream and the recorder, sized for
/// `channels` at `sample_rate`. Whole frames are pushed or dropped, never
/// split, so the recorder's frame count stays in step with
/// [`InputShared::captured_frames`].
pub fn input_ring(channels: usize, sample_rate: u32) -> (Producer<f32>, Consumer<f32>) {
    RingBuffer::new(channels.max(1) * sample_rate as usize * RING_SECONDS)
}

/// The writing end, owned by the input stream's callback.
pub struct InputFeed {
    ring: Producer<f32>,
    shared: Arc<InputShared>,
    channels: usize,
}

impl InputFeed {
    pub fn new(ring: Producer<f32>, shared: Arc<InputShared>, channels: usize) -> Self {
        shared.active.store(true, Ordering::Relaxed);
        Self {
            ring,
            shared,
            channels: channels.max(1),
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Takes one callback's worth of interleaved input. Real-time safe.
    pub fn push(&mut self, interleaved: &[f32], latency_frames: u32) {
        let frames = interleaved.len() / self.channels;
        let samples = &interleaved[..frames * self.channels];
        if let Ok(mut chunk) = self.ring.write_chunk_uninit(samples.len()) {
            let (a, b) = chunk.as_mut_slices();
            let (sa, sb) = samples.split_at(a.len());
            for (d, s) in a.iter_mut().zip(sa) {
                d.write(*s);
            }
            for (d, s) in b.iter_mut().zip(sb) {
                d.write(*s);
            }
            // SAFETY: every slot of both slices was written above.
            unsafe { chunk.commit_all() };
        } else {
            self.shared
                .dropped_frames
                .fetch_add(frames as u64, Ordering::Relaxed);
        }

        let mut pl = 0.0f32;
        let mut pr = 0.0f32;
        for frame in samples.chunks_exact(self.channels) {
            pl = pl.max(frame[0].abs());
            pr = pr.max(frame[self.channels.min(2) - 1].abs());
        }
        let s = &self.shared;
        if s.jam_active.load(Ordering::Relaxed) {
            let first = s.captured_frames.load(Ordering::Relaxed);
            s.jam_tap.write_interleaved(first, samples, self.channels);
            s.jam_clock.publish(first + frames as u64);
        }
        s.peak_l.fetch_max(pl.to_bits(), Ordering::Relaxed);
        s.peak_r.fetch_max(pr.to_bits(), Ordering::Relaxed);
        s.latency_frames.store(latency_frames, Ordering::Relaxed);
        // Release: a reader that sees the new count also sees the samples.
        s.captured_frames
            .fetch_add(frames as u64, Ordering::Release);
    }
}

impl Drop for InputFeed {
    fn drop(&mut self) {
        self.shared.active.store(false, Ordering::Relaxed);
    }
}

/// Id of the built-in test input in device lists.
pub const TEST_TONE_ID: &str = "test-tone";
pub const TEST_TONE_NAME: &str = "Test tone (built in)";

/// A stand-in input that plays a short tone on every beat of 120 BPM, for
/// trying recording without hardware and for automated tests. Mono.
pub struct TestToneInput {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl TestToneInput {
    pub fn start(mut feed: InputFeed, sample_rate: u32) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = Arc::clone(&stop);
            thread::Builder::new()
                .name("test-tone-input".into())
                .spawn(move || {
                    const BLOCK: usize = 256;
                    let mut buf = vec![0.0f32; BLOCK * feed.channels()];
                    let started = Instant::now();
                    let mut produced: u64 = 0;
                    while !stop.load(Ordering::Relaxed) {
                        let due = (started.elapsed().as_secs_f64() * f64::from(sample_rate)) as u64;
                        while produced + BLOCK as u64 <= due {
                            fill_test_tone(&mut buf, feed.channels(), produced, sample_rate);
                            feed.push(&buf, 0);
                            produced += BLOCK as u64;
                        }
                        thread::sleep(Duration::from_millis(2));
                    }
                })
                .expect("spawn test tone thread")
        };
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for TestToneInput {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// 440 Hz for the first 100 ms of every half second, fading out.
pub fn fill_test_tone(buf: &mut [f32], channels: usize, first_frame: u64, sample_rate: u32) {
    let sr = f64::from(sample_rate);
    let beat = (sr / 2.0) as u64;
    let tone = (sr / 10.0) as u64;
    for (i, frame) in buf.chunks_exact_mut(channels.max(1)).enumerate() {
        let n = first_frame + i as u64;
        let in_beat = n % beat.max(1);
        let s = if in_beat < tone {
            let env = 1.0 - in_beat as f64 / tone as f64;
            (0.5 * env * (std::f64::consts::TAU * 440.0 * n as f64 / sr).sin()) as f32
        } else {
            0.0
        };
        frame.fill(s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pushes_whole_frames_and_counts_everything() {
        let shared = Arc::new(InputShared::default());
        let (tx, mut rx) = RingBuffer::new(6);
        let mut feed = InputFeed::new(tx, Arc::clone(&shared), 2);
        assert!(shared.active.load(Ordering::Relaxed));

        feed.push(&[0.1, -0.2, 0.3, -0.9], 32);
        assert_eq!(rx.slots(), 4);
        // Three frames don't fit in the two free slots: dropped whole.
        feed.push(&[0.0; 6], 32);
        assert_eq!(rx.slots(), 4);
        assert_eq!(shared.captured_frames.load(Ordering::Relaxed), 5);
        assert_eq!(shared.dropped_frames.load(Ordering::Relaxed), 3);
        assert_eq!(shared.latency_frames.load(Ordering::Relaxed), 32);
        assert_eq!(shared.take_peaks(), (0.3, 0.9));
        assert_eq!(shared.take_peaks(), (0.0, 0.0), "peaks reset when read");
        assert_eq!(rx.pop(), Ok(0.1));

        drop(feed);
        assert!(!shared.active.load(Ordering::Relaxed));
    }

    #[test]
    fn test_tone_starts_on_the_beat() {
        let mut buf = vec![0.0; 1000];
        fill_test_tone(&mut buf, 1, 0, 1000);
        assert_eq!(buf[0], 0.0, "sine starts at zero");
        assert!(buf[1..100].iter().any(|s| s.abs() > 0.1));
        assert!(buf[100..500].iter().all(|&s| s == 0.0));
        assert!(buf[501..600].iter().any(|s| s.abs() > 0.1));
    }
}
