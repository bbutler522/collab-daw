//! Pitch-preserving time-stretching with Signalsmith Stretch.
//!
//! [`Stretcher`] plays a source buffer at a varying speed: the caller says
//! which source position each output frame should be at, and the stretcher
//! keeps its stream in step, re-positioning itself whenever the output jumps
//! (a seek, a loop, the first block). Real-time safe once created: buffers
//! are allocated up front.

use std::os::raw::{c_double, c_float, c_int};

#[repr(C)]
struct RawStretch {
    _private: [u8; 0],
}

extern "C" {
    fn daw_stretch_new(channels: c_int, sample_rate: c_float) -> *mut RawStretch;
    fn daw_stretch_free(h: *mut RawStretch);
    fn daw_stretch_reset(h: *mut RawStretch);
    fn daw_stretch_input_latency(h: *const RawStretch) -> c_int;
    fn daw_stretch_output_latency(h: *const RawStretch) -> c_int;
    fn daw_stretch_seek(h: *mut RawStretch, input: *const *mut f32, frames: c_int, rate: c_double);
    fn daw_stretch_process(
        h: *mut RawStretch,
        input: *const *mut f32,
        in_frames: c_int,
        output: *const *mut f32,
        out_frames: c_int,
    );
}

/// The most channels a stretcher handles.
pub const MAX_CHANNELS: usize = 8;
/// The fastest the source can play relative to the output (8x).
pub const MAX_RATE: f64 = 8.0;

pub struct Stretcher {
    raw: *mut RawStretch,
    channels: usize,
    max_block: usize,
    input_latency: usize,
    output_latency: usize,
    /// Input staged per block (zero-padded past the source's ends).
    input: Vec<Vec<f32>>,
    output: Vec<Vec<f32>>,
    /// The output frame the stream continues from, if it is positioned.
    next_frame: Option<u64>,
    /// The next source frame to feed.
    fed: i64,
}

// The instance is only ever used from one thread at a time.
unsafe impl Send for Stretcher {}

