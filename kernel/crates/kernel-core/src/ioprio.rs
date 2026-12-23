//! `ioprio_set(2)` and `ioprio_get(2)` rules (contract K28, syscalls 251 and 252 on x86-64).
//!
//! Each task stores a raw 16-bit I/O priority (`0` when never set). `ioprio_get` with
//! `IOPRIO_WHO_PROCESS` returns that raw stored value, so userspace can distinguish an unset
//! priority (`IOPRIO_CLASS_NONE`, level 0) from an explicit one. `IOPRIO_WHO_PGRP` and
//! `IOPRIO_WHO_USER` compute each member's effective priority (mapping `IOPRIO_CLASS_NONE` to
//! best-effort `(nice + 20) / 5`) and return the highest priority (lowest numeric value) among
//! matching live tasks, matching Linux's `block/ioprio.c`.

use crate::abi::errno;

/// `IOPRIO_WHO_PROCESS`: a process or thread, by pid (0 is the caller).
pub const IOPRIO_WHO_PROCESS: i32 = 1;
/// `IOPRIO_WHO_PGRP`: a process group, by id (0 is the caller's group).
pub const IOPRIO_WHO_PGRP: i32 = 2;
/// `IOPRIO_WHO_USER`: the processes of a user, by uid (0 is the caller's uid).
pub const IOPRIO_WHO_USER: i32 = 3;

/// Bit shift for the 3-bit scheduling class inside a 16-bit I/O priority value.
pub const IOPRIO_CLASS_SHIFT: u16 = 13;
/// Mask for the 3-bit scheduling class after shifting right by [`IOPRIO_CLASS_SHIFT`].
pub const IOPRIO_CLASS_MASK: u16 = 0x7;
/// Mask for the 3-bit scheduling level (`0` highest .. `7` lowest).
pub const IOPRIO_LEVEL_MASK: u16 = 0x7;

/// Scheduling class: none (unset / derive from CPU nice).
pub const IOPRIO_CLASS_NONE: u16 = 0;
/// Scheduling class: real-time (requires `CAP_SYS_ADMIN` or `CAP_SYS_NICE`).
pub const IOPRIO_CLASS_RT: u16 = 1;
/// Scheduling class: best-effort.
pub const IOPRIO_CLASS_BE: u16 = 2;
/// Scheduling class: idle.
pub const IOPRIO_CLASS_IDLE: u16 = 3;

/// Default stored I/O priority for a task whose priority was never set (`IOPRIO_CLASS_NONE`, 0).
pub const IOPRIO_DEFAULT: u16 = 0;

/// `IOPRIO_PRIO_VALUE(IOPRIO_CLASS_BE, IOPRIO_NORM)`: class 2 shifted by 13, level 4.
pub const BEST_EFFORT_NORMAL: i64 = ((IOPRIO_CLASS_BE as i64) << IOPRIO_CLASS_SHIFT) | 4;

/// Encodes `(class, level)` into a Linux 16-bit I/O priority value with no hint bits.
#[must_use]
pub const fn prio_value(class: u16, level: u16) -> u16 {
    ((class & IOPRIO_CLASS_MASK) << IOPRIO_CLASS_SHIFT) | (level & IOPRIO_LEVEL_MASK)
}

/// Extracts the 3-bit I/O scheduling class from a 16-bit priority value.
#[must_use]
pub const fn prio_class(ioprio: u16) -> u16 {
    (ioprio >> IOPRIO_CLASS_SHIFT) & IOPRIO_CLASS_MASK
}

/// Extracts the 3-bit I/O scheduling level (`0..=7`) from a 16-bit priority value.
#[must_use]
pub const fn prio_level(ioprio: u16) -> u16 {
    ioprio & IOPRIO_LEVEL_MASK
}

/// Validates the `which` argument of `ioprio_get` and `ioprio_set`.
///
/// # Errors
///
/// Returns `-EINVAL` for any `which` other than the three `IOPRIO_WHO_*` values.
pub const fn which_valid(which: i32) -> Result<(), i64> {
    match which {
        IOPRIO_WHO_PROCESS | IOPRIO_WHO_PGRP | IOPRIO_WHO_USER => Ok(()),
        _ => Err(-errno::EINVAL),
    }
}

/// The priority that `ioprio_get` reports for a `which` whose target has no stored priority and
/// nice value 0.
///
/// # Errors
///
/// `EINVAL` for any `which` other than the three `IOPRIO_WHO_*` values.
pub fn default_for(which: i32) -> Result<i64, i64> {
    which_valid(which)?;
    match which {
        IOPRIO_WHO_PROCESS => Ok(i64::from(IOPRIO_DEFAULT)),
        IOPRIO_WHO_PGRP | IOPRIO_WHO_USER => Ok(BEST_EFFORT_NORMAL),
        _ => Err(-errno::EINVAL),
    }
}

