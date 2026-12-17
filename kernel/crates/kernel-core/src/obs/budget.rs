//! Bounded waits for the panic path.
//!
//! The panic handler waits for other CPUs to park and for a NIC to finish
//! sending the panic datagram. Each wait must end even when something is
//! broken, including the clock. A [`Budget`] ends a wait after a time limit
//! when the clock reads, and after a fixed number of polls when it does not
//! (for example before the TSC is calibrated). A hard poll cap also ends a
//! timed wait, so a clock that reads but never moves cannot hold the wait
//! open.

/// Default hard poll cap of a timed wait (see [`Budget::with_hard_cap`]).
pub const HARD_POLLS: u32 = 1 << 30;

/// A wait limit: `limit_ns` of clock time, or `max_polls` polls without one,
/// and never more than a hard cap of polls in either case.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    start: Option<i128>,
    limit_ns: i128,
    polls: u32,
    max_polls: u32,
    hard_polls: u32,
}

impl Budget {
    /// Start a wait at `start` (the clock reading, `None` if the clock does
    /// not read). The hard poll cap is [`HARD_POLLS`].
    #[must_use]
    pub const fn new(start: Option<i128>, limit_ns: i128, max_polls: u32) -> Self {
        Self {
            start,
            limit_ns,
            polls: 0,
            max_polls,
            hard_polls: HARD_POLLS,
        }
    }

    /// Set the hard poll cap: after `hard_polls` polls the wait ends even
    /// when the clock reads and says time remains.
    #[must_use]
    pub const fn with_hard_cap(mut self, hard_polls: u32) -> Self {
        self.hard_polls = hard_polls;
        self
    }

    /// Count one poll and say whether the wait may go on.
    ///
    /// With both a start and a current clock reading the time limit decides;
    /// otherwise the poll count does. Past the hard cap the wait always ends.
    pub fn more(&mut self, now: Option<i128>) -> bool {
        self.polls = self.polls.saturating_add(1);
        if self.polls > self.hard_polls {
            return false;
        }
        match (self.start, now) {
            (Some(start), Some(now)) => now.saturating_sub(start) < self.limit_ns,
            _ => self.polls <= self.max_polls,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_limit_decides_when_clock_reads() {
        let mut budget = Budget::new(Some(1_000), 50, 2);
        assert!(budget.more(Some(1_000)));
        assert!(budget.more(Some(1_049)));
        // The poll count does not end a timed wait.
        assert!(budget.more(Some(1_049)));
        assert!(!budget.more(Some(1_050)));
        assert!(!budget.more(Some(9_999)));
    }

    #[test]
    fn poll_count_decides_without_clock() {
        let mut budget = Budget::new(None, 50, 3);
        assert!(budget.more(Some(0)));
        assert!(budget.more(None));
        assert!(budget.more(None));
        assert!(!budget.more(None));
        assert!(!budget.more(Some(0)));
    }

    #[test]
    fn lost_clock_falls_back_to_poll_count() {
        let mut budget = Budget::new(Some(0), 1_000_000, 2);
        assert!(budget.more(None));
        assert!(budget.more(None));
        assert!(!budget.more(None));
    }

    #[test]
    fn zero_polls_never_waits_without_clock() {
        let mut budget = Budget::new(None, 50, 0);
        assert!(!budget.more(None));
    }

    #[test]
    fn clock_going_backwards_counts_as_no_time() {
        let mut budget = Budget::new(Some(100), 50, 1);
        // A backwards step reads as no elapsed time; the timed rule holds.
        assert!(budget.more(Some(10)));
        assert!(!budget.more(Some(150)));
    }

    #[test]
    fn hard_cap_ends_a_wait_on_a_stuck_clock() {
        let mut budget = Budget::new(Some(0), 1_000, 1).with_hard_cap(3);
        // The clock reads but never moves: only the hard cap ends the wait.
        assert!(budget.more(Some(0)));
        assert!(budget.more(Some(0)));
        assert!(budget.more(Some(0)));
        assert!(!budget.more(Some(0)));
        assert!(!budget.more(Some(0)));
    }

    #[test]
    fn default_hard_cap_is_large() {
        let mut budget = Budget::new(Some(0), 1_000, 0);
        assert_eq!(budget.hard_polls, HARD_POLLS);
        assert!(budget.more(Some(0)));
    }
}
