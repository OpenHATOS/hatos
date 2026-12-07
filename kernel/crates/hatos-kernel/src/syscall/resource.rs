//! Resource accounting, `nice`, scheduling policy, and `prlimit64` system calls.

use crate::{arch::uaccess, drivers, sched};
use kernel_core::{
    abi::{RLimit64, SchedParam, Timespec, errno, rlimit},
    resource::{USER_HZ_NS, sched_priority_bounds},
};

pub fn sys_times(tms_va: u64) -> i64 {
    let acct = sched::get_cpu_acct(kernel_core::abi::rusage::RUSAGE_SELF).unwrap_or_default();
    if tms_va != 0 {
        let tms = acct.to_tms();
        if let Err(e) = uaccess::write_pod(tms_va, &tms) {
            return e;
        }
    }
    i64::try_from(drivers::timer::uptime_ns() / USER_HZ_NS).unwrap_or(i64::MAX)
}

pub fn sys_getrusage(who: u64, rusage_va: u64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux getrusage `who` is a signed 32-bit int"
    )]
    let who_i32 = who as i32;
    let acct = match sched::get_cpu_acct(who_i32) {
        Ok(a) => a,
        Err(e) => return e,
    };
    let include_children = who_i32 == kernel_core::abi::rusage::RUSAGE_CHILDREN;
    let ru = acct.to_rusage(include_children);
    uaccess::write_pod(rusage_va, &ru).map_or_else(|e| e, |()| 0)
}

pub fn sys_getpriority(which: u64, who: u64) -> i64 {
    let Ok(who_u32) = u32::try_from(who) else {
        return -errno::ESRCH;
    };
    sched::getpriority(which, who_u32).unwrap_or_else(|e| e)
}

pub fn sys_setpriority(which: u64, who: u64, niceval: u64) -> i64 {
    let Ok(who_u32) = u32::try_from(who) else {
        return -errno::ESRCH;
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux setpriority `niceval` is a signed 32-bit int"
    )]
    let nice_i32 = niceval as i32;
    sched::setpriority(which, who_u32, nice_i32).map_or_else(|e| e, |()| 0)
}

pub fn sys_sched_getscheduler(pid: u64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux pid is a signed 32-bit int"
    )]
    let pid_i32 = pid as i32;
    sched::getscheduler(pid_i32).map_or_else(|e| e, i64::from)
}

pub fn sys_sched_setscheduler(pid: u64, policy: u64, param_va: u64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux pid and policy are 32-bit values"
    )]
    let (pid_i32, policy_u32) = (pid as i32, policy as u32);
    let Ok(param) = uaccess::read_pod::<SchedParam>(param_va) else {
        return -errno::EFAULT;
    };
    sched::setscheduler(pid_i32, policy_u32, param.sched_priority).map_or_else(|e| e, |()| 0)
}

pub fn sys_sched_getparam(pid: u64, param_va: u64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux pid is a signed 32-bit int"
    )]
    let pid_i32 = pid as i32;
    if param_va == 0 {
        return -errno::EINVAL;
    }
    let priority = match sched::getparam(pid_i32) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let param = SchedParam {
        sched_priority: priority,
    };
    uaccess::write_pod(param_va, &param).map_or_else(|e| e, |()| 0)
}

pub fn sys_sched_setparam(pid: u64, param_va: u64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux pid is a signed 32-bit int"
    )]
    let pid_i32 = pid as i32;
    let Ok(param) = uaccess::read_pod::<SchedParam>(param_va) else {
        return -errno::EFAULT;
    };
    sched::setparam(pid_i32, param.sched_priority).map_or_else(|e| e, |()| 0)
}

pub fn sys_sched_get_priority_min(policy: u64) -> i64 {
    let Ok(pol) = u32::try_from(policy) else {
        return -errno::EINVAL;
    };
    sched_priority_bounds(pol).map_or_else(|e| e, |(min, _)| i64::from(min))
}

pub fn sys_sched_get_priority_max(policy: u64) -> i64 {
    let Ok(pol) = u32::try_from(policy) else {
        return -errno::EINVAL;
    };
    sched_priority_bounds(pol).map_or_else(|e| e, |(_, max)| i64::from(max))
}

pub fn sys_sched_rr_get_interval(pid: u64, tp_va: u64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux pid is a signed 32-bit int"
    )]
    let pid_i32 = pid as i32;
    if let Err(e) = sched::getscheduler(pid_i32) {
        return e;
    }
    let ts = Timespec {
        tv_sec: 0,
        tv_nsec: 100_000_000,
    };
    uaccess::write_pod(tp_va, &ts).map_or_else(|e| e, |()| 0)
}

pub fn sys_prlimit64(pid: u64, resource: u64, new_va: u64, old_va: u64) -> i64 {
    let Ok(pid_u32) = u32::try_from(pid) else {
        return -errno::ESRCH;
    };
    let Ok(res) = usize::try_from(resource) else {
        return -errno::EINVAL;
    };
    if res >= rlimit::RLIM_NLIMITS {
        return -errno::EINVAL;
    }
    let new_limit = if new_va != 0 {
        let Ok(lim) = uaccess::read_pod::<RLimit64>(new_va) else {
            return -errno::EFAULT;
        };
        Some(lim)
    } else {
        None
    };
    let prev = match sched::prlimit64(pid_u32, res, new_limit) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if old_va != 0
        && let Err(e) = uaccess::write_pod(old_va, &prev)
    {
        return e;
    }
    0
}
