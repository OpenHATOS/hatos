//! Static musl /init for the x86-64 UEFI smoke of the user namespace (ADR 0011, stage 1; issue #605).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k30`. As an
//! unprivileged user (uid 1000) it checks, with the errnos Linux gives:
//!
//! - `unshare(CLONE_NEWUSER)` succeeds, and the task keeps its uid.
//! - **The safety rule:** before and after entering the namespace, a global `mount` is `EPERM`.
//!   The namespace gives no power over the global mount tree.
//! - `unshare(CLONE_NEWNS)` is `ENOSYS` (not implemented in this stage), and an unknown flag is
//!   `EINVAL`.
//! - `clone(CLONE_NEWUSER|SIGCHLD)` makes a child in a new namespace that `wait4` reports.
//! - `/proc/self/uid_map`, `gid_map` and `setgroups` take the maps an unprivileged owner may write, and
//!   refuse the rest. A parent writes its child's map, as `bwrap` does.
//! - 100 children in new namespaces, one after another, all succeed: a namespace that no task
//!   is in is reclaimed.
//! - A task that nests namespaces without end is refused with `ENOSPC` after 16, the limit for
//!   one owner, and does not hang.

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
    fn read(fd: c_int, data: *mut u8, length: usize) -> isize;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn sched_yield() -> c_int;
    fn __errno_location() -> *mut c_int;
    fn _exit(status: c_int) -> !;
}

const SYS_MOUNT: c_long = 165;
const SYS_CLONE: c_long = 56;
const SYS_WAIT4: c_long = 61;
const SYS_GETUID: c_long = 102;
const SYS_SETUID: c_long = 105;
const SYS_UNSHARE: c_long = 272;

const SIGCHLD: c_long = 17;
const CLONE_NEWUSER: c_long = 0x1000_0000;
const CLONE_NEWNS: c_long = 0x0002_0000;
const USER: c_long = 1000;

const O_RDWR: c_int = 2;
const EPERM: c_int = 1;
const EINVAL: c_int = 22;
const ENOSYS: c_int = 38;
const ENOSPC: c_int = 28;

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
        say(b"HATOS K30 user namespaces: FAIL ");
        say(label);
        say(b"\n");
        *failures += 1;
    }
}

/// A global `mount` that only a privileged task may make. It is refused before it looks at the
/// arguments that matter.
fn global_mount() -> Result<c_long, c_int> {
    call(SYS_MOUNT, [b"none\0".as_ptr() as c_long, b"/\0".as_ptr() as c_long, b"tmpfs\0".as_ptr() as c_long, 0, 0, 0])
}

/// Runs `body` in a forked child and reports whether it exited with status 0.
fn in_child(body: fn() -> c_int) -> bool {
    match call(SYS_CLONE, [SIGCHLD, 0, 0, 0, 0, 0]) {
        Ok(0) => {
            let status = body();
            // SAFETY: The child ends here and never returns to the caller.
            unsafe { _exit(status) }
        }
        Ok(child) => {
            let mut status = [0 as c_int; 1];
            call(SYS_WAIT4, [child, address(&mut status), 0, 0, 0, 0]) == Ok(child) && status[0] == 0
        }
        Err(_) => false,
    }
}

/// Writes `text` to the proc file `path`. Returns the errno on failure.
fn write_file(path: &[u8], text: &[u8]) -> Result<(), c_int> {
    // SAFETY: `path` ends with a NUL and `text` is a valid slice.
    unsafe {
        let fd = open(path.as_ptr().cast(), O_RDWR);
        if fd < 0 {
            return Err(*__errno_location());
        }
        let written = write(fd, text.as_ptr(), text.len());
        let error = if written < 0 { *__errno_location() } else { 0 };
        close(fd);
        if written < 0 { Err(error) } else { Ok(()) }
    }
}

/// Whether the proc file `path` reads as exactly `want`.
fn file_is(path: &[u8], want: &[u8]) -> bool {
    let mut buffer = [0u8; 64];
    // SAFETY: `path` ends with a NUL and the buffer is local.
    unsafe {
        let fd = open(path.as_ptr().cast(), 0);
        if fd < 0 {
            return false;
        }
        let count = read(fd, buffer.as_mut_ptr(), buffer.len());
        close(fd);
        count >= 0 && &buffer[..count as usize] == want
    }
}

