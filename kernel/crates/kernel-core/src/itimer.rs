//! `ITIMER_REAL`, the real-time interval timer of one process, behind `setitimer`, `getitimer`
//! and `alarm` (contract K29).
//!
//! The state machine is pure. The caller supplies the monotonic clock in nanoseconds and owns
//! the signal. A timer is either disarmed or has a deadline; a periodic timer also has an
//! interval. The caller asks [`RealItimer::is_due`] whether `SIGALRM` is pending, and calls
//! [`RealItimer::expire`] when it delivers the signal (or discards it, when it is ignored).
//! `expire` moves a periodic timer to the next point on its original grid after the given time,
//! so a late delivery does not move the period, and the periods that were missed are not replayed.

use crate::abi::ITimerVal;
use crate::timer::{ns_to_timeval, timeval_to_ns};

/// Nanoseconds in one second.
pub const NS_PER_SEC: u64 = 1_000_000_000;

/// The `ITIMER_REAL` of one process.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RealItimer {
    /// Monotonic time of the next expiry, or `None` while the timer is disarmed.
    deadline_ns: Option<u64>,
    /// Time between expiries, or zero for a one-shot timer.
    interval_ns: u64,
}

impl RealItimer {
    /// A timer that is not armed. It is also the state of a new process and of an exec'd one.
    pub const DISARMED: Self = Self {
        deadline_ns: None,
        interval_ns: 0,
    };

    /// The next expiry at or after `now_ns`: the stored deadline while it has not passed. Once
    /// it has, a periodic timer's next point on its grid after `now_ns`, and a one-shot timer
    /// has none.
    const fn next_expiry(&self, now_ns: u64) -> Option<u64> {
        let Some(deadline) = self.deadline_ns else {
            return None;
        };
        if deadline > now_ns {
            return Some(deadline);
        }
        if self.interval_ns == 0 {
            return None;
        }
        let periods = (now_ns - deadline) / self.interval_ns + 1;
        Some(deadline.saturating_add(periods.saturating_mul(self.interval_ns)))
    }

    /// The value at `now_ns`: the time left to the next expiry, and the interval.
    ///
    /// A periodic timer whose expiry has passed but is not yet delivered reports the next point
    /// on its grid, as the kernel would have re-armed it at the expiry.
    #[must_use]
    pub fn get(&self, now_ns: u64) -> ITimerVal {
        let remaining = self
            .next_expiry(now_ns)
            .map_or(0, |next| next.saturating_sub(now_ns));
        ITimerVal {
            it_interval: ns_to_timeval(self.interval_ns),
            it_value: ns_to_timeval(remaining),
        }
    }

    /// `setitimer`: arms the timer to expire `new.it_value` after `now_ns`, with period
    /// `new.it_interval`, or disarms it when `it_value` is zero. Returns the previous value.
    ///
    /// # Errors
    /// Returns `-EINVAL` when either `Timeval` is negative or has `tv_usec` outside
    /// `0..1_000_000`. The timer is unchanged in that case.
    pub fn set(&mut self, now_ns: u64, new: ITimerVal) -> Result<ITimerVal, i64> {
        let value_ns = timeval_to_ns(new.it_value)?;
        let interval_ns = timeval_to_ns(new.it_interval)?;
        let previous = self.get(now_ns);
        *self = if value_ns == 0 {
            Self::DISARMED
        } else {
            Self {
                deadline_ns: Some(now_ns.saturating_add(value_ns)),
                interval_ns,
            }
        };
        Ok(previous)
    }

    /// `alarm(seconds)`: arms a one-shot timer for `seconds` (zero disarms it). Returns the
    /// previous time left, in whole seconds rounded up, as Linux does: the remaining time is
    /// first cut to microseconds, and a non-zero microsecond part then adds one second.
    pub fn alarm(&mut self, now_ns: u64, seconds: u32) -> u64 {
        let previous = self.get(now_ns).it_value;
        let whole = previous.tv_sec.cast_unsigned() + u64::from(previous.tv_usec != 0);
        *self = if seconds == 0 {
            Self::DISARMED
        } else {
            Self {
                deadline_ns: Some(
                    now_ns.saturating_add(u64::from(seconds).saturating_mul(NS_PER_SEC)),
                ),
                interval_ns: 0,
            }
        };
        whole
    }

    /// Whether the timer has expired by `now_ns` and its signal has not been delivered yet.
    #[must_use]
    pub const fn is_due(&self, now_ns: u64) -> bool {
        match self.deadline_ns {
            Some(deadline) => deadline <= now_ns,
            None => false,
        }
    }

