//! Built-in effects and the built-in synth.
//!
//! These give every machine the same baseline sound with no plugins
//! installed (see the architecture doc, "Same plugins on every machine").
//! They are deterministic: the same input and parameters produce the same
//! output everywhere. Buffers are allocated in `new`, never while
//! processing, and parameter changes only recompute coefficients.
//!
//! Parameter order follows `crates/daw-model/devices.json`.

mod compressor;
mod delay;
mod eq;
mod reverb;
pub mod synth;

pub use compressor::Compressor;
pub use delay::Delay;
pub use eq::Eq;
pub use reverb::Reverb;
pub use synth::Synth;

use crate::processor::Processor;
use daw_model::devices::ParamValues;

/// Builds a built-in effect by its document kind, or `None` for a kind this
/// version doesn't know (a newer collaborator's effect, or a plugin), which
/// the renderer then passes through untouched.
pub fn create_effect(
    kind: &str,
    sample_rate: u32,
    params: &ParamValues,
) -> Option<Box<dyn Processor>> {
    let mut fx: Box<dyn Processor> = match kind {
        "eq" => Box::new(Eq::new(sample_rate)),
        "compressor" => Box::new(Compressor::new(sample_rate)),
        "reverb" => Box::new(Reverb::new(sample_rate)),
        "delay" => Box::new(Delay::new(sample_rate)),
        _ => return None,
    };
    fx.set_params(params);
    Some(fx)
}

#[inline]
pub(crate) fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Biquad filter, transposed direct form II.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum BiquadKind {
    LowShelf,
    Peak,
    HighShelf,
}

impl Biquad {
    /// RBJ cookbook coefficients. Shelves use a slope of 1.
    pub fn set(&mut self, kind: BiquadKind, sample_rate: f32, freq: f32, gain_db: f32, q: f32) {
        let freq = freq.clamp(10.0, sample_rate * 0.49);
        let a = 10f32.powf(gain_db / 40.0);
        let w0 = std::f32::consts::TAU * freq / sample_rate;
        let (sin, cos) = w0.sin_cos();
        let (b0, b1, b2, a0, a1, a2) = match kind {
            BiquadKind::Peak => {
                let alpha = sin / (2.0 * q.max(0.05));
                (
                    1.0 + alpha * a,
                    -2.0 * cos,
                    1.0 - alpha * a,
                    1.0 + alpha / a,
                    -2.0 * cos,
                    1.0 - alpha / a,
                )
            }
            BiquadKind::LowShelf | BiquadKind::HighShelf => {
                let alpha = sin / 2.0 * std::f32::consts::SQRT_2;
                let k = 2.0 * a.sqrt() * alpha;
                if matches!(kind, BiquadKind::LowShelf) {
                    (
                        a * ((a + 1.0) - (a - 1.0) * cos + k),
                        2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                        a * ((a + 1.0) - (a - 1.0) * cos - k),
                        (a + 1.0) + (a - 1.0) * cos + k,
                        -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                        (a + 1.0) + (a - 1.0) * cos - k,
                    )
                } else {
                    (
                        a * ((a + 1.0) + (a - 1.0) * cos + k),
                        -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                        a * ((a + 1.0) + (a - 1.0) * cos - k),
                        (a + 1.0) - (a - 1.0) * cos + k,
                        2.0 * ((a - 1.0) - (a + 1.0) * cos),
                        (a + 1.0) - (a - 1.0) * cos - k,
                    )
                }
            }
        };
        self.b0 = b0 / a0;
        self.b1 = b1 / a0;
        self.b2 = b2 / a0;
        self.a1 = a1 / a0;
        self.a2 = a2 / a0;
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

#[cfg(test)]
pub(crate) mod test_util {
    /// A sine at `freq` Hz, `frames` long.
    pub fn sine(freq: f32, sample_rate: u32, frames: usize, amp: f32) -> Vec<f32> {
        (0..frames)
            .map(|i| amp * (std::f32::consts::TAU * freq * i as f32 / sample_rate as f32).sin())
            .collect()
    }

    pub fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }
}
