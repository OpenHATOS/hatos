//! Static musl /init for the x86-64 UEFI smoke of contract K7
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k7`. Each probe
//! asks for a feature HATOS does not have and must get the error K7 defines:
//!
//! - `prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, NULL)` returns EINVAL.
//! - `seccomp(2)` returns ENOSYS.
//! - `socket(AF_NETLINK, ...)` and `socket(AF_INET6, ...)` return EAFNOSUPPORT.
//! - `setsockopt` with an unknown option returns ENOPROTOOPT.
//! - `memfd_create` with a flag it does not implement returns EINVAL.
//!
//! The unknown `prctl` option is not probed here. Contract K8 pins it to ENOSYS in the gap
//! log, and Linux returns EINVAL. That disagreement is recorded in the kernel documentation.
#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_long, c_void},
    panic::PanicInfo,
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn prctl(option: c_int, ...) -> c_int;
    fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
    fn setsockopt(fd: c_int, level: c_int, name: c_int, value: *const c_void, length: u32) -> c_int;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn __errno_location() -> *mut c_int;
    fn _exit(status: c_int) -> !;
}

const PR_SET_SECCOMP: c_int = 22;
const SECCOMP_MODE_FILTER: c_long = 2;
const SECCOMP: c_long = 317;
const SECCOMP_SET_MODE_FILTER: c_long = 1;
const MEMFD_CREATE: c_long = 319;
/// A flag bit `memfd_create` does not implement (`MFD_HUGETLB` is bit 2; this bit is unassigned).
const UNIMPLEMENTED_MEMFD_FLAG: c_long = 0x100;
const AF_INET: c_int = 2;
const AF_NETLINK: c_int = 16;
const AF_INET6: c_int = 10;
const SOCK_STREAM: c_int = 1;
const SOCK_RAW: c_int = 3;
const SOL_SOCKET: c_int = 1;
/// A socket option number no kernel defines.
const UNKNOWN_SOCKET_OPTION: c_int = 0x7fff;
const EINVAL: c_int = 22;
const ENOSYS: c_int = 38;
const ENOPROTOOPT: c_int = 92;
const EAFNOSUPPORT: c_int = 97;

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

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let mut passed = true;
    // SAFETY: PR_SET_SECCOMP takes an integer mode and a NULL program pointer. The kernel
    // refuses the request without installing a filter.
    let seccomp_prctl = unsafe { prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER as c_int, 0 as *const c_void) };
    passed &= seccomp_prctl == -1 && errno() == EINVAL;
    // SAFETY: seccomp takes an operation, flags and a NULL argument. The kernel refuses it.
    let seccomp_call = unsafe { syscall(SECCOMP, SECCOMP_SET_MODE_FILTER, 0 as c_long, 0 as c_long) };
    passed &= refused(seccomp_call, ENOSYS);
    // SAFETY: socket takes three integers and creates no object when refused.
    let netlink = unsafe { socket(AF_NETLINK, SOCK_RAW, 0) };
    passed &= netlink == -1 && errno() == EAFNOSUPPORT;
    // SAFETY: socket takes three integers and creates no object when refused.
    let inet6 = unsafe { socket(AF_INET6, SOCK_STREAM, 0) };
    passed &= inet6 == -1 && errno() == EAFNOSUPPORT;
    // SAFETY: An IPv4 stream socket is valid to create. Its descriptor is closed below.
    let inet = unsafe { socket(AF_INET, SOCK_STREAM, 0) };
    passed &= inet >= 0;
    if inet >= 0 {
        let value: c_int = 1;
        // SAFETY: The option value is a readable c_int for the stated length.
        let set = unsafe {
            setsockopt(inet, SOL_SOCKET, UNKNOWN_SOCKET_OPTION, (&raw const value).cast(), 4)
        };
        passed &= set == -1 && errno() == ENOPROTOOPT;
        // SAFETY: inet is the descriptor created above and is not used after this call.
        unsafe { syscall(3, c_long::from(inet)) };
    }
    // SAFETY: The name is a NUL-terminated string, and the flag is refused before any file is created.
    let memfd = unsafe { syscall(MEMFD_CREATE, c"k7-probe".as_ptr(), UNIMPLEMENTED_MEMFD_FLAG) };
    passed &= refused(memfd, EINVAL);
    if passed {
        say(b"HATOS K7 probes: PASS\n");
        // SAFETY: Ends the fixture.
        unsafe { _exit(0) }
    }
    say(b"HATOS K7 probes: FAIL\n");
    // SAFETY: Ends the fixture.
    unsafe { _exit(1) }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K7 probes: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
