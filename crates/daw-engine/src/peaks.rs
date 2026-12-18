//! Waveform overview data for drawing clips.

use crate::AudioData;
use serde::Serialize;

/// Min/max pairs, one per `samples_per_peak` source frames, across all
/// channels. Computed once per asset; the UI draws any zoom level from it.
///
/// Later this is what gets cached next to the asset in object storage so a
/// collaborator sees waveforms before the full file has downloaded.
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
}
