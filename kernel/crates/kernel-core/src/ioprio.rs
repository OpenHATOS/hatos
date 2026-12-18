//! `ioprio_get(2)` values (contract K28, syscall 252 on x86-64).
//!
//! HATOS has no `ioprio_set` and keeps no I/O priority per task. Linux reports the default
//! priority for a process whose priority was never set: class none, level 0, which is the value
//! 0. A process group or a user has no stored priority either, so the default for those is the
//! best-effort class at the normal level, `IOPRIO_PRIO_VALUE(IOPRIO_CLASS_BE, IOPRIO_NORM)`.
//! The value is the one Linux gives for a group or user whose processes all keep the default.

use crate::abi::errno;

/// `IOPRIO_WHO_PROCESS`: a process or thread, by pid (0 is the caller).
pub const IOPRIO_WHO_PROCESS: i32 = 1;
/// `IOPRIO_WHO_PGRP`: a process group, by id (0 is the caller's group).
pub const IOPRIO_WHO_PGRP: i32 = 2;
/// `IOPRIO_WHO_USER`: the processes of a user, by uid (0 is the caller's uid).
pub const IOPRIO_WHO_USER: i32 = 3;

/// `IOPRIO_PRIO_VALUE(IOPRIO_CLASS_BE, IOPRIO_NORM)`: class 2 shifted by 13, level 4.
pub const BEST_EFFORT_NORMAL: i64 = (2 << 13) | 4;

/// The priority that `ioprio_get` reports for a `which` whose target has no stored priority.
/// `which` is validated here. Whether the target exists is the caller's check, because it needs
/// the process table.
///
/// # Errors
///
/// `EINVAL` for any `which` other than the three `IOPRIO_WHO_*` values.
pub fn default_for(which: i32) -> Result<i64, i64> {
    match which {
        IOPRIO_WHO_PROCESS => Ok(0),
        IOPRIO_WHO_PGRP | IOPRIO_WHO_USER => Ok(BEST_EFFORT_NORMAL),
        _ => Err(-errno::EINVAL),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_without_a_priority_reports_class_none_level_zero() {
        assert_eq!(default_for(IOPRIO_WHO_PROCESS), Ok(0));
    }

    #[test]
    fn a_group_or_user_reports_best_effort_at_the_normal_level() {
        // The value the Linux host reports for a process group whose processes keep the default.
        assert_eq!(BEST_EFFORT_NORMAL, 16388);
        assert_eq!(default_for(IOPRIO_WHO_PGRP), Ok(16388));
        assert_eq!(default_for(IOPRIO_WHO_USER), Ok(16388));
    }

    #[test]
    fn any_other_which_is_einval() {
        for which in [0, 4, 9, -1, i32::MIN] {
            assert_eq!(default_for(which), Err(-errno::EINVAL), "which {which}");
        }
    }
}
