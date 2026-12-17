//! Static musl /init for the x86-64 UEFI smoke of `/proc/hatos/events` and
//! `/proc/hatos/panic-target` (docs/kernel-build.md, panic target).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=hatos-proc`.
//! The boot has no NIC and no `hatos.panic=`, so the kernel event ring is normally empty, but
//! the fixture does not rely on it: it first reads past any records already there. As root
//! it checks that:
//!
//! - `/proc/hatos/events` opens only for reading and `/proc/hatos/panic-target` only for
//!   writing;
//! - reading past the records already in the ring ends with a read of 0;
//! - a write of invalid text fails with `EINVAL`, and a valid `ip=`/`port=` write is accepted;
//! - the accepted target appears as one `log`/`info` record, `msg=panic target
//!   10.9.8.7:6600 source=file`, and the next read returns 0;
//! - a buffer too small for the next record fails with `EINVAL` and keeps the record for a
//!   later read.
#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_void},
    panic::PanicInfo,
};

#[link(name = "c")]
unsafe extern "C" {
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn read(fd: c_int, buffer: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, data: *const c_void, count: usize) -> isize;
    fn mount(
        source: *const c_char,
        target: *const c_char,
        kind: *const c_char,
        flags: usize,
        data: *const c_void,
    ) -> c_int;
    fn __errno_location() -> *mut c_int;
    fn _exit(status: c_int) -> !;
}

const O_RDONLY: c_int = 0;
const O_WRONLY: c_int = 1;
const EACCES: c_int = 13;
const EINVAL: c_int = 22;
const EVENTS: &core::ffi::CStr = c"/proc/hatos/events";
const TARGET: &core::ffi::CStr = c"/proc/hatos/panic-target";

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr().cast(), message.len()) };
}

/// Prints `label` when a check fails, and returns the check's result.
fn check(label: &[u8], passed: bool) -> bool {
    if !passed {
        say(b"HATOS hatos-proc failed: ");
        say(label);
        say(b"\n");
    }
    passed
}

fn errno() -> c_int {
    // SAFETY: musl returns a pointer to this thread's errno, which is always valid.
    unsafe { *__errno_location() }
}

fn open_path(path: &core::ffi::CStr, flags: c_int) -> c_int {
    // SAFETY: `path` is NUL-terminated and outlives the call.
    unsafe { open(path.as_ptr(), flags) }
}

fn read_into(fd: c_int, buffer: &mut [u8]) -> isize {
    // SAFETY: The buffer is writable for its whole length.
    unsafe { read(fd, buffer.as_mut_ptr().cast(), buffer.len()) }
}

fn write_text(fd: c_int, text: &[u8]) -> isize {
    // SAFETY: The text is readable for its whole length.
    unsafe { write(fd, text.as_ptr().cast(), text.len()) }
}

fn mount_proc() -> bool {
    // SAFETY: All three names are NUL-terminated static C strings, and no data is passed.
    unsafe {
        mount(
            c"proc".as_ptr(),
            c"/proc".as_ptr(),
            c"proc".as_ptr(),
            0,
            core::ptr::null(),
        ) == 0
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// The next record from `events`, checked to be the `info` record for `target`.
fn check_target_record(events: c_int, target: &[u8]) -> bool {
    let mut buffer = [0_u8; 512];
    let count = read_into(events, &mut buffer);
    let Ok(count) = usize::try_from(count) else {
        return check(b"read target record", false);
    };
    let record = &buffer[..count];
    check(b"record header", record.starts_with(b"HATOS1 kind=log sev=info "))
        && check(b"record message", contains(record, target))
        && check(b"record ends with a newline", record.ends_with(b"\n"))
}

fn run() -> bool {
    if !check(b"mount procfs at /proc", mount_proc()) {
        return false;
    }
    let wrong_events = open_path(EVENTS, O_WRONLY);
    let wrong_events_errno = errno();
    let wrong_target = open_path(TARGET, O_RDONLY);
    let wrong_target_errno = errno();
    if !(check(b"events refuses writing", wrong_events < 0 && wrong_events_errno == EACCES)
        && check(b"panic-target refuses reading", wrong_target < 0 && wrong_target_errno == EACCES))
    {
        return false;
    }
    let events = open_path(EVENTS, O_RDONLY);
    let target = open_path(TARGET, O_WRONLY);
    if !check(b"open both files", events >= 0 && target >= 0) {
        return false;
    }
    let mut buffer = [0_u8; 512];
    // Older records (at most the 256 the ring holds, plus one `# lost` line) come first.
    let caught_up = (0..=257).any(|_| read_into(events, &mut buffer) == 0);
    if !check(b"caught up with the ring reads 0", caught_up) {
        return false;
    }
    let garbage = write_text(target, b"garbage\n");
    let garbage_errno = errno();
    let good = b"ip=10.9.8.7\nport=6600\n";
    if !(check(b"garbage is EINVAL", garbage < 0 && garbage_errno == EINVAL)
        && check(b"valid target accepted", write_text(target, good) == good.len() as isize)
        && check_target_record(events, b"\nmsg=panic target 10.9.8.7:6600 source=file")
        && check(b"caught up reads 0", read_into(events, &mut buffer) == 0))
    {
        return false;
    }
    let next = b"ip=10.9.8.8\nport=6601\n";
    if !check(b"second target accepted", write_text(target, next) == next.len() as isize) {
        return false;
    }
    let mut small = [0_u8; 8];
    let short = read_into(events, &mut small);
    let short_errno = errno();
    check(b"short buffer is EINVAL", short < 0 && short_errno == EINVAL)
        && check_target_record(events, b"\nmsg=panic target 10.9.8.8:6601 source=file")
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    if run() {
        say(b"HATOS hatos-proc: PASS\n");
        // SAFETY: Ends the fixture.
        unsafe { _exit(0) }
    }
    say(b"HATOS hatos-proc: FAIL\n");
    // SAFETY: Ends the fixture.
    unsafe { _exit(1) }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS hatos-proc: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
