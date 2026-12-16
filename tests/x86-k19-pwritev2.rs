//! Static musl /init for the x86-64 UEFI smoke of contract K19
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k19`. It works on
//! an anonymous memfd, so no filesystem is needed. It checks:
//!
//! - `pwritev2(fd, iov, 2, 4, 0, 0)` gathers two iovecs and writes them at offset 4, returns the
//!   total of 11, and leaves the file position at 0. A `pread` at 0 sees the bytes at 4.
//! - A position of -1 (all ones) writes at the current position, which is 0 here, and advances
//!   the position by the length written. `lseek(fd, 0, SEEK_CUR)` then returns 3.
//! - A negative position other than -1 returns EINVAL. A nonzero flag (RWF_NOWAIT) returns
//!   EOPNOTSUPP, and the flag is checked before the position.
//! - A descriptor that is not open returns EBADF. An iovec count above IOV_MAX returns EINVAL,
//!   and a null iovec array with a count of 1 returns EFAULT.
//! - The file holds the bytes that the checks wrote, in order.
#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_long, c_void},
    panic::PanicInfo,
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn __errno_location() -> *mut c_int;
    fn _exit(status: c_int) -> !;
}

const CLOSE: c_long = 3;
const LSEEK: c_long = 8;
const PREAD64: c_long = 17;
const MEMFD_CREATE: c_long = 319;
const PWRITEV2: c_long = 328;
const SEEK_CUR: c_long = 1;
const RWF_NOWAIT: u64 = 0x8;
const EBADF: c_int = 9;
const EFAULT: c_int = 14;
const EINVAL: c_int = 22;
const EOPNOTSUPP: c_int = 95;
const IOV_MAX: u64 = 1024;
const MINUS_ONE: u64 = u64::MAX;

/// The kernel's `struct iovec`.
#[repr(C)]
struct IoVec {
    base: *const u8,
    length: usize,
}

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
        say(b"HATOS K19 check failed: ");
        say(name);
        say(b"\n");
    }
    passed
}

/// `pwritev2` with a position split into its low and high halves, as the syscall takes it.
fn pwritev2(fd: c_long, vectors: *const IoVec, count: u64, position: u64, flags: u64) -> c_long {
    // SAFETY: The caller passes a vector array that stays live for the call. The kernel reads
    // each iovec and checks its range, so a bad pointer is refused with EFAULT, not a fault here.
    unsafe {
        syscall(
            PWRITEV2,
            fd,
            vectors,
            count,
            position,
            0 as c_long,
            flags,
        )
    }
}

/// Reads `length` bytes at `offset` into `buffer`, and returns the count the kernel reports.
fn pread(fd: c_long, buffer: &mut [u8], offset: u64) -> c_long {
    // SAFETY: The buffer is writable for its whole length, and the kernel writes at most that.
    unsafe {
        syscall(
            PREAD64,
            fd,
            buffer.as_mut_ptr() as *mut c_void,
            buffer.len(),
            offset,
        )
    }
}

fn file_position(fd: c_long) -> c_long {
    // SAFETY: lseek takes no user memory.
    unsafe { syscall(LSEEK, fd, 0 as c_long, SEEK_CUR) }
}

fn vector(bytes: &'static [u8]) -> IoVec {
    IoVec {
        base: bytes.as_ptr(),
        length: bytes.len(),
    }
}

fn run() -> bool {
    // SAFETY: memfd_create takes a NUL-terminated name, and c"..." is one.
    let fd = unsafe { syscall(MEMFD_CREATE, c"k19-pwritev2".as_ptr() as *const c_char, 0 as c_long) };
    if !check(b"memfd_create returns a descriptor", fd >= 0) {
        return false;
    }
    let mut passed = true;

    // Offset form: two iovecs at offset 4. The total is 11 and the position stays 0.
    let pair = [vector(b"hello"), vector(b" world")];
    let wrote = pwritev2(fd, pair.as_ptr(), 2, 4, 0);
    passed &= check(b"pwritev2 at offset 4 returns the total of two iovecs", wrote == 11);
    passed &= check(b"an offset write leaves the file position at 0", file_position(fd) == 0);

    // Current-position form: position -1 writes "abc" at 0 and advances the position to 3.
    let single = [vector(b"abc")];
    let wrote = pwritev2(fd, single.as_ptr(), 1, MINUS_ONE, 0);
    passed &= check(b"pwritev2 at position -1 returns the length written", wrote == 3);
    passed &= check(b"position -1 advances the file position to 3", file_position(fd) == 3);

    // Refusals.
    let negative = (-2i64) as u64;
    let refused_offset = pwritev2(fd, single.as_ptr(), 1, negative, 0);
    passed &= check(b"a negative offset other than -1 returns EINVAL", refused(refused_offset, EINVAL));
    let refused_flag = pwritev2(fd, single.as_ptr(), 1, 0, RWF_NOWAIT);
    passed &= check(b"a nonzero flag returns EOPNOTSUPP", refused(refused_flag, EOPNOTSUPP));
    let flag_first = pwritev2(fd, single.as_ptr(), 1, negative, RWF_NOWAIT);
    passed &= check(b"a flag is checked before a bad offset", refused(flag_first, EOPNOTSUPP));
    let closed = pwritev2(99, single.as_ptr(), 1, 0, 0);
    passed &= check(b"a descriptor that is not open returns EBADF", refused(closed, EBADF));
    let too_many = pwritev2(fd, single.as_ptr(), IOV_MAX + 1, 0, 0);
    passed &= check(b"an iovec count above IOV_MAX returns EINVAL", refused(too_many, EINVAL));
    let null_vectors = pwritev2(fd, core::ptr::null(), 1, 0, 0);
    passed &= check(b"a null iovec array returns EFAULT", refused(null_vectors, EFAULT));

    // The refusals wrote nothing, so the file holds the two successful writes only.
    let mut contents = [0xffu8; 15];
    let read = pread(fd, &mut contents, 0);
    passed &= check(b"pread returns the 15 bytes written", read == 15);
    passed &= check(
        b"the file holds \"abc\\0hello world\"",
        &contents == b"abc\0hello world",
    );

    // SAFETY: close takes a descriptor value only.
    unsafe { syscall(CLOSE, fd) };
    passed
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    if run() {
        say(b"HATOS K19 pwritev2: PASS\n");
        // SAFETY: _exit ends the process and never returns.
        unsafe { _exit(0) }
    }
    say(b"HATOS K19 pwritev2: FAIL\n");
    // SAFETY: _exit ends the process and never returns.
    unsafe { _exit(1) }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    say(b"HATOS K19 pwritev2: panic\n");
    // SAFETY: _exit ends the process and never returns.
    unsafe { _exit(2) }
}