    /// Records that the expiry was taken (the signal was delivered or discarded) at `now_ns`.
    /// A one-shot timer disarms. A periodic timer moves to the first point on its grid after
    /// `now_ns`. Before the deadline this does nothing.
    pub const fn expire(&mut self, now_ns: u64) {
        self.deadline_ns = self.next_expiry(now_ns);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::{Timeval, errno};

    const S: u64 = NS_PER_SEC;
    const ZERO: Timeval = Timeval {
        tv_sec: 0,
        tv_usec: 0,
    };

    fn tv(sec: i64, usec: i64) -> Timeval {
        Timeval {
            tv_sec: sec,
            tv_usec: usec,
        }
    }

    /// An `ITimerVal` written in the order `setitimer` takes its arguments: value, then interval.
    fn itv(value: Timeval, interval: Timeval) -> ITimerVal {
        ITimerVal {
            it_interval: interval,
            it_value: value,
        }
    }

    #[test]
    fn disarmed_timer_reads_zero() {
        assert_eq!(RealItimer::DISARMED.get(5 * S), itv(ZERO, ZERO));
        assert!(!RealItimer::DISARMED.is_due(u64::MAX));
    }

    #[test]
    fn arm_reports_time_left_and_interval() {
        let mut timer = RealItimer::DISARMED;
        let old = timer.set(S, itv(tv(2, 500_000), tv(0, 500_000))).unwrap();
        assert_eq!(old, itv(ZERO, ZERO));
        // Armed at 1 s for 2.5 s, so at 1 s it reads 2.5 s; the interval is 0.5 s.
        assert_eq!(timer.get(S), itv(tv(2, 500_000), tv(0, 500_000)));
        assert_eq!(timer.get(2 * S), itv(tv(1, 500_000), tv(0, 500_000)));
    }

    #[test]
    fn rearm_returns_the_old_value_and_restarts_the_count() {
        let mut timer = RealItimer::DISARMED;
        timer.set(0, itv(tv(3, 0), ZERO)).unwrap();
        // At 1 s, 2 s are left; the new 5 s counts from 1 s.
        let old = timer.set(S, itv(tv(5, 0), ZERO)).unwrap();
        assert_eq!(old, itv(tv(2, 0), ZERO));
        assert_eq!(timer.get(S), itv(tv(5, 0), ZERO));
        assert!(!timer.is_due(5 * S));
        assert!(timer.is_due(6 * S));
    }

    #[test]
    fn zero_value_disarms_returns_old_and_drops_the_interval() {
        let mut timer = RealItimer::DISARMED;
        timer.set(0, itv(tv(2, 0), tv(1, 0))).unwrap();
        let old = timer.set(S, itv(ZERO, tv(9, 0))).unwrap();
        assert_eq!(old, itv(tv(1, 0), tv(1, 0)));
        assert_eq!(timer.get(S), itv(ZERO, ZERO));
        assert!(!timer.is_due(100 * S));
    }

    #[test]
    fn invalid_timeval_is_einval_and_leaves_the_timer_unchanged() {
        let mut timer = RealItimer::DISARMED;
        timer.set(0, itv(tv(2, 0), ZERO)).unwrap();
        let before = timer;
        let bad = [
            itv(tv(1, 1_000_000), ZERO),
            itv(tv(-1, 0), ZERO),
            itv(tv(1, -1), ZERO),
            itv(tv(1, 0), tv(0, 1_000_000)),
            itv(tv(1, 0), tv(-1, 0)),
        ];
        for value in bad {
            assert_eq!(timer.set(0, value), Err(-errno::EINVAL));
            assert_eq!(timer, before);
        }
    }

    #[test]
    fn is_due_from_the_deadline_on() {
        let mut timer = RealItimer::DISARMED;
        timer.set(0, itv(tv(1, 0), ZERO)).unwrap();
        assert!(!timer.is_due(S - 1));
        assert!(timer.is_due(S));
        assert!(timer.is_due(2 * S));
    }

    #[test]
    fn one_shot_expiry_disarms() {
        let mut timer = RealItimer::DISARMED;
        timer.set(0, itv(tv(1, 0), ZERO)).unwrap();
        timer.expire(S);
        assert!(!timer.is_due(2 * S));
        assert_eq!(timer.get(S), itv(ZERO, ZERO));
    }

    #[test]
    fn periodic_expiry_reloads_the_interval() {
        let mut timer = RealItimer::DISARMED;
        timer.set(0, itv(tv(1, 0), tv(1, 0))).unwrap();
        timer.expire(S);
        assert_eq!(timer.get(S), itv(tv(1, 0), tv(1, 0)));
        assert!(!timer.is_due(2 * S - 1));
        assert!(timer.is_due(2 * S));
    }

    #[test]
    fn expiry_after_missed_periods_catches_up_to_the_grid() {
        let mut timer = RealItimer::DISARMED;
        timer.set(0, itv(tv(1, 0), tv(1, 0))).unwrap();
        // The periods at 1 s, 2 s and 3 s were missed; the next one is at 4 s.
        timer.expire(3 * S + S / 2);
        assert_eq!(timer.get(3 * S + S / 2), itv(tv(0, 500_000), tv(1, 0)));
        assert!(!timer.is_due(4 * S - 1));
        assert!(timer.is_due(4 * S));
    }

    #[test]
    fn expiry_exactly_on_a_period_moves_to_the_next_one() {
        let mut timer = RealItimer::DISARMED;
        timer.set(0, itv(tv(1, 0), tv(1, 0))).unwrap();
        timer.expire(3 * S);
        assert_eq!(timer.get(3 * S), itv(tv(1, 0), tv(1, 0)));
        assert!(!timer.is_due(4 * S - 1));
        assert!(timer.is_due(4 * S));
    }

    #[test]
    fn a_pending_expiry_reads_the_next_point_on_the_grid() {
        let mut timer = RealItimer::DISARMED;
        timer.set(0, itv(tv(1, 0), tv(1, 0))).unwrap();
        // The expiry at 1 s has not been delivered by 2.25 s, so it is still due, and the value
        // read is the time to the next grid point, 3 s.
        assert_eq!(timer.get(2 * S + S / 4), itv(tv(0, 750_000), tv(1, 0)));
        assert!(timer.is_due(2 * S + S / 4));
    }

    #[test]
    fn expire_before_the_deadline_changes_nothing() {
        let mut timer = RealItimer::DISARMED;
        timer.set(0, itv(tv(2, 0), tv(1, 0))).unwrap();
        timer.expire(S);
        assert_eq!(timer.get(0), itv(tv(2, 0), tv(1, 0)));
        assert!(timer.is_due(2 * S));
    }

    #[test]
    fn alarm_returns_the_previous_whole_seconds_rounded_up() {
        let mut timer = RealItimer::DISARMED;
        assert_eq!(timer.alarm(0, 10), 0);
        assert_eq!(timer.alarm(0, 0), 10);
        assert_eq!(timer.alarm(0, 0), 0);
    }

    #[test]
    fn alarm_rounds_a_fraction_of_a_second_up() {
        let mut timer = RealItimer::DISARMED;
        timer.alarm(0, 10);
        // 9.6 s are left, which is 10 whole seconds.
        assert_eq!(timer.alarm(400_000_000, 0), 10);
    }

    #[test]
    fn alarm_rounds_up_only_for_a_microsecond_part() {
        let mut timer = RealItimer::DISARMED;
        timer.alarm(0, 2);
        // 1.000001 s are left: one microsecond over a second, so the value is 2.
        assert_eq!(timer.alarm(999_999_000, 0), 2);
    }

    #[test]
    fn alarm_cuts_the_remaining_time_to_microseconds_before_rounding() {
        let mut timer = RealItimer::DISARMED;
        timer.alarm(0, 3);
        // 100 ns are left. They are below one microsecond, so the value is 0, as on Linux.
        assert_eq!(timer.alarm(3 * S - 100, 0), 0);
    }

    #[test]
    fn alarm_after_the_deadline_reports_zero() {
        let mut timer = RealItimer::DISARMED;
        timer.alarm(0, 1);
        assert_eq!(timer.alarm(5 * S, 0), 0);
    }

    #[test]
    fn alarm_is_one_shot_and_clears_the_interval() {
        let mut timer = RealItimer::DISARMED;
        timer.set(0, itv(tv(1, 0), tv(1, 0))).unwrap();
        timer.alarm(0, 5);
        assert_eq!(timer.get(0), itv(tv(5, 0), ZERO));
        timer.expire(5 * S);
        assert!(!timer.is_due(6 * S));
    }

    #[test]
    fn alarm_takes_the_full_32_bit_range() {
        let mut timer = RealItimer::DISARMED;
        assert_eq!(timer.alarm(0, u32::MAX), 0);
        assert_eq!(timer.get(0), itv(tv(4_294_967_295, 0), ZERO));
    }

    #[test]
    fn huge_values_saturate_without_a_panic() {
        let mut timer = RealItimer::DISARMED;
        let far = tv(i64::MAX, 999_999);
        assert!(timer.set(0, itv(far, ZERO)).is_ok());
        assert!(!timer.is_due(u64::MAX - 1));
        assert!(timer.is_due(u64::MAX));
    }

    #[test]
    fn a_tiny_period_expired_late_does_not_overflow() {
        let mut timer = RealItimer::DISARMED;
        timer.set(0, itv(tv(0, 1), tv(0, 1))).unwrap();
        timer.expire(u64::MAX - 1);
        assert!(!timer.is_due(u64::MAX - 2));
    }
}
