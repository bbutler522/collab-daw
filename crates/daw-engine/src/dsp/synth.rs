//! The built-in instrument: a 16-voice subtractive synth.
//!
//! One oscillator (saw, square, triangle or sine, band-limited with polyBLEP
//! where it matters), an ADSR amplitude envelope, and a resonant low-pass
//! whose cutoff the same envelope can open.
//!
//! Notes from clips carry their own end frame, so the synth releases them
//! itself. That means an edit that swaps in a new arrangement mid-note can
//! never leave a note hanging. Notes played live have no end until their
//! note-off arrives.

use super::db_to_lin;
use daw_model::devices::ParamValues;

pub const VOICES: usize = 16;
/// Filter coefficients are refreshed this often (in frames), not per sample.
const CONTROL_RATE: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Idle,
    Attack,
    Decay,
    Sustain,
    Release,
}

#[derive(Debug, Clone, Copy)]
struct Voice {
    stage: Stage,
    pitch: u8,
    velocity: f32,
    phase: f32,
    inc: f32,
    env: f32,
    /// Transport frame where a clip note ends; `u64::MAX` for live notes.
    end: u64,
    live: bool,
    /// Higher is newer; the oldest voice is stolen when all are busy.
    age: u64,
    // TPT state-variable filter.
    ic1: f32,
    ic2: f32,
    g: f32,
    k: f32,
    countdown: u32,
}

impl Voice {
    const IDLE: Voice = Voice {
        stage: Stage::Idle,
        pitch: 0,
        velocity: 0.0,
        phase: 0.0,
        inc: 0.0,
        env: 0.0,
        end: 0,
        live: false,
        age: 0,
        ic1: 0.0,
        ic2: 0.0,
        g: 0.0,
        k: 2.0,
        countdown: 0,
    };
}

#[derive(Debug, Clone)]
pub struct Synth {
    sample_rate: f32,
    voices: [Voice; VOICES],
    clock: u64,
    wave: u8,
    attack_step: f32,
    decay_coef: f32,
    sustain: f32,
    release_coef: f32,
    cutoff: f32,
    resonance: f32,
    env_amount: f32,
    gain: f32,
}

/// Frames for an exponential segment to cover ~99% of its distance.
fn coef(sample_rate: f32, ms: f32) -> f32 {
    (-4.6 / (ms.max(0.5) * 0.001 * sample_rate)).exp()
}

#[inline]
fn poly_blep(t: f32, dt: f32) -> f32 {
    if t < dt {
        let t = t / dt;
        t + t - t * t - 1.0
    } else if t > 1.0 - dt {
        let t = (t - 1.0) / dt;
        t * t + t + t + 1.0
    } else {
        0.0
    }
}

impl Synth {
    pub fn new(sample_rate: u32) -> Self {
        let mut s = Self {
            sample_rate: sample_rate as f32,
            voices: [Voice::IDLE; VOICES],
            clock: 0,
            wave: 0,
            attack_step: 1.0,
            decay_coef: 0.0,
            sustain: 1.0,
            release_coef: 0.0,
            cutoff: 3000.0,
            resonance: 0.0,
            env_amount: 0.0,
            gain: 1.0,
        };
        s.set_params(
            &daw_model::devices::devices().instruments["synth"].resolve(&Default::default()),
        );
        s
    }

    pub fn set_params(&mut self, p: &ParamValues) {
        let [wave, attack, decay, sustain, release, cutoff, resonance, env_amount, gain, ..] = *p;
        let sr = self.sample_rate;
        self.wave = wave.round().clamp(0.0, 3.0) as u8;
        self.attack_step = 1.0 / (attack.max(0.5) * 0.001 * sr);
        self.decay_coef = coef(sr, decay);
        self.sustain = sustain.clamp(0.0, 1.0);
        self.release_coef = coef(sr, release);
        self.cutoff = cutoff;
        self.resonance = resonance.clamp(0.0, 0.95);
        self.env_amount = env_amount.clamp(0.0, 1.0);
        self.gain = db_to_lin(gain);
    }

    /// Starts a note. `end` is the frame a clip note ends at, or `None` for
    /// a live note that waits for its note-off.
    pub fn note_on(&mut self, pitch: u8, velocity: u8, end: Option<u64>) {
        self.clock += 1;
        let pitch = pitch.min(127);
        let idx = self
            .voices
            .iter()
            .position(|v| v.stage == Stage::Idle)
            .or_else(|| {
                // Steal the oldest, preferring one already releasing.
                (0..VOICES).min_by_key(|&i| {
                    let v = &self.voices[i];
                    (v.stage != Stage::Release, v.age)
                })
            })
            .unwrap_or(0);
        let freq = 440.0 * 2f32.powf((f32::from(pitch) - 69.0) / 12.0);
        let v = &mut self.voices[idx];
        let restart = v.stage == Stage::Idle;
        *v = Voice {
            stage: Stage::Attack,
            pitch,
            velocity: f32::from(velocity.clamp(1, 127)) / 127.0,
            inc: freq / self.sample_rate,
            end: end.unwrap_or(u64::MAX),
            live: end.is_none(),
            age: self.clock,
            countdown: 0,
            // A stolen voice keeps its level and phase so it doesn't click.
            ..if restart { Voice::IDLE } else { *v }
        };
    }

