//! Interval timer, POSIX timer, and `clock_getres` system calls.

use crate::{
    arch::{self, uaccess},
    sched,
};
use kernel_core::{
    abi::{ITimerSpec, ITimerVal, SigEvent, Timespec, errno},
    timer::clock_resolution_ns,
};

pub fn sys_clock_getres(clock_id: u64, res_va: u64) -> i64 {
    let ns = match clock_resolution_ns(clock_id, arch::cntfrq_el0()) {
        Ok(n) => n,
        Err(e) => return e,
    };
    if res_va != 0 {
        let ts = Timespec {
            tv_sec: (ns / 1_000_000_000).cast_signed(),
            tv_nsec: (ns % 1_000_000_000).cast_signed(),
        };
        if let Err(e) = uaccess::write_pod(res_va, &ts) {
            return e;
        }
    }
    0
}

pub fn sys_getitimer(which: u64, curr_va: u64) -> i64 {
    let Ok(which_usize) = usize::try_from(which) else {
        return -errno::EINVAL;
    };
    let val = match sched::getitimer(which_usize) {
        Ok(v) => v,
        Err(e) => return e,
    };
    uaccess::write_pod(curr_va, &val).map_or_else(|e| e, |()| 0)
}

pub fn sys_setitimer(which: u64, new_va: u64, old_va: u64) -> i64 {
    let Ok(which_usize) = usize::try_from(which) else {
        return -errno::EINVAL;
    };
    let Ok(new_val) = uaccess::read_pod::<ITimerVal>(new_va) else {
        return -errno::EFAULT;
    };
    let prev = match sched::setitimer(which_usize, new_val) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if old_va != 0
        && let Err(e) = uaccess::write_pod(old_va, &prev)
    {
        return e;
    }
    0
}

pub fn sys_timer_create(clock_id: u64, sevp_va: u64, timerid_va: u64) -> i64 {
    let ev = if sevp_va != 0 {
        let Ok(e) = uaccess::read_pod::<SigEvent>(sevp_va) else {
            return -errno::EFAULT;
        };
        Some(e)
    } else {
        None
    };
    let id = match sched::timer_create(clock_id, ev) {
        Ok(i) => i,
        Err(e) => return e,
    };
    uaccess::copy_to_user(timerid_va, &id.to_le_bytes()).map_or_else(|e| e, |()| 0)
}

pub fn sys_timer_settime(timer_id: u64, flags: u64, new_va: u64, old_va: u64) -> i64 {
    let Ok(id) = i32::try_from(timer_id) else {
        return -errno::EINVAL;
    };
    let Ok(new_spec) = uaccess::read_pod::<ITimerSpec>(new_va) else {
        return -errno::EFAULT;
    };
    let prev = match sched::timer_settime(id, flags, new_spec) {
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

pub fn sys_timer_gettime(timer_id: u64, curr_va: u64) -> i64 {
    let Ok(id) = i32::try_from(timer_id) else {
        return -errno::EINVAL;
    };
    let spec = match sched::timer_gettime(id) {
        Ok(s) => s,
        Err(e) => return e,
    };
    uaccess::write_pod(curr_va, &spec).map_or_else(|e| e, |()| 0)
}

pub fn sys_timer_getoverrun(timer_id: u64) -> i64 {
    let Ok(id) = i32::try_from(timer_id) else {
        return -errno::EINVAL;
    };
    sched::timer_getoverrun(id).map_or_else(|e| e, i64::from)
}

pub fn sys_timer_delete(timer_id: u64) -> i64 {
    let Ok(id) = i32::try_from(timer_id) else {
        return -errno::EINVAL;
    };
    sched::timer_delete(id).map_or_else(|e| e, |()| 0)
}