unsafe fn mount_proc() -> bool {
    call(SYS_MOUNT, [b"proc\0".as_ptr() as c_long, b"/proc\0".as_ptr() as c_long, b"proc\0".as_ptr() as c_long, 0, 0, 0]) == Ok(0)
}

fn child_checks() -> c_int {
    let mut failed = 0;
    let mut note = |passed: bool, label: &[u8]| {
        if !passed {
            say(b"HATOS K30 user namespaces: FAIL ");
            say(label);
            say(b"\n");
            failed += 1;
        }
    };
    note(call(SYS_SETUID, [USER, 0, 0, 0, 0, 0]) == Ok(0), b"setuid to the test user");
    note(global_mount() == Err(EPERM), b"a global mount is EPERM before the namespace");
    note(call(SYS_UNSHARE, [CLONE_NEWUSER, 0, 0, 0, 0, 0]) == Ok(0), b"unshare(CLONE_NEWUSER) succeeds");
    note(call(SYS_GETUID, [0; 6]) == Ok(USER), b"the uid is unchanged inside the namespace");
    note(global_mount() == Err(EPERM), b"a global mount is still EPERM inside the namespace");
    note(call(SYS_UNSHARE, [CLONE_NEWNS, 0, 0, 0, 0, 0]) == Err(ENOSYS), b"unshare(CLONE_NEWNS) is ENOSYS");
    note(call(SYS_UNSHARE, [0x0000_0001, 0, 0, 0, 0, 0]) == Err(EINVAL), b"an unknown unshare flag is EINVAL");
    note(call(SYS_UNSHARE, [CLONE_NEWUSER, 0, 0, 0, 0, 0]) == Ok(0), b"a namespace nests");
    note(global_mount() == Err(EPERM), b"a global mount is EPERM in a nested namespace");
    failed
}

fn clone_checks() -> c_int {
    let mut failed = 0;
    if call(SYS_SETUID, [USER, 0, 0, 0, 0, 0]) != Ok(0) {
        return 1;
    }
    // One child in a new namespace, then many in a row: each exits before the next starts.
    for round in 0..101 {
        match call(SYS_CLONE, [CLONE_NEWUSER | SIGCHLD, 0, 0, 0, 0, 0]) {
            Ok(0) => {
                // SAFETY: The child ends here, with the namespace refused for a global mount.
                unsafe { _exit(if global_mount() == Err(EPERM) { 0 } else { 3 }) }
            }
            Ok(child) => {
                let mut status = [0 as c_int; 1];
                let waited = call(SYS_WAIT4, [child, address(&mut status), 0, 0, 0, 0]);
                if waited != Ok(child) || status[0] != 0 {
                    say(b"HATOS K30 user namespaces: FAIL clone(CLONE_NEWUSER) child\n");
                    failed += 1;
                    break;
                }
            }
            Err(_) => {
                say(b"HATOS K30 user namespaces: FAIL clone(CLONE_NEWUSER) was refused\n");
                failed += 1;
                let _ = round;
                break;
            }
        }
    }
    failed
}

fn nesting_checks() -> c_int {
    if call(SYS_SETUID, [USER, 0, 0, 0, 0, 0]) != Ok(0) {
        return 1;
    }
    let mut made = 0;
    let mut last = Ok(0);
    while made < 40 {
        last = call(SYS_UNSHARE, [CLONE_NEWUSER, 0, 0, 0, 0, 0]);
        if last != Ok(0) {
            break;
        }
        made += 1;
    }
    if last == Err(ENOSPC) && (16..=32).contains(&made) {
        0
    } else {
        say(b"HATOS K30 user namespaces: FAIL endless nesting is not refused with ENOSPC\n");
        1
    }
}

