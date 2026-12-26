//! Chess clock with per-side time/increment and lag-compensation helpers.

use std::time::Instant;

use serde::{Deserialize, Serialize};

use super::Side;

/// Wire representation of the clock state.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub struct ClockSnap {
    pub white_ms: i64,
    pub black_ms: i64,
    pub running: Option<Side>,
}

#[derive(Clone, Debug)]
pub struct Clock {
    pub enabled: bool,
    remaining: [i64; 2],
    increment: [i64; 2],
    running: Option<Side>,
    turn_started: Option<Instant>,
}

/// The most lag (ms) the host will forgive per move.
pub const MAX_LAG_COMP_MS: i64 = 1000;

/// Decide how much time to charge for a remote player's move.
///
/// `reported` is the think time the mover measured locally, and `observed` is the time
/// the authority saw between starting the mover's clock and receiving the move.
/// We trust the report, but it can't exceed what we saw, and it can't undercut what we saw
/// by more than the lag allowance (`min(rtt, MAX_LAG_COMP_MS)`).
pub fn charge_for_remote_move(reported_ms: i64, observed_ms: i64, rtt_ms: i64) -> i64 {
    let comp = rtt_ms.clamp(0, MAX_LAG_COMP_MS);
    let lo = (observed_ms - comp).max(0);
    let hi = observed_ms.max(lo);
    reported_ms.clamp(lo, hi)
}

impl Clock {
    pub fn new(enabled: bool, white: (u32, u32), black: (u32, u32)) -> Self {
        Clock {
            enabled,
            remaining: [white.0 as i64 * 1000, black.0 as i64 * 1000],
            increment: [white.1 as i64 * 1000, black.1 as i64 * 1000],
            running: None,
            turn_started: None,
        }
    }

    pub fn running(&self) -> Option<Side> {
        self.running
    }

    /// Milliseconds elapsed since the running side's clock started (0 if stopped).
    pub fn elapsed_ms(&self) -> i64 {
        self.turn_started
            .map(|t| t.elapsed().as_millis() as i64)
            .unwrap_or(0)
    }

    /// Remaining time for `side` right now, counting down if it's running.
    pub fn remaining_now(&self, side: Side) -> i64 {
        let base = self.remaining[side.idx()];
        if self.running == Some(side) {
            base - self.elapsed_ms()
        } else {
            base
        }
    }

    /// Stored remaining time (as of the last move).
    pub fn remaining_at_turn_start(&self, side: Side) -> i64 {
        self.remaining[side.idx()]
    }

    /// Record that `mover` has moved, charging `charged_ms` (ignored if the clock is not
    /// running yet, i.e. White's first move) and starting the opponent's clock.
    pub fn on_move(&mut self, mover: Side, charged_ms: i64) {
        if self.running == Some(mover) {
            let i = mover.idx();
            self.remaining[i] = self.remaining[i] - charged_ms + self.increment[i];
        }
        self.running = Some(mover.other());
        self.turn_started = Some(Instant::now());
    }

    pub fn stop(&mut self) {
        if let Some(side) = self.running {
            self.remaining[side.idx()] = self.remaining_now(side).max(0);
        }
        self.running = None;
        self.turn_started = None;
    }

    pub fn snap(&self) -> ClockSnap {
        ClockSnap {
            white_ms: self.remaining_now(Side::White),
            black_ms: self.remaining_now(Side::Black),
            running: self.running,
        }
    }

    /// Adopt the authority's clock values; the running side's clock restarts from now.
    pub fn apply_snap(&mut self, snap: ClockSnap) {
        self.remaining = [snap.white_ms, snap.black_ms];
        self.running = snap.running;
        self.turn_started = snap.running.map(|_| Instant::now());
    }
}

/// Format milliseconds as a clock string (m:ss, or s.t under 10 s).
pub fn format_ms(ms: i64) -> String {
    let ms = ms.max(0);
    if ms < 10_000 {
        format!("{}.{}", ms / 1000, (ms % 1000) / 100)
    } else {
        let secs = ms / 1000;
        if secs >= 3600 {
            format!("{}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
        } else {
            format!("{}:{:02}", secs / 60, secs % 60)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lag_compensation_clamps() {
        // Honest report under 150 ms RTT: accepted.
        assert_eq!(charge_for_remote_move(2000, 2150, 150), 2000);
        // Claims less than observed minus the lag allowance: clamped up.
        assert_eq!(charge_for_remote_move(500, 2150, 150), 2000);
        // Claims more than observed (clock skew): clamped down.
        assert_eq!(charge_for_remote_move(3000, 2150, 150), 2150);
        // Enormous RTT is capped at MAX_LAG_COMP_MS.
        assert_eq!(charge_for_remote_move(0, 5000, 10_000), 4000);
        // Never negative.
        assert_eq!(charge_for_remote_move(0, 50, 150), 0);
    }

    #[test]
    fn first_move_is_free_and_increment_applies() {
        let mut c = Clock::new(true, (60, 2), (60, 2));
        c.on_move(Side::White, 5000);
        assert_eq!(c.remaining_at_turn_start(Side::White), 60_000);
        assert_eq!(c.running(), Some(Side::Black));
        c.on_move(Side::Black, 5000);
        assert_eq!(c.remaining_at_turn_start(Side::Black), 57_000);
        assert_eq!(c.running(), Some(Side::White));
    }

    #[test]
    fn format() {
        assert_eq!(format_ms(300_000), "5:00");
        assert_eq!(format_ms(9_950), "9.9");
        assert_eq!(format_ms(-5), "0.0");
        assert_eq!(format_ms(3_723_000), "1:02:03");
    }
}
