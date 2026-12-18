//! Per-process resource limits (`prlimit64`), CPU time accounting (`times`,
//! `getrusage`, `CLOCK_*_CPUTIME_ID`), `nice` scheduling weights, and `sched_*`
//! policy validation.

use crate::abi::{RLimit64, RUsage, Timeval, Tms, errno, prio, rlimit, rusage, sched_policy};

/// Default soft stack size (`RLIMIT_STACK` `rlim_cur` = 8 MiB).
pub const DEFAULT_STACK_SOFT: u64 = 8 * 1024 * 1024;
/// Default hard stack size (`RLIMIT_STACK` `rlim_max` = 8 MiB).
pub const DEFAULT_STACK_HARD: u64 = 8 * 1024 * 1024;
/// Default soft open-file limit (`RLIMIT_NOFILE` `rlim_cur`).
pub const DEFAULT_NOFILE_SOFT: u64 = 1024;
/// Default hard open-file limit (`RLIMIT_NOFILE` `rlim_max`).
pub const DEFAULT_NOFILE_HARD: u64 = 4096;
/// `CLK_TCK` (`USER_HZ`) for `times(2)` tick conversion (100 Hz = 10 ms/tick).
pub const USER_HZ_NS: u64 = 10_000_000;

/// Per-process POSIX resource limits (`RLIMIT_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceLimits {
    limits: [RLimit64; rlimit::RLIM_NLIMITS],
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self::new()
    }
}

impl ResourceLimits {
    /// Create a default `ResourceLimits` table matching Linux/HATOS process defaults.
    #[must_use]
    pub const fn new() -> Self {
        let mut limits = [RLimit64 {
            rlim_cur: rlimit::RLIM_INFINITY,
            rlim_max: rlimit::RLIM_INFINITY,
        }; rlimit::RLIM_NLIMITS];
        limits[rlimit::RLIMIT_STACK] = RLimit64 {
            rlim_cur: DEFAULT_STACK_SOFT,
            rlim_max: DEFAULT_STACK_HARD,
        };
        limits[rlimit::RLIMIT_NOFILE] = RLimit64 {
            rlim_cur: DEFAULT_NOFILE_SOFT,
            rlim_max: DEFAULT_NOFILE_HARD,
        };
        Self { limits }
    }

    /// Read the current soft/hard limit for `resource`.
    ///
    /// # Errors
    /// Returns `-EINVAL` if `resource >= RLIM_NLIMITS`.
    pub const fn get(&self, resource: usize) -> Result<RLimit64, i64> {
        if resource >= rlimit::RLIM_NLIMITS {
            return Err(-errno::EINVAL);
        }
        Ok(self.limits[resource])
    }

    /// Update `resource` to `new_limit`, enforcing POSIX privilege rules, and
    /// return the previous limit.
    ///
    /// # Errors
    /// - `-EINVAL` if `resource >= RLIM_NLIMITS` or `new_limit.rlim_cur > new_limit.rlim_max`.
    /// - `-EPERM` if `new_limit.rlim_max > current.rlim_max` without `CAP_SYS_RESOURCE`.
    pub const fn set(
        &mut self,
        resource: usize,
        new_limit: RLimit64,
        has_cap_sys_resource: bool,
    ) -> Result<RLimit64, i64> {
        if resource >= rlimit::RLIM_NLIMITS {
            return Err(-errno::EINVAL);
        }
        if new_limit.rlim_cur > new_limit.rlim_max {
            return Err(-errno::EINVAL);
        }
        let prev = self.limits[resource];
        if !has_cap_sys_resource && new_limit.rlim_max > prev.rlim_max {
            return Err(-errno::EPERM);
        }
        self.limits[resource] = new_limit;
        Ok(prev)
    }
}

/// Action to take when checking accumulated CPU time against `RLIMIT_CPU`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuLimitAction {
    Ok,
    SoftExceeded,
    HardExceeded,
}

/// Per-thread / per-process CPU time accounting in nanoseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CpuAccounting {
    pub user_ns: u64,
    pub sys_ns: u64,
    pub child_user_ns: u64,
    pub child_sys_ns: u64,
}

impl CpuAccounting {
    /// Accumulate user-mode CPU nanoseconds.
    pub const fn record_user(&mut self, delta_ns: u64) {
        self.user_ns = self.user_ns.saturating_add(delta_ns);
    }

