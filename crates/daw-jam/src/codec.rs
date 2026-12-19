//! Opus encoding and decoding of 10 ms packets, with resampling between
//! the engine's rate and Opus's 48 kHz.
//!
//! Every common device rate (44.1, 48, 88.2, 96 kHz) has a whole number of
//! frames in 10 ms, so a packet is always exactly `rate / 100` engine frames
//! and 480 Opus frames. Resampling one packet at a time then never drifts,
//! and a receiver can lay packets end to end on its own timeline.

use opus::{Application, Bitrate, Channels};

pub const OPUS_RATE: u32 = 48_000;
/// Frames per packet at 48 kHz (10 ms).
pub const OPUS_FRAMES: usize = 480;
/// Largest encoded packet we accept or produce.
pub const MAX_PACKET: usize = 1275;
/// Stereo Opus bitrate: transparent enough to monitor a mix by.
const BITRATE: i32 = 128_000;

/// Engine frames in one packet at `sample_rate`.
pub fn packet_frames(sample_rate: u32) -> usize {
    (sample_rate as usize / 100).max(1)
}

/// Linear interpolation of one packet to a new length, continuing from the
/// previous packet's last frame so packet edges don't click. Good enough to
/// monitor by; the full-quality audio is each player's own recording.
#[derive(Debug, Default)]
pub struct Resampler {
    last: (f32, f32),
}

