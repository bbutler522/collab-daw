//! Clocks: how far a peer's jam clock is from ours, and how a stream's
//! frame counter maps onto our jam clock.

use std::collections::VecDeque;

/// Round trips kept for the offset estimate.
const PEER_SAMPLES: usize = 16;

/// The offset from our jam clock to a peer's, measured NTP-style from
/// ping/pong round trips. The sample with the shortest round trip wins:
/// its one-way times are the most symmetric, so its offset is the most
/// accurate.
#[derive(Debug, Default, Clone)]
pub struct PeerClock {
    /// `(round trip, offset)` in microseconds, newest last.
    samples: VecDeque<(i64, i64)>,
}

impl PeerClock {
    /// `t0` we sent the ping, `t1` the peer answered (their clock), `t3` the
    /// answer arrived. All in microseconds.
    pub fn add(&mut self, t0: i64, t1: i64, t3: i64) {
        let rtt = t3 - t0;
        if rtt < 0 {
            return;
        }
        let offset = t1 - (t0 + t3) / 2;
        if self.samples.len() == PEER_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back((rtt, offset));
    }

    /// Peer clock minus ours, once there's a measurement.
    pub fn offset(&self) -> Option<i64> {
        self.samples.iter().min_by_key(|s| s.0).map(|s| s.1)
    }

    /// The typical recent round trip (median), for display and lead times.
    pub fn rtt(&self) -> Option<i64> {
        let mut r: Vec<i64> = self.samples.iter().map(|s| s.0).collect();
        r.sort_unstable();
        r.get(r.len() / 2).copied()
    }

    /// A time on the peer's clock as a time on ours.
    pub fn to_local(&self, peer_time: i64) -> Option<i64> {
        self.offset().map(|o| peer_time - o)
    }
}

/// Window over which a stream's timing reports are summarised.
const STREAM_WINDOW_US: i64 = 2_000_000;

/// Maps a stream's frame counter to our jam clock from `(frame, time)`
/// reports made by its callbacks.
///
/// Callbacks run a little late now and then but never early, so for each
/// report `time - frame / rate` is the stream's true start time plus that
/// lateness. The smallest value over the last two windows is the estimate;
/// re-estimating every window follows the device's clock drift.
#[derive(Debug, Clone)]
pub struct StreamClock {
    rate: f64,
    cur: Option<f64>,
    prev: Option<f64>,
    window_start: i64,
    last_frame: Option<u64>,
}

impl StreamClock {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            rate: f64::from(sample_rate.max(1)),
            cur: None,
            prev: None,
            window_start: 0,
            last_frame: None,
        }
    }

    /// Adds a report: `frame` was handled at `time` (µs). Repeats of the
    /// last report are ignored.
    pub fn observe(&mut self, frame: u64, time: i64) {
        if self.last_frame == Some(frame) {
            return;
        }
        if self.last_frame.is_some_and(|f| frame < f) {
            // The stream restarted (a new device): start over.
            *self = Self::new(self.rate as u32);
        }
        self.last_frame = Some(frame);
        if self.cur.is_none() && self.prev.is_none() {
            self.window_start = time;
        }
        if time - self.window_start > STREAM_WINDOW_US {
            self.prev = self.cur.take();
            self.window_start = time;
        }
        let base = time as f64 - frame as f64 * 1e6 / self.rate;
        self.cur = Some(self.cur.map_or(base, |c| c.min(base)));
    }

    fn base(&self) -> Option<f64> {
        match (self.cur, self.prev) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// When `frame` is (or was) handled, in jam-clock µs.
    pub fn time_of(&self, frame: u64) -> Option<i64> {
        self.base()
            .map(|b| (b + frame as f64 * 1e6 / self.rate).round() as i64)
    }

    /// The frame handled at `time`.
    pub fn frame_at(&self, time: i64) -> Option<u64> {
        self.base()
            .map(|b| ((time as f64 - b) * self.rate / 1e6).round().max(0.0) as u64)
    }

    pub fn is_ready(&self) -> bool {
        self.base().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_offset_comes_from_the_fastest_round_trip() {
        let mut c = PeerClock::default();
        assert_eq!(c.offset(), None);
        // Peer clock is 5000 µs ahead. A slow, asymmetric sample...
        c.add(0, 5000 + 9000, 10_000);
        // ...and a fast one.
        c.add(20_000, 25_000 + 1000, 22_000);
        assert_eq!(c.offset(), Some(5000));
        assert_eq!(c.to_local(105_000), Some(100_000));
        assert_eq!(c.rtt(), Some(10_000), "median of two is the upper");
    }

    #[test]
    fn stream_clock_ignores_late_callbacks_and_maps_both_ways() {
        let mut c = StreamClock::new(48_000);
        assert!(!c.is_ready());
        // Frame 0 at t=1000 µs; callbacks every 480 frames (10 ms), some late.
        for k in 0..50u64 {
            let late = if k % 3 == 0 { 700 } else { 0 };
            c.observe(k * 480, 1000 + (k as i64) * 10_000 + late);
        }
        assert_eq!(c.time_of(0), Some(1000));
        assert_eq!(c.time_of(48_000), Some(1_001_000));
        assert_eq!(c.frame_at(501_000), Some(24_000));
    }

    #[test]
    fn stream_clock_follows_drift_window_by_window() {
        let mut c = StreamClock::new(1000);
        // A device running 1% slow: frame f handled at f * 1.01 ms.
        for f in (0..10_000u64).step_by(10) {
            c.observe(f, (f as f64 * 1010.0) as i64);
        }
        // Near the end the estimate is within a couple of windows' drift.
        let t = c.time_of(10_000).unwrap();
        let truth = 10_100_000;
        assert!((t - truth).abs() < 50_000, "{t} vs {truth}");
    }
}