    /// Accumulate kernel-mode CPU nanoseconds.
    pub const fn record_sys(&mut self, delta_ns: u64) {
        self.sys_ns = self.sys_ns.saturating_add(delta_ns);
    }

    /// Fold an exiting/reaped child process's CPU usage into `child_*` counters.
    pub const fn add_child(&mut self, child: &Self) {
        self.child_user_ns = self
            .child_user_ns
            .saturating_add(child.user_ns)
            .saturating_add(child.child_user_ns);
        self.child_sys_ns = self
            .child_sys_ns
            .saturating_add(child.sys_ns)
            .saturating_add(child.child_sys_ns);
    }

    /// Fold a terminating thread's own CPU usage into the thread-group leader.
    pub const fn add_thread(&mut self, thread: &Self) {
        self.user_ns = self.user_ns.saturating_add(thread.user_ns);
        self.sys_ns = self.sys_ns.saturating_add(thread.sys_ns);
    }

    /// Total self CPU nanoseconds (user + system).
    #[must_use]
    pub const fn total_ns(&self) -> u64 {
        self.user_ns.saturating_add(self.sys_ns)
    }

    /// Convert to Linux `struct rusage` for `RUSAGE_SELF`/`RUSAGE_THREAD`
    /// (`include_children = false`) or `RUSAGE_CHILDREN` (`include_children = true`).
    #[must_use]
    pub const fn to_rusage(&self, include_children: bool) -> RUsage {
        let (u_ns, s_ns) = if include_children {
            (self.child_user_ns, self.child_sys_ns)
        } else {
            (self.user_ns, self.sys_ns)
        };
        RUsage {
            ru_utime: ns_to_timeval(u_ns),
            ru_stime: ns_to_timeval(s_ns),
            ru_maxrss: 0,
            ru_ixrss: 0,
            ru_idrss: 0,
            ru_isrss: 0,
            ru_minflt: 0,
            ru_majflt: 0,
            ru_nswap: 0,
            ru_inblock: 0,
            ru_oublock: 0,
            ru_msgsnd: 0,
            ru_msgrcv: 0,
            ru_nsignals: 0,
            ru_nvcsw: 0,
            ru_nivcsw: 0,
        }
    }

    /// Convert to Linux `struct tms` in `USER_HZ` (100 Hz) ticks.
    #[must_use]
    pub const fn to_tms(&self) -> Tms {
        Tms {
            tms_utime: (self.user_ns / USER_HZ_NS).cast_signed(),
            tms_stime: (self.sys_ns / USER_HZ_NS).cast_signed(),
            tms_cutime: (self.child_user_ns / USER_HZ_NS).cast_signed(),
            tms_cstime: (self.child_sys_ns / USER_HZ_NS).cast_signed(),
        }
    }

    /// Evaluate whether total CPU seconds exceed `RLIMIT_CPU`.
    #[must_use]
    pub const fn check_cpu_limit(&self, limit: RLimit64) -> CpuLimitAction {
        let total_secs = self.total_ns() / 1_000_000_000;
        if limit.rlim_max != rlimit::RLIM_INFINITY && total_secs >= limit.rlim_max {
            CpuLimitAction::HardExceeded
        } else if limit.rlim_cur != rlimit::RLIM_INFINITY && total_secs >= limit.rlim_cur {
            CpuLimitAction::SoftExceeded
        } else {
            CpuLimitAction::Ok
        }
    }
}

const fn ns_to_timeval(ns: u64) -> Timeval {
    Timeval {
        tv_sec: (ns / 1_000_000_000).cast_signed(),
        tv_usec: ((ns % 1_000_000_000) / 1_000).cast_signed(),
    }
}

/// Map a POSIX `nice` value (`-20..=19`) to a scheduler time-slice weight (`1..=8` ticks).
///
/// Lower `nice` (higher priority) receives more ticks per quantum:
/// - `nice = -20` -> 8 ticks (80 ms at 100 Hz)
/// - `nice = 0`   -> 5 ticks (50 ms)
/// - `nice = 19`  -> 1 tick  (10 ms)
#[must_use]
pub fn nice_to_quantum_ticks(nice: i32) -> u8 {
    let clamped = nice.clamp(prio::NICE_MIN, prio::NICE_MAX);
    let raw = (20 - clamped) / 5 + 1;
    u8::try_from(raw.clamp(1, 8)).unwrap_or(1)
}

