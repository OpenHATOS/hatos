//! Static musl /init for the x86-64 UEFI smoke of contract K23
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k23`. It mounts
//! devtmpfs on /dev and procfs on /proc itself: the K fixtures run as their own /init, and the
//! kernel does not mount either before it. It checks:
//!
//! - `/dev/urandom` and `/dev/random` exist as character devices, 1:9 and 1:8. A read returns
//!   the requested bytes, which are not zero, and two reads differ. A write is accepted and
//!   discarded, and a write on a descriptor opened read-only is EBADF.
//! - `/proc/sys/crypto/fips_enabled` reads `0`, and `/proc/self/cgroup` exists and is empty,
//!   because HATOS has no cgroups.
//! - `/proc/self/comm` reads the name of the caller, which is `init` for this fixture.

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
const SYS_STAT_PATH: c_long = 4;
const SYS_FCHOWN: c_long = 93;

const O_RDONLY: c_long = 0;
const O_WRONLY: c_long = 1;
const EBADF: c_int = 9;
/// `S_IFMT` and `S_IFCHR` of `st_mode`.
const S_IFMT: u32 = 0o170000;
const S_IFCHR: u32 = 0o020000;

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

fn errno() -> c_int {
    // SAFETY: musl returns a pointer to this thread's errno, which is always valid.
    unsafe { *__errno_location() }
}

fn clear_errno() {
    // SAFETY: As above; the pointer is this thread's errno.
    unsafe { *__errno_location() = 0 };
}

fn sys(number: c_long, args: [c_long; 6]) -> c_long {
    clear_errno();
    // SAFETY: The caller passes the arguments that the call takes. Every pointer refers to a
    // buffer that outlives the call.
    unsafe { syscall(number, args[0], args[1], args[2], args[3], args[4], args[5]) }
}

fn check(failures: &mut u32, label: &[u8], passed: bool) {
    if !passed {
        say(b"HATOS K23 device paths: FAIL ");
        say(label);
        say(b"\n");
        *failures += 1;
    }
}

/// Mounts procfs on the empty `/proc` of the initramfs. The kernel does not mount it before
/// `/init` runs.
fn mount_devtmpfs() -> bool {
    // SAFETY: All three names are NUL-terminated static C strings, and no data is passed.
    let mounted = unsafe {
        mount(
            c"devtmpfs".as_ptr(),
            c"/dev".as_ptr(),
            c"devtmpfs".as_ptr(),
            0,
            core::ptr::null(),
        )
    };
    mounted == 0
}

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

/// Opens `path`, a NUL-terminated name, with `flags`. Returns the descriptor or -1.
fn open(path: &[u8], flags: c_long) -> c_int {
    // SAFETY: The path is NUL-terminated, and open reads it only.
    let fd = unsafe { syscall(SYS_OPEN, path.as_ptr(), flags, 0 as c_long) };
    fd as c_int
}

/// Reads up to `buffer.len()` bytes from `fd`, and returns the count, or -1.
fn read_into(fd: c_int, buffer: &mut [u8]) -> isize {
    // SAFETY: The buffer is writable for its whole length.
    unsafe { read(fd, buffer.as_mut_ptr(), buffer.len()) }
}

/// The `st_mode` and `st_rdev` of `path`, from `stat(2)`, or None.
fn stat_path(path: &[u8]) -> Option<(u32, u64)> {
    let mut stat = [0_u8; 144];
    let result = sys(
        SYS_STAT_PATH,
        [path.as_ptr() as c_long, stat.as_mut_ptr() as c_long, 0, 0, 0, 0],
    );
    if result != 0 {
        return None;
    }
    // `st_mode` is the 32-bit field at byte 24, and `st_rdev` the 64-bit field at byte 40.
    let mode = u32::from_ne_bytes([stat[24], stat[25], stat[26], stat[27]]);
    let mut rdev = [0_u8; 8];
    rdev.copy_from_slice(&stat[40..48]);
    Some((mode, u64::from_ne_bytes(rdev)))
}

/// The `st_uid` and `st_gid` of `fd`, from `fstat(2)`, or None.
fn owner_of_fd(fd: c_int) -> Option<(u32, u32)> {
    let mut stat = [0_u8; 144];
    let result = sys(SYS_FSTAT, [c_long::from(fd), stat.as_mut_ptr() as c_long, 0, 0, 0, 0]);
    if result != 0 {
        return None;
    }
    // `st_uid` is the 32-bit field at byte 28 and `st_gid` the one at byte 32 on x86-64.
    let uid = u32::from_ne_bytes([stat[28], stat[29], stat[30], stat[31]]);
    let gid = u32::from_ne_bytes([stat[32], stat[33], stat[34], stat[35]]);
    Some((uid, gid))
}

/// `fchown(2)`: a new owner, a partial change with -1 (unchanged), and EBADF for a bad fd.
fn fchown_checks(failures: &mut u32) {
    const O_RDWR_CREAT: c_long = 0o2 | 0o100;
    let path = b"/run/k23-owner\0";
    let fd = open_with(path, O_RDWR_CREAT, 0o600);
    check(failures, b"create /run/k23-owner", fd >= 0);
    if fd < 0 {
        return;
    }
    let set = |uid: c_long, gid: c_long| sys(SYS_FCHOWN, [c_long::from(fd), uid, gid, 0, 0, 0]);
    check(
        failures,
        b"fchown sets the owner to 1000:1000",
        set(1000, 1000) == 0 && owner_of_fd(fd) == Some((1000, 1000)),
    );
    check(
        failures,
        b"fchown with -1 keeps the owner and changes only the group",
        set(-1, 50) == 0 && owner_of_fd(fd) == Some((1000, 50)),
    );
    check(
        failures,
        b"fchown on a bad descriptor is EBADF",
        fails_with_fchown(c_long::from(-1), 1000, 1000, EBADF),
    );
    // SAFETY: The descriptor came from open_with above.
    unsafe { close(fd) };
}

fn fails_with_fchown(fd: c_long, uid: c_long, gid: c_long, code: c_int) -> bool {
    sys(SYS_FCHOWN, [fd, uid, gid, 0, 0, 0]) == -1 && errno() == code
}

/// `open(2)` with explicit flags and mode. Returns the descriptor or -1.
fn open_with(path: &[u8], flags: c_long, mode: c_long) -> c_int {
    // SAFETY: The path is NUL-terminated, and open reads it only.
    let fd = unsafe { syscall(SYS_OPEN, path.as_ptr(), flags, mode) };
    fd as c_int
}

fn random_devices(failures: &mut u32) {
    let urandom = b"/dev/urandom\0";
    let random = b"/dev/random\0";

    // Character device 1:9 for urandom, 1:8 for random.
    check(
        failures,
        b"stat /dev/urandom is a character device 1:9",
        stat_path(urandom).is_some_and(|(mode, rdev)| mode & S_IFMT == S_IFCHR && rdev == 0x109),
    );
    check(
        failures,
        b"stat /dev/random is a character device 1:8",
        stat_path(random).is_some_and(|(mode, rdev)| mode & S_IFMT == S_IFCHR && rdev == 0x108),
    );

    let fd = open(urandom, O_RDONLY);
    check(failures, b"open /dev/urandom", fd >= 0);
    let mut first = [0_u8; 16];
    let mut second = [0_u8; 16];
    check(
        failures,
        b"read 16 bytes from /dev/urandom",
        read_into(fd, &mut first) == 16,
    );
    check(
        failures,
        b"read 16 bytes from /dev/urandom again",
        read_into(fd, &mut second) == 16,
    );
    check(
        failures,
        b"/dev/urandom gives bytes that are not zero",
        first.iter().any(|&byte| byte != 0),
    );
    check(
        failures,
        b"two reads of /dev/urandom differ",
        first != second,
    );
    // SAFETY: The descriptor came from open above.
    unsafe { close(fd) };

    // A write-only descriptor takes a write, which is accepted and discarded: the count comes back.
    let writer = open(urandom, O_WRONLY);
    check(failures, b"open /dev/urandom write-only", writer >= 0);
    // SAFETY: The four bytes are readable.
    let written = unsafe { write(writer, b"seed".as_ptr(), 4) };
    check(failures, b"write to /dev/urandom is accepted", written == 4);
    // SAFETY: The descriptor came from open above.
    unsafe { close(writer) };

    let read_only = open(urandom, O_RDONLY);
    // SAFETY: The one byte is readable.
    let refused = unsafe { write(read_only, b"x".as_ptr(), 1) };
    check(
        failures,
        b"write to a read-only /dev/urandom descriptor is EBADF",
        refused == -1 && errno() == EBADF,
    );
    // SAFETY: The descriptor came from open above.
    unsafe { close(read_only) };

    let random_fd = open(random, O_RDONLY);
    check(failures, b"open /dev/random", random_fd >= 0);
    let mut bytes = [0_u8; 16];
    check(
        failures,
        b"read 16 bytes from /dev/random",
        read_into(random_fd, &mut bytes) == 16 && bytes.iter().any(|&byte| byte != 0),
    );
    // SAFETY: The descriptor came from open above.
    unsafe { close(random_fd) };

    let writer = open(random, O_WRONLY);
    check(
        failures,
        b"write-only open of /dev/random",
        writer >= 0,
    );
    if writer >= 0 {
        // SAFETY: The descriptor came from open above.
        unsafe { close(writer) };
    }
}

fn procfs_files(failures: &mut u32) {
    let fips = open(b"/proc/sys/crypto/fips_enabled\0", O_RDONLY);
    check(failures, b"open /proc/sys/crypto/fips_enabled", fips >= 0);
    let mut text = [0_u8; 8];
    let count = if fips >= 0 { read_into(fips, &mut text) } else { -1 };
    check(
        failures,
        b"/proc/sys/crypto/fips_enabled reads 0 and a newline",
        count == 2 && text[..2] == *b"0\n",
    );
    if fips >= 0 {
        // SAFETY: The descriptor came from open above.
        unsafe { close(fips) };
    }

    let cgroup = open(b"/proc/self/cgroup\0", O_RDONLY);
    check(failures, b"open /proc/self/cgroup", cgroup >= 0);
    let mut none = [0_u8; 8];
    check(
        failures,
        b"/proc/self/cgroup is empty, with no cgroups",
        cgroup >= 0 && read_into(cgroup, &mut none) == 0,
    );
    if cgroup >= 0 {
        // SAFETY: The descriptor came from open above.
        unsafe { close(cgroup) };
    }

    let comm = open(b"/proc/self/comm\0", O_RDONLY);
    let mut name = [0_u8; 16];
    let count = if comm >= 0 { read_into(comm, &mut name) } else { -1 };
    check(
        failures,
        b"/proc/self/comm reads init for this fixture",
        count == 5 && name[..5] == *b"init\n",
    );
    if comm >= 0 {
        // SAFETY: The descriptor came from open above.
        unsafe { close(comm) };
    }
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let mut failures = 0_u32;
    check(&mut failures, b"mount devtmpfs on /dev", mount_devtmpfs());
    check(&mut failures, b"mount procfs on /proc", mount_proc());
    random_devices(&mut failures);
    fchown_checks(&mut failures);
    procfs_files(&mut failures);
    let _ = SYS_FSTAT;
    if failures == 0 {
        say(b"HATOS K23 device paths: PASS\n");
        0
    } else {
        say(b"HATOS K23 device paths: FAIL\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K23 device paths: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
