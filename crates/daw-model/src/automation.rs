//! Automation: parameters that change over the song.
//!
//! A track's (or the master's) `automation` map holds points keyed by
//! their own id, each naming its lane. Points are flat rather than nested
//! under lanes so two people drawing in the same new lane at once never
//! race to create it: a lane exists exactly while it has points.
//!
//! Lane keys:
//! * `volume` (dB, the bottom of the range is silence), `pan` (-1..1)
//! * `send/<send id>` (dB)
//! * `insert/<insert id>/<param id>`: a built-in effect's parameter (its
//!   units) or a plugin's (plain values for CLAP, 0..1 for VST3)
//! * `instrument/<param id>`: the track's synth or instrument plugin
//!
//! Between points the value moves in a straight line; before the first
//! and after the last it holds. While a lane has points it overrides the
//! control's static value.

use crate::Id;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The lowest volume an automation lane can draw, heard as silence.
pub const AUTOMATION_FLOOR_DB: f32 = -60.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationPoint {
    pub lane: String,
    pub tick: i64,
    pub value: f64,
}

/// What a lane key automates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaneTarget<'a> {
    Volume,
    Pan,
    Send(&'a str),
    Insert { insert: &'a str, param: &'a str },
    Instrument(&'a str),
}

impl<'a> LaneTarget<'a> {
    pub fn parse(key: &'a str) -> Option<Self> {
        let mut parts = key.splitn(3, '/');
        match (parts.next()?, parts.next(), parts.next()) {
            ("volume", None, None) => Some(Self::Volume),
            ("pan", None, None) => Some(Self::Pan),
            ("send", Some(id), None) if !id.is_empty() => Some(Self::Send(id)),
            ("insert", Some(insert), Some(param)) if !insert.is_empty() && !param.is_empty() => {
                Some(Self::Insert { insert, param })
            }
            ("instrument", Some(param), None) if !param.is_empty() => Some(Self::Instrument(param)),
            _ => None,
        }
    }
}

/// Points grouped by lane, each lane sorted by tick (ties by point id, so
/// every machine agrees on a vertical step).
pub fn lanes(points: &BTreeMap<Id, AutomationPoint>) -> BTreeMap<&str, Vec<(i64, f64)>> {
    let mut out: BTreeMap<&str, Vec<(i64, &Id, f64)>> = BTreeMap::new();
    for (id, p) in points {
        if p.value.is_finite() {
            out.entry(p.lane.as_str())
                .or_default()
                .push((p.tick, id, p.value));
        }
    }
    out.into_iter()
        .map(|(k, mut v)| {
            v.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
            (k, v.into_iter().map(|(t, _, v)| (t, v)).collect())
        })
        .collect()
}

/// The value of a sorted lane at `x` (ticks or frames).
pub fn value_at(points: &[(i64, f64)], x: f64) -> Option<f64> {
    let first = points.first()?;
    if x <= first.0 as f64 {
        return Some(first.1);
    }
    // The last point at or before x.
    let i = points.partition_point(|p| p.0 as f64 <= x);
    let (t0, v0) = points[i - 1];
    match points.get(i) {
        None => Some(v0),
        Some(&(t1, v1)) => {
            let (t0, t1) = (t0 as f64, t1 as f64);
            if t1 <= t0 {
                Some(v1)
            } else {
                Some(v0 + (v1 - v0) * (x - t0) / (t1 - t0))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(lane: &str, tick: i64, value: f64) -> AutomationPoint {
        AutomationPoint {
            lane: lane.into(),
            tick,
            value,
        }
    }

    #[test]
    fn parses_lane_keys() {
        assert_eq!(LaneTarget::parse("volume"), Some(LaneTarget::Volume));
        assert_eq!(LaneTarget::parse("pan"), Some(LaneTarget::Pan));
        assert_eq!(LaneTarget::parse("send/s1"), Some(LaneTarget::Send("s1")));
        assert_eq!(
            LaneTarget::parse("insert/i1/cutoff"),
            Some(LaneTarget::Insert {
                insert: "i1",
                param: "cutoff"
            })
        );
        assert_eq!(
            LaneTarget::parse("instrument/7"),
            Some(LaneTarget::Instrument("7"))
        );
        for bad in ["", "volume/x", "send", "send/", "insert/i1", "nope"] {
            assert_eq!(LaneTarget::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn groups_and_interpolates() {
        let points: BTreeMap<Id, AutomationPoint> = [
            ("b".to_string(), pt("volume", 960, -6.0)),
            ("a".to_string(), pt("volume", 0, 0.0)),
            ("c".to_string(), pt("pan", 0, 0.5)),
            ("d".to_string(), pt("volume", 1920, f64::NAN)),
        ]
        .into_iter()
        .collect();
        let lanes = lanes(&points);
        assert_eq!(lanes["volume"], vec![(0, 0.0), (960, -6.0)]);
        assert_eq!(lanes["pan"], vec![(0, 0.5)]);
        let v = &lanes["volume"];
        assert_eq!(value_at(v, -10.0), Some(0.0));
        assert_eq!(value_at(v, 480.0), Some(-3.0));
        assert_eq!(value_at(v, 5000.0), Some(-6.0));
        assert_eq!(value_at(&[], 0.0), None);
        // A vertical step: the later point (by id) wins after the tick.
        let step = [(0i64, 0.0), (100, 0.0), (100, 1.0), (200, 1.0)];
        assert_eq!(value_at(&step, 100.0), Some(1.0));
        assert_eq!(value_at(&step, 99.0), Some(0.0));
    }
}