/// Convert internal `nice` (`-20..=19`) to Linux `getpriority(2)` raw return value (`40..=1`).
///
/// Linux `getpriority` returns `20 - nice` in the range `1..=40` so it is never negative.
#[must_use]
pub fn nice_to_linux_getpriority(nice: i32) -> i64 {
    let clamped = nice.clamp(prio::NICE_MIN, prio::NICE_MAX);
    i64::from(20 - clamped)
}

/// Validate a `setpriority` change according to POSIX/Linux permission rules.
///
/// # Errors
/// - `-EPERM` if `caller_euid != target_uid && caller_euid != target_euid && !has_cap_sys_nice`.
/// - `-EACCES` if lowering `nice` (raising priority) without `CAP_SYS_NICE`.
pub fn validate_setpriority(
    current_nice: i32,
    requested_nice: i32,
    caller_euid: u32,
    owner_uid: u32,
    effective_uid: u32,
    has_cap_sys_nice: bool,
) -> Result<i32, i64> {
    let clamped = requested_nice.clamp(prio::NICE_MIN, prio::NICE_MAX);
    if !has_cap_sys_nice && caller_euid != owner_uid && caller_euid != effective_uid {
        return Err(-errno::EPERM);
    }
    if !has_cap_sys_nice && clamped < current_nice {
        return Err(-errno::EACCES);
    }
    Ok(clamped)
}

/// Validate `sched_setscheduler` policy and static priority.
///
/// Supports `SCHED_OTHER`, `SCHED_BATCH`, and `SCHED_IDLE` (with `priority == 0`).
/// Real-time policies (`SCHED_FIFO`, `SCHED_RR`) validate `1..=99` and return
/// `-EPERM` because HATOS currently schedules only fair-share normal tasks.
///
/// # Errors
/// - `-EINVAL` for unknown policies or invalid static priorities.
/// - `-EPERM` for `SCHED_FIFO` / `SCHED_RR`.
pub const fn validate_sched_setscheduler(policy_raw: u32, priority: i32) -> Result<u32, i64> {
    let base = policy_raw & !sched_policy::SCHED_RESET_ON_FORK;
    match base {
        sched_policy::SCHED_OTHER | sched_policy::SCHED_BATCH | sched_policy::SCHED_IDLE => {
            if priority != 0 {
                return Err(-errno::EINVAL);
            }
            Ok(base)
        }
        sched_policy::SCHED_FIFO | sched_policy::SCHED_RR => {
            if priority < 1 || priority > 99 {
                return Err(-errno::EINVAL);
            }
            Err(-errno::EPERM)
        }
        _ => Err(-errno::EINVAL),
    }
}

/// Return `(min_priority, max_priority)` for `sched_get_priority_min` / `max`.
///
/// # Errors
/// Returns `-EINVAL` for unrecognized scheduling policies.
pub const fn sched_priority_bounds(policy: u32) -> Result<(i32, i32), i64> {
    match policy {
        sched_policy::SCHED_OTHER | sched_policy::SCHED_BATCH | sched_policy::SCHED_IDLE => {
            Ok((0, 0))
        }
        sched_policy::SCHED_FIFO | sched_policy::SCHED_RR => Ok((1, 99)),
        _ => Err(-errno::EINVAL),
    }
}

/// The `who` argument of `getrusage`: `Some(true)` for the children's total, `Some(false)` for the
/// caller (`RUSAGE_SELF` and `RUSAGE_THREAD`), and `None` for a value Linux rejects with `EINVAL`.
#[must_use]
pub const fn rusage_who(who: i32) -> Option<bool> {
    match who {
        rusage::RUSAGE_SELF | rusage::RUSAGE_THREAD => Some(false),
        rusage::RUSAGE_CHILDREN => Some(true),
        _ => None,
    }
}

/// The mask that `umask` keeps from a request: its low nine permission bits.
#[must_use]
pub const fn umask_from_request(requested: u64) -> u32 {
    (requested & 0o777) as u32
}

/// The mode a new file or directory gets: the requested mode without the bits of the mask.
#[must_use]
pub const fn creation_mode(mode: u64, umask: u32) -> u64 {
    mode & !(umask as u64)
}