/// Validates an `ioprio` value passed to `ioprio_set`, matching Linux's `ioprio_check_cap`.
///
/// `can_set_rt` must be `true` when the caller holds `CAP_SYS_ADMIN` or `CAP_SYS_NICE`.
///
/// # Errors
///
/// - `-EINVAL` for negative values, values outside `u16`, unknown classes (`>= 4`), or
///   `IOPRIO_CLASS_NONE` with a non-zero level.
/// - `-EPERM` for `IOPRIO_CLASS_RT` when `!can_set_rt`.
pub fn validate_ioprio(ioprio: i32, can_set_rt: bool) -> Result<u16, i64> {
    let raw = u16::try_from(ioprio).map_err(|_| -errno::EINVAL)?;
    match prio_class(raw) {
        IOPRIO_CLASS_RT => {
            if !can_set_rt {
                return Err(-errno::EPERM);
            }
            Ok(raw)
        }
        IOPRIO_CLASS_BE | IOPRIO_CLASS_IDLE => Ok(raw),
        IOPRIO_CLASS_NONE => {
            if prio_level(raw) != 0 {
                return Err(-errno::EINVAL);
            }
            Ok(raw)
        }
        _ => Err(-errno::EINVAL),
    }
}

/// Checks whether a caller may change the I/O priority of a target task, matching Linux's
/// `set_task_ioprio` UID rule (`capable(CAP_SYS_NICE)`) and `cap_safe_nice` permitted-capability
/// subset rule (`ns_capable(target_user_ns, CAP_SYS_NICE)`).
#[must_use]
pub const fn may_set_target(
    caller_real_uid: u32,
    caller_effective_uid: u32,
    caller_permitted: u64,
    target_uid: u32,
    target_permitted: u64,
    has_global_cap_sys_nice: bool,
    has_target_ns_cap_sys_nice: bool,
) -> bool {
    let uid_ok = has_global_cap_sys_nice
        || target_uid == caller_effective_uid
        || target_uid == caller_real_uid;
    let caps_ok = has_global_cap_sys_nice
        || has_target_ns_cap_sys_nice
        || (target_permitted & !caller_permitted) == 0;
    uid_ok && caps_ok
}

/// Computes the effective I/O priority of a task for `IOPRIO_WHO_PGRP` and `IOPRIO_WHO_USER`
/// aggregation, matching Linux's `__get_task_ioprio`.
///
/// An unset priority (`IOPRIO_CLASS_NONE`) resolves to best-effort level `(nice + 20) / 5`
/// (`nice` clamped to `-20..=19`, giving level `4` at nice `0`).
#[must_use]
pub const fn effective_ioprio(stored: u16, nice: i32) -> u16 {
    if prio_class(stored) == IOPRIO_CLASS_NONE {
        let clamped = if nice < -20 {
            -20
        } else if nice > 19 {
            19
        } else {
            nice
        };
        // `clamped` is in `-20..=19`, so `(clamped + 20) / 5` is in `0..=7`.
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let level = ((clamped + 20) / 5) as u16;
        prio_value(IOPRIO_CLASS_BE, level)
    } else {
        stored
    }
}

/// Returns the higher-priority (numerically smaller) of two effective I/O priorities, matching
/// Linux's `ioprio_best`.
#[must_use]
pub const fn best_ioprio(a: u16, b: u16) -> u16 {
    if a < b { a } else { b }
}

