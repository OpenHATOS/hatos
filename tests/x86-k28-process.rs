//! Static musl /init for the x86-64 UEFI smoke of contract K28, clock and process calls
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k28-process`. It
//! checks, with the errnos Linux gives:
//!
//! - `gettimeofday` (96) fills `struct timeval` from the realtime clock, with the microseconds
//!   below one million. A NULL `tv` is accepted, a bad pointer is EFAULT, and the timezone is
//!   zero, as on Linux when no timezone has been set.
//! - `ioprio_set` (251) and `ioprio_get` (252) store a per-task I/O priority (copied on fork,
//!   cleared on exec), validate classes/levels and `CAP_SYS_NICE`/`CAP_SYS_ADMIN` for
//!   `IOPRIO_CLASS_RT` and cross-user targets, return raw values for `IOPRIO_WHO_PROCESS` (`0`
//!   when unset), and return the best effective priority for `IOPRIO_WHO_PGRP` and
//!   `IOPRIO_WHO_USER` (#541).
//! - `prctl(PR_SET_PTRACER)` returns 0 for 0, for `PR_SET_PTRACER_ANY` (-1) and for a live pid,
//!   and EINVAL for a pid that does not exist. HATOS has no ptrace, so nothing else changes.
//! - `prctl(PR_CAPBSET_READ)` (option 23) returns 1 for valid capability numbers (`0..=40`,
//!   `CAP_LAST_CAP`) and EINVAL for out-of-range or negative capability numbers (#542).
//! - `clone(SIGCHLD, 0)` is `fork`: the child exits with status 7, and `wait4` reports it.

#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_long},
    panic::PanicInfo,
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn __errno_location() -> *mut c_int;
    fn _exit(status: c_int) -> !;
}

const SYS_GETPID: c_long = 39;
const SYS_CLONE: c_long = 56;
const SYS_EXECVE: c_long = 59;
const SYS_WAIT4: c_long = 61;
const SYS_SETUID: c_long = 105;
const SYS_PRCTL: c_long = 157;
const SYS_CLOCK_GETTIME: c_long = 228;
const SYS_GETTIMEOFDAY: c_long = 96;
const SYS_IOPRIO_SET: c_long = 251;
const SYS_IOPRIO_GET: c_long = 252;

const SIGCHLD: c_long = 17;
const CLOCK_REALTIME: c_long = 0;
const PR_CAPBSET_READ: c_long = 23;
const CAP_SYS_ADMIN: c_long = 21;
const CAP_LAST_CAP: c_long = 40;
const PR_SET_PTRACER: c_long = 0x5961_6d61;
const PR_SET_PTRACER_ANY: c_long = -1;
const IOPRIO_WHO_PROCESS: c_long = 1;
const IOPRIO_WHO_PGRP: c_long = 2;
const IOPRIO_WHO_USER: c_long = 3;
const IOPRIO_WHO_INVALID: c_long = 9;
const IOPRIO_CLASS_NONE: c_long = 0;
const IOPRIO_CLASS_RT: c_long = 1;
const IOPRIO_CLASS_BE: c_long = 2;
const IOPRIO_CLASS_IDLE: c_long = 3;
const MISSING_PID: c_long = 999_999;
const CHILD_STATUS: c_int = 7;

const EPERM: c_int = 1;
const EFAULT: c_int = 14;
const ESRCH: c_int = 3;
const EINVAL: c_int = 22;

const fn ioprio_value(class: c_long, level: c_long) -> c_long {
    (class << 13) | level
}

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

fn errno() -> c_int {
    // SAFETY: musl returns a pointer to this thread's errno, which is always valid.
    unsafe { *__errno_location() }
}

/// Runs a system call. Returns its result, or the errno that it set.
fn call(number: c_long, args: [c_long; 6]) -> Result<c_long, c_int> {
    // SAFETY: errno belongs to this thread, and the pointer is always valid.
    unsafe { *__errno_location() = 0 };
    // SAFETY: The caller passes the arguments that the call takes. Every pointer refers to a
    // buffer that outlives the call.
    let result = unsafe { syscall(number, args[0], args[1], args[2], args[3], args[4], args[5]) };
    if result == -1 { Err(errno()) } else { Ok(result) }
}

/// The address of a buffer that the kernel writes.
fn address<T>(value: &mut T) -> c_long {
    (value as *mut T) as usize as c_long
}

fn check(failures: &mut u32, label: &[u8], passed: bool) {
    if !passed {
        say(b"HATOS K28 process: FAIL ");
        say(label);
        say(b"\n");
        *failures += 1;
    }
}

/// The realtime clock as `[seconds, nanoseconds]`, or zeros if the call fails.
fn realtime() -> [i64; 2] {
    let mut now = [0_i64; 2];
    let _ = call(SYS_CLOCK_GETTIME, [CLOCK_REALTIME, address(&mut now), 0, 0, 0, 0]);
    now
}

fn gettimeofday_checks(failures: &mut u32) {
    let before = realtime()[0];
    let mut timeval = [0_i64; 2];
    check(
        failures,
        b"gettimeofday fills struct timeval and returns 0",
        call(SYS_GETTIMEOFDAY, [address(&mut timeval), 0, 0, 0, 0, 0]) == Ok(0),
    );
    let after = realtime()[0];
    check(
        failures,
        b"gettimeofday reports the realtime clock in seconds",
        before <= timeval[0] && timeval[0] <= after,
    );
    check(
        failures,
        b"gettimeofday microseconds are below one million",
        (0..1_000_000).contains(&timeval[1]),
    );
    let mut zone = [1_i32; 2];
    check(
        failures,
        b"gettimeofday with a timezone pointer returns a zero timezone",
        call(SYS_GETTIMEOFDAY, [address(&mut timeval), address(&mut zone), 0, 0, 0, 0]) == Ok(0)
            && zone == [0, 0],
    );
    check(
        failures,
        b"gettimeofday with NULL pointers returns 0",
        call(SYS_GETTIMEOFDAY, [0, 0, 0, 0, 0, 0]) == Ok(0),
    );
    check(
        failures,
        b"gettimeofday with a bad pointer is EFAULT",
        call(SYS_GETTIMEOFDAY, [1, 0, 0, 0, 0, 0]) == Err(EFAULT),
    );
}

fn wait_child_status(child: c_long) -> Option<c_int> {
    let mut status = [0 as c_int; 1];
    let waited = call(SYS_WAIT4, [child, address(&mut status), 0, 0, 0, 0]);
    if waited == Ok(child) && (status[0] & 0x7f) == 0 {
        Some((status[0] >> 8) & 0xff)
    } else {
        None
    }
}

fn ioprio_checks(failures: &mut u32) {
    let me = call(SYS_GETPID, [0, 0, 0, 0, 0, 0]).unwrap_or(-1);
    let be_norm = ioprio_value(IOPRIO_CLASS_BE, 4);
    let be2 = ioprio_value(IOPRIO_CLASS_BE, 2);
    let be3 = ioprio_value(IOPRIO_CLASS_BE, 3);
    let be5 = ioprio_value(IOPRIO_CLASS_BE, 5);
    let be6 = ioprio_value(IOPRIO_CLASS_BE, 6);
    let be7 = ioprio_value(IOPRIO_CLASS_BE, 7);
    let rt3 = ioprio_value(IOPRIO_CLASS_RT, 3);
    let idle0 = ioprio_value(IOPRIO_CLASS_IDLE, 0);

    check(
        failures,
        b"ioprio_get of the calling process is 0 when no priority was set",
        call(SYS_IOPRIO_GET, [IOPRIO_WHO_PROCESS, 0, 0, 0, 0, 0]) == Ok(0),
    );
    check(
        failures,
        b"ioprio_get of the calling pid is 0 when no priority was set",
        call(SYS_IOPRIO_GET, [IOPRIO_WHO_PROCESS, me, 0, 0, 0, 0]) == Ok(0),
    );
    check(
        failures,
        b"ioprio_get of the calling pgrp and user defaults to BE/4",
        call(SYS_IOPRIO_GET, [IOPRIO_WHO_PGRP, 0, 0, 0, 0, 0]) == Ok(be_norm)
            && call(SYS_IOPRIO_GET, [IOPRIO_WHO_USER, 0, 0, 0, 0, 0]) == Ok(be_norm),
    );
    check(
        failures,
        b"ioprio_get of a missing process or pgrp is ESRCH",
        call(SYS_IOPRIO_GET, [IOPRIO_WHO_PROCESS, MISSING_PID, 0, 0, 0, 0]) == Err(ESRCH)
            && call(SYS_IOPRIO_GET, [IOPRIO_WHO_PGRP, MISSING_PID, 0, 0, 0, 0]) == Err(ESRCH),
    );
    check(
        failures,
        b"ioprio_get with an unknown which is EINVAL",
        call(SYS_IOPRIO_GET, [IOPRIO_WHO_INVALID, 0, 0, 0, 0, 0]) == Err(EINVAL),
    );

    // Basic ioprio_set / ioprio_get round-trips for BE, RT (privileged), IDLE, and NONE reset.
    check(
        failures,
        b"ioprio_set stores BE/2 and reflects in process, pgrp, and user queries",
        call(SYS_IOPRIO_SET, [IOPRIO_WHO_PROCESS, 0, be2, 0, 0, 0]) == Ok(0)
            && call(SYS_IOPRIO_GET, [IOPRIO_WHO_PROCESS, 0, 0, 0, 0, 0]) == Ok(be2)
            && call(SYS_IOPRIO_GET, [IOPRIO_WHO_PGRP, 0, 0, 0, 0, 0]) == Ok(be2)
            && call(SYS_IOPRIO_GET, [IOPRIO_WHO_USER, 0, 0, 0, 0, 0]) == Ok(be2),
    );
    check(
        failures,
        b"ioprio_set allows RT class for root and IDLE class",
        call(SYS_IOPRIO_SET, [IOPRIO_WHO_PROCESS, 0, rt3, 0, 0, 0]) == Ok(0)
            && call(SYS_IOPRIO_GET, [IOPRIO_WHO_PROCESS, 0, 0, 0, 0, 0]) == Ok(rt3)
            && call(SYS_IOPRIO_SET, [IOPRIO_WHO_PROCESS, 0, idle0, 0, 0, 0]) == Ok(0)
            && call(SYS_IOPRIO_GET, [IOPRIO_WHO_PROCESS, 0, 0, 0, 0, 0]) == Ok(idle0),
    );
    check(
        failures,
        b"ioprio_set NONE/0 resets stored priority to 0 and pgrp query back to BE/4",
        call(SYS_IOPRIO_SET, [IOPRIO_WHO_PROCESS, 0, 0, 0, 0, 0]) == Ok(0)
            && call(SYS_IOPRIO_GET, [IOPRIO_WHO_PROCESS, 0, 0, 0, 0, 0]) == Ok(0)
            && call(SYS_IOPRIO_GET, [IOPRIO_WHO_PGRP, 0, 0, 0, 0, 0]) == Ok(be_norm),
    );
    check(
        failures,
        b"ioprio_set rejects invalid priority, invalid which, and missing pid",
        call(SYS_IOPRIO_SET, [IOPRIO_WHO_PROCESS, 0, ioprio_value(IOPRIO_CLASS_NONE, 1), 0, 0, 0])
            == Err(EINVAL)
            && call(SYS_IOPRIO_SET, [IOPRIO_WHO_PROCESS, 0, ioprio_value(4, 0), 0, 0, 0])
                == Err(EINVAL)
            && call(SYS_IOPRIO_SET, [IOPRIO_WHO_PROCESS, 0, -1, 0, 0, 0]) == Err(EINVAL)
            && call(SYS_IOPRIO_SET, [IOPRIO_WHO_INVALID, 0, be_norm, 0, 0, 0]) == Err(EINVAL)
            && call(SYS_IOPRIO_SET, [IOPRIO_WHO_PROCESS, MISSING_PID, be_norm, 0, 0, 0])
                == Err(ESRCH),
    );

    // Fork inheritance, group/user aggregation, and unprivileged EPERM checks.
    check(
        failures,
        b"ioprio_set sets parent to BE/6 before fork",
        call(SYS_IOPRIO_SET, [IOPRIO_WHO_PROCESS, 0, be6, 0, 0, 0]) == Ok(0),
    );
    match call(SYS_CLONE, [SIGCHLD, 0, 0, 0, 0, 0]) {
        Ok(0) => {
            let mut child_failures = 0_u32;
            check(
                &mut child_failures,
                b"forked child inherits parent ioprio BE/6",
                call(SYS_IOPRIO_GET, [IOPRIO_WHO_PROCESS, 0, 0, 0, 0, 0]) == Ok(be6),
            );
            check(
                &mut child_failures,
                b"pgrp and user queries pick child's higher priority BE/2 over parent's BE/6",
                call(SYS_IOPRIO_SET, [IOPRIO_WHO_PROCESS, 0, be2, 0, 0, 0]) == Ok(0)
                    && call(SYS_IOPRIO_GET, [IOPRIO_WHO_PGRP, 0, 0, 0, 0, 0]) == Ok(be2)
                    && call(SYS_IOPRIO_GET, [IOPRIO_WHO_USER, 0, 0, 0, 0, 0]) == Ok(be2),
            );
            check(
                &mut child_failures,
                b"pgrp query picks parent's BE/6 over child's lower priority BE/7",
                call(SYS_IOPRIO_SET, [IOPRIO_WHO_PROCESS, 0, be7, 0, 0, 0]) == Ok(0)
                    && call(SYS_IOPRIO_GET, [IOPRIO_WHO_PGRP, 0, 0, 0, 0, 0]) == Ok(be6),
            );
            check(
                &mut child_failures,
                b"ioprio_set on PGRP updates both child and parent processes",
                call(SYS_IOPRIO_SET, [IOPRIO_WHO_PGRP, 0, be2, 0, 0, 0]) == Ok(0)
                    && call(SYS_IOPRIO_GET, [IOPRIO_WHO_PROCESS, 0, 0, 0, 0, 0]) == Ok(be2)
                    && call(SYS_IOPRIO_GET, [IOPRIO_WHO_PROCESS, me, 0, 0, 0, 0]) == Ok(be2),
            );
            // Drop privileges to UID 1000 and verify RT and cross-user EPERM.
            check(
                &mut child_failures,
                b"unprivileged child cannot set RT or parent ioprio, but can set own BE/IDLE",
                call(SYS_SETUID, [1000, 0, 0, 0, 0, 0]) == Ok(0)
                    && call(SYS_IOPRIO_SET, [IOPRIO_WHO_PROCESS, 0, rt3, 0, 0, 0]) == Err(EPERM)
                    && call(SYS_IOPRIO_SET, [IOPRIO_WHO_PROCESS, me, be3, 0, 0, 0]) == Err(EPERM)
                    && call(SYS_IOPRIO_SET, [IOPRIO_WHO_PROCESS, 0, be5, 0, 0, 0]) == Ok(0)
                    && call(SYS_IOPRIO_GET, [IOPRIO_WHO_PROCESS, 0, 0, 0, 0, 0]) == Ok(be5)
                    && call(SYS_IOPRIO_GET, [IOPRIO_WHO_USER, 0, 0, 0, 0, 0]) == Ok(be5)
                    && call(SYS_IOPRIO_SET, [IOPRIO_WHO_PROCESS, 0, idle0, 0, 0, 0]) == Ok(0)
                    && call(SYS_IOPRIO_GET, [IOPRIO_WHO_PROCESS, 0, 0, 0, 0, 0]) == Ok(idle0),
            );
            // SAFETY: Ends the child cleanly with 0 iff every check passed.
            unsafe { _exit(if child_failures == 0 { 0 } else { 1 }) }
        }
        Ok(child) => {
            check(
                failures,
                b"ioprio fork/aggregation/privilege child passed",
                wait_child_status(child) == Some(0),
            );
        }
        Err(_) => check(failures, b"clone for ioprio checks", false),
    }

    // Group set + execve clears stored ioprio back to 0.
    check(
        failures,
        b"ioprio_set on PGRP sets caller to BE/3",
        call(SYS_IOPRIO_SET, [IOPRIO_WHO_PGRP, 0, be3, 0, 0, 0]) == Ok(0)
            && call(SYS_IOPRIO_GET, [IOPRIO_WHO_PROCESS, 0, 0, 0, 0, 0]) == Ok(be3),
    );
    match call(SYS_CLONE, [SIGCHLD, 0, 0, 0, 0, 0]) {
        Ok(0) => {
            if call(SYS_IOPRIO_GET, [IOPRIO_WHO_PROCESS, 0, 0, 0, 0, 0]) != Ok(be3) {
                // SAFETY: Fail explicitly if child did not inherit BE/3 before execve.
                unsafe { _exit(8) }
            }
            let path = b"/exec-child\0";
            let flag = b"--check-ioprio-exec\0";
            let argv: [*const u8; 3] = [path.as_ptr(), flag.as_ptr(), core::ptr::null()];
            let envp: [*const u8; 1] = [core::ptr::null()];
            let _ = call(
                SYS_EXECVE,
                [
                    path.as_ptr() as usize as c_long,
                    argv.as_ptr() as usize as c_long,
                    envp.as_ptr() as usize as c_long,
                    0,
                    0,
                    0,
                ],
            );
            // SAFETY: Reached only if execve failed.
            unsafe { _exit(9) }
        }
        Ok(child) => {
            check(
                failures,
                b"execve clears stored ioprio back to 0",
                wait_child_status(child) == Some(0),
            );
        }
        Err(_) => check(failures, b"clone for ioprio exec check", false),
    }
    let _ = call(SYS_IOPRIO_SET, [IOPRIO_WHO_PROCESS, 0, 0, 0, 0, 0]);
}

fn ptracer_checks(failures: &mut u32) {
    let me = call(SYS_GETPID, [0, 0, 0, 0, 0, 0]).unwrap_or(-1);
    check(
        failures,
        b"PR_SET_PTRACER with 0 returns 0",
        call(SYS_PRCTL, [PR_SET_PTRACER, 0, 0, 0, 0, 0]) == Ok(0),
    );
    check(
        failures,
        b"PR_SET_PTRACER with PR_SET_PTRACER_ANY returns 0",
        call(SYS_PRCTL, [PR_SET_PTRACER, PR_SET_PTRACER_ANY, 0, 0, 0, 0]) == Ok(0),
    );
    check(
        failures,
        b"PR_SET_PTRACER with a live pid returns 0",
        call(SYS_PRCTL, [PR_SET_PTRACER, me, 0, 0, 0, 0]) == Ok(0),
    );
    check(
        failures,
        b"PR_SET_PTRACER with a pid that does not exist is EINVAL",
        call(SYS_PRCTL, [PR_SET_PTRACER, MISSING_PID, 0, 0, 0, 0]) == Err(EINVAL),
    );
}

fn capbset_read_checks(failures: &mut u32) {
    check(
        failures,
        b"PR_CAPBSET_READ returns 1 for CAP_CHOWN (0)",
        call(SYS_PRCTL, [PR_CAPBSET_READ, 0, 0, 0, 0, 0]) == Ok(1),
    );
    check(
        failures,
        b"PR_CAPBSET_READ returns 1 for CAP_SYS_ADMIN (21)",
        call(SYS_PRCTL, [PR_CAPBSET_READ, CAP_SYS_ADMIN, 0, 0, 0, 0]) == Ok(1),
    );
    check(
        failures,
        b"PR_CAPBSET_READ returns 1 for CAP_LAST_CAP (40)",
        call(SYS_PRCTL, [PR_CAPBSET_READ, CAP_LAST_CAP, 0, 0, 0, 0]) == Ok(1),
    );
    check(
        failures,
        b"PR_CAPBSET_READ ignores extra arguments like Linux",
        call(SYS_PRCTL, [PR_CAPBSET_READ, 0, 1, 2, 3, 0]) == Ok(1),
    );
    check(
        failures,
        b"PR_CAPBSET_READ returns EINVAL for CAP_LAST_CAP + 1 (41)",
        call(SYS_PRCTL, [PR_CAPBSET_READ, CAP_LAST_CAP + 1, 0, 0, 0, 0]) == Err(EINVAL),
    );
    check(
        failures,
        b"PR_CAPBSET_READ returns EINVAL for -1",
        call(SYS_PRCTL, [PR_CAPBSET_READ, -1, 0, 0, 0, 0]) == Err(EINVAL),
    );
    check(
        failures,
        b"PR_CAPBSET_READ returns EINVAL for c_long::MIN",
        call(SYS_PRCTL, [PR_CAPBSET_READ, c_long::MIN, 0, 0, 0, 0]) == Err(EINVAL),
    );
    check(
        failures,
        b"PR_CAPBSET_READ returns EINVAL when upper 32 bits are set",
        call(SYS_PRCTL, [PR_CAPBSET_READ, 1_i64 << 32, 0, 0, 0, 0]) == Err(EINVAL),
    );
}

fn fork_checks(failures: &mut u32) {
    match call(SYS_CLONE, [SIGCHLD, 0, 0, 0, 0, 0]) {
        Ok(0) => {
            // SAFETY: The child ends here with its status, and it never returns to the caller.
            unsafe { _exit(CHILD_STATUS) }
        }
        Ok(child) => {
            let mut status = [0 as c_int; 1];
            let waited = call(
                SYS_WAIT4,
                [child, address(&mut status), 0, 0, 0, 0],
            );
            check(
                failures,
                b"clone(SIGCHLD, 0) creates a child that wait4 reports with status 7",
                waited == Ok(child) && (status[0] >> 8) & 0xff == CHILD_STATUS,
            );
        }
        Err(_) => check(failures, b"clone(SIGCHLD, 0) returns a child pid", false),
    }
}

#[unsafe(no_mangle)]
extern "C" fn main(argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    if argc >= 2 {
        return if call(SYS_IOPRIO_GET, [IOPRIO_WHO_PROCESS, 0, 0, 0, 0, 0]) == Ok(0) {
            0
        } else {
            1
        };
    }
    let mut failures = 0_u32;
    gettimeofday_checks(&mut failures);
    ioprio_checks(&mut failures);
    ptracer_checks(&mut failures);
    capbset_read_checks(&mut failures);
    fork_checks(&mut failures);
    if failures == 0 {
        say(b"HATOS K28 process: PASS\n");
        0
    } else {
        say(b"HATOS K28 process: FAIL\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K28 process: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