impl Stretcher {
    /// A stretcher for `channels` (1..=8) at `sample_rate`, rendering at most
    /// `max_block` frames per call.
    pub fn new(channels: usize, sample_rate: u32, max_block: usize) -> Self {
        let channels = channels.clamp(1, MAX_CHANNELS);
        // SAFETY: plain constructor; freed in Drop.
        let raw = unsafe { daw_stretch_new(channels as c_int, sample_rate as c_float) };
        assert!(!raw.is_null(), "stretcher allocation failed");
        // SAFETY: raw is valid.
        let (input_latency, output_latency) = unsafe {
            (
                daw_stretch_input_latency(raw).max(0) as usize,
                daw_stretch_output_latency(raw).max(0) as usize,
            )
        };
        let capacity = input_latency + (max_block as f64 * MAX_RATE).ceil() as usize + 1;
        Self {
            raw,
            channels,
            max_block,
            input_latency,
            output_latency,
            input: vec![vec![0.0; capacity]; channels],
            output: vec![vec![0.0; max_block]; channels],
            next_frame: None,
            fed: 0,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn max_block(&self) -> usize {
        self.max_block
    }

    /// Forgets the stream position: the next render re-positions.
    pub fn invalidate(&mut self) {
        self.next_frame = None;
    }

    /// Renders `frames` output frames starting at output frame `from`, where
    /// output frame `f` plays source position `pos(f)` (in source frames,
    /// fractional, increasing). `source` is planar; channels beyond it repeat
    /// its last one. Returns the planar output.
    pub fn render(
        &mut self,
        source: &[Vec<f32>],
        pos: &dyn Fn(f64) -> f64,
        from: u64,
        frames: usize,
    ) -> &[Vec<f32>] {
        let frames = frames.min(self.max_block);
        let lat_out = self.output_latency as f64;
        if self.next_frame != Some(from) {
            self.position(source, pos, from);
        }
        let end = from as f64 + frames as f64;
        let target = (pos(end + lat_out) + self.input_latency as f64).round() as i64;
        self.process(source, target, frames);
        self.next_frame = Some(from + frames as u64);
        &self.output
    }

    /// Starts the stream at output frame `from`. Seeking primes it with the
    /// source at pos(from), which comes out after the output latency, so it
    /// then runs that long into a throwaway buffer: after that, the next
    /// output frame is pos(from).
    fn position(&mut self, source: &[Vec<f32>], pos: &dyn Fn(f64) -> f64, from: u64) {
        let f = from as f64;
        let rate = (pos(f + 1.0) - pos(f)).clamp(1.0 / MAX_RATE, MAX_RATE);
        let start = pos(f).round() as i64;
        let n = self.input_latency;
        self.stage(source, start, n);
        // SAFETY: raw is valid; the staged channels hold at least n frames.
        unsafe {
            daw_stretch_reset(self.raw);
            let ptrs = Self::ptrs(&mut self.input);
            daw_stretch_seek(self.raw, ptrs.as_ptr(), n as c_int, rate);
        }
        let first_fed = start + n as i64;
        self.fed = first_fed;
        let mut done = 0;
        while done < self.output_latency {
            let k = (self.output_latency - done).min(self.max_block);
            let target = first_fed + ((done + k) as f64 * rate).round() as i64;
            self.process(source, target, k);
            done += k;
        }
    }

    /// Feeds the source up to `target` (exclusive) and renders `frames`.
    fn process(&mut self, source: &[Vec<f32>], target: i64, frames: usize) {
        let cap = self.input[0].len();
        let count = (target - self.fed).clamp(0, cap as i64) as usize;
        self.stage(source, self.fed, count);
        // SAFETY: input holds `count` frames per channel and output `frames`.
        unsafe {
            let inp = Self::ptrs(&mut self.input);
            let out = Self::ptrs(&mut self.output);
            daw_stretch_process(
                self.raw,
                inp.as_ptr(),
                count as c_int,
                out.as_ptr(),
                frames as c_int,
            );
        }
        self.fed += count as i64;
    }

    /// The first `frames` of the last render, per channel.
    pub fn output(&self, channel: usize, frames: usize) -> &[f32] {
        &self.output[channel.min(self.channels - 1)][..frames.min(self.max_block)]
    }

    fn stage(&mut self, source: &[Vec<f32>], start: i64, n: usize) {
        let n = n.min(self.input[0].len());
        for (c, staged) in self.input.iter_mut().enumerate() {
            let Some(src) = source.get(c).or(source.last()) else {
                staged[..n].fill(0.0);
                continue;
            };
            let len = src.len() as i64;
            for (i, s) in staged[..n].iter_mut().enumerate() {
                let at = start + i as i64;
                *s = if at >= 0 && at < len {
                    src[at as usize]
                } else {
                    0.0
                };
            }
        }
    }

    fn ptrs(bufs: &mut [Vec<f32>]) -> [*mut f32; MAX_CHANNELS] {
        let mut p = [std::ptr::null_mut(); MAX_CHANNELS];
        for (slot, b) in p.iter_mut().zip(bufs.iter_mut()) {
            *slot = b.as_mut_ptr();
        }
        p
    }
}

impl Drop for Stretcher {
    fn drop(&mut self) {
        // SAFETY: created in new, dropped once.
        unsafe { daw_stretch_free(self.raw) }
    }
}

impl std::fmt::Debug for Stretcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stretcher")
            .field("channels", &self.channels)
            .field("next_frame", &self.next_frame)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    fn sine(freq: f64, secs: f64) -> Vec<f32> {
        (0..(secs * f64::from(SR)) as usize)
            .map(|i| (std::f64::consts::TAU * freq * i as f64 / f64::from(SR)).sin() as f32 * 0.5)
            .collect()
    }

    /// Zero crossings per second, a rough pitch.
    fn crossings(x: &[f32]) -> f64 {
        let n = x.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        n as f64 / (x.len() as f64 / f64::from(SR))
    }

    fn render_all(
        s: &mut Stretcher,
        src: &[Vec<f32>],
        pos: &dyn Fn(f64) -> f64,
        from: u64,
        n: usize,
    ) -> Vec<f32> {
        let mut out = Vec::new();
        let mut f = from;
        while out.len() < n {
            let k = (n - out.len()).min(512);
            s.render(src, pos, f, k);
            out.extend_from_slice(s.output(0, k));
            f += k as u64;
        }
        out
    }

    #[test]
    fn keeps_pitch_at_half_speed() {
        let src = vec![sine(440.0, 3.0)];
        let mut s = Stretcher::new(1, SR, 512);
        // Output plays the source at half speed: 2 s of output covers 1 s.
        let out = render_all(&mut s, &src, &|f| f * 0.5, 0, 2 * SR as usize);
        let mid = &out[SR as usize / 2..SR as usize * 3 / 2];
        let hz = crossings(mid);
        assert!((hz - 440.0).abs() < 8.0, "pitch {hz}");
        let rms = (mid.iter().map(|x| x * x).sum::<f32>() / mid.len() as f32).sqrt();
        assert!((rms - 0.354).abs() < 0.06, "level {rms}");
    }

    #[test]
    fn lines_up_with_the_source_after_a_seek() {
        // A click every 0.25 s of source; at double speed they come every
        // 0.125 s of output. Seek to output 0.5 s (source 1 s): the next
        // click should be right at the start.
        let mut src = vec![0.0f32; 4 * SR as usize];
        for k in 0..16 {
            let at = k * SR as usize / 4;
            for i in 0..48 {
                src[at + i] = 0.8 * (1.0 - i as f32 / 48.0);
            }
        }
        let src = vec![src];
        let mut s = Stretcher::new(1, SR, 512);
        let from = SR as u64 / 2;
        let out = render_all(&mut s, &src, &|f| f * 2.0, from, SR as usize / 4);
        let peak_at = |range: std::ops::Range<usize>| {
            range
                .clone()
                .max_by(|&a, &b| out[a].abs().total_cmp(&out[b].abs()))
                .unwrap()
        };
        let first = peak_at(0..2400);
        let second = peak_at(4000..8000);
        assert!(first < 600, "first click at {first}");
        let gap = second as f64 - first as f64;
        assert!((gap - 6000.0).abs() < 600.0, "clicks {gap} frames apart");
    }
}
