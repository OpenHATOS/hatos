//! Static musl /init for the x86-64 UEFI smoke of contract K20
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k20` on the plain
//! x86-uefi build, which has 32 process slots and 64 runnable tasks. It reproduces the condition
//! that refused fork in the Firefox run (issue #481): exited children that nobody has reaped
//! must not take live process slots.
//!
//! 1. Twenty children exit at once, and this process does not wait for them, so they stay
//!    unreaped. A short sleep lets them run.
//! 2. Sixteen children are then forked, without a pause between forks, so all sixteen are alive
//!    at the same time. Each fork must succeed. On Linux a zombie is not a live task, so the
//!    fork limit counts live tasks only.
//! 3. Each live child sleeps and exits. This process reaps all thirty-six children, one wait
//!    each, and then `wait` reports that no child is left.
//!
//! Before K20 the exited children were subtracted from the 32 slots, leaving 12, so the thirteenth
//! live fork was refused with EAGAIN.
#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_long},
    panic::PanicInfo,
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn nanosleep(request: *const Timespec, remaining: *mut Timespec) -> c_int;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn __errno_location() -> *mut c_int;
    fn _exit(status: c_int) -> !;
}

/// The C `struct timespec` on x86-64.
#[repr(C)]
struct Timespec {
    seconds: c_long,
    nanoseconds: c_long,
}

const SYS_FORK: c_long = 57;
const ZERO: c_long = 0;
const ECHILD: c_int = 10;
/// Children that exit and stay unreaped.
const EXITED: usize = 20;
/// Children that are alive at the same time.
const LIVE: usize = 16;
/// Long enough that every live child is still alive while the parent forks the rest.
const LIVE_NANOSECONDS: c_long = 1_000_000_000;
/// Long enough for the exiting children to run before the parent forks the live ones.
const PAUSE_NANOSECONDS: c_long = 100_000_000;

fn errno() -> c_int {
    // SAFETY: musl returns a pointer to this thread's errno, which is always valid.
    unsafe { *__errno_location() }
}

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

/// Sleeps for `nanoseconds`. A sleep lets the children that are queued run.
fn pause(nanoseconds: c_long) {
    let request = Timespec {
        seconds: 0,
        nanoseconds,
    };
    // SAFETY: The request is a readable Timespec for the call, and no remainder is wanted.
    unsafe { nanosleep(&raw const request, core::ptr::null_mut()) };
}

/// Forks one child. The child runs `child_body`, which does not return. Returns the child's pid,
/// or -1 with errno set in the parent.
fn fork_child(child_body: fn() -> !) -> c_long {
    // SAFETY: fork takes no arguments and returns in both processes. The child only calls
    // `child_body`, which does not return.
    let pid = unsafe { syscall(SYS_FORK, ZERO, ZERO, ZERO, ZERO, ZERO, ZERO) };
    if pid == 0 {
        child_body();
    }
    pid
}

fn exit_now() -> ! {
    // SAFETY: _exit ends the calling process and does not return.
    unsafe { _exit(0) }
}

fn live_child() -> ! {
    pause(LIVE_NANOSECONDS);
    exit_now()
}

/// Reaps one child. Returns true when a child was reaped and its exit status is zero.
fn reap_one() -> bool {
    let mut status: c_int = -1;
    // SAFETY: `status` is a writable c_int for the duration of the call.
    let reaped = unsafe { waitpid(-1, &raw mut status, 0) };
    reaped > 0 && status == 0
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let mut passed = true;
    for _ in 0..EXITED {
        let pid = fork_child(exit_now);
        passed &= pid > 0;
    }
    pause(PAUSE_NANOSECONDS);
    let mut first_refused = 0;
    for index in 0..LIVE {
        let pid = fork_child(live_child);
        if pid < 0 {
            if first_refused == 0 {
                first_refused = index + 1;
            }
            passed = false;
        }
    }
    if first_refused != 0 {
        say(b"HATOS K20 fork zombies: live fork refused, index ");
        report_number(first_refused);
        say(b"\n");
    }
    for _ in 0..EXITED + LIVE {
        passed &= reap_one();
    }
    // With every child reaped, a wait finds no child.
    let mut status: c_int = 0;
    // SAFETY: `status` is a writable c_int for the duration of the call.
    let none = unsafe { waitpid(-1, &raw mut status, 0) };
    passed &= none == -1 && errno() == ECHILD;
    if passed {
        say(b"HATOS K20 fork zombies: PASS\n");
        0
    } else {
        say(b"HATOS K20 fork zombies: FAIL\n");
        1
    }
}

/// Writes a small decimal number, for the index of a refused fork.
fn report_number(value: usize) {
    let mut digits = [0u8; 4];
    let mut length = 0;
    let mut rest = value;
    loop {
        digits[length] = b'0' + (rest % 10) as u8;
        length += 1;
        rest /= 10;
        if rest == 0 || length == digits.len() {
            break;
        }
    }
    digits[..length].reverse();
    say(&digits[..length]);
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
