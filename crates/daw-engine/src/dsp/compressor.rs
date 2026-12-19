//! Stereo-linked feed-forward compressor with a soft knee.

use super::db_to_lin;
use crate::processor::{AudioBlock, Processor};
use daw_model::devices::ParamValues;

const KNEE_DB: f32 = 6.0;

pub struct Compressor {
    sample_rate: f32,
    threshold: f32,
    ratio: f32,
    attack_coef: f32,
    release_coef: f32,
    makeup: f32,
    /// Smoothed gain reduction in dB (<= 0).
    gr_db: f32,
}

impl Compressor {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate: sample_rate as f32,
            threshold: -18.0,
            ratio: 4.0,
            attack_coef: 0.0,
            release_coef: 0.0,
            makeup: 1.0,
            gr_db: 0.0,
        }
    }

    fn coef(&self, ms: f32) -> f32 {
        (-1.0 / (ms.max(0.01) * 0.001 * self.sample_rate)).exp()
    }

    /// Static curve: the gain change in dB for a level in dB.
    fn curve(&self, level_db: f32) -> f32 {
        let over = level_db - self.threshold;
        let slope = 1.0 / self.ratio - 1.0;
        if 2.0 * over < -KNEE_DB {
            0.0
        } else if 2.0 * over > KNEE_DB {
            slope * over
        } else {
            let x = over + KNEE_DB / 2.0;
            slope * x * x / (2.0 * KNEE_DB)
        }
    }
}

impl Processor for Compressor {
    fn set_params(&mut self, p: &ParamValues) {
        let [threshold, ratio, attack, release, makeup, ..] = *p;
        self.threshold = threshold;
        self.ratio = ratio.max(1.0);
        self.attack_coef = self.coef(attack);
        self.release_coef = self.coef(release);
        self.makeup = db_to_lin(makeup);
    }

    fn process(&mut self, block: &mut AudioBlock<'_>) {
        for (l, r) in block.left.iter_mut().zip(block.right.iter_mut()) {
            let peak = l.abs().max(r.abs()).max(1e-9);
            let target = self.curve(20.0 * peak.log10());
            // Gain falls fast (attack) and recovers slowly (release).
            let coef = if target < self.gr_db {
                self.attack_coef
            } else {
                self.release_coef
            };
            self.gr_db = target + coef * (self.gr_db - target);
            let g = db_to_lin(self.gr_db) * self.makeup;
            *l *= g;
            *r *= g;
        }
    }

    fn reset(&mut self) {
        self.gr_db = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::test_util::{rms, sine};
    use daw_model::devices::devices;
    use std::collections::BTreeMap;

    #[test]
    fn reduces_loud_signals_by_the_ratio() {
        let spec = &devices().effects["compressor"];
        let mut c = Compressor::new(48_000);
        let params = BTreeMap::from([
            ("threshold".to_string(), -20.0),
            ("ratio".to_string(), 4.0),
            ("attack".to_string(), 1.0),
            ("release".to_string(), 50.0),
        ]);
        c.set_params(&spec.resolve(&params));
        // A 0 dBFS-peak sine is 20 dB over: expect about 15 dB of reduction.
        let input = sine(200.0, 48_000, 48_000, 1.0);
        let (mut l, mut r) = (input.clone(), input.clone());
        c.process(&mut AudioBlock {
            left: &mut l,
            right: &mut r,
            sample_rate: 48_000,
            transport: &Default::default(),
        });
        let reduction = 20.0 * (rms(&l[24_000..]) / rms(&input[24_000..])).log10();
        assert!((reduction + 15.0).abs() < 1.5, "reduction {reduction}");

        // Quiet signals pass untouched.
        c.reset();
        let quiet = sine(200.0, 48_000, 4800, 0.01);
        let (mut l, mut r) = (quiet.clone(), quiet.clone());
        c.process(&mut AudioBlock {
            left: &mut l,
            right: &mut r,
            sample_rate: 48_000,
            transport: &Default::default(),
        });
        assert!((rms(&l) / rms(&quiet) - 1.0).abs() < 0.01);
    }
}
