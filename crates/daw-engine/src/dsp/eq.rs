//! Three-band EQ: low shelf, peaking mid, high shelf.

use super::{Biquad, BiquadKind};
use crate::processor::{AudioBlock, Processor};
use daw_model::devices::ParamValues;

pub struct Eq {
    sample_rate: f32,
    /// [band][channel]
    bands: [[Biquad; 2]; 3],
    /// Bands at 0 dB are skipped.
    active: [bool; 3],
}

impl Eq {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate: sample_rate as f32,
            bands: [[Biquad::default(); 2]; 3],
            active: [false; 3],
        }
    }
}

impl Processor for Eq {
    fn set_params(&mut self, p: &ParamValues) {
        let [low_f, low_g, mid_f, mid_g, mid_q, high_f, high_g, ..] = *p;
        let settings = [
            (BiquadKind::LowShelf, low_f, low_g, 0.707),
            (BiquadKind::Peak, mid_f, mid_g, mid_q),
            (BiquadKind::HighShelf, high_f, high_g, 0.707),
        ];
        for (i, (kind, f, g, q)) in settings.into_iter().enumerate() {
            let was = self.active[i];
            self.active[i] = g.abs() > 0.01;
            for ch in &mut self.bands[i] {
                ch.set(kind, self.sample_rate, f, g, q);
                if !was {
                    ch.reset();
                }
            }
        }
    }

    fn process(&mut self, block: &mut AudioBlock<'_>) {
        for (band, active) in self.bands.iter_mut().zip(self.active) {
            if !active {
                continue;
            }
            let [l, r] = band;
            for s in block.left.iter_mut() {
                *s = l.process(*s);
            }
            for s in block.right.iter_mut() {
                *s = r.process(*s);
            }
        }
    }

    fn reset(&mut self) {
        for band in &mut self.bands {
            for ch in band {
                ch.reset();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::test_util::{rms, sine};
    use daw_model::devices::devices;
    use std::collections::BTreeMap;

    fn gain_at(eq: &mut Eq, freq: f32) -> f32 {
        let input = sine(freq, 48_000, 48_000, 0.5);
        let (mut l, mut r) = (input.clone(), input.clone());
        eq.reset();
        eq.process(&mut AudioBlock {
            left: &mut l,
            right: &mut r,
            sample_rate: 48_000,
            transport: &Default::default(),
        });
        // Skip the settling time.
        rms(&l[4800..]) / rms(&input[4800..])
    }

    #[test]
    fn shelves_and_peak_shape_the_spectrum() {
        let spec = &devices().effects["eq"];
        let mut eq = Eq::new(48_000);
        eq.set_params(&spec.resolve(&BTreeMap::new()));
        assert!(
            (gain_at(&mut eq, 1000.0) - 1.0).abs() < 0.01,
            "flat by default"
        );

        let params = BTreeMap::from([
            ("lowGain".to_string(), 12.0),
            ("midGain".to_string(), -12.0),
            ("highGain".to_string(), 6.0),
        ]);
        eq.set_params(&spec.resolve(&params));
        let db = |g: f32| 20.0 * g.log10();
        assert!((db(gain_at(&mut eq, 30.0)) - 12.0).abs() < 1.0);
        assert!((db(gain_at(&mut eq, 1000.0)) + 12.0).abs() < 1.0);
        assert!((db(gain_at(&mut eq, 18_000.0)) - 6.0).abs() < 1.0);
    }
}
