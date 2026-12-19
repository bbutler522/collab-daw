//! Tick <-> seconds conversion through a tempo map.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TempoPoint {
    pub tick: i64,
    pub bpm: f64,
    /// [numerator, denominator]
    pub time_sig: [u32; 2],
}

/// A sorted, validated tempo map. Tempo is constant between points (no ramps
/// yet).
#[derive(Debug, Clone)]
pub struct TempoMap {
    ticks_per_quarter: f64,
    /// (start tick, start seconds, seconds per tick)
    segments: Vec<(i64, f64, f64)>,
}

impl TempoMap {
    /// Builds a map from document points. Points are sorted (the CRDT array
    /// has no order guarantee after merges), non-positive tempos are ignored,
    /// and a 120 BPM point is assumed at tick 0 if none is there.
    pub fn new(ticks_per_quarter: u32, points: &[TempoPoint]) -> Self {
        let tpq = f64::from(ticks_per_quarter.max(1));
        let mut pts: Vec<_> = points
            .iter()
            .filter(|p| p.bpm.is_finite() && p.bpm > 0.0)
            .copied()
            .collect();
        pts.sort_by_key(|p| p.tick);
        pts.dedup_by_key(|p| p.tick);
        if pts.first().is_none_or(|p| p.tick > 0) {
            let bpm = pts.first().map_or(120.0, |p| p.bpm);
            pts.insert(
                0,
                TempoPoint {
                    tick: 0,
                    bpm,
                    time_sig: [4, 4],
                },
            );
        }
        let mut segments = Vec::with_capacity(pts.len());
        let mut secs = 0.0;
        for (i, p) in pts.iter().enumerate() {
            let spt = 60.0 / p.bpm / tpq;
            if i > 0 {
                let (prev_tick, prev_secs, prev_spt) = segments[i - 1];
                secs = prev_secs + (p.tick - prev_tick) as f64 * prev_spt;
            }
            segments.push((p.tick, secs, spt));
        }
        Self {
            ticks_per_quarter: tpq,
            segments,
        }
    }

    pub fn ticks_per_quarter(&self) -> f64 {
        self.ticks_per_quarter
    }

    fn segment_for_tick(&self, tick: i64) -> &(i64, f64, f64) {
        let i = self.segments.partition_point(|s| s.0 <= tick);
        &self.segments[i.saturating_sub(1)]
    }

    pub fn tick_to_seconds(&self, tick: i64) -> f64 {
        let (t0, s0, spt) = *self.segment_for_tick(tick);
        s0 + (tick - t0) as f64 * spt
    }

    pub fn seconds_to_tick(&self, secs: f64) -> f64 {
        let i = self.segments.partition_point(|s| s.1 <= secs);
        let (t0, s0, spt) = self.segments[i.saturating_sub(1)];
        t0 as f64 + (secs - s0) / spt
    }

    /// The constant-tempo stretches: (start tick, start seconds, seconds per
    /// tick), sorted.
    pub fn segments(&self) -> &[(i64, f64, f64)] {
        &self.segments
    }

    /// Seconds per tick at `tick`.
    pub fn seconds_per_tick_at(&self, tick: i64) -> f64 {
        self.segment_for_tick(tick).2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(tick: i64, bpm: f64) -> TempoPoint {
        TempoPoint {
            tick,
            bpm,
            time_sig: [4, 4],
        }
    }

    #[test]
    fn constant_tempo() {
        let m = TempoMap::new(960, &[pt(0, 120.0)]);
        assert_eq!(m.tick_to_seconds(960), 0.5);
        assert_eq!(m.seconds_to_tick(1.0), 1920.0);
    }

    #[test]
    fn tempo_change_and_unsorted_points() {
        // 120 BPM for one bar (4 beats = 2 s), then 60 BPM.
        let m = TempoMap::new(960, &[pt(3840, 60.0), pt(0, 120.0)]);
        assert_eq!(m.tick_to_seconds(3840), 2.0);
        assert_eq!(m.tick_to_seconds(3840 + 960), 3.0);
        assert_eq!(m.seconds_to_tick(3.0), 4800.0);
        assert_eq!(m.seconds_to_tick(1.0), 1920.0);
    }

    #[test]
    fn missing_origin_and_bad_points() {
        let m = TempoMap::new(960, &[pt(960, 60.0), pt(0, 0.0)]);
        // Assumes the first valid tempo from tick 0.
        assert_eq!(m.tick_to_seconds(960), 1.0);
        let empty = TempoMap::new(960, &[]);
        assert_eq!(empty.tick_to_seconds(960), 0.5);
    }
}
