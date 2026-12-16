//! Static musl /init for the x86-64 UEFI smoke of contract K21
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k21`. The calls are
//! made as raw system calls, so the kernel's own return values are checked, not musl's rewrite.
//! It checks:
//!
//! - `prctl(PR_SET_NAME)` copies at most 15 bytes and a NUL. `PR_GET_NAME` returns the 16-byte
//!   name, zero-padded. A NULL pointer returns EFAULT for both. `/proc/self/comm` shows the name.
//! - `prctl(PR_SET_VMA, PR_SET_VMA_ANON_NAME)` succeeds on a mapped, page-aligned range. An
//!   unaligned address returns EINVAL, an unmapped range ENOMEM, and another option EINVAL.
//! - `umask` returns the old mask and applies to `open(O_CREAT)` and `mkdir`.
//! - `getpriority` returns `20 - nice` (the raw ABI). `setpriority` clamps the nice value to
//!   -20..19, a lowered value needs privilege, and both calls check the `which` and `who`.
//! - `getrusage` zero-fills the 144-byte `struct rusage` for `RUSAGE_SELF`, `RUSAGE_CHILDREN`
//!   and `RUSAGE_THREAD`, and returns EINVAL for any other `who`.
//! - `clock_getres` reports a 1 ns resolution for the supported clocks, and EINVAL otherwise.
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
    fn read(fd: c_int, buffer: *mut u8, length: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn __errno_location() -> *mut c_int;
    fn _exit(status: c_int) -> !;
    fn mount(
        source: *const c_char,
        target: *const c_char,
        kind: *const c_char,
        flags: c_long,
        data: *const u8,
    ) -> c_int;
}

const SYS_OPEN: c_long = 2;
const SYS_FSTAT: c_long = 5;
const SYS_MMAP: c_long = 9;
const SYS_MUNMAP: c_long = 11;
const SYS_UMASK: c_long = 95;
const SYS_GETRUSAGE: c_long = 98;
const SYS_MKDIR: c_long = 83;
const SYS_PRCTL: c_long = 157;
const SYS_GETPRIORITY: c_long = 140;
const SYS_SETPRIORITY: c_long = 141;
const SYS_CLOCK_GETRES: c_long = 229;

const PR_SET_NAME: c_long = 15;
const PR_GET_NAME: c_long = 16;
/// `PR_SET_VMA` (0x53564d41, "SVMA"), and its only sub-operation, `PR_SET_VMA_ANON_NAME`.
const PR_SET_VMA: c_long = 0x5356_4d41;
const PR_SET_VMA_ANON_NAME: c_long = 0;

const PRIO_PROCESS: c_long = 0;
const PRIO_PGRP: c_long = 1;
const PRIO_USER: c_long = 2;
const RUSAGE_SELF: c_long = 0;
const RUSAGE_CHILDREN: c_long = -1;
const RUSAGE_THREAD: c_long = 1;
const RUSAGE_BYTES: usize = 144;
const CLOCK_REALTIME: c_long = 0;
const CLOCK_MONOTONIC: c_long = 1;
const CLOCK_BOOTTIME: c_long = 7;

const PAGE: usize = 4096;
const PROT_READ_WRITE: c_long = 3;
const MAP_PRIVATE_ANONYMOUS: c_long = 0x22;
const O_WRONLY_CREAT: c_long = 0o1 | 0o100;
const O_RDONLY: c_long = 0;

const ESRCH: c_int = 3;
const EFAULT: c_int = 14;
const ENOMEM: c_int = 12;
const EINVAL: c_int = 22;

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

fn errno() -> c_int {
    // SAFETY: musl returns a pointer to this thread's errno, which is always valid.
    unsafe { *__errno_location() }
}

/// Mounts procfs on the empty `/proc` of the initramfs. The kernel does not mount it before
/// `/init` runs, so the `/proc/self/comm` check needs its own mount.
fn mount_proc() -> bool {
    // SAFETY: All three names are NUL-terminated static C strings, and no data is passed.
    let mounted = unsafe {
        mount(
            c"proc".as_ptr(),
            c"/proc".as_ptr(),
            c"proc".as_ptr(),
            0,
            core::ptr::null(),
        )
    };
    mounted == 0
}

fn clear_errno() {
    // SAFETY: As above; the pointer is this thread's errno.
    unsafe { *__errno_location() = 0 };
}

/// Makes one raw system call. A failed call returns -1 with errno set, as musl's `syscall` does.
fn sys(number: c_long, args: [c_long; 6]) -> c_long {
    clear_errno();
    // SAFETY: The caller passes the arguments that the call takes. Pointers are checked by the
    // kernel, and the tests below pass only buffers that outlive the call.
    unsafe { syscall(number, args[0], args[1], args[2], args[3], args[4], args[5]) }
}

/// Whether the call failed with `code`.
fn fails_with(result: c_long, code: c_int) -> bool {
    result == -1 && errno() == code
}

fn address<T>(value: &T) -> c_long {
    (value as *const T) as c_long
}

/// Records one check. A failed check names itself on the console, and the run fails.
fn check(failures: &mut u32, label: &[u8], passed: bool) {
    if !passed {
        say(b"HATOS K21 process state: FAIL ");
        say(label);
        say(b"\n");
        *failures += 1;
    }
}

/// Reads a whole file by path into `buffer`, and returns the byte count, or -1.
fn read_file(path: &[u8], buffer: &mut [u8]) -> isize {
    // SAFETY: The path is NUL-terminated, and the open call reads it only.
    let fd = unsafe { syscall(SYS_OPEN, path.as_ptr(), O_RDONLY, 0 as c_long) };
    if fd < 0 {
        return -1;
    }
    // SAFETY: The buffer is writable for its whole length.
    let count = unsafe { read(fd as c_int, buffer.as_mut_ptr(), buffer.len()) };
    // SAFETY: The descriptor was returned by open above.
    unsafe { close(fd as c_int) };
    count
}

/// The `st_mode` of a path, or None when it cannot be opened.
fn mode_of(path: &[u8]) -> Option<u32> {
    // SAFETY: The path is NUL-terminated, and the open call reads it only.
    let fd = unsafe { syscall(SYS_OPEN, path.as_ptr(), O_RDONLY, 0 as c_long) };
    if fd < 0 {
        return None;
    }
    let mut stat = [0_u8; 144];
    let result = sys(SYS_FSTAT, [fd, stat.as_mut_ptr() as c_long, 0, 0, 0, 0]);
    // SAFETY: The descriptor was returned by open above.
    unsafe { close(fd as c_int) };
    if result != 0 {
        return None;
    }
    // `st_mode` is the 32-bit field at byte 24 of the x86-64 `struct stat`.
    Some(u32::from_ne_bytes([stat[24], stat[25], stat[26], stat[27]]))
}

/// Writes `value` in decimal. Used only in diagnostic lines.
fn say_number(value: c_long) {
    let mut digits = [0_u8; 21];
    let mut position = digits.len();
    let mut rest = value.unsigned_abs();
    loop {
        position -= 1;
        digits[position] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if value < 0 {
        position -= 1;
        digits[position] = b'-';
    }
    say(&digits[position..]);
}

/// `prctl` names and `PR_SET_VMA`.
fn names(failures: &mut u32) {
    let long = b"hatos-test-name-long\0";
    check(
        failures,
        b"prctl PR_SET_NAME long name",
        sys(SYS_PRCTL, [PR_SET_NAME, address(&long[0]), 0, 0, 0, 0]) == 0,
    );
    let mut name = [0xff_u8; 16];
    check(
        failures,
        b"prctl PR_GET_NAME after a long name",
        sys(SYS_PRCTL, [PR_GET_NAME, name.as_mut_ptr() as c_long, 0, 0, 0, 0]) == 0,
    );
    check(
        failures,
        b"PR_GET_NAME truncates to 15 bytes and a NUL",
        name == *b"hatos-test-name\0",
    );

    let short = b"fx\0";
    check(
        failures,
        b"prctl PR_SET_NAME short name",
        sys(SYS_PRCTL, [PR_SET_NAME, address(&short[0]), 0, 0, 0, 0]) == 0,
    );
    let mut name = [0xff_u8; 16];
    check(
        failures,
        b"prctl PR_GET_NAME after a short name",
        sys(SYS_PRCTL, [PR_GET_NAME, name.as_mut_ptr() as c_long, 0, 0, 0, 0]) == 0,
    );
    let mut expected = [0_u8; 16];
    expected[..2].copy_from_slice(b"fx");
    check(failures, b"PR_GET_NAME zero-pads the name", name == expected);

    check(
        failures,
        b"PR_SET_NAME with NULL is EFAULT",
        fails_with(sys(SYS_PRCTL, [PR_SET_NAME, 0, 0, 0, 0, 0]), EFAULT),
    );
    check(
        failures,
        b"PR_GET_NAME with NULL is EFAULT",
        fails_with(sys(SYS_PRCTL, [PR_GET_NAME, 0, 0, 0, 0, 0]), EFAULT),
    );

    // The name is the one the process shows in /proc/self/comm: the name plus a newline.
    let mut comm = [0_u8; 32];
    let count = read_file(b"/proc/self/comm\0", &mut comm);
    let comm_passed = count == 3 && comm[..3] == *b"fx\n";
    if !comm_passed {
        let probe = sys(SYS_OPEN, [b"/proc/self/comm\0".as_ptr() as c_long, O_RDONLY, 0, 0, 0, 0]);
        say(b"HATOS K21 process state: /proc/self/comm read ");
        say_number(count as c_long);
        say(b" bytes, open ");
        say_number(probe);
        say(b" errno ");
        say_number(c_long::from(errno()));
        say(b", first byte ");
        say_number(c_long::from(comm[0]));
        say(b"\n");
    }
    check(failures, b"/proc/self/comm reads the PR_SET_NAME name", comm_passed);

    // PR_SET_VMA: a mapped, aligned range takes the name.
    let mapped = sys(
        SYS_MMAP,
        [0, PAGE as c_long, PROT_READ_WRITE, MAP_PRIVATE_ANONYMOUS, -1, 0],
    );
    check(failures, b"mmap for PR_SET_VMA", mapped > 0);
    let vma_name = b"hatos-k21\0";
    check(
        failures,
        b"PR_SET_VMA names a mapped page",
        sys(
            SYS_PRCTL,
            [PR_SET_VMA, PR_SET_VMA_ANON_NAME, mapped, PAGE as c_long, address(&vma_name[0]), 0],
        ) == 0,
    );
    check(
        failures,
        b"PR_SET_VMA with an unaligned address is EINVAL",
        fails_with(
            sys(
                SYS_PRCTL,
                [PR_SET_VMA, PR_SET_VMA_ANON_NAME, mapped + 1, PAGE as c_long, address(&vma_name[0]), 0],
            ),
            EINVAL,
        ),
    );
    check(
        failures,
        b"PR_SET_VMA with an unknown option is EINVAL",
        fails_with(
            sys(SYS_PRCTL, [PR_SET_VMA, 1, mapped, PAGE as c_long, address(&vma_name[0]), 0]),
            EINVAL,
        ),
    );
    // After munmap the range is unmapped, so naming it is ENOMEM.
    check(
        failures,
        b"munmap of the named page",
        sys(SYS_MUNMAP, [mapped, PAGE as c_long, 0, 0, 0, 0]) == 0,
    );
    check(
        failures,
        b"PR_SET_VMA on an unmapped range is ENOMEM",
        fails_with(
            sys(
                SYS_PRCTL,
                [PR_SET_VMA, PR_SET_VMA_ANON_NAME, mapped, PAGE as c_long, address(&vma_name[0]), 0],
            ),
            ENOMEM,
        ),
    );
}

/// `umask`, applied to new files and directories.
fn umask_calls(failures: &mut u32) {
    // The initial mask is 022, so the first call returns it, and the second returns the mask
    // this test set.
    check(
        failures,
        b"umask returns the initial mask 022",
        sys(SYS_UMASK, [0o027, 0, 0, 0, 0, 0]) == 0o022,
    );
    check(
        failures,
        b"umask returns the previous mask 027",
        sys(SYS_UMASK, [0o027, 0, 0, 0, 0, 0]) == 0o027,
    );
    // A file created with mode 0666 under mask 027 is 0640.
    let file = b"/run/k21-umask-file\0";
    // SAFETY: The path is NUL-terminated, and open reads it only.
    let fd = unsafe { syscall(SYS_OPEN, file.as_ptr(), O_WRONLY_CREAT, 0o666 as c_long) };
    check(failures, b"open O_CREAT under umask 027", fd >= 0);
    if fd >= 0 {
        // SAFETY: The descriptor was returned by open above.
        unsafe { close(fd as c_int) };
    }
    check(
        failures,
        b"umask 027 gives mode 0640 to a 0666 file",
        mode_of(file) == Some(0o100640),
    );
    let directory = b"/run/k21-umask-dir\0";
    check(
        failures,
        b"mkdir 0777 under umask 027",
        sys(SYS_MKDIR, [address(&directory[0]), 0o777, 0, 0, 0, 0]) == 0,
    );
    check(
        failures,
        b"umask 027 gives mode 0750 to a 0777 directory",
        mode_of(directory) == Some(0o040750),
    );
    check(
        failures,
        b"umask returns 027 when restored",
        sys(SYS_UMASK, [0o022, 0, 0, 0, 0, 0]) == 0o027,
    );
}

/// `getpriority` and `setpriority`, in the raw ABI: `getpriority` returns `20 - nice`.
fn priorities(failures: &mut u32) {
    check(
        failures,
        b"getpriority of self is 20 (nice 0)",
        sys(SYS_GETPRIORITY, [PRIO_PROCESS, 0, 0, 0, 0, 0]) == 20,
    );
    check(
        failures,
        b"setpriority to nice 5",
        sys(SYS_SETPRIORITY, [PRIO_PROCESS, 0, 5, 0, 0, 0]) == 0,
    );
    check(
        failures,
        b"getpriority reports nice 5 as 15",
        sys(SYS_GETPRIORITY, [PRIO_PROCESS, 0, 0, 0, 0, 0]) == 15,
    );
    check(
        failures,
        b"setpriority clamps nice 100 to 19",
        sys(SYS_SETPRIORITY, [PRIO_PROCESS, 0, 100, 0, 0, 0]) == 0,
    );
    check(
        failures,
        b"getpriority reports nice 19 as 1",
        sys(SYS_GETPRIORITY, [PRIO_PROCESS, 0, 0, 0, 0, 0]) == 1,
    );
    // Init is root, and lowering the nice value needs CAP_SYS_NICE, which root has.
    check(
        failures,
        b"setpriority lowers nice to -5 as root",
        sys(SYS_SETPRIORITY, [PRIO_PROCESS, 0, -5, 0, 0, 0]) == 0,
    );
    check(
        failures,
        b"getpriority reports nice -5 as 25",
        sys(SYS_GETPRIORITY, [PRIO_PROCESS, 0, 0, 0, 0, 0]) == 25,
    );
    check(
        failures,
        b"setpriority back to nice 0",
        sys(SYS_SETPRIORITY, [PRIO_PROCESS, 0, 0, 0, 0, 0]) == 0,
    );
    check(
        failures,
        b"process group and user priorities of self are 20",
        sys(SYS_GETPRIORITY, [PRIO_PGRP, 0, 0, 0, 0, 0]) == 20
            && sys(SYS_GETPRIORITY, [PRIO_USER, 0, 0, 0, 0, 0]) == 20,
    );
    check(
        failures,
        b"getpriority with an unknown which is EINVAL",
        fails_with(sys(SYS_GETPRIORITY, [3, 0, 0, 0, 0, 0]), EINVAL),
    );
    check(
        failures,
        b"setpriority with an unknown which is EINVAL",
        fails_with(sys(SYS_SETPRIORITY, [3, 0, 0, 0, 0, 0]), EINVAL),
    );
    check(
        failures,
        b"getpriority of a process that does not exist is ESRCH",
        fails_with(sys(SYS_GETPRIORITY, [PRIO_PROCESS, 9999, 0, 0, 0, 0]), ESRCH),
    );
}

/// `getrusage` fills all 144 bytes, and rejects an unknown `who`.
fn usage(failures: &mut u32) {
    for (label, who) in [
        (&b"getrusage RUSAGE_SELF zero-fills"[..], RUSAGE_SELF),
        (&b"getrusage RUSAGE_CHILDREN zero-fills"[..], RUSAGE_CHILDREN),
        (&b"getrusage RUSAGE_THREAD zero-fills"[..], RUSAGE_THREAD),
    ] {
        let mut buffer = [0xff_u8; RUSAGE_BYTES];
        let result = sys(SYS_GETRUSAGE, [who, buffer.as_mut_ptr() as c_long, 0, 0, 0, 0]);
        check(failures, label, result == 0 && buffer.iter().all(|&byte| byte == 0));
    }
    let mut buffer = [0_u8; RUSAGE_BYTES];
    check(
        failures,
        b"getrusage with an unknown who is EINVAL",
        fails_with(sys(SYS_GETRUSAGE, [2, buffer.as_mut_ptr() as c_long, 0, 0, 0, 0]), EINVAL),
    );
    check(
        failures,
        b"getrusage with NULL is EFAULT",
        fails_with(sys(SYS_GETRUSAGE, [RUSAGE_SELF, 0, 0, 0, 0, 0]), EFAULT),
    );
}

/// `clock_getres` reports 1 ns for the clocks that `clock_gettime` reads.
fn resolution(failures: &mut u32) {
    for (label, clock) in [
        (&b"clock_getres CLOCK_MONOTONIC is 1 ns"[..], CLOCK_MONOTONIC),
        (&b"clock_getres CLOCK_REALTIME is 1 ns"[..], CLOCK_REALTIME),
        (&b"clock_getres CLOCK_BOOTTIME is 1 ns"[..], CLOCK_BOOTTIME),
    ] {
        let mut time = [-1_i64; 2];
        let result = sys(SYS_CLOCK_GETRES, [clock, time.as_mut_ptr() as c_long, 0, 0, 0, 0]);
        check(failures, label, result == 0 && time == [0, 1]);
    }
    check(
        failures,
        b"clock_getres of an unknown clock is EINVAL",
        fails_with(sys(SYS_CLOCK_GETRES, [99, 0, 0, 0, 0, 0]), EINVAL),
    );
    check(
        failures,
        b"clock_getres with a NULL result succeeds",
        sys(SYS_CLOCK_GETRES, [CLOCK_MONOTONIC, 0, 0, 0, 0, 0]) == 0,
    );
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let mut failures = 0_u32;
    check(&mut failures, b"mount procfs on /proc", mount_proc());
    names(&mut failures);
    umask_calls(&mut failures);
    priorities(&mut failures);
    usage(&mut failures);
    resolution(&mut failures);
    if failures == 0 {
        say(b"HATOS K21 process state: PASS\n");
        0
    } else {
        say(b"HATOS K21 process state: FAIL, failures ");
        say_number(c_long::from(failures));
        say(b"\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K21 process state: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
