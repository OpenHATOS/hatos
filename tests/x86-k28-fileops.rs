//! Static musl /init for the x86-64 UEFI smoke of contract K28, file operations
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k28` on a run that
//! attaches the ext4 data volume, which the kernel mounts on /data. The fixture mounts devtmpfs
//! on /dev itself, because the K fixtures run as their own /init. The volume and devtmpfs are
//! two mounts, so a hard link from one to the other is EXDEV. It checks, every name under
//! /data/k28:
//!
//! - `link`, `linkat`: a hard link shares the inode and counts in `st_nlink`; an existing name is
//!   EEXIST, a directory is EPERM, a missing source is ENOENT, a link across mounts is EXDEV, and
//!   `AT_SYMLINK_FOLLOW` links the target of a symbolic link.
//! - `symlink`, `symlinkat`, `readlink`, `readlinkat`: a symbolic link reports its target, a
//!   short buffer is filled and truncated, a zero buffer is EINVAL, and a regular file is EINVAL.
//! - `utimensat` (also `futimens` through a NULL path): explicit times, UTIME_OMIT, UTIME_NOW,
//!   a NULL array (both now), EINVAL for a bad nanosecond field, and AT_SYMLINK_NOFOLLOW.
//! - `fallocate`: mode 0 extends the file and reserves ext4 blocks (`st_blocks` grows), KEEP_SIZE
//!   reserves blocks without changing size, oversize requests fail with ENOSPC leaving size and
//!   blocks unchanged, `PUNCH_HOLE | KEEP_SIZE` zeroes partial edge blocks and frees full interior
//!   blocks (`st_blocks` drops while `st_size` and surrounding bytes stay intact), and EINVAL,
//!   EBADF, ESPIPE, EFBIG and EOPNOTSUPP match Linux.
//! - `fchownat`: owner and group changes through a directory descriptor, AT_SYMLINK_NOFOLLOW,
//!   AT_EMPTY_PATH, EINVAL for an unknown flag, ENOTDIR and ENOENT.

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

const SYS_CLOSE: c_long = 3;
const SYS_STAT: c_long = 4;
const SYS_FSTAT: c_long = 5;
const SYS_LSTAT: c_long = 6;
const SYS_PREAD64: c_long = 17;
const SYS_PWRITE64: c_long = 18;
const SYS_PIPE: c_long = 22;
const SYS_MKDIR: c_long = 83;
const SYS_UNLINK: c_long = 87;
const SYS_LINK: c_long = 86;
const SYS_SYMLINK: c_long = 88;
const SYS_READLINK: c_long = 89;
const SYS_FCHOWNAT: c_long = 260;
const SYS_OPENAT: c_long = 257;
const SYS_FCNTL: c_long = 72;
const SYS_LINKAT: c_long = 265;
const SYS_SYMLINKAT: c_long = 266;
const SYS_READLINKAT: c_long = 267;
const SYS_UTIMENSAT: c_long = 280;
const SYS_FALLOCATE: c_long = 285;
const SYS_MEMFD_CREATE: c_long = 319;
const SYS_CLOCK_GETTIME: c_long = 228;

const F_ADD_SEALS: c_long = 1033;
const F_SEAL_WRITE: c_long = 0x0008;
const MFD_ALLOW_SEALING: c_long = 2;

const AT_FDCWD: c_long = -100;
const AT_SYMLINK_NOFOLLOW: c_long = 0x100;
const AT_SYMLINK_FOLLOW: c_long = 0x400;
const AT_EMPTY_PATH: c_long = 0x1000;
const UTIME_NOW: i64 = (1 << 30) - 1;
const UTIME_OMIT: i64 = (1 << 30) - 2;

const O_RDONLY: c_long = 0;
const O_RDWR: c_long = 2;
const O_CREAT: c_long = 0o100;
const O_TRUNC: c_long = 0o1000;
const O_DIRECTORY: c_long = 0o200000;

const EPERM: c_int = 1;
const ENOENT: c_int = 2;
const EBADF: c_int = 9;
const EEXIST: c_int = 17;
const EXDEV: c_int = 18;
const ENOTDIR: c_int = 20;
const EINVAL: c_int = 22;
const EFBIG: c_int = 27;
const ENOSPC: c_int = 28;
const ESPIPE: c_int = 29;
const EOPNOTSUPP: c_int = 95;

/// `S_IFMT` and `S_IFLNK` of `st_mode`.
const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;

const DIR: &[u8] = b"/data/k28\0";
const FILE_A: &[u8] = b"/data/k28/a\0";
const FILE_B: &[u8] = b"/data/k28/b\0";
const FILE_C: &[u8] = b"/data/k28/c\0";
const FILE_F: &[u8] = b"/data/k28/f\0";
const SUBDIR: &[u8] = b"/data/k28/dir\0";
const MISSING: &[u8] = b"/data/k28/missing\0";
const CROSS: &[u8] = b"/dev/k28-cross\0";
const SYMLINK: &[u8] = b"/data/k28/s\0";
const SYMLINK_TWO: &[u8] = b"/data/k28/sl2\0";
const SYMLINK_THREE: &[u8] = b"/data/k28/sl3\0";
const LONG_LINK: &[u8] = b"/data/k28/long\0";
const RELATIVE_LINK: &[u8] = b"s2\0";
const NAME_A: &[u8] = b"a\0";
const NAME_S: &[u8] = b"s\0";
const NAME_MISSING: &[u8] = b"missing\0";
const EMPTY: &[u8] = b"\0";
const CONTENT: &[u8] = b"hatos-k28";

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

/// The address of a buffer that the kernel only reads.
fn ptr<T>(value: &T) -> c_long {
    (value as *const T) as usize as c_long
}

/// The address of a buffer that the kernel writes.
fn out_ptr<T>(value: &mut T) -> c_long {
    (value as *mut T) as usize as c_long
}

fn bytes_ptr(value: &[u8]) -> c_long {
    value.as_ptr() as usize as c_long
}

fn check(failures: &mut u32, label: &[u8], passed: bool) {
    if !passed {
        say(b"HATOS K28 file operations: FAIL ");
        say(label);
        say(b"\n");
        *failures += 1;
    }
}

/// The fields of `struct stat` that the fixture reads: x86-64 offsets.
#[derive(Clone, Copy)]
struct Stat([u8; 144]);

impl Stat {
    fn u64_at(&self, at: usize) -> u64 {
        let mut word = [0_u8; 8];
        word.copy_from_slice(&self.0[at..at + 8]);
        u64::from_ne_bytes(word)
    }

    fn u32_at(&self, at: usize) -> u32 {
        let mut word = [0_u8; 4];
        word.copy_from_slice(&self.0[at..at + 4]);
        u32::from_ne_bytes(word)
    }

    fn ino(&self) -> u64 {
        self.u64_at(8)
    }

    fn nlink(&self) -> u64 {
        self.u64_at(16)
    }

    fn mode(&self) -> u32 {
        self.u32_at(24)
    }

    fn uid(&self) -> u32 {
        self.u32_at(28)
    }

    fn gid(&self) -> u32 {
        self.u32_at(32)
    }

    fn size(&self) -> i64 {
        self.u64_at(48) as i64
    }

    fn blocks(&self) -> i64 {
        self.u64_at(64) as i64
    }

    fn atime(&self) -> i64 {
        self.u64_at(72) as i64
    }

    fn mtime(&self) -> i64 {
        self.u64_at(88) as i64
    }
}

/// Runs `stat`, `lstat` or `fstat`. `first` is the path address or the descriptor; the buffer is
/// the second argument of each call.
fn stat_call(number: c_long, first: c_long) -> Option<Stat> {
    let mut stat = Stat([0_u8; 144]);
    call(number, [first, out_ptr(&mut stat.0), 0, 0, 0, 0]).ok()?;
    Some(stat)
}

fn stat_of(path: &[u8]) -> Option<Stat> {
    stat_call(SYS_STAT, bytes_ptr(path))
}

fn lstat_of(path: &[u8]) -> Option<Stat> {
    stat_call(SYS_LSTAT, bytes_ptr(path))
}

fn fstat_of(fd: c_long) -> Option<Stat> {
    stat_call(SYS_FSTAT, fd)
}

/// Opens `path` relative to `dir` (AT_FDCWD for an absolute path). Returns the descriptor.
fn open_at(dir: c_long, path: &[u8], flags: c_long) -> Result<c_long, c_int> {
    call(SYS_OPENAT, [dir, bytes_ptr(path), flags, 0o644, 0, 0])
}

fn create(path: &[u8], content: &[u8]) -> Result<c_long, c_int> {
    let fd = open_at(AT_FDCWD, path, O_CREAT | O_RDWR | O_TRUNC)?;
    // SAFETY: The buffer is readable for its whole length, and fd is the descriptor just opened.
    let written = unsafe { write_fd(fd, content) };
    if written == content.len() as isize { Ok(fd) } else { Err(EINVAL) }
}

/// Writes `content` to `fd` with `write(2)`.
///
/// # Safety
///
/// The caller must pass a descriptor that is open for writing.
unsafe fn write_fd(fd: c_long, content: &[u8]) -> isize {
    // SAFETY: The buffer is readable for its whole length, and the caller owns the descriptor.
    unsafe { write(fd as c_int, content.as_ptr(), content.len()) }
}

fn close(fd: c_long) {
    let _ = call(SYS_CLOSE, [fd, 0, 0, 0, 0, 0]);
}

/// `readlink(2)` into a fresh buffer. Returns the length the call reports and the bytes it wrote.
fn readlink_path(path: &[u8], buffer_len: usize) -> Result<(c_long, [u8; 64]), c_int> {
    let mut buffer = [0_u8; 64];
    let length = call(
        SYS_READLINK,
        [bytes_ptr(path), out_ptr(&mut buffer), buffer_len as c_long, 0, 0, 0],
    )?;
    Ok((length, buffer))
}

fn readlink_at(dir: c_long, path: &[u8], buffer_len: usize) -> Result<(c_long, [u8; 64]), c_int> {
    let mut buffer = [0_u8; 64];
    let length = call(
        SYS_READLINKAT,
        [dir, bytes_ptr(path), out_ptr(&mut buffer), buffer_len as c_long, 0, 0],
    )?;
    Ok((length, buffer))
}

/// A `struct timespec` pair for `utimensat`.
fn times(atime: (i64, i64), mtime: (i64, i64)) -> [i64; 4] {
    [atime.0, atime.1, mtime.0, mtime.1]
}

fn realtime_seconds() -> i64 {
    let mut now = [0_i64; 2];
    let _ = call(SYS_CLOCK_GETTIME, [0, out_ptr(&mut now), 0, 0, 0, 0]);
    now[0]
}

fn utimensat(dir: c_long, path: Option<&[u8]>, values: Option<[i64; 4]>, flags: c_long) -> Result<c_long, c_int> {
    let path_arg = path.map_or(0, bytes_ptr);
    let time_arg = values.as_ref().map_or(0, ptr);
    call(SYS_UTIMENSAT, [dir, path_arg, time_arg, flags, 0, 0])
}

fn fallocate(fd: c_long, mode: c_long, offset: i64, length: i64) -> Result<c_long, c_int> {
    call(SYS_FALLOCATE, [fd, mode, offset as c_long, length as c_long, 0, 0])
}

fn hard_links(failures: &mut u32) {
    check(
        failures,
        b"link of a new name to an existing file returns 0",
        call(SYS_LINK, [bytes_ptr(FILE_A), bytes_ptr(FILE_B), 0, 0, 0, 0]) == Ok(0),
    );
    let a = stat_of(FILE_A);
    let b = stat_of(FILE_B);
    check(
        failures,
        b"a hard link shares the inode and counts two names",
        matches!((a, b), (Some(a), Some(b)) if a.ino() == b.ino() && a.nlink() == 2),
    );
    check(
        failures,
        b"link to an existing name is EEXIST",
        call(SYS_LINK, [bytes_ptr(FILE_A), bytes_ptr(FILE_B), 0, 0, 0, 0]) == Err(EEXIST),
    );
    check(
        failures,
        b"hard link to a directory is EPERM",
        call(SYS_LINK, [bytes_ptr(DIR), bytes_ptr(SUBDIR), 0, 0, 0, 0]) == Err(EPERM),
    );
    check(
        failures,
        b"link of a missing source is ENOENT",
        call(SYS_LINK, [bytes_ptr(MISSING), bytes_ptr(FILE_C), 0, 0, 0, 0]) == Err(ENOENT),
    );
    check(
        failures,
        b"link across mounts is EXDEV",
        call(SYS_LINK, [bytes_ptr(FILE_A), bytes_ptr(CROSS), 0, 0, 0, 0]) == Err(EXDEV),
    );
    check(
        failures,
        b"linkat with flags 0 returns 0 and counts three names",
        call(
            SYS_LINKAT,
            [AT_FDCWD, bytes_ptr(FILE_A), AT_FDCWD, bytes_ptr(FILE_C), 0, 0],
        ) == Ok(0)
            && stat_of(FILE_A).is_some_and(|a| a.nlink() == 3),
    );
    check(
        failures,
        b"unlink of one name leaves the file with two",
        call(SYS_UNLINK, [bytes_ptr(FILE_B), 0, 0, 0, 0, 0]) == Ok(0)
            && stat_of(FILE_A).is_some_and(|a| a.nlink() == 2),
    );
}

fn symbolic_links(failures: &mut u32, dir: c_long) {
    check(
        failures,
        b"symlink returns 0",
        call(SYS_SYMLINK, [bytes_ptr(b"a\0"), bytes_ptr(SYMLINK), 0, 0, 0, 0]) == Ok(0),
    );
    check(
        failures,
        b"a symbolic link is S_IFLNK by lstat and follows to its target by stat",
        matches!(lstat_of(SYMLINK), Some(s) if s.mode() & S_IFMT == S_IFLNK)
            && stat_of(SYMLINK).is_some_and(|s| s.size() == CONTENT.len() as i64),
    );
    check(
        failures,
        b"readlink returns the target name, without a NUL",
        matches!(readlink_path(SYMLINK, 64), Ok((1, buffer)) if buffer[0] == b'a'),
    );
    check(
        failures,
        b"readlink with a zero buffer is EINVAL",
        readlink_path(SYMLINK, 0).err() == Some(EINVAL),
    );
    check(
        failures,
        b"symlink to an existing name is EEXIST",
        call(SYS_SYMLINK, [bytes_ptr(b"a\0"), bytes_ptr(SYMLINK), 0, 0, 0, 0]) == Err(EEXIST),
    );
    check(
        failures,
        b"readlink truncates to a short buffer and reports the bytes written",
        call(SYS_SYMLINK, [bytes_ptr(b"abcdefgh\0"), bytes_ptr(LONG_LINK), 0, 0, 0, 0]) == Ok(0)
            && matches!(readlink_path(LONG_LINK, 4), Ok((4, buffer)) if buffer[..4] == *b"abcd"),
    );
    check(
        failures,
        b"readlink of a regular file is EINVAL",
        readlink_path(FILE_A, 64).err() == Some(EINVAL),
    );
    check(
        failures,
        b"symlinkat resolves a relative name from the directory descriptor",
        call(
            SYS_SYMLINKAT,
            [bytes_ptr(b"a\0"), dir, bytes_ptr(RELATIVE_LINK), 0, 0, 0],
        ) == Ok(0)
            && matches!(readlink_at(dir, RELATIVE_LINK, 64), Ok((1, buffer)) if buffer[0] == b'a'),
    );
    check(
        failures,
        b"linkat with AT_SYMLINK_FOLLOW links the file the symbolic link names",
        call(
            SYS_LINKAT,
            [AT_FDCWD, bytes_ptr(SYMLINK), AT_FDCWD, bytes_ptr(SYMLINK_TWO), AT_SYMLINK_FOLLOW, 0],
        ) == Ok(0)
            && matches!((stat_of(SYMLINK_TWO), stat_of(FILE_A)), (Some(two), Some(a)) if two.ino() == a.ino()),
    );
    check(
        failures,
        b"linkat without AT_SYMLINK_FOLLOW links the symbolic link itself",
        call(
            SYS_LINKAT,
            [AT_FDCWD, bytes_ptr(SYMLINK), AT_FDCWD, bytes_ptr(SYMLINK_THREE), 0, 0],
        ) == Ok(0)
            && matches!(lstat_of(SYMLINK_THREE), Some(s) if s.mode() & S_IFMT == S_IFLNK),
    );
}

fn timestamps(failures: &mut u32, dir: c_long) {
    check(
        failures,
        b"utimensat sets explicit access and modification times",
        utimensat(AT_FDCWD, Some(FILE_A), Some(times((1_000_000_000, 0), (2_000_000_000, 0))), 0) == Ok(0)
            && matches!(stat_of(FILE_A), Some(a) if a.atime() == 1_000_000_000 && a.mtime() == 2_000_000_000),
    );
    check(
        failures,
        b"UTIME_OMIT leaves the access time and sets the modification time",
        utimensat(
            AT_FDCWD,
            Some(FILE_A),
            Some(times((0, UTIME_OMIT), (3_000_000_000, 0))),
            0,
        ) == Ok(0)
            && matches!(stat_of(FILE_A), Some(a) if a.atime() == 1_000_000_000 && a.mtime() == 3_000_000_000),
    );
    let before = realtime_seconds();
    check(
        failures,
        b"UTIME_NOW sets both times to the current time",
        utimensat(
            AT_FDCWD,
            Some(FILE_A),
            Some(times((0, UTIME_NOW), (0, UTIME_NOW))),
            0,
        ) == Ok(0)
            && matches!(stat_of(FILE_A), Some(a) if a.mtime() >= before && a.mtime() <= realtime_seconds() + 1 && a.atime() >= before),
    );
    let before = realtime_seconds();
    check(
        failures,
        b"a NULL time array sets both times to the current time",
        utimensat(AT_FDCWD, Some(FILE_A), None, 0) == Ok(0)
            && matches!(stat_of(FILE_A), Some(a) if a.mtime() >= before && a.mtime() <= realtime_seconds() + 1),
    );
    check(
        failures,
        b"a nanosecond field of 1e9 is EINVAL",
        utimensat(
            AT_FDCWD,
            Some(FILE_A),
            Some(times((0, 0), (1, 1_000_000_000))),
            0,
        ) == Err(EINVAL),
    );
    check(
        failures,
        b"utimensat of a missing path is ENOENT",
        utimensat(AT_FDCWD, Some(MISSING), Some(times((1, 0), (1, 0))), 0) == Err(ENOENT),
    );
    let Ok(file) = open_at(AT_FDCWD, FILE_A, O_RDWR) else {
        check(failures, b"open a for futimens", false);
        return;
    };
    check(
        failures,
        b"futimens (utimensat with a NULL path) sets the time of a descriptor",
        utimensat(file, None, Some(times((4_000_000_000, 0), (5_000_000_000, 0))), 0) == Ok(0)
            && matches!(fstat_of(file), Some(a) if a.mtime() == 5_000_000_000 && a.atime() == 4_000_000_000),
    );
    close(file);
    check(
        failures,
        b"AT_SYMLINK_NOFOLLOW sets the time of the symbolic link, not its target",
        utimensat(
            dir,
            Some(NAME_S),
            Some(times((6_000_000_000, 0), (6_000_000_000, 0))),
            AT_SYMLINK_NOFOLLOW,
        ) == Ok(0)
            && matches!(lstat_of(SYMLINK), Some(s) if s.mtime() == 6_000_000_000)
            && matches!(stat_of(FILE_A), Some(a) if a.mtime() == 5_000_000_000),
    );
}

fn allocation(failures: &mut u32) {
    let fd = match create(FILE_F, b"") {
        Ok(fd) => fd,
        Err(_) => {
            check(failures, b"create f for fallocate", false);
            return;
        }
    };
    check(
        failures,
        b"fallocate mode 0 extends an empty file and reserves blocks",
        fallocate(fd, 0, 0, 8192) == Ok(0)
            && matches!(fstat_of(fd), Some(s) if s.size() == 8192 && s.blocks() >= 16),
    );
    let mut zeros = [1_u8; 16];
    let read = call(SYS_PREAD64, [fd, out_ptr(&mut zeros), 16, 0, 0, 0]);
    check(
        failures,
        b"the extended range reads as zeros",
        read == Ok(16) && zeros.iter().all(|byte| *byte == 0),
    );
    check(
        failures,
        b"fallocate with KEEP_SIZE reserves blocks without changing size",
        fallocate(fd, 1, 0, 16384) == Ok(0)
            && matches!(fstat_of(fd), Some(s) if s.size() == 8192 && s.blocks() >= 32),
    );
    check(
        failures,
        b"fallocate with KEEP_SIZE past the end keeps the size",
        fallocate(fd, 1, 8192, 4096) == Ok(0)
            && matches!(fstat_of(fd), Some(s) if s.size() == 8192 && s.blocks() >= 32),
    );
    check(
        failures,
        b"fallocate mode 0 past the end extends the file",
        fallocate(fd, 0, 8192, 4096) == Ok(0) && matches!(fstat_of(fd), Some(s) if s.size() == 12288),
    );
    let blocks_before_enospc = fstat_of(fd).map_or(0, |s| s.blocks());
    check(
        failures,
        b"fallocate past available space fails with ENOSPC and leaves size and blocks unchanged",
        fallocate(fd, 0, 0, 1_i64 << 40) == Err(ENOSPC)
            && matches!(
                fstat_of(fd),
                Some(s) if s.size() == 12288 && s.blocks() == blocks_before_enospc
            ),
    );
    let pattern = [0x5a_u8; 12288];
    let wrote = call(SYS_PWRITE64, [fd, bytes_ptr(&pattern), 12288, 0, 0, 0]);
    let blocks_before_punch = fstat_of(fd).map_or(0, |s| s.blocks());
    check(
        failures,
        b"writing preallocated blocks initializes them without growing st_blocks",
        wrote == Ok(12288) && blocks_before_punch == blocks_before_enospc,
    );
    check(
        failures,
        b"PUNCH_HOLE with KEEP_SIZE frees full interior blocks while keeping st_size",
        fallocate(fd, 3, 2048, 8192) == Ok(0)
            && matches!(
                fstat_of(fd),
                Some(s) if s.size() == 12288 && s.blocks() <= blocks_before_punch - 8
            ),
    );
    let mut after = [0_u8; 12288];
    let read_back = call(SYS_PREAD64, [fd, out_ptr(&mut after), 12288, 0, 0, 0]);
    check(
        failures,
        b"PUNCH_HOLE zeroes partial edge blocks and full interior blocks while preserving neighbors",
        read_back == Ok(12288)
            && after[..2048].iter().all(|&b| b == 0x5a)
            && after[2048..10240].iter().all(|&b| b == 0)
            && after[10240..12288].iter().all(|&b| b == 0x5a),
    );
    check(
        failures,
        b"fallocate with a negative offset is EINVAL",
        fallocate(fd, 0, -1, 10) == Err(EINVAL),
    );
    check(
        failures,
        b"fallocate with a zero length is EINVAL",
        fallocate(fd, 0, 0, 0) == Err(EINVAL),
    );
    check(
        failures,
        b"fallocate with an offset and length that overflow is EFBIG",
        fallocate(fd, 0, i64::MAX - 10, 100) == Err(EFBIG),
    );
    match open_at(AT_FDCWD, FILE_F, O_RDONLY) {
        Ok(read_only) => {
            check(
                failures,
                b"fallocate on a descriptor open read-only is EBADF",
                fallocate(read_only, 0, 0, 10) == Err(EBADF),
            );
            close(read_only);
        }
        Err(_) => check(failures, b"open f read-only", false),
    }
    check(
        failures,
        b"PUNCH_HOLE without KEEP_SIZE is EOPNOTSUPP",
        fallocate(fd, 2, 0, 4096) == Err(EOPNOTSUPP),
    );
    check(
        failures,
        b"ZERO_RANGE is EOPNOTSUPP (not implemented)",
        fallocate(fd, 0x10, 0, 4096) == Err(EOPNOTSUPP),
    );
    check(
        failures,
        b"an unknown mode bit is EOPNOTSUPP",
        fallocate(fd, 4, 0, 10) == Err(EOPNOTSUPP),
    );
    let mut ends = [0_i32; 2];
    if call(SYS_PIPE, [out_ptr(&mut ends), 0, 0, 0, 0, 0]).is_ok() {
        check(
            failures,
            b"fallocate on a pipe is ESPIPE",
            fallocate(ends[1] as c_long, 0, 0, 10) == Err(ESPIPE),
        );
        close(ends[0] as c_long);
        close(ends[1] as c_long);
    } else {
        check(failures, b"create a pipe for fallocate", false);
    }
    check(
        failures,
        b"refused fallocate calls leave the size unchanged",
        matches!(fstat_of(fd), Some(s) if s.size() == 12288),
    );
    close(fd);
    if let Ok(mfd) = call(SYS_MEMFD_CREATE, [bytes_ptr(b"k28\0"), MFD_ALLOW_SEALING, 0, 0, 0, 0]) {
        let _ = call(SYS_PWRITE64, [mfd, bytes_ptr(b"abcdefgh"), 8, 0, 0, 0]);
        let mut mbuf = [0_u8; 8];
        check(
            failures,
            b"memfd PUNCH_HOLE with KEEP_SIZE zeroes the range and keeps size",
            fallocate(mfd, 3, 2, 4) == Ok(0)
                && matches!(fstat_of(mfd), Some(s) if s.size() == 8)
                && call(SYS_PREAD64, [mfd, out_ptr(&mut mbuf), 8, 0, 0, 0]) == Ok(8)
                && &mbuf == b"ab\0\0\0\0gh",
        );
        check(
            failures,
            b"memfd PUNCH_HOLE respects F_SEAL_WRITE with EPERM",
            call(SYS_FCNTL, [mfd, F_ADD_SEALS, F_SEAL_WRITE, 0, 0, 0]) == Ok(0)
                && fallocate(mfd, 3, 0, 4) == Err(EPERM),
        );
        close(mfd);
    } else {
        check(failures, b"create a memfd for fallocate", false);
    }
}

fn owners(failures: &mut u32, dir: c_long) {
    check(
        failures,
        b"fchownat sets the owner and group by path",
        call(
            SYS_FCHOWNAT,
            [AT_FDCWD, bytes_ptr(FILE_A), 1000, 1000, 0, 0],
        ) == Ok(0)
            && matches!(stat_of(FILE_A), Some(a) if a.uid() == 1000 && a.gid() == 1000),
    );
    check(
        failures,
        b"fchownat with -1 leaves the owner and sets the group",
        call(
            SYS_FCHOWNAT,
            [AT_FDCWD, bytes_ptr(FILE_A), -1, 0, 0, 0],
        ) == Ok(0)
            && matches!(stat_of(FILE_A), Some(a) if a.uid() == 1000 && a.gid() == 0),
    );
    check(
        failures,
        b"fchownat relative to a directory descriptor changes the owner",
        call(
            SYS_FCHOWNAT,
            [dir, bytes_ptr(NAME_A), 2000, -1, 0, 0],
        ) == Ok(0)
            && matches!(stat_of(FILE_A), Some(a) if a.uid() == 2000),
    );
    check(
        failures,
        b"AT_SYMLINK_NOFOLLOW changes the symbolic link, not its target",
        call(
            SYS_FCHOWNAT,
            [dir, bytes_ptr(NAME_S), 3000, 3000, AT_SYMLINK_NOFOLLOW, 0],
        ) == Ok(0)
            && matches!(lstat_of(SYMLINK), Some(s) if s.uid() == 3000 && s.gid() == 3000)
            && matches!(stat_of(FILE_A), Some(a) if a.uid() == 2000),
    );
    check(
        failures,
        b"fchownat with an unknown flag is EINVAL",
        call(SYS_FCHOWNAT, [AT_FDCWD, bytes_ptr(FILE_A), 0, 0, 0x800, 0]) == Err(EINVAL),
    );
    if let Ok(file) = open_at(AT_FDCWD, FILE_F, O_RDWR) {
        check(
            failures,
            b"fchownat with AT_EMPTY_PATH changes the descriptor's owner",
            call(
                SYS_FCHOWNAT,
                [file, bytes_ptr(EMPTY), 4000, 4000, AT_EMPTY_PATH, 0],
            ) == Ok(0)
                && matches!(fstat_of(file), Some(s) if s.uid() == 4000 && s.gid() == 4000),
        );
        check(
            failures,
            b"fchownat relative to a regular-file descriptor is ENOTDIR",
            call(SYS_FCHOWNAT, [file, bytes_ptr(NAME_A), 0, 0, 0, 0]) == Err(ENOTDIR),
        );
        close(file);
    } else {
        check(failures, b"open f for fchownat", false);
    }
    check(
        failures,
        b"fchownat of a missing name is ENOENT",
        call(SYS_FCHOWNAT, [dir, bytes_ptr(NAME_MISSING), 0, 0, 0, 0]) == Err(ENOENT),
    );
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let mut failures = 0_u32;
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
    check(&mut failures, b"mount devtmpfs on /dev", mounted == 0);
    check(
        &mut failures,
        b"create /data/k28 on the data volume",
        call(SYS_MKDIR, [bytes_ptr(DIR), 0o755, 0, 0, 0, 0]) == Ok(0),
    );
    let Ok(dir) = open_at(AT_FDCWD, DIR, O_RDONLY | O_DIRECTORY) else {
        check(&mut failures, b"open /data/k28", false);
        return finish(failures);
    };
    match create(FILE_A, CONTENT) {
        Ok(fd) => close(fd),
        Err(_) => check(&mut failures, b"create a with its content", false),
    }
    // A directory on the volume for the EPERM check, and the file the link checks use.
    check(
        &mut failures,
        b"create the directory that a hard link must refuse",
        call(SYS_MKDIR, [bytes_ptr(SUBDIR), 0o755, 0, 0, 0, 0]) == Ok(0),
    );
    hard_links(&mut failures);
    symbolic_links(&mut failures, dir);
    timestamps(&mut failures, dir);
    allocation(&mut failures);
    owners(&mut failures, dir);
    close(dir);
    finish(failures)
}

fn finish(failures: u32) -> c_int {
    if failures == 0 {
        say(b"HATOS K28 file operations: PASS\n");
        0
    } else {
        say(b"HATOS K28 file operations: FAIL\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K28 file operations: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
