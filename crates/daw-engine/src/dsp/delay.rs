//! Stereo feedback delay with a gentle low-pass in the feedback path, so
//! repeats darken like tape.

use crate::processor::{AudioBlock, Processor};
use daw_model::devices::ParamValues;

const MAX_SECONDS: f32 = 2.0;

pub struct Delay {
    sample_rate: f32,
    buf: [Vec<f32>; 2],
    pos: usize,
    delay_frames: usize,
    feedback: f32,
    mix: f32,
    lp: [f32; 2],
}

impl Delay {
    pub fn new(sample_rate: u32) -> Self {
        let len = (sample_rate as f32 * MAX_SECONDS) as usize + 1;
        Self {
            sample_rate: sample_rate as f32,
            buf: [vec![0.0; len], vec![0.0; len]],
            pos: 0,
            delay_frames: 1,
            feedback: 0.0,
            mix: 0.0,
            lp: [0.0; 2],
        }
    }
}

impl Processor for Delay {
    fn set_params(&mut self, p: &ParamValues) {
        let [time_ms, feedback, mix, ..] = *p;
        let len = self.buf[0].len();
        self.delay_frames = ((time_ms * 0.001 * self.sample_rate) as usize).clamp(1, len - 1);
        self.feedback = feedback.clamp(0.0, 0.95);
        self.mix = mix.clamp(0.0, 1.0);
    }

    fn process(&mut self, block: &mut AudioBlock<'_>) {
        let len = self.buf[0].len();
        for (l, r) in block.left.iter_mut().zip(block.right.iter_mut()) {
            let read = (self.pos + len - self.delay_frames) % len;
            for (ch, s) in [l, r].into_iter().enumerate() {
                let delayed = self.buf[ch][read];
                self.lp[ch] += 0.35 * (delayed - self.lp[ch]);
                self.buf[ch][self.pos] = *s + self.lp[ch] * self.feedback;
                *s = *s * (1.0 - self.mix) + delayed * self.mix;
            }
            self.pos = (self.pos + 1) % len;
        }
    }

    fn reset(&mut self) {
        for b in &mut self.buf {
            b.fill(0.0);
        }
        self.lp = [0.0; 2];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_model::devices::devices;
    use std::collections::BTreeMap;

    #[test]
    fn repeats_after_the_delay_time() {
        let spec = &devices().effects["delay"];
        let mut d = Delay::new(1000);
        let params = BTreeMap::from([
            ("time".to_string(), 100.0),
            ("feedback".to_string(), 0.5),
            ("mix".to_string(), 1.0),
        ]);
        d.set_params(&spec.resolve(&params));
        let mut l = vec![0.0; 400];
        l[0] = 1.0;
        let mut r = l.clone();
        d.process(&mut AudioBlock {
            left: &mut l,
            right: &mut r,
            sample_rate: 1000,
            transport: &Default::default(),
        });
        assert_eq!(l[0], 0.0, "fully wet: no dry signal");
        assert_eq!(l[100], 1.0, "first repeat at 100 ms");
        assert!(
            l[200] > 0.0 && l[200] < 0.5,
            "second repeat quieter and darker"
        );
    }
}
