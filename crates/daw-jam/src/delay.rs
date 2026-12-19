//! How late each peer is heard.
//!
//! Every player hears themselves at once (their own monitoring) and
//! everyone else a fixed delay after they played:
//!
//! * **Tight**: as little as the network allows. The delay is the worst
//!   recent lateness of that peer's packets plus this machine's output
//!   latency and a small margin. Works for players on a LAN or in the same
//!   city (under about 30 ms round trip).
//! * **One bar**: exactly a whole number of bars at the song's tempo
//!   (normally one), so what someone played in bar 4 arrives on the
//!   downbeat of bar 5 and sits in time with the song. Works at any
//!   distance, NINJAM-style.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum JamMode {
    #[default]
    Tight,
    Bar,
}

/// Safety margin on top of the measured lateness: scheduling slack on the
/// receiving side (one output callback is already in the output latency).
pub const MARGIN_US: i64 = 8_000;

/// The delay to hear a peer at, given how late their packets are
/// (`lateness_us`, arrival minus the time it was played, worst recent) and
/// this machine's output latency.
pub fn playout_delay(mode: JamMode, lateness_us: i64, output_latency_us: i64, bar_us: i64) -> i64 {
    let needed = lateness_us.max(0) + output_latency_us.max(0) + MARGIN_US;
    match mode {
        JamMode::Tight => needed,
        JamMode::Bar => {
            let bar = bar_us.max(1);
            let bars = ((needed + bar - 1) / bar).max(1);
            bars * bar
        }
    }
}

/// Worst lateness over the last few seconds, per peer.
#[derive(Debug, Default, Clone)]
pub struct Lateness {
    /// `(window start µs, worst lateness)` for the current and previous
    /// windows.
    windows: VecDeque<(i64, i64)>,
}

const LATENESS_WINDOW_US: i64 = 2_000_000;

impl Lateness {
    pub fn observe(&mut self, now: i64, lateness: i64) {
        match self.windows.back_mut() {
            Some((start, worst)) if now - *start < LATENESS_WINDOW_US => {
                *worst = (*worst).max(lateness);
            }
            _ => {
                if self.windows.len() == 3 {
                    self.windows.pop_front();
                }
                self.windows.push_back((now, lateness));
            }
        }
    }

    /// Worst lateness over the last 4 to 6 seconds.
    pub fn worst(&self) -> Option<i64> {
        self.windows.iter().map(|w| w.1).max()
    }
}

/// A peer's playout delay, which only moves when it has to: up at once when
/// packets would arrive too late, down only when well over what's needed.
/// Each move is a small jump in what you hear, so they're kept rare.
#[derive(Debug, Default, Clone)]
pub struct Delay {
    current: Option<i64>,
}

/// Tight-mode delay comes down only if it's this much more than needed.
const SHRINK_US: i64 = 15_000;

impl Delay {
    pub fn update(&mut self, target: i64) -> i64 {
        let next = match self.current {
            Some(c) if target <= c && c - target < SHRINK_US => c,
            _ => target,
        };
        self.current = Some(next);
        next
    }

    pub fn get(&self) -> Option<i64> {
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tight_adds_latency_and_margin_bar_rounds_up_to_whole_bars() {
        assert_eq!(
            playout_delay(JamMode::Tight, 12_000, 10_000, 2_000_000),
            30_000
        );
        // 2 s bars: one bar covers it.
        assert_eq!(
            playout_delay(JamMode::Bar, 12_000, 10_000, 2_000_000),
            2_000_000
        );
        // A very fast song with a slow link needs two bars.
        assert_eq!(
            playout_delay(JamMode::Bar, 400_000, 10_000, 300_000),
            600_000
        );
    }

    #[test]
    fn lateness_remembers_recent_spikes_then_forgets_them() {
        let mut l = Lateness::default();
        l.observe(0, 30_000);
        l.observe(500_000, 10_000);
        assert_eq!(l.worst(), Some(30_000));
        l.observe(2_500_000, 10_000);
        l.observe(4_500_000, 10_000);
        assert_eq!(l.worst(), Some(30_000), "kept for a few windows");
        l.observe(6_500_000, 10_000);
        assert_eq!(l.worst(), Some(10_000));
    }

    #[test]
    fn delay_grows_at_once_and_shrinks_only_by_a_lot() {
        let mut d = Delay::default();
        assert_eq!(d.update(30_000), 30_000);
        assert_eq!(d.update(40_000), 40_000);
        assert_eq!(d.update(30_000), 40_000, "10 ms less: keep");
        assert_eq!(d.update(20_000), 20_000);
    }
}