fn map_checks() -> c_int {
    let mut failed = 0;
    let mut note = |passed: bool, label: &[u8]| {
        if !passed {
            say(b"HATOS K30 user namespaces: FAIL ");
            say(label);
            say(b"\n");
            failed += 1;
        }
    };
    note(call(SYS_SETUID, [USER, 0, 0, 0, 0, 0]) == Ok(0), b"setuid to the test user");
    note(
        file_is(b"/proc/self/uid_map\0", b"         0          0 4294967295\n"),
        b"the initial namespace shows the identity map",
    );
    note(call(SYS_UNSHARE, [CLONE_NEWUSER, 0, 0, 0, 0, 0]) == Ok(0), b"unshare");
    note(file_is(b"/proc/self/uid_map\0", b""), b"a new namespace has an empty uid_map");
    note(write_file(b"/proc/self/uid_map\0", b"0 1001 1\n") == Err(EPERM), b"mapping another uid is EPERM");
    note(write_file(b"/proc/self/uid_map\0", b"0 1000 2\n") == Err(EPERM), b"mapping two uids is EPERM");
    note(write_file(b"/proc/self/gid_map\0", b"0 0 1\n") == Err(EPERM), b"a gid map before setgroups deny is EPERM");
    note(write_file(b"/proc/self/uid_map\0", b"0 1000 1\n") == Ok(()), b"mapping its own uid works");
    note(
        file_is(b"/proc/self/uid_map\0", b"         0       1000          1\n"),
        b"the uid_map reads back",
    );
    note(write_file(b"/proc/self/uid_map\0", b"0 1000 1\n") == Err(EPERM), b"a second write is EPERM");
    note(write_file(b"/proc/self/setgroups\0", b"deny\n") == Ok(()), b"setgroups deny works");
    note(file_is(b"/proc/self/setgroups\0", b"deny\n"), b"setgroups reads deny");
    note(write_file(b"/proc/self/gid_map\0", b"0 0 1\n") == Ok(()), b"mapping its own gid works after setgroups deny");
    note(global_mount() == Err(EPERM), b"a global mount is still EPERM after the maps");
    failed
}

/// A child in a new namespace waits until its parent writes its map, as `bwrap` does.
fn parent_writes_child_map() -> c_int {
    if call(SYS_SETUID, [USER, 0, 0, 0, 0, 0]) != Ok(0) {
        return 1;
    }
    match call(SYS_CLONE, [CLONE_NEWUSER | SIGCHLD, 0, 0, 0, 0, 0]) {
        Ok(0) => {
            let mut spins = 0;
            while !file_is(b"/proc/self/uid_map\0", b"         0       1000          1\n") {
                spins += 1;
                if spins > 2_000_000 {
                    // SAFETY: The child ends here.
                    unsafe { _exit(4) }
                }
                // SAFETY: A plain yield.
                unsafe { sched_yield() };
            }
            // SAFETY: The child ends here.
            unsafe { _exit(0) }
        }
        Ok(child) => {
            let digits = [child / 1_000_000_000 % 10, child / 100_000_000 % 10, child / 10_000_000 % 10, child / 1_000_000 % 10, child / 100_000 % 10, child / 10_000 % 10, child / 1_000 % 10, child / 100 % 10, child / 10 % 10, child % 10];
            // The leading zeros are not a valid pid name, so use the shortest form.
            let mut name = [0u8; 40];
            let mut length = 0;
            for byte in b"/proc/" {
                name[length] = *byte;
                length += 1;
            }
            let start = digits.iter().position(|d| *d != 0).unwrap_or(9);
            for digit in &digits[start..] {
                name[length] = b'0' + *digit as u8;
                length += 1;
            }
            for byte in b"/uid_map\0" {
                name[length] = *byte;
                length += 1;
            }
            let wrote = write_file(&name[..length], b"0 1000 1\n");
            let mut status = [0 as c_int; 1];
            let waited = call(SYS_WAIT4, [child, address(&mut status), 0, 0, 0, 0]);
            if wrote == Ok(()) && waited == Ok(child) && status[0] == 0 { 0 } else { 5 }
        }
        Err(_) => 6,
    }
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let mut failures = 0_u32;
    // SAFETY: Both strings end with a NUL.
    let mounted = unsafe { mount_proc() };
    check(&mut failures, b"mount /proc", mounted);
    for (label, body) in [
        (&b"namespace and safety checks"[..], child_checks as fn() -> c_int),
        (&b"clone(CLONE_NEWUSER) in a loop"[..], clone_checks),
        (&b"nesting limit"[..], nesting_checks),
        (&b"writing maps"[..], map_checks),
        (&b"parent writes the child's map"[..], parent_writes_child_map),
    ] {
        check(&mut failures, label, in_child(body));
    }
    if failures == 0 {
        say(b"HATOS K30 user namespaces: PASS\n");
        0
    } else {
        say(b"HATOS K30 user namespaces: FAIL\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K30 user namespaces: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