    /// Releases live notes of `pitch`.
    pub fn note_off(&mut self, pitch: u8) {
        for v in &mut self.voices {
            if v.live && v.pitch == pitch && v.stage != Stage::Idle {
                v.stage = Stage::Release;
            }
        }
    }

    /// Releases every note that came from a clip (on stop or seek).
    pub fn release_sequenced(&mut self) {
        for v in &mut self.voices {
            if !v.live && v.stage != Stage::Idle {
                v.stage = Stage::Release;
            }
        }
    }

    /// Releases notes played live (when live input moves to another track).
    pub fn release_live(&mut self) {
        for v in &mut self.voices {
            if v.live && v.stage != Stage::Idle {
                v.stage = Stage::Release;
            }
        }
    }

    pub fn is_silent(&self) -> bool {
        self.voices.iter().all(|v| v.stage == Stage::Idle)
    }

    /// Adds one frame of output for transport frame `frame`.
    #[inline]
    pub fn next_sample(&mut self, frame: u64) -> f32 {
        let mut out = 0.0;
        let sr = self.sample_rate;
        for v in &mut self.voices {
            if v.stage == Stage::Idle {
                continue;
            }
            if frame >= v.end && v.stage != Stage::Release {
                v.stage = Stage::Release;
            }
            match v.stage {
                Stage::Attack => {
                    v.env += self.attack_step;
                    if v.env >= 1.0 {
                        v.env = 1.0;
                        v.stage = Stage::Decay;
                    }
                }
                Stage::Decay => {
                    v.env = self.sustain + (v.env - self.sustain) * self.decay_coef;
                    if (v.env - self.sustain).abs() < 1e-4 {
                        v.stage = Stage::Sustain;
                    }
                }
                Stage::Sustain => v.env = self.sustain,
                Stage::Release => {
                    v.env *= self.release_coef;
                    if v.env < 1e-4 {
                        *v = Voice::IDLE;
                        continue;
                    }
                }
                Stage::Idle => unreachable!(),
            }

            let t = v.phase;
            let dt = v.inc;
            let osc = match self.wave {
                0 => 2.0 * t - 1.0 - poly_blep(t, dt),
                1 => {
                    let sq = if t < 0.5 { 1.0 } else { -1.0 };
                    sq + poly_blep(t, dt) - poly_blep((t + 0.5) % 1.0, dt)
                }
                2 => 4.0 * (t - 0.5).abs() - 1.0,
                _ => (std::f32::consts::TAU * t).sin(),
            };
            v.phase += dt;
            if v.phase >= 1.0 {
                v.phase -= 1.0;
            }

            if v.countdown == 0 {
                v.countdown = CONTROL_RATE;
                let fc = (self.cutoff * 2f32.powf(self.env_amount * v.env * 6.0)).min(sr * 0.45);
                v.g = (std::f32::consts::PI * fc / sr).tan();
                v.k = 2.0 - 2.0 * self.resonance;
            }
            v.countdown -= 1;
            // Zavalishin's TPT SVF, low-pass output.
            let a1 = 1.0 / (1.0 + v.g * (v.g + v.k));
            let a2 = v.g * a1;
            let a3 = v.g * a2;
            let v3 = osc - v.ic2;
            let v1 = a1 * v.ic1 + a2 * v3;
            let v2 = v.ic2 + a2 * v.ic1 + a3 * v3;
            v.ic1 = 2.0 * v1 - v.ic1;
            v.ic2 = 2.0 * v2 - v.ic2;

            out += v2 * v.env * v.velocity;
        }
        out * self.gain
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::test_util::rms;

    fn render(s: &mut Synth, from: u64, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| s.next_sample(from + i as u64))
            .collect()
    }

    #[test]
    fn clip_notes_end_on_their_own() {
        let mut s = Synth::new(48_000);
        s.note_on(69, 100, Some(4800));
        let held = render(&mut s, 0, 4800);
        assert!(rms(&held[2400..]) > 0.01, "sounding");
        // Release is 250 ms by default; well after that it is silent.
        let after = render(&mut s, 4800, 48_000);
        assert!(rms(&after[40_000..]) < 1e-4);
        assert!(s.is_silent());
    }

    #[test]
    fn live_notes_wait_for_note_off() {
        let mut s = Synth::new(48_000);
        s.note_on(60, 127, None);
        render(&mut s, 0, 96_000);
        assert!(!s.is_silent(), "still held after 2 s");
        s.release_sequenced();
        assert!(!s.is_silent(), "stop doesn't cut live notes");
        s.note_off(60);
        render(&mut s, 96_000, 48_000);
        assert!(s.is_silent());
    }

    #[test]
    fn pitch_follows_the_note() {
        let mut s = Synth::new(48_000);
        let mut p = daw_model::devices::devices().instruments["synth"].resolve(&Default::default());
        p[0] = 3.0; // sine
        p[5] = 18_000.0; // filter open
        s.set_params(&p);
        s.note_on(69, 127, None);
        let out = render(&mut s, 0, 48_000);
        // Count rising zero crossings in the second half: ~220 for 440 Hz.
        let crossings = out[24_000..]
            .windows(2)
            .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
            .count();
        assert!((218..=222).contains(&crossings), "{crossings}");
    }

    #[test]
    fn steals_the_oldest_voice() {
        let mut s = Synth::new(48_000);
        for p in 0..(VOICES as u8 + 4) {
            s.note_on(40 + p, 100, None);
        }
        assert!(s.voices.iter().all(|v| v.pitch >= 44));
    }
}
