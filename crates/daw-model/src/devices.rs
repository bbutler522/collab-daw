//! Built-in devices (effects and instruments) and their parameters.
//!
//! The list lives in `devices.json`, which the UI imports too, so both sides
//! agree on parameter ids, ranges and defaults. The document stores
//! parameters by id as plain numbers; anything missing or out of range falls
//! back to the default or is clamped, so a project written by a newer
//! version (with parameters this one doesn't know) still plays.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// Most parameters any built-in device has.
pub const MAX_PARAMS: usize = 12;

#[derive(Debug, Clone, Deserialize)]
pub struct ParamSpec {
    pub id: String,
    pub label: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    #[serde(default)]
    pub step: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeviceSpec {
    pub label: String,
    pub params: Vec<ParamSpec>,
}

#[derive(Debug, Deserialize)]
pub struct Devices {
    pub effects: BTreeMap<String, DeviceSpec>,
    pub instruments: BTreeMap<String, DeviceSpec>,
}

pub fn devices() -> &'static Devices {
    static DEVICES: OnceLock<Devices> = OnceLock::new();
    DEVICES.get_or_init(|| {
        serde_json::from_str(include_str!("../devices.json")).expect("devices.json is valid")
    })
}

/// Parameter values in spec order, ready for the audio thread.
pub type ParamValues = [f32; MAX_PARAMS];

impl DeviceSpec {
    /// Resolves stored parameters: defaults for missing ones, clamped to
    /// range, rounded where the parameter is stepped.
    pub fn resolve(&self, stored: &BTreeMap<String, f64>) -> ParamValues {
        let mut out = [0.0; MAX_PARAMS];
        for (slot, spec) in out.iter_mut().zip(&self.params) {
            let mut v = stored
                .get(&spec.id)
                .copied()
                .filter(|v| v.is_finite())
                .unwrap_or(spec.default)
                .clamp(spec.min, spec.max);
            if let Some(step) = spec.step.filter(|s| *s > 0.0) {
                v = (v / step).round() * step;
            }
            *slot = v as f32;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_parses_and_fits() {
        let d = devices();
        for name in ["eq", "compressor", "reverb", "delay"] {
            assert!(d.effects.contains_key(name), "{name}");
        }
        assert!(d.instruments.contains_key("synth"));
        for spec in d.effects.values().chain(d.instruments.values()) {
            assert!(spec.params.len() <= MAX_PARAMS);
            for p in &spec.params {
                assert!(p.min <= p.default && p.default <= p.max, "{}", p.id);
            }
        }
    }

    #[test]
    fn resolves_defaults_and_clamps() {
        let comp = &devices().effects["compressor"];
        let stored = BTreeMap::from([
            ("ratio".to_string(), 100.0),
            ("threshold".to_string(), f64::NAN),
            ("unknown".to_string(), 1.0),
        ]);
        let v = comp.resolve(&stored);
        assert_eq!(v[0], -18.0, "NaN threshold falls back to the default");
        assert_eq!(v[1], 20.0, "ratio clamps to its max");
        let synth = &devices().instruments["synth"];
        let v = synth.resolve(&BTreeMap::from([("wave".to_string(), 1.6)]));
        assert_eq!(v[0], 2.0, "stepped parameters round");
    }
}