/// Aggregates effective I/O priorities across a set of `(stored_ioprio, nice)` tasks for
/// `IOPRIO_WHO_PGRP` or `IOPRIO_WHO_USER`.
///
/// # Errors
///
/// Returns `-ESRCH` when `tasks` yields no items.
pub fn aggregate_ioprio(tasks: impl IntoIterator<Item = (u16, i32)>) -> Result<i64, i64> {
    let mut best: Option<u16> = None;
    for (stored, nice) in tasks {
        let effective = effective_ioprio(stored, nice);
        best = Some(match best {
            Some(current) => best_ioprio(current, effective),
            None => effective,
        });
    }
    best.map(i64::from).ok_or(-errno::ESRCH)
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
            assert_eq!(which_valid(which), Err(-errno::EINVAL), "which {which}");
        }
    }

    #[test]
    fn validate_ioprio_checks_classes_levels_bounds_and_rt_privilege() {
        assert_eq!(validate_ioprio(0, false), Ok(0));
        assert_eq!(
            validate_ioprio(i32::from(prio_value(IOPRIO_CLASS_BE, 0)), false),
            Ok(prio_value(IOPRIO_CLASS_BE, 0))
        );
        assert_eq!(
            validate_ioprio(i32::from(prio_value(IOPRIO_CLASS_BE, 7)), false),
            Ok(prio_value(IOPRIO_CLASS_BE, 7))
        );
        assert_eq!(
            validate_ioprio(i32::from(prio_value(IOPRIO_CLASS_IDLE, 0)), false),
            Ok(prio_value(IOPRIO_CLASS_IDLE, 0))
        );
        // RT requires CAP_SYS_ADMIN or CAP_SYS_NICE.
        let rt3 = i32::from(prio_value(IOPRIO_CLASS_RT, 3));
        assert_eq!(validate_ioprio(rt3, false), Err(-errno::EPERM));
        assert_eq!(
            validate_ioprio(rt3, true),
            Ok(prio_value(IOPRIO_CLASS_RT, 3))
        );
        // CLASS_NONE with non-zero level is EINVAL.
        assert_eq!(validate_ioprio(1, true), Err(-errno::EINVAL));
        assert_eq!(validate_ioprio(7, true), Err(-errno::EINVAL));
        // Unknown classes and out-of-range values are EINVAL.
        for bad in [
            i32::from(prio_value(4, 0)),
            i32::from(prio_value(5, 0)),
            i32::from(prio_value(6, 0)),
            i32::from(prio_value(7, 0)),
            -1,
            i32::MIN,
            1 << 16,
        ] {
            assert_eq!(validate_ioprio(bad, true), Err(-errno::EINVAL), "bad {bad}");
        }
    }

    #[test]
    fn may_set_target_enforces_uid_and_permitted_capability_subset() {
        assert!(may_set_target(1000, 1000, 0, 1000, 0, false, false));
        assert!(may_set_target(1000, 2000, 0, 1000, 0, false, false));
        assert!(may_set_target(2000, 1000, 0, 1000, 0, false, false));
        assert!(!may_set_target(1000, 1000, 0, 1001, 0, false, false));
        // Namespace-only CAP_SYS_NICE satisfies cap_safe_nice for same UID, not cross-UID.
        assert!(!may_set_target(1000, 1000, 0, 1001, 0, false, true));
        assert!(may_set_target(1000, 1000, 0, 1000, 1 << 5, false, true));
        assert!(!may_set_target(1000, 1000, 0, 1000, 1 << 5, false, false));
        assert!(may_set_target(
            1000,
            1000,
            1 << 5,
            1000,
            1 << 5,
            false,
            false
        ));
        assert!(may_set_target(1000, 1000, 0, 0, u64::MAX, true, true));
    }

    #[test]
    fn effective_ioprio_maps_unset_from_nice_and_preserves_explicit() {
        assert_eq!(
            effective_ioprio(IOPRIO_DEFAULT, -20),
            prio_value(IOPRIO_CLASS_BE, 0)
        );
        assert_eq!(
            effective_ioprio(IOPRIO_DEFAULT, 0),
            prio_value(IOPRIO_CLASS_BE, 4)
        );
        assert_eq!(
            effective_ioprio(IOPRIO_DEFAULT, 19),
            prio_value(IOPRIO_CLASS_BE, 7)
        );
        assert_eq!(
            effective_ioprio(IOPRIO_DEFAULT, -99),
            prio_value(IOPRIO_CLASS_BE, 0)
        );
        assert_eq!(
            effective_ioprio(IOPRIO_DEFAULT, 99),
            prio_value(IOPRIO_CLASS_BE, 7)
        );
        let idle = prio_value(IOPRIO_CLASS_IDLE, 0);
        assert_eq!(effective_ioprio(idle, -20), idle);
        let rt = prio_value(IOPRIO_CLASS_RT, 2);
        assert_eq!(effective_ioprio(rt, 19), rt);
    }

    #[test]
    fn aggregate_ioprio_picks_highest_priority_and_errors_when_empty() {
        assert_eq!(aggregate_ioprio([]), Err(-errno::ESRCH));
        // Unset task (BE/4) beats IDLE/0 and BE/6.
        assert_eq!(
            aggregate_ioprio([
                (prio_value(IOPRIO_CLASS_IDLE, 0), 0),
                (IOPRIO_DEFAULT, 0),
                (prio_value(IOPRIO_CLASS_BE, 6), 0),
            ]),
            Ok(BEST_EFFORT_NORMAL)
        );
        // BE/2 beats unset (BE/4).
        let be2 = prio_value(IOPRIO_CLASS_BE, 2);
        assert_eq!(
            aggregate_ioprio([(IOPRIO_DEFAULT, 0), (be2, 0)]),
            Ok(i64::from(be2))
        );
        // RT/7 beats BE/0.
        let rt7 = prio_value(IOPRIO_CLASS_RT, 7);
        assert_eq!(
            aggregate_ioprio([(prio_value(IOPRIO_CLASS_BE, 0), 0), (rt7, 0)]),
            Ok(i64::from(rt7))
        );
    }
}
