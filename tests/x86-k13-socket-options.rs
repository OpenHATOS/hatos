//! Static musl /init for the x86-64 UEFI smoke of contract K13
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k13`. Firefox
//! creates its crash-reporter channel with `socketpair(AF_UNIX, SOCK_SEQPACKET, 0)`, then
//! `setsockopt(SOL_SOCKET, SO_PASSCRED)` and `fcntl(F_SETFL, O_NONBLOCK)`. If any of the three
//! fails, Firefox aborts with `can't create crash reporter socketpair()`. The fixture checks:
//!
//! - For both SOCK_STREAM and SOCK_SEQPACKET, `SO_PASSCRED` is accepted on an AF_UNIX socket,
//!   reads back as 1, and an unknown option returns ENOPROTOOPT.
//! - `O_NONBLOCK` set with `F_SETFL` is read back with `F_GETFL`.
#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_long, c_void},
    panic::PanicInfo,
};

#[link(name = "c")]
unsafe extern "C" {
    fn socketpair(domain: c_int, kind: c_int, protocol: c_int, pair: *mut c_int) -> c_int;
    fn setsockopt(fd: c_int, level: c_int, name: c_int, value: *const c_void, length: u32) -> c_int;
    fn getsockopt(fd: c_int, level: c_int, name: c_int, value: *mut c_void, length: *mut u32) -> c_int;
    fn fcntl(fd: c_int, command: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn __errno_location() -> *mut c_int;
    fn _exit(status: c_int) -> !;
}

const AF_UNIX: c_int = 1;
const SOCK_STREAM: c_int = 1;
const SOCK_SEQPACKET: c_int = 5;
const SOL_SOCKET: c_int = 1;
const SO_PASSCRED: c_int = 16;
/// A socket option number no kernel defines.
const UNKNOWN_SOCKET_OPTION: c_int = 0x7fff;
const F_GETFL: c_int = 3;
const F_SETFL: c_int = 4;
const O_NONBLOCK: c_int = 0x800;
const ENOPROTOOPT: c_int = 92;

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

fn errno() -> c_int {
    // SAFETY: musl returns a pointer to this thread's errno, which is always valid.
    unsafe { *__errno_location() }
}

/// `SO_PASSCRED` is accepted on an AF_UNIX socket of the given type and reads back as 1.
fn passcred_round_trip(kind: c_int) -> bool {
    let mut pair = [-1 as c_int; 2];
    // SAFETY: `pair` holds the two descriptors that socketpair writes.
    if unsafe { socketpair(AF_UNIX, kind, 0, pair.as_mut_ptr()) } != 0 {
        return false;
    }
    let one: c_int = 1;
    let mut value: c_int = 0;
    let mut length: u32 = 4;
    // SAFETY: The option value is a readable c_int of the stated length, and the output is a
    // writable c_int with its length.
    let set = unsafe { setsockopt(pair[0], SOL_SOCKET, SO_PASSCRED, (&raw const one).cast(), 4) };
    // SAFETY: As above; the output and its length are live for the call.
    let get = unsafe {
        getsockopt(pair[0], SOL_SOCKET, SO_PASSCRED, (&raw mut value).cast(), &raw mut length)
    };
    // SAFETY: Each descriptor is closed once, after its last use.
    unsafe {
        close(pair[0]);
        close(pair[1]);
    }
    set == 0 && get == 0 && value == 1 && length == 4
}

/// An unknown option on an AF_UNIX socket is refused with ENOPROTOOPT.
fn unknown_option_refused() -> bool {
    let mut pair = [-1 as c_int; 2];
    // SAFETY: `pair` holds the two descriptors that socketpair writes.
    if unsafe { socketpair(AF_UNIX, SOCK_STREAM, 0, pair.as_mut_ptr()) } != 0 {
        return false;
    }
    let one: c_int = 1;
    // SAFETY: The option value is a readable c_int of the stated length.
    let set = unsafe {
        setsockopt(pair[0], SOL_SOCKET, UNKNOWN_SOCKET_OPTION, (&raw const one).cast(), 4)
    };
    let refused = set == -1 && errno() == ENOPROTOOPT;
    // SAFETY: Each descriptor is closed once, after its last use.
    unsafe {
        close(pair[0]);
        close(pair[1]);
    }
    refused
}

/// `O_NONBLOCK` set with F_SETFL is read back with F_GETFL.
fn nonblocking_round_trip() -> bool {
    let mut pair = [-1 as c_int; 2];
    // SAFETY: `pair` holds the two descriptors that socketpair writes.
    if unsafe { socketpair(AF_UNIX, SOCK_SEQPACKET, 0, pair.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: fcntl takes a descriptor, a command and one integer argument.
    let set = unsafe { fcntl(pair[0], F_SETFL, O_NONBLOCK as c_long) };
    // SAFETY: As above, with no argument.
    let flags = unsafe { fcntl(pair[0], F_GETFL) };
    // SAFETY: Each descriptor is closed once, after its last use.
    unsafe {
        close(pair[0]);
        close(pair[1]);
    }
    set == 0 && flags != -1 && flags & O_NONBLOCK != 0
}

/// Reports a check that failed by name, so a failing run says which request was refused.
fn check(name: &[u8], passed: bool) -> bool {
    if !passed {
        say(b"HATOS K13 check failed: ");
        say(name);
        say(b"\n");
    }
    passed
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let passed = check(b"SO_PASSCRED on SOCK_STREAM", passcred_round_trip(SOCK_STREAM))
        & check(b"SO_PASSCRED on SOCK_SEQPACKET", passcred_round_trip(SOCK_SEQPACKET))
        & check(b"unknown option is ENOPROTOOPT", unknown_option_refused())
        & check(b"O_NONBLOCK with F_SETFL and F_GETFL", nonblocking_round_trip());
    if passed {
        say(b"HATOS K13 socket options: PASS\n");
        // SAFETY: Ends the fixture.
        unsafe { _exit(0) }
    }
    say(b"HATOS K13 socket options: FAIL\n");
    // SAFETY: Ends the fixture.
    unsafe { _exit(1) }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K13 socket options: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