/// Whether `which` is a kind that `getpriority` and `setpriority` accept: `PRIO_PROCESS`,
/// `PRIO_PGRP` or `PRIO_USER`. Any other value returns `-EINVAL`.
#[must_use]
pub const fn priority_which_valid(which: u64) -> bool {
    matches!(
        which,
        prio::PRIO_PROCESS | prio::PRIO_PGRP | prio::PRIO_USER
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rlimit_defaults_and_permission_checks() {
        let mut rlimits = ResourceLimits::new();
        assert_eq!(
            rlimits.get(rlimit::RLIMIT_STACK).unwrap(),
            RLimit64 {
                rlim_cur: DEFAULT_STACK_SOFT,
                rlim_max: DEFAULT_STACK_HARD,
            }
        );
        assert_eq!(
            rlimits.get(rlimit::RLIMIT_NOFILE).unwrap(),
            RLimit64 {
                rlim_cur: DEFAULT_NOFILE_SOFT,
                rlim_max: DEFAULT_NOFILE_HARD,
            }
        );
        assert_eq!(rlimits.get(rlimit::RLIM_NLIMITS), Err(-errno::EINVAL));

        // Unprivileged lowering soft limit succeeds.
        let prev = rlimits
            .set(
                rlimit::RLIMIT_NOFILE,
                RLimit64 {
                    rlim_cur: 256,
                    rlim_max: DEFAULT_NOFILE_HARD,
                },
                false,
            )
            .unwrap();
        assert_eq!(prev.rlim_cur, DEFAULT_NOFILE_SOFT);
        assert_eq!(rlimits.get(rlimit::RLIMIT_NOFILE).unwrap().rlim_cur, 256);

        // Soft > hard is EINVAL.
        assert_eq!(
            rlimits.set(
                rlimit::RLIMIT_NOFILE,
                RLimit64 {
                    rlim_cur: 8192,
                    rlim_max: 4096,
                },
                true,
            ),
            Err(-errno::EINVAL)
        );

        // Unprivileged raising hard limit is EPERM.
        assert_eq!(
            rlimits.set(
                rlimit::RLIMIT_NOFILE,
                RLimit64 {
                    rlim_cur: 256,
                    rlim_max: 8192,
                },
                false,
            ),
            Err(-errno::EPERM)
        );

        // Privileged raising hard limit succeeds.
        assert!(
            rlimits
                .set(
                    rlimit::RLIMIT_NOFILE,
                    RLimit64 {
                        rlim_cur: 256,
                        rlim_max: 8192,
                    },
                    true,
                )
                .is_ok()
        );
    }

    #[test]
    fn cpu_accounting_conversions_and_limits() {
        let mut parent = CpuAccounting::default();
        parent.record_user(1_250_000_500);
        parent.record_sys(40_000_000);

        let mut child = CpuAccounting::default();
        child.record_user(500_000_000);
        child.record_sys(100_000_000);
        parent.add_child(&child);

        let self_ru = parent.to_rusage(false);
        assert_eq!(
            self_ru.ru_utime,
            Timeval {
                tv_sec: 1,
                tv_usec: 250_000
            }
        );
        assert_eq!(
            self_ru.ru_stime,
            Timeval {
                tv_sec: 0,
                tv_usec: 40_000
            }
        );

        let child_ru = parent.to_rusage(true);
        assert_eq!(
            child_ru.ru_utime,
            Timeval {
                tv_sec: 0,
                tv_usec: 500_000
            }
        );
        assert_eq!(
            child_ru.ru_stime,
            Timeval {
                tv_sec: 0,
                tv_usec: 100_000
            }
        );

        let tms = parent.to_tms();
        assert_eq!(tms.tms_utime, 125);
        assert_eq!(tms.tms_stime, 4);
        assert_eq!(tms.tms_cutime, 50);
        assert_eq!(tms.tms_cstime, 10);

        assert_eq!(
            parent.check_cpu_limit(RLimit64 {
                rlim_cur: 2,
                rlim_max: 5,
            }),
            CpuLimitAction::Ok
        );
        parent.record_user(1_000_000_000);
        assert_eq!(
            parent.check_cpu_limit(RLimit64 {
                rlim_cur: 2,
                rlim_max: 5,
            }),
            CpuLimitAction::SoftExceeded
        );
        parent.record_sys(3_000_000_000);
        assert_eq!(
            parent.check_cpu_limit(RLimit64 {
                rlim_cur: 2,
                rlim_max: 5,
            }),
            CpuLimitAction::HardExceeded
        );
    }

    #[test]
    fn nice_weights_and_setpriority_rules() {
        assert!(nice_to_quantum_ticks(-20) > nice_to_quantum_ticks(0));
        assert!(nice_to_quantum_ticks(0) > nice_to_quantum_ticks(19));
        assert_eq!(nice_to_linux_getpriority(-20), 40);
        assert_eq!(nice_to_linux_getpriority(0), 20);
        assert_eq!(nice_to_linux_getpriority(19), 1);

        // Unprivileged user can raise nice (lower priority) on own process.
        assert_eq!(validate_setpriority(0, 10, 1000, 1000, 1000, false), Ok(10));
        // Unprivileged user cannot lower nice (raise priority).
        assert_eq!(
            validate_setpriority(0, -5, 1000, 1000, 1000, false),
            Err(-errno::EACCES)
        );
        // Unprivileged user cannot touch another user's process.
        assert_eq!(
            validate_setpriority(0, 5, 1000, 2000, 2000, false),
            Err(-errno::EPERM)
        );
        // CAP_SYS_NICE can do anything, clamped to -20..=19.
        assert_eq!(
            validate_setpriority(0, -99, 0, 1000, 1000, true),
            Ok(prio::NICE_MIN)
        );
    }

    #[test]
    fn sched_policy_validation() {
        assert_eq!(
            validate_sched_setscheduler(sched_policy::SCHED_OTHER, 0),
            Ok(sched_policy::SCHED_OTHER)
        );
        assert_eq!(
            validate_sched_setscheduler(
                sched_policy::SCHED_BATCH | sched_policy::SCHED_RESET_ON_FORK,
                0
            ),
            Ok(sched_policy::SCHED_BATCH)
        );
        assert_eq!(
            validate_sched_setscheduler(sched_policy::SCHED_OTHER, 1),
            Err(-errno::EINVAL)
        );
        assert_eq!(
            validate_sched_setscheduler(sched_policy::SCHED_FIFO, 0),
            Err(-errno::EINVAL)
        );
        assert_eq!(
            validate_sched_setscheduler(sched_policy::SCHED_FIFO, 50),
            Err(-errno::EPERM)
        );
        assert_eq!(sched_priority_bounds(sched_policy::SCHED_OTHER), Ok((0, 0)));
        assert_eq!(sched_priority_bounds(sched_policy::SCHED_RR), Ok((1, 99)));
        assert_eq!(sched_priority_bounds(99), Err(-errno::EINVAL));
    }
}

#[cfg(test)]
mod k21_tests {
    use super::*;
    use crate::abi::{RUsage, prio, rusage};

    #[test]
    fn rusage_who_accepts_self_children_and_thread() {
        assert_eq!(rusage_who(rusage::RUSAGE_SELF), Some(false));
        assert_eq!(rusage_who(rusage::RUSAGE_THREAD), Some(false));
        assert_eq!(rusage_who(rusage::RUSAGE_CHILDREN), Some(true));
        assert_eq!(rusage_who(2), None);
        assert_eq!(rusage_who(-2), None);
    }

    #[test]
    fn struct_rusage_is_144_bytes() {
        assert_eq!(core::mem::size_of::<RUsage>(), 144);
    }

    #[test]
    fn umask_keeps_only_the_permission_bits() {
        assert_eq!(umask_from_request(0o027), 0o027);
        assert_eq!(umask_from_request(0o7777), 0o777);
        assert_eq!(umask_from_request(0), 0);
    }

    #[test]
    fn umask_removes_its_bits_from_a_creation_mode() {
        assert_eq!(creation_mode(0o666, 0o027), 0o640);
        assert_eq!(creation_mode(0o777, 0o027), 0o750);
        assert_eq!(creation_mode(0o777, 0), 0o777);
    }

    #[test]
    fn priority_which_accepts_the_three_linux_kinds() {
        assert!(priority_which_valid(prio::PRIO_PROCESS));
        assert!(priority_which_valid(prio::PRIO_PGRP));
        assert!(priority_which_valid(prio::PRIO_USER));
        assert!(!priority_which_valid(3));
    }
}
