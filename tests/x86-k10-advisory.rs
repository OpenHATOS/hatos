//! Static musl /init for the x86-64 UEFI smoke of contract K10
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k10`. It checks:
//!
//! - `readahead(2)` on a regular file returns 0, on a descriptor that is not open it returns
//!   EBADF, and on a pipe it returns EINVAL (Linux: only regular files can be read ahead).
//! - `membarrier(2)` with `MEMBARRIER_CMD_QUERY` returns the mask of commands HATOS supports;
//!   a command outside the mask, and any flag, returns EINVAL.
//! - `PRIVATE_EXPEDITED` and `GLOBAL_EXPEDITED` return EPERM until the process registers
//!   for them, and succeed afterwards.
//! - A fork inherits the registration, and exec clears it. The exec'd image is this same
//!   binary, run with the argument `membarrier-after-exec`, which must then see EPERM.
#![no_std]
#![no_main]

use core::{
    ffi::{CStr, c_char, c_int, c_long},
    panic::PanicInfo,
    ptr,
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn pipe(descriptors: *mut c_int) -> c_int;
    fn waitpid(process: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn __errno_location() -> *mut c_int;
    fn _exit(status: c_int) -> !;
}

const CLOSE: c_long = 3;
const FORK: c_long = 57;
const EXECVE: c_long = 59;
const READAHEAD: c_long = 187;
const MEMBARRIER: c_long = 324;
const O_RDONLY: c_int = 0;
const EPERM: c_int = 1;
const EBADF: c_int = 9;
const EINVAL: c_int = 22;
/// A descriptor number the fixture never opens.
const UNOPENED_FD: c_long = 99;
const READ_LENGTH: c_long = 4096;
const MEMBARRIER_CMD_QUERY: c_long = 0;
const MEMBARRIER_CMD_GLOBAL: c_long = 1 << 0;
const MEMBARRIER_CMD_GLOBAL_EXPEDITED: c_long = 1 << 1;
const MEMBARRIER_CMD_REGISTER_GLOBAL_EXPEDITED: c_long = 1 << 2;
const MEMBARRIER_CMD_PRIVATE_EXPEDITED: c_long = 1 << 3;
const MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED: c_long = 1 << 4;
/// `MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE`, which HATOS does not support.
const MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE: c_long = 1 << 5;
/// The commands HATOS supports: the mask that QUERY returns.
const SUPPORTED_MASK: c_long = 0x1f;
/// Argument that makes the exec'd image run the post-exec probe instead of the whole fixture.
const AFTER_EXEC: &CStr = c"membarrier-after-exec";

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

fn errno() -> c_int {
    // SAFETY: musl returns a pointer to this thread's errno, which is always valid.
    unsafe { *__errno_location() }
}

/// True when the call failed and left `errno` at `expected`.
fn refused(result: c_long, expected: c_int) -> bool {
    result == -1 && errno() == expected
}

/// Reports a check that failed by name, so a failing run says which request was refused.
fn check(name: &[u8], passed: bool) -> bool {
    if !passed {
        say(b"HATOS K10 check failed: ");
        say(name);
        say(b"\n");
    }
    passed
}

fn barrier(command: c_long, flags: c_long) -> c_long {
    // SAFETY: membarrier takes a command, flags and a CPU number; no pointer is passed.
    unsafe { syscall(MEMBARRIER, command, flags, 0 as c_long) }
}

fn close(fd: c_long) {
    // SAFETY: Closes a descriptor this fixture opened.
    unsafe { syscall(CLOSE, fd) };
}

/// `readahead` on a regular file returns 0; a missing descriptor returns EBADF; a pipe returns EINVAL.
fn check_readahead() -> bool {
    // SAFETY: /init is a regular file in the initramfs, and the path is NUL-terminated.
    let file = unsafe { open(c"/init".as_ptr(), O_RDONLY) };
    if file < 0 {
        return false;
    }
    let mut ends = [-1 as c_int; 2];
    // SAFETY: `ends` holds the two descriptors that pipe writes.
    let piped = unsafe { pipe(ends.as_mut_ptr()) } == 0;
    // SAFETY: readahead takes a descriptor, an offset and a count; it reads no user memory.
    let on_file = unsafe { syscall(READAHEAD, c_long::from(file), 0 as c_long, READ_LENGTH) };
    // errno is read right after each call: a later failing call would overwrite it.
    // SAFETY: As above.
    let on_missing = unsafe { syscall(READAHEAD, UNOPENED_FD, 0 as c_long, READ_LENGTH) };
    let missing_refused = refused(on_missing, EBADF);
    let pipe_refused = piped && {
        // SAFETY: As above, for the read end of the pipe.
        let on_pipe = unsafe { syscall(READAHEAD, c_long::from(ends[0]), 0 as c_long, READ_LENGTH) };
        refused(on_pipe, EINVAL)
    };
    let passed = check(b"readahead on a regular file returns 0", on_file == 0)
        & check(b"readahead on a descriptor that is not open is EBADF", missing_refused)
        & check(b"readahead on a pipe is EINVAL", pipe_refused);
    if piped {
        close(c_long::from(ends[0]));
        close(c_long::from(ends[1]));
    }
    close(c_long::from(file));
    passed
}

/// QUERY returns the supported mask; GLOBAL always succeeds; unsupported commands and flags are EINVAL.
fn check_query() -> bool {
    barrier(MEMBARRIER_CMD_QUERY, 0) == SUPPORTED_MASK
        && barrier(MEMBARRIER_CMD_GLOBAL, 0) == 0
        && refused(barrier(MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE, 0), EINVAL)
        && refused(barrier(MEMBARRIER_CMD_QUERY, 1), EINVAL)
}

/// Before registration the expedited commands are refused with EPERM.
fn check_unregistered() -> bool {
    refused(barrier(MEMBARRIER_CMD_PRIVATE_EXPEDITED, 0), EPERM)
        && refused(barrier(MEMBARRIER_CMD_GLOBAL_EXPEDITED, 0), EPERM)
}

/// Registers for both expedited commands. Returns true when both registrations succeed.
fn register() -> bool {
    barrier(MEMBARRIER_CMD_REGISTER_GLOBAL_EXPEDITED, 0) == 0
        && barrier(MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED, 0) == 0
}

/// The expedited commands succeed in the calling process.
fn expedited_succeeds() -> bool {
    barrier(MEMBARRIER_CMD_GLOBAL_EXPEDITED, 0) == 0 && barrier(MEMBARRIER_CMD_PRIVATE_EXPEDITED, 0) == 0
}

/// Exit status of a child that exited normally with status 0.
fn exited_cleanly(status: c_int) -> bool {
    status & 0x7f == 0 && (status >> 8) & 0xff == 0
}

/// A fork inherits the registration.
fn check_inherited() -> bool {
    // SAFETY: fork takes no arguments. The child only checks the barrier and exits.
    let pid = unsafe { syscall(FORK) };
    if pid == 0 {
        // SAFETY: The child ends here, without returning into the parent's code.
        unsafe { _exit(if expedited_succeeds() { 0 } else { 1 }) }
    }
    if pid < 0 {
        return false;
    }
    let mut status: c_int = -1;
    // SAFETY: The status pointer refers to a live c_int for the duration of the call.
    let waited = unsafe { waitpid(pid as c_int, &raw mut status, 0) };
    waited == pid as c_int && exited_cleanly(status)
}

/// Exec clears the registration: the new image sees EPERM until it registers again.
fn check_exec_clears() -> bool {
    // SAFETY: fork takes no arguments. The child execs this binary with a probe argument.
    let pid = unsafe { syscall(FORK) };
    if pid == 0 {
        let args = [c"/exec-child".as_ptr(), AFTER_EXEC.as_ptr(), ptr::null()];
        let env = [ptr::null::<c_char>()];
        // SAFETY: The pathname and the null-terminated argument and environment vectors are live.
        unsafe { syscall(EXECVE, c"/exec-child".as_ptr(), args.as_ptr(), env.as_ptr()) };
        // SAFETY: Reached only when exec failed.
        unsafe { _exit(3) }
    }
    if pid < 0 {
        return false;
    }
    let mut status: c_int = -1;
    // SAFETY: The status pointer refers to a live c_int for the duration of the call.
    let waited = unsafe { waitpid(pid as c_int, &raw mut status, 0) };
    waited == pid as c_int && exited_cleanly(status)
}

/// The image that exec starts with the probe argument: the registration must be gone.
fn after_exec() -> c_int {
    if refused(barrier(MEMBARRIER_CMD_PRIVATE_EXPEDITED, 0), EPERM) {
        0
    } else {
        1
    }
}

#[unsafe(no_mangle)]
extern "C" fn main(argc: c_int, argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    if argc >= 2 {
        // SAFETY: The kernel passes argc pointers in argv, and argv[1] is a NUL-terminated string.
        let mode = unsafe { CStr::from_ptr(*argv.add(1)) };
        if mode == AFTER_EXEC {
            return after_exec();
        }
    }
    let passed = check_readahead()
        & check(b"membarrier QUERY, GLOBAL, unsupported command and flags", check_query())
        & check(b"expedited commands are EPERM before registration", check_unregistered())
        & check(b"registration succeeds", register())
        & check(b"expedited commands succeed after registration", expedited_succeeds())
        & check(b"fork inherits the registration", check_inherited())
        & check(b"exec clears the registration", check_exec_clears());
    if passed {
        say(b"HATOS K10 advisory and barrier: PASS\n");
        // SAFETY: Ends the fixture.
        unsafe { _exit(0) }
    }
    say(b"HATOS K10 advisory and barrier: FAIL\n");
    // SAFETY: Ends the fixture.
    unsafe { _exit(1) }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K10 advisory and barrier: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
