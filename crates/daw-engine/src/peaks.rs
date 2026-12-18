//! Waveform overview data for drawing clips.
//!
//! Peaks are computed once per asset from the audio at its *native* sample
//! rate, so every machine that computes them gets the same bytes whatever its
//! output device runs at. Serialized with [`Peaks::to_bytes`] they are small
//! (two bytes per 256 frames, about 34 KB for three minutes of audio), and
//! are stored next to the audio in content-addressed storage. A collaborator
//! downloads them first and draws the clip before the audio arrives.

use crate::AudioData;
use serde::Serialize;

const MAGIC: &[u8; 4] = b"CDWP";
const FORMAT_VERSION: u8 = 1;
const HEADER_LEN: usize = 4 + 1 + 4 + 4 + 4;
/// Quantization steps per unit of amplitude.
const SCALE: f32 = 127.0;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum PeaksError {
    #[error("not a peaks file")]
    BadMagic,
    #[error("peaks file version {0} is newer than this app understands")]
    UnsupportedVersion(u8),
    #[error("peaks file is truncated")]
    Truncated,
}

/// Min/max pairs, one per `samples_per_peak` source frames, across all
/// channels. The UI draws any zoom level from it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Peaks {
    pub samples_per_peak: u32,
    pub sample_rate: u32,
    pub min: Vec<f32>,
    pub max: Vec<f32>,
}

impl Peaks {
    pub fn compute(audio: &AudioData, samples_per_peak: u32) -> Self {
        let spp = samples_per_peak.max(1) as usize;
        let frames = audio.frames();
        let n = frames.div_ceil(spp);
        let mut min = vec![0.0f32; n];
        let mut max = vec![0.0f32; n];
        for ch in &audio.channels {
            for (i, chunk) in ch.chunks(spp).enumerate() {
                for &s in chunk {
                    min[i] = min[i].min(s);
                    max[i] = max[i].max(s);
                }
            }
        }
        Self {
            samples_per_peak: spp as u32,
            sample_rate: audio.sample_rate,
            min,
            max,
        }
    }

    /// Compact, deterministic encoding: a small header, then one signed byte
    /// each for min and max. Rounded outwards, so a quantized waveform never
    /// looks quieter than the audio.
    pub fn to_bytes(&self) -> Vec<u8> {
        let n = self.min.len().min(self.max.len());
        let mut out = Vec::with_capacity(HEADER_LEN + 2 * n);
        out.extend_from_slice(MAGIC);
        out.push(FORMAT_VERSION);
        out.extend_from_slice(&self.samples_per_peak.to_le_bytes());
        out.extend_from_slice(&self.sample_rate.to_le_bytes());
        out.extend_from_slice(&(n as u32).to_le_bytes());
        let q = |v: f32, round: fn(f32) -> f32| round(v * SCALE).clamp(-SCALE, SCALE) as i8 as u8;
        for i in 0..n {
            out.push(q(self.min[i], f32::floor));
            out.push(q(self.max[i], f32::ceil));
        }
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, PeaksError> {
        if bytes.len() < HEADER_LEN {
            return Err(if bytes.starts_with(MAGIC) || MAGIC.starts_with(bytes) {
                PeaksError::Truncated
            } else {
                PeaksError::BadMagic
            });
        }
        if &bytes[..4] != MAGIC {
            return Err(PeaksError::BadMagic);
        }
        if bytes[4] != FORMAT_VERSION {
            return Err(PeaksError::UnsupportedVersion(bytes[4]));
        }
        let u32_at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
        let samples_per_peak = u32_at(5);
        let sample_rate = u32_at(9);
        let n = u32_at(13) as usize;
        let body = &bytes[HEADER_LEN..];
        if body.len() < 2 * n {
            return Err(PeaksError::Truncated);
        }
        let mut min = Vec::with_capacity(n);
        let mut max = Vec::with_capacity(n);
        for pair in body[..2 * n].chunks_exact(2) {
            min.push(f32::from(pair[0] as i8) / SCALE);
            max.push(f32::from(pair[1] as i8) / SCALE);
        }
        Ok(Self {
            samples_per_peak,
            sample_rate,
            min,
            max,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_min_max_across_channels() {
        let a = AudioData::new(
            100,
            vec![
                vec![0.1, -0.5, 0.2, 0.9, 0.0],
                vec![0.3, 0.0, -0.8, 0.0, 0.4],
            ],
        );
        let p = Peaks::compute(&a, 2);
        assert_eq!(p.min, vec![-0.5, -0.8, 0.0]);
        assert_eq!(p.max, vec![0.3, 0.9, 0.4]);
    }

    #[test]
    fn round_trips_through_bytes_rounding_outwards() {
        let p = Peaks {
            samples_per_peak: 256,
            sample_rate: 44_100,
            min: vec![-1.0, -0.5, 0.0, -2.0],
            max: vec![1.0, 0.501, 0.0, 0.004],
        };
        let bytes = p.to_bytes();
        assert_eq!(bytes.len(), HEADER_LEN + 8);
        let back = Peaks::from_bytes(&bytes).unwrap();
        assert_eq!(back.samples_per_peak, 256);
        assert_eq!(back.sample_rate, 44_100);
        assert_eq!(back.min[0], -1.0);
        assert_eq!(back.max[0], 1.0);
        // Never quieter than the source, never off by more than one step.
        for i in 0..4 {
            assert!(back.min[i] <= p.min[i].max(-1.0));
            assert!(back.max[i] >= p.max[i].min(1.0));
            assert!(back.max[i] - p.max[i].min(1.0) <= 1.0 / SCALE);
        }
        assert_eq!(back.min[3], -1.0, "clipped samples clamp to full scale");
        // Same input, same bytes: collaborators computing peaks for the same
        // file agree on the content hash.
        assert_eq!(bytes, Peaks::from_bytes(&bytes).unwrap().to_bytes());
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(
            Peaks::from_bytes(b"RIFF....").unwrap_err(),
            PeaksError::BadMagic
        );
        assert_eq!(
            Peaks::from_bytes(b"CDW").unwrap_err(),
            PeaksError::Truncated
        );
        let mut bytes = Peaks::compute(&AudioData::new(10, vec![vec![0.5; 20]]), 4).to_bytes();
        bytes.pop();
        assert_eq!(
            Peaks::from_bytes(&bytes).unwrap_err(),
            PeaksError::Truncated
        );
        bytes[4] = 9;
        assert_eq!(
            Peaks::from_bytes(&bytes).unwrap_err(),
            PeaksError::UnsupportedVersion(9)
        );
    }
}
