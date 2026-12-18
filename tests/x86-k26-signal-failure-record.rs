//! Static musl /init for the x86-64 UEFI smoke of contract K26
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k26`. Each case
//! forks a child and waits for it. A child that ends by a signal it does not handle must leave one
//! failure record on the serial console:
//!
//! 1. SIGSEGV sent with `kill`, SIGKILL, SIGABRT and SIGTERM, each with its default action.
//!
//! Three children must leave no record:
//!
//! 2. one that exits with status 0,
//! 3. one that runs its SIGUSR1 handler, which exits with status 7,
//! 4. one that ignores SIGTERM and exits with status 0.
//!
//! This fixture checks each child's wait status. The script checks the serial log: the records
//! name the four signals of cases 1, in that order, and no other process.
#![no_std]
#![no_main]

use core::{
    ffi::{c_int, c_long},
    panic::PanicInfo,
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn signal(signal: c_int, handler: usize) -> usize;
    fn getpid() -> c_int;
    fn _exit(status: c_int) -> !;
}

const SYS_FORK: c_long = 57;
const SYS_KILL: c_long = 62;
const ZERO: c_long = 0;
const SIGKILL: c_int = 9;
const SIGUSR1: c_int = 10;
const SIGSEGV: c_int = 11;
const SIGTERM: c_int = 15;
const SIGABRT: c_int = 6;
/// The handler's exit status: it ran.
const HANDLED_STATUS: c_int = 7;
/// Exit status of a child whose `kill` returned an error, so the signal was not sent.
const KILL_REFUSED: c_int = 3;
/// Exit status of a child that continued past a signal it should have died from.
const SURVIVED: c_int = 8;

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

/// Forks one child. The child runs `child_body`, which does not return. Returns the child's pid,
/// or -1 with errno set in the parent.
fn fork_child(child_body: fn() -> !) -> c_int {
    // SAFETY: fork takes no arguments and returns in both processes. The child only calls
    // `child_body`, which does not return.
    let pid = unsafe { syscall(SYS_FORK, ZERO, ZERO, ZERO, ZERO, ZERO, ZERO) };
    if pid == 0 {
        child_body();
    }
    pid as c_int
}

/// Sends `signal` to the calling process. The signal is delivered when the call returns, so a
/// child that the signal kills never reaches the code after the call.
fn kill_self(signal: c_int) -> c_long {
    // SAFETY: kill reads no memory. The pid is the calling process.
    unsafe { syscall(SYS_KILL, c_long::from(getpid()), c_long::from(signal)) }
}

/// Child: sends SIGSEGV with `kill`, which the kernel delivers with its default action.
fn kill_segv() -> ! {
    let sent = kill_self(SIGSEGV) == 0;
    // SAFETY: _exit ends the calling child.
    unsafe { _exit(if sent { SURVIVED } else { KILL_REFUSED }) }
}

/// Child: SIGKILL with its default action.
fn kill_kill() -> ! {
    let sent = kill_self(SIGKILL) == 0;
    // SAFETY: _exit ends the calling child.
    unsafe { _exit(if sent { SURVIVED } else { KILL_REFUSED }) }
}

/// Child: SIGABRT with its default action.
fn kill_abrt() -> ! {
    let sent = kill_self(SIGABRT) == 0;
    // SAFETY: _exit ends the calling child.
    unsafe { _exit(if sent { SURVIVED } else { KILL_REFUSED }) }
}

/// Child: SIGTERM with its default action.
fn kill_term() -> ! {
    let sent = kill_self(SIGTERM) == 0;
    // SAFETY: _exit ends the calling child.
    unsafe { _exit(if sent { SURVIVED } else { KILL_REFUSED }) }
}

/// Child: exits normally.
fn exit_zero() -> ! {
    // SAFETY: _exit ends the calling child.
    unsafe { _exit(0) }
}

extern "C" fn on_user_signal(_signal: c_int) {
    // SAFETY: _exit ends the calling child from its handler.
    unsafe { _exit(HANDLED_STATUS) }
}

/// Child: handles SIGUSR1 and sends it to itself. The handler exits, so the child never returns
/// from the call.
fn handled() -> ! {
    // SAFETY: Installs a handler that only calls _exit. The handler address is a valid function.
    let handler: extern "C" fn(c_int) = on_user_signal;
    // SAFETY: The handler is a valid `extern "C"` function that only calls _exit.
    unsafe { signal(SIGUSR1, handler as *const () as usize) };
    kill_self(SIGUSR1);
    // SAFETY: _exit ends the calling child.
    unsafe { _exit(SURVIVED) }
}

/// Child: ignores SIGTERM, then sends it to itself. The child survives and exits with status 0.
fn ignored() -> ! {
    // SAFETY: SIG_IGN (1) is a valid disposition for SIGTERM.
    unsafe { signal(SIGTERM, 1) };
    kill_self(SIGTERM);
    // SAFETY: _exit ends the calling child.
    unsafe { _exit(0) }
}

/// What a child must do: die by `signal`, or exit with `status`.
#[derive(Clone, Copy)]
enum Outcome {
    Killed(c_int),
    Exited(c_int),
}

/// Waits for `pid` and checks its wait status against `outcome`.
fn reaped_as(pid: c_int, outcome: Outcome) -> bool {
    if pid <= 0 {
        return false;
    }
    let mut status: c_int = -1;
    // SAFETY: `status` is a writable c_int for the duration of the call.
    let reaped = unsafe { waitpid(pid, &raw mut status, 0) };
    if reaped != pid {
        return false;
    }
    match outcome {
        Outcome::Killed(signal) => status & 0x7f == signal,
        Outcome::Exited(code) => status & 0x7f == 0 && (status >> 8) & 0xff == code,
    }
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const u8, _env: *const *const u8) -> c_int {
    // Cases 1: the records the kernel must write, in this order.
    let deaths: [(fn() -> !, Outcome); 4] = [
        (kill_segv, Outcome::Killed(SIGSEGV)),
        (kill_kill, Outcome::Killed(SIGKILL)),
        (kill_abrt, Outcome::Killed(SIGABRT)),
        (kill_term, Outcome::Killed(SIGTERM)),
    ];
    // Cases 2 to 4: no record.
    let quiet: [(fn() -> !, Outcome); 3] = [
        (exit_zero, Outcome::Exited(0)),
        (handled, Outcome::Exited(HANDLED_STATUS)),
        (ignored, Outcome::Exited(0)),
    ];
    let mut passed = true;
    for (child, outcome) in deaths.into_iter().chain(quiet) {
        let pid = fork_child(child);
        if !reaped_as(pid, outcome) {
            passed = false;
            say(b"HATOS K26 signal failure record: child status wrong\n");
        }
    }
    if passed {
        say(b"HATOS K26 signal failure record: PASS\n");
        0
    } else {
        say(b"HATOS K26 signal failure record: FAIL\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
