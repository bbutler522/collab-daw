//! Schroeder-Moorer reverb in the Freeverb layout: eight damped combs into
//! four allpasses per channel, the right channel slightly detuned for width.

use crate::processor::{AudioBlock, Processor};
use daw_model::devices::ParamValues;

const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASSES: [usize; 4] = [556, 441, 341, 225];
const STEREO_SPREAD: usize = 23;
const INPUT_GAIN: f32 = 0.015;

struct Comb {
    buf: Vec<f32>,
    pos: usize,
    store: f32,
}

impl Comb {
    fn new(len: usize) -> Self {
        Self {
            buf: vec![0.0; len.max(1)],
            pos: 0,
            store: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, x: f32, feedback: f32, damp: f32) -> f32 {
        let y = self.buf[self.pos];
        self.store = y * (1.0 - damp) + self.store * damp;
        self.buf[self.pos] = x + self.store * feedback;
        self.pos = (self.pos + 1) % self.buf.len();
        y
    }
}

struct Allpass {
    buf: Vec<f32>,
    pos: usize,
}

impl Allpass {
    fn new(len: usize) -> Self {
        Self {
            buf: vec![0.0; len.max(1)],
            pos: 0,
        }
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let b = self.buf[self.pos];
        self.buf[self.pos] = x + b * 0.5;
        self.pos = (self.pos + 1) % self.buf.len();
        b - x
    }
}

pub struct Reverb {
    combs: [Vec<Comb>; 2],
    allpasses: [Vec<Allpass>; 2],
    feedback: f32,
    damp: f32,
    wet1: f32,
    wet2: f32,
    dry: f32,
}

impl Reverb {
    pub fn new(sample_rate: u32) -> Self {
        // The tunings are for 44.1 kHz; scale so the room sounds the same.
        let scale = |n: usize, spread: usize| {
            ((n + spread) as f64 * f64::from(sample_rate) / 44_100.0).round() as usize
        };
        let combs =
            [0, STEREO_SPREAD].map(|s| COMBS.iter().map(|&n| Comb::new(scale(n, s))).collect());
        let allpasses = [0, STEREO_SPREAD].map(|s| {
            ALLPASSES
                .iter()
                .map(|&n| Allpass::new(scale(n, s)))
                .collect()
        });
        let mut r = Self {
            combs,
            allpasses,
            feedback: 0.0,
            damp: 0.0,
            wet1: 0.0,
            wet2: 0.0,
            dry: 1.0,
        };
        r.set_params(&daw_model::devices::devices().effects["reverb"].resolve(&Default::default()));
        r
    }
}

impl Processor for Reverb {
    fn set_params(&mut self, p: &ParamValues) {
        let [size, damping, width, mix, ..] = *p;
        self.feedback = 0.7 + 0.28 * size;
        self.damp = damping * 0.4;
        let wet = mix * 3.0;
        self.wet1 = wet * (width / 2.0 + 0.5);
        self.wet2 = wet * ((1.0 - width) / 2.0);
        self.dry = 1.0 - mix;
    }

    fn process(&mut self, block: &mut AudioBlock<'_>) {
        let [combs_l, combs_r] = &mut self.combs;
        let [ap_l, ap_r] = &mut self.allpasses;
        for (l, r) in block.left.iter_mut().zip(block.right.iter_mut()) {
            let input = (*l + *r) * INPUT_GAIN;
            let mut out_l = 0.0;
            let mut out_r = 0.0;
            for c in combs_l.iter_mut() {
                out_l += c.process(input, self.feedback, self.damp);
            }
            for c in combs_r.iter_mut() {
                out_r += c.process(input, self.feedback, self.damp);
            }
            for a in ap_l.iter_mut() {
                out_l = a.process(out_l);
            }
            for a in ap_r.iter_mut() {
                out_r = a.process(out_r);
            }
            let (dl, dr) = (*l, *r);
            *l = out_l * self.wet1 + out_r * self.wet2 + dl * self.dry;
            *r = out_r * self.wet1 + out_l * self.wet2 + dr * self.dry;
        }
    }

    fn reset(&mut self) {
        for c in self.combs.iter_mut().flatten() {
            c.buf.fill(0.0);
            c.store = 0.0;
        }
        for a in self.allpasses.iter_mut().flatten() {
            a.buf.fill(0.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::test_util::rms;
    use daw_model::devices::devices;
    use std::collections::BTreeMap;

    #[test]
    fn an_impulse_leaves_a_decaying_tail() {
        let spec = &devices().effects["reverb"];
        let mut rv = Reverb::new(48_000);
        rv.set_params(&spec.resolve(&BTreeMap::from([("mix".to_string(), 1.0)])));
        let mut l = vec![0.0; 96_000];
        l[0] = 1.0;
        let mut r = l.clone();
        rv.process(&mut AudioBlock {
            left: &mut l,
            right: &mut r,
            sample_rate: 48_000,
            transport: &Default::default(),
        });
        let early = rms(&l[2_000..12_000]);
        let late = rms(&l[80_000..90_000]);
        assert!(early > 1e-3, "tail present: {early}");
        assert!(late < early / 4.0, "tail decays: {early} -> {late}");
        assert!(l.iter().all(|s| s.is_finite() && s.abs() < 1.0));
        assert_ne!(l[5_000..6_000], r[5_000..6_000], "stereo");
    }
}