impl Resampler {
    pub fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        let n_in = in_l.len();
        let n_out = out_l.len();
        if n_in == n_out {
            out_l.copy_from_slice(in_l);
            out_r.copy_from_slice(in_r);
        } else if n_in > 0 {
            let step = n_in as f64 / n_out as f64;
            for j in 0..n_out {
                // Position -1 is the previous packet's last frame.
                let x = (j + 1) as f64 * step - 1.0;
                let i = x.floor();
                let frac = (x - i) as f32;
                let i = i as isize;
                let at = |k: isize| -> (f32, f32) {
                    if k < 0 {
                        self.last
                    } else {
                        let k = (k as usize).min(n_in - 1);
                        (in_l[k], in_r[k])
                    }
                };
                let (al, ar) = at(i);
                let (bl, br) = at(i + 1);
                out_l[j] = al + (bl - al) * frac;
                out_r[j] = ar + (br - ar) * frac;
            }
        }
        if n_in > 0 {
            self.last = (in_l[n_in - 1], in_r[n_in - 1]);
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("opus: {0}")]
pub struct CodecError(#[from] opus::Error);

/// Engine-rate stereo in, Opus packets out.
pub struct Encoder {
    opus: opus::Encoder,
    resampler: Resampler,
    l48: Vec<f32>,
    r48: Vec<f32>,
    interleaved: Vec<f32>,
    out: Vec<u8>,
}

impl Encoder {
    pub fn new() -> Result<Self, CodecError> {
        // Restricted low delay: CELT only, the lowest algorithmic delay
        // Opus has (2.5 ms on top of the 10 ms packet).
        let mut opus = opus::Encoder::new(OPUS_RATE, Channels::Stereo, Application::LowDelay)?;
        opus.set_bitrate(Bitrate::Bits(BITRATE))?;
        opus.set_complexity(5)?;
        Ok(Self {
            opus,
            resampler: Resampler::default(),
            l48: vec![0.0; OPUS_FRAMES],
            r48: vec![0.0; OPUS_FRAMES],
            interleaved: vec![0.0; OPUS_FRAMES * 2],
            out: vec![0; MAX_PACKET],
        })
    }

    /// Encodes one packet's worth (`packet_frames` engine frames).
    pub fn encode(&mut self, left: &[f32], right: &[f32]) -> Result<&[u8], CodecError> {
        self.resampler
            .process(left, right, &mut self.l48, &mut self.r48);
        for i in 0..OPUS_FRAMES {
            self.interleaved[2 * i] = self.l48[i];
            self.interleaved[2 * i + 1] = self.r48[i];
        }
        let n = self.opus.encode_float(&self.interleaved, &mut self.out)?;
        Ok(&self.out[..n])
    }

    /// How much later than its input the decoded audio comes out, in
    /// microseconds (Opus's look-ahead). Senders stamp packets this much
    /// earlier so the far side hears them on time.
    pub fn delay_us(&mut self) -> i64 {
        let samples = self.opus.get_lookahead().unwrap_or(120);
        i64::from(samples) * 1_000_000 / i64::from(OPUS_RATE)
    }
}

/// Opus packets in, engine-rate stereo out.
pub struct Decoder {
    opus: opus::Decoder,
    resampler: Resampler,
    pcm: Vec<f32>,
    l48: Vec<f32>,
    r48: Vec<f32>,
}

impl Decoder {
    pub fn new() -> Result<Self, CodecError> {
        Ok(Self {
            opus: opus::Decoder::new(OPUS_RATE, Channels::Stereo)?,
            resampler: Resampler::default(),
            pcm: vec![0.0; OPUS_FRAMES * 2 * 6],
            l48: vec![0.0; OPUS_FRAMES],
            r48: vec![0.0; OPUS_FRAMES],
        })
    }

    /// Decodes a packet into `left`/`right` (`packet_frames` engine frames).
    /// `None` conceals a lost packet from what came before.
    pub fn decode(
        &mut self,
        packet: Option<&[u8]>,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Result<(), CodecError> {
        let pcm = &mut self.pcm[..OPUS_FRAMES * 2];
        let n = self.opus.decode_float(packet.unwrap_or(&[]), pcm, false)?;
        for i in 0..OPUS_FRAMES {
            let (l, r) = if i < n {
                (pcm[2 * i], pcm[2 * i + 1])
            } else {
                (0.0, 0.0)
            };
            self.l48[i] = l;
            self.r48[i] = r;
        }
        self.resampler.process(&self.l48, &self.r48, left, right);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(n: usize, rate: f64, freq: f64, phase0: usize) -> Vec<f32> {
        (0..n)
            .map(|i| {
                (0.5 * (std::f64::consts::TAU * freq * (i + phase0) as f64 / rate).sin()) as f32
            })
            .collect()
    }

    #[test]
    fn packet_sizes_are_whole_frames() {
        assert_eq!(packet_frames(44_100), 441);
        assert_eq!(packet_frames(48_000), 480);
        assert_eq!(packet_frames(96_000), 960);
    }

    #[test]
    fn resampler_keeps_a_tone_continuous_across_packets() {
        let mut rs = Resampler::default();
        let mut out = Vec::new();
        for p in 0..10 {
            let input = sine(441, 44_100.0, 440.0, p * 441);
            let (mut l, mut r) = (vec![0.0; 480], vec![0.0; 480]);
            rs.process(&input, &input, &mut l, &mut r);
            out.extend(l);
        }
        // Compare with the ideal 48 kHz tone, delayed by one input frame.
        let delay = 48_000.0 / 44_100.0;
        for (i, &s) in out.iter().enumerate().skip(480) {
            let t = (i as f64 - delay + 1.0) / 48_000.0;
            let ideal = (0.5 * (std::f64::consts::TAU * 440.0 * t).sin()) as f32;
            assert!((s - ideal).abs() < 0.01, "frame {i}: {s} vs {ideal}");
        }
    }

    #[test]
    fn opus_round_trip_preserves_a_tone_at_44_1_khz() {
        let mut enc = Encoder::new().unwrap();
        let mut dec = Decoder::new().unwrap();
        let n = packet_frames(44_100);
        let mut decoded = Vec::new();
        for p in 0..50 {
            let input = sine(n, 44_100.0, 440.0, p * n);
            let packet = enc.encode(&input, &input).unwrap().to_vec();
            assert!(packet.len() < 400, "about 128 kbps");
            let (mut l, mut r) = (vec![0.0; n], vec![0.0; n]);
            dec.decode(Some(&packet), &mut l, &mut r).unwrap();
            decoded.extend(l);
        }
        // Energy survives (after the codec's start-up).
        let rms = |s: &[f32]| (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt();
        let tail = &decoded[decoded.len() / 2..];
        let expected = 0.5 / 2f32.sqrt();
        assert!((rms(tail) - expected).abs() < 0.05, "rms {}", rms(tail));
        // Concealment produces a packet's worth without failing.
        let (mut l, mut r) = (vec![0.0; n], vec![0.0; n]);
        dec.decode(None, &mut l, &mut r).unwrap();
    }
}
