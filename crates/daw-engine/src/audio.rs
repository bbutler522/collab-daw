//! In-memory audio buffers.

/// Decoded audio, stored planar (one `Vec` per channel).
#[derive(Debug, Clone, PartialEq)]
pub struct AudioData {
    pub sample_rate: u32,
    pub channels: Vec<Vec<f32>>,
}

impl AudioData {
    pub fn new(sample_rate: u32, channels: Vec<Vec<f32>>) -> Self {
        debug_assert!(channels.windows(2).all(|w| w[0].len() == w[1].len()));
        Self {
            sample_rate,
            channels,
        }
    }

    pub fn from_interleaved(sample_rate: u32, num_channels: usize, samples: &[f32]) -> Self {
        let num_channels = num_channels.max(1);
        let frames = samples.len() / num_channels;
        let mut channels = vec![Vec::with_capacity(frames); num_channels];
        for frame in samples.chunks_exact(num_channels) {
            for (ch, s) in channels.iter_mut().zip(frame) {
                ch.push(*s);
            }
        }
        Self::new(sample_rate, channels)
    }

    pub fn num_channels(&self) -> usize {
        self.channels.len()
    }

    pub fn frames(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    pub fn duration_secs(&self) -> f64 {
        self.frames() as f64 / self.sample_rate as f64
    }

    /// Returns the left and right sample at `frame`, upmixing mono and
    /// dropping channels past the second.
    #[inline]
    pub fn stereo_frame(&self, frame: usize) -> (f32, f32) {
        match self.channels.as_slice() {
            [] => (0.0, 0.0),
            [mono] => {
                let s = mono[frame];
                (s, s)
            }
            [l, r, ..] => (l[frame], r[frame]),
        }
    }

    /// Converts to `target_rate` with linear interpolation.
    ///
    /// Good enough to make milestone 1 play files at the right speed. Swap in
    /// a windowed-sinc resampler (e.g. `rubato`) before anyone does critical
    /// listening; the call site will not change.
    pub fn resampled(&self, target_rate: u32) -> AudioData {
        if target_rate == self.sample_rate || self.frames() == 0 {
            return self.clone();
        }
        let ratio = self.sample_rate as f64 / target_rate as f64;
        let in_frames = self.frames();
        let out_frames = ((in_frames as f64) / ratio).round() as usize;
        let channels = self
            .channels
            .iter()
            .map(|src| {
                (0..out_frames)
                    .map(|i| {
                        let pos = i as f64 * ratio;
                        let idx = pos.floor() as usize;
                        let frac = (pos - idx as f64) as f32;
                        let a = src[idx.min(in_frames - 1)];
                        let b = src[(idx + 1).min(in_frames - 1)];
                        a + (b - a) * frac
                    })
                    .collect()
            })
            .collect();
        AudioData::new(target_rate, channels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deinterleaves() {
        let a = AudioData::from_interleaved(10, 2, &[1.0, -1.0, 2.0, -2.0, 3.0, -3.0]);
        assert_eq!(
            a.channels,
            vec![vec![1.0, 2.0, 3.0], vec![-1.0, -2.0, -3.0]]
        );
        assert_eq!(a.frames(), 3);
        assert_eq!(a.duration_secs(), 0.3);
    }

    #[test]
    fn mono_upmixes_to_both_sides() {
        let a = AudioData::new(10, vec![vec![0.5]]);
        assert_eq!(a.stereo_frame(0), (0.5, 0.5));
    }

    #[test]
    fn resample_keeps_duration_and_interpolates() {
        let a = AudioData::new(4, vec![vec![0.0, 1.0, 2.0, 3.0]]);
        let up = a.resampled(8);
        assert_eq!(up.frames(), 8);
        assert_eq!(&up.channels[0][..4], &[0.0, 0.5, 1.0, 1.5]);
        let down = a.resampled(2);
        assert_eq!(down.channels[0], vec![0.0, 2.0]);
        assert_eq!(down.duration_secs(), a.duration_secs());
    }
}
