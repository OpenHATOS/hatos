//! The `prctl(PR_SET_PTRACER)` pid rule (contract K28).
//!
//! HATOS has no ptrace, so the exception a process names is recorded nowhere. What the call
//! checks is the pid, with the rule Linux applies when Yama is enabled, which is the default on
//! the distributions Firefox runs on: 0 clears the exception, `PR_SET_PTRACER_ANY` (-1) allows
//! any process, a live pid is accepted, and a pid that does not exist is `EINVAL`.

use crate::abi::errno;

/// `PR_SET_PTRACER`, the `prctl` option (0x59616d61, "Yama").
pub const PR_SET_PTRACER: u64 = 0x5961_6d61;
/// `PR_SET_PTRACER_ANY`: any process may trace the caller.
pub const PR_SET_PTRACER_ANY: i32 = -1;

/// Checks the pid of `PR_SET_PTRACER`. `is_live` says whether a process with that pid exists.
///
/// # Errors
///
/// `EINVAL` for a pid that is negative (other than -1) or that no live process has.
pub fn check(pid: i32, is_live: impl FnOnce(i32) -> bool) -> Result<(), i64> {
    match pid {
        0 | PR_SET_PTRACER_ANY => Ok(()),
        pid if pid > 0 && is_live(pid) => Ok(()),
        _ => Err(-errno::EINVAL),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_and_any_are_accepted_without_a_lookup() {
        assert_eq!(check(0, |_| panic!("no lookup for 0")), Ok(()));
        assert_eq!(
            check(PR_SET_PTRACER_ANY, |_| panic!("no lookup for -1")),
            Ok(())
        );
    }

    #[test]
    fn a_live_pid_is_accepted_and_a_missing_one_is_einval() {
        assert_eq!(check(42, |pid| pid == 42), Ok(()));
        assert_eq!(check(999_999, |_| false), Err(-errno::EINVAL));
    }

    #[test]
    fn other_negative_pids_are_einval() {
        assert_eq!(check(-2, |_| true), Err(-errno::EINVAL));
        assert_eq!(check(i32::MIN, |_| true), Err(-errno::EINVAL));
    }

    #[test]
    fn the_option_is_the_yama_value() {
        assert_eq!(PR_SET_PTRACER, 1_499_557_217);
    }
}
