//! Static musl /init for the x86-64 UEFI smoke of the mount namespace (ADR 0011, stage 2; issue #605).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k31`. It checks:
//!
//! - Root, in the initial namespace: `umount2` with its busy rules, a bind, and a mount flag.
//! - Uid 1000 without a namespace, and in a user namespace alone: every mount call is `EPERM`.
//! - Uid 1000 in new user and mount namespaces: the mounts it got are locked, it cannot mount
//!   devices, and it can run the sequence `bwrap` runs (tmpfs, bind, `pivot_root` twice, detach).
//! - A read-only bind refuses a write, and the writer outside is not affected.
//! - The parent and the child run in turn, and each sees only its own mounts.
//! - After `capset` drops the namespace capabilities, the sandbox cannot undo its read-only bind, and
//!   a nested namespace cannot either.
//! - 80 namespaces, one after another, all succeed: one that no process is in is reclaimed.

#![no_std]
#![no_main]

use core::{
    ffi::{c_char, c_int, c_long},
    panic::PanicInfo,
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn __errno_location() -> *mut c_int;
    fn _exit(status: c_int) -> !;
}

const SYS_READ: c_long = 0;
const SYS_WRITE: c_long = 1;
const SYS_OPEN: c_long = 2;
const SYS_CLOSE: c_long = 3;
const SYS_MMAP: c_long = 9;
const SYS_MPROTECT: c_long = 10;
const SYS_MUNMAP: c_long = 11;
const SYS_SCHED_YIELD: c_long = 24;
const SYS_CLONE: c_long = 56;
const SYS_WAIT4: c_long = 61;
const SYS_CHDIR: c_long = 80;
const SYS_FCHDIR: c_long = 81;
const SYS_MKDIR: c_long = 83;
const SYS_UNLINK: c_long = 87;
const SYS_READLINK: c_long = 89;
const SYS_CHMOD: c_long = 90;
const SYS_SETUID: c_long = 105;
const SYS_SETRESUID: c_long = 117;
const SYS_CAPSET: c_long = 126;
const SYS_PIVOT_ROOT: c_long = 155;
const SYS_MOUNT: c_long = 165;
const SYS_UMOUNT2: c_long = 166;
const SYS_UNSHARE: c_long = 272;

const SIGCHLD: c_long = 17;
const CLONE_NEWNS: c_long = 0x0002_0000;
const CLONE_NEWUSER: c_long = 0x1000_0000;
const USER: c_long = 1000;

const MS_RDONLY: c_long = 1;
const MS_NOSUID: c_long = 2;
const MS_NODEV: c_long = 4;
const MS_NOEXEC: c_long = 8;
const MS_REMOUNT: c_long = 32;
const MS_BIND: c_long = 4096;
const MS_REC: c_long = 16384;
const MS_SILENT: c_long = 32768;
const MS_PRIVATE: c_long = 1 << 18;
const MS_SLAVE: c_long = 1 << 19;
const MS_SHARED: c_long = 1 << 20;
const MNT_DETACH: c_long = 2;

const O_RDWR: c_long = 2;
const O_CREAT_RDWR: c_long = 0o102;
const O_DIRECTORY: c_long = 0o200_000;
const EPERM: c_int = 1;
const ENOENT: c_int = 2;
const EACCES: c_int = 13;
const EBUSY: c_int = 16;
const ENOTDIR: c_int = 20;
const EINVAL: c_int = 22;
const ENOSPC: c_int = 28;
const EROFS: c_int = 30;

const PAGE: c_long = 4096;
const PROT_READ: c_long = 1;
const PROT_EXEC: c_long = 4;
const MAP_SHARED: c_long = 1;
const MAP_PRIVATE: c_long = 2;

type Outcome = Result<c_long, c_int>;

/// Runs a system call. Returns its result, or the errno that it set.
fn call(number: c_long, args: [c_long; 5]) -> Outcome {
    // SAFETY: Every pointer argument names a buffer or a NUL-terminated string that outlives the
    // call, and errno belongs to this thread.
    unsafe {
        let result = syscall(number, args[0], args[1], args[2], args[3], args[4], 0 as c_long);
        if result == -1 { Err(*__errno_location()) } else { Ok(result) }
    }
}

fn text(path: &[u8]) -> c_long {
    assert!(path.last() == Some(&0));
    path.as_ptr() as c_long
}

fn say(message: &[u8]) {
    let _ = call(SYS_WRITE, [1, message.as_ptr() as c_long, message.len() as c_long, 0, 0]);
}

/// Counts failed checks and names each one.
struct Checks(c_int);

impl Checks {
    fn that(&mut self, passed: bool, label: &[u8]) {
        if !passed {
            say(b"HATOS K31 mount namespaces: FAIL ");
            say(label);
            say(b"\n");
            self.0 += 1;
        }
    }

    fn is(&mut self, got: Outcome, want: Outcome, label: &[u8]) {
        self.that(got == want, label);
    }
}

fn mount(source: &[u8], target: &[u8], kind: &[u8], flags: c_long) -> Outcome {
    call(SYS_MOUNT, [text(source), text(target), text(kind), flags, 0])
}

/// A `mount` that has no source and no type, as `bwrap` makes them.
fn change(target: &[u8], flags: c_long) -> Outcome {
    call(SYS_MOUNT, [0, text(target), 0, flags | MS_SILENT, 0])
}

fn bind(source: &[u8], target: &[u8], flags: c_long) -> Outcome {
    call(SYS_MOUNT, [text(source), text(target), 0, MS_BIND | MS_SILENT | flags, 0])
}

fn umount(target: &[u8], flags: c_long) -> Outcome {
    call(SYS_UMOUNT2, [text(target), flags, 0, 0, 0])
}

fn pivot(new_root: &[u8], put_old: &[u8]) -> Outcome {
    call(SYS_PIVOT_ROOT, [text(new_root), text(put_old), 0, 0, 0])
}

fn mkdir(path: &[u8]) -> Outcome {
    call(SYS_MKDIR, [text(path), 0o755, 0, 0, 0])
}

fn chdir(path: &[u8]) -> Outcome {
    call(SYS_CHDIR, [text(path), 0, 0, 0, 0])
}

fn open(path: &[u8], flags: c_long) -> Outcome {
    call(SYS_OPEN, [text(path), flags, 0o644, 0, 0])
}

fn close(fd: c_long) {
    let _ = call(SYS_CLOSE, [fd, 0, 0, 0, 0]);
}

fn unshare(flags: c_long) -> Outcome {
    call(SYS_UNSHARE, [flags, 0, 0, 0, 0])
}

/// Opens `path` and closes it again.
fn probe(path: &[u8], flags: c_long) -> Outcome {
    open(path, flags).map(|fd| {
        close(fd);
        0
    })
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// Whether the caller's mount table holds `needle`. `None` if the table cannot be read to
/// its end or is empty.
fn mountinfo_holds(path: &[u8], needle: &[u8]) -> Option<bool> {
    let mut buffer = [0_u8; 4096];
    let fd = open(path, 0).ok()?;
    let mut length = 0;
    let complete = loop {
        let rest = &mut buffer[length..];
        match call(SYS_READ, [fd, rest.as_mut_ptr() as c_long, rest.len() as c_long, 0, 0]) {
            Ok(0) => break !rest.is_empty(),
            Ok(count) => length += count as usize,
            Err(_) => break false,
        }
    };
    close(fd);
    (complete && length > 0).then(|| contains(&buffer[..length], needle))
}

fn mountinfo_has(path: &[u8], needle: &[u8]) -> bool {
    mountinfo_holds(path, needle) == Some(true)
}

fn mount_link(buffer: &mut [u8; 64]) -> usize {
    call(
        SYS_READLINK,
        [text(b"/proc/self/ns/mnt\0"), buffer.as_mut_ptr() as c_long, buffer.len() as c_long, 0, 0],
    )
    .map_or(0, |length| length as usize)
}

/// Starts `body` in a child made with `flags`.
fn start(flags: c_long, body: fn(&mut Checks)) -> Outcome {
    let child = call(SYS_CLONE, [flags | SIGCHLD, 0, 0, 0, 0]);
    if child == Ok(0) {
        let mut checks = Checks(0);
        body(&mut checks);
        // SAFETY: The child ends here and never returns to the caller.
        unsafe { _exit(c_int::from(checks.0 != 0)) }
    }
    child
}

fn finished(child: Outcome) -> bool {
    let mut status = 0 as c_int;
    child.is_ok_and(|child| {
        call(SYS_WAIT4, [child, (&raw mut status) as c_long, 0, 0, 0]) == Ok(child) && status == 0
    })
}

/// Waits, giving up the CPU, until `path` exists.
fn wait_for(path: &[u8]) -> bool {
    for _ in 0..2_000_000 {
        if probe(path, 0).is_ok() {
            return true;
        }
        let _ = call(SYS_SCHED_YIELD, [0; 5]);
    }
    false
}

fn root_checks(checks: &mut Checks) {
    checks.is(mkdir(b"/m\0"), Ok(0), b"mkdir /m");
    checks.is(umount(b"/m\0", 0), Err(EINVAL), b"umount of a plain directory is EINVAL");
    checks.is(mount(b"none\0", b"/m\0", b"tmpfs\0", MS_NODEV), Ok(0), b"mount a tmpfs with a flag");
    checks.that(
        mountinfo_has(b"/proc/self/mountinfo\0", b" /m rw,nodev - tmpfs "),
        b"mountinfo shows the mount and its flag",
    );
    checks.is(mount(b"none\0", b"/m\0", b"tmpfs\0", 0), Err(EBUSY), b"a second boot mount is EBUSY");
    checks.is(open(b"/proc/self/mountinfo\0", O_DIRECTORY), Err(ENOTDIR), b"mountinfo is not a directory");
    let file = open(b"/m/file\0", O_CREAT_RDWR);
    checks.that(file.is_ok(), b"create a file");
    checks.is(umount(b"/m\0", 0), Err(EBUSY), b"umount with an open file is EBUSY");
    checks.is(umount(b"/m\0", MNT_DETACH), Ok(0), b"a detaching umount");
    checks.is(probe(b"/m/file\0", 0), Err(ENOENT), b"the detached file has no path");
    if let Ok(fd) = file {
        checks.is(call(SYS_WRITE, [fd, b"x".as_ptr() as c_long, 1, 0, 0]), Ok(1), b"the open file still works");
        close(fd);
    }
    checks.is(bind(b"/work\0", b"/m\0", 0), Ok(0), b"bind /work");
    checks.is(probe(b"/m/file\0", 0), Ok(0), b"the bind shows the source");
    checks.is(change(b"/m\0", MS_REMOUNT | MS_BIND | MS_RDONLY), Ok(0), b"make the bind read-only");
    checks.is(probe(b"/m/new\0", O_CREAT_RDWR), Err(EROFS), b"a read-only bind refuses a file");
    checks.is(call(SYS_CHMOD, [text(b"/m/file\0"), 0o644, 0, 0, 0]), Err(EROFS), b"and a chmod");
    checks.is(call(SYS_CHMOD, [text(b"/work/file\0"), 0o644, 0, 0, 0]), Ok(0), b"the source allows the chmod");
    checks.is(umount(b"/m\0", 0), Ok(0), b"umount the bind");
}

fn plain_user_checks(checks: &mut Checks) {
    checks.is(call(SYS_SETUID, [USER, 0, 0, 0, 0]), Ok(0), b"setuid");
    for label in [&b"a user"[..], b"a user namespace alone"] {
        checks.is(mount(b"none\0", b"/work/a\0", b"tmpfs\0", 0), Err(EPERM), label);
        checks.is(bind(b"/work\0", b"/work/a\0", 0), Err(EPERM), label);
        checks.is(change(b"/work\0", MS_REMOUNT | MS_BIND), Err(EPERM), label);
        checks.is(umount(b"/work\0", MNT_DETACH), Err(EPERM), label);
        checks.is(pivot(b"/work\0", b"/work\0"), Err(EPERM), label);
        if label == b"a user" {
            checks.is(unshare(CLONE_NEWNS), Err(EPERM), b"unshare(CLONE_NEWNS) is EPERM for a user");
            checks.is(unshare(CLONE_NEWUSER), Ok(0), b"unshare(CLONE_NEWUSER)");
        }
    }
    checks.is(unshare(CLONE_NEWNS), Ok(0), b"unshare(CLONE_NEWNS) works inside the user namespace");
    checks.is(mount(b"none\0", b"/work/a\0", b"tmpfs\0", 0), Ok(0), b"and then a mount does");
}

/// What `bwrap` does, in its order, and what must not be possible around it.
fn sandbox(checks: &mut Checks) {
    let nothing_new = MS_REMOUNT | MS_BIND;
    checks.is(change(b"/\0", MS_SLAVE | MS_REC), Ok(0), b"make / a slave");
    checks.is(change(b"/\0", MS_SHARED), Err(EINVAL), b"a shared mount is refused");
    checks.is(umount(b"/work\0", MNT_DETACH), Err(EINVAL), b"an inherited mount is locked");
    checks.is(change(b"/work\0", nothing_new), Err(EPERM), b"an inherited flag is locked");
    checks.is(mount(b"none\0", b"/work/a\0", b"devtmpfs\0", 0), Err(EPERM), b"devtmpfs is refused");

    checks.is(mount(b"tmpfs\0", b"/work/a\0", b"tmpfs\0", MS_NODEV | MS_NOSUID), Ok(0), b"mount the base tmpfs");
    checks.is(chdir(b"/work/a\0"), Ok(0), b"enter it");
    checks.is(mkdir(b"newroot\0"), Ok(0), b"mkdir newroot");
    checks.is(bind(b"newroot\0", b"newroot\0", MS_REC), Ok(0), b"bind newroot onto itself");
    checks.is(mkdir(b"oldroot\0"), Ok(0), b"mkdir oldroot");
    checks.is(pivot(b"/work/a\0", b"oldroot\0"), Ok(0), b"the first pivot_root");
    checks.is(chdir(b"/\0"), Ok(0), b"chdir /");
    checks.is(probe(b"/oldroot/work/file\0", 0), Ok(0), b"the old root is below /oldroot");
    checks.is(mkdir(b"newroot/w\0"), Ok(0), b"mkdir newroot/w");
    checks.is(bind(b"/oldroot/work\0", b"/newroot/w\0", MS_REC), Ok(0), b"bind a host directory");
    checks.is(
        change(b"/newroot/w\0", nothing_new | MS_RDONLY | MS_NOSUID | MS_NODEV),
        Ok(0),
        b"make it read-only",
    );
    checks.that(
        mountinfo_has(b"/oldroot/proc/self/mountinfo\0", b" /newroot/w ro,nosuid,nodev - tmpfs "),
        b"mountinfo shows the bind in this namespace",
    );
    checks.is(probe(b"/newroot/w/new\0", O_CREAT_RDWR), Err(EROFS), b"the bind refuses a file");

    // Let the parent look, and see that both views last over process switches.
    checks.is(probe(b"/oldroot/work/ready\0", O_CREAT_RDWR), Ok(0), b"tell the parent");
    checks.that(wait_for(b"/oldroot/work/go\0"), b"the parent answers");
    checks.is(probe(b"/newroot/w/file\0", 0), Ok(0), b"this view is unchanged");

    checks.is(change(b"oldroot\0", MS_PRIVATE | MS_REC), Ok(0), b"make oldroot private");
    checks.is(umount(b"oldroot\0", MNT_DETACH), Ok(0), b"detach the old root");
    checks.is(probe(b"/oldroot/work\0", O_DIRECTORY), Err(ENOENT), b"the old root is gone");
    let old = open(b"/\0", O_DIRECTORY);
    checks.is(chdir(b"/newroot\0"), Ok(0), b"chdir /newroot");
    checks.is(pivot(b".\0", b".\0"), Ok(0), b"the second pivot_root");
    checks.is(call(SYS_FCHDIR, [old.unwrap_or(-1), 0, 0, 0, 0]), Ok(0), b"fchdir to the old root");
    checks.is(umount(b".\0", MNT_DETACH), Ok(0), b"detach it");
    checks.is(chdir(b"/\0"), Ok(0), b"chdir / again");
    close(old.unwrap_or(-1));
    checks.is(probe(b"/w/file\0", 0), Ok(0), b"the sandbox sees its bind");
    checks.is(probe(b"/newroot\0", 0), Err(ENOENT), b"and not the base");
    checks.is(probe(b"/../../work\0", 0), Err(ENOENT), b"and not the host");

    // The sandbox owns its bind, so until it drops its capabilities it may change it.
    let header = [0x2008_0522_u32, 0];
    let none = [0_u32; 6];
    checks.is(change(b"/w\0", nothing_new | MS_RDONLY), Err(EPERM), b"the inherited nosuid is locked");
    checks.is(
        call(SYS_CAPSET, [header.as_ptr() as c_long, none.as_ptr() as c_long, 0, 0, 0]),
        Ok(0),
        b"drop the capabilities",
    );
    checks.is(change(b"/w\0", nothing_new | MS_NOSUID | MS_NODEV), Err(EPERM), b"no remount after the drop");
    checks.is(umount(b"/w\0", MNT_DETACH), Err(EPERM), b"no umount after the drop");
    checks.is(unshare(CLONE_NEWUSER | CLONE_NEWNS), Ok(0), b"a nested namespace");
    checks.is(
        change(b"/w\0", nothing_new | MS_NOSUID | MS_NODEV),
        Err(EPERM),
        b"a nested namespace cannot make the bind writable",
    );
    checks.is(change(b"/w\0", nothing_new | MS_RDONLY | MS_NOSUID | MS_NODEV | MS_NOEXEC), Ok(0), b"it may restrict it more");
}

/// Runs the sandbox as uid 1000 next to a parent that checks its own view.
fn side_by_side(checks: &mut Checks) {
    checks.is(call(SYS_SETUID, [USER, 0, 0, 0, 0]), Ok(0), b"setuid");
    let (mut before, mut after) = ([0_u8; 64], [0_u8; 64]);
    let length = mount_link(&mut before);
    checks.that(&before[..length] == b"mnt:[4026531840]", b"the initial namespace has its number");
    let child = start(CLONE_NEWUSER | CLONE_NEWNS, |checks| {
        let mut link = [0_u8; 64];
        let length = mount_link(&mut link);
        checks.that(length > 5 && &link[..length] != b"mnt:[4026531840]", b"a new namespace has another number");
        sandbox(checks);
    });
    checks.that(wait_for(b"/work/ready\0"), b"the sandbox reports");
    checks.that(
        mountinfo_holds(b"/proc/self/mountinfo\0", b"newroot") == Some(false),
        b"its mounts are not in the parent's table",
    );
    checks.is(probe(b"/work/a/newroot\0", 0), Err(ENOENT), b"its files are not in the parent's tree");
    checks.is(probe(b"/work/go\0", O_CREAT_RDWR), Ok(0), b"the read-only bind does not bind the parent");
    checks.that(finished(child), b"the sandbox passes");
    checks.that(mount_link(&mut after) == length && before == after, b"the parent stays in its namespace");
}

/// Creates `path` with the text `x`, and returns a read-only descriptor of it.
fn small_file(checks: &mut Checks, path: &[u8]) -> c_long {
    let file = open(path, O_CREAT_RDWR).unwrap_or(-1);
    checks.is(call(SYS_WRITE, [file, b"x".as_ptr() as c_long, 1, 0, 0]), Ok(1), b"write a small file");
    close(file);
    open(path, 0).unwrap_or(-1)
}

fn map(fd: c_long, protection: c_long, flags: c_long) -> Outcome {
    call(SYS_MMAP, [0, PAGE, protection, flags, fd])
}

/// A file of a `noexec` mount cannot become code, and a mapping outlives the mount and the file.
fn mapped_files(checks: &mut Checks) {
    let _ = mkdir(b"/n\0");
    checks.is(mount(b"none\0", b"/n\0", b"tmpfs\0", MS_NOEXEC), Ok(0), b"mount a noexec tmpfs");
    let fd = small_file(checks, b"/n/file\0");
    checks.is(map(fd, PROT_READ | PROT_EXEC, MAP_PRIVATE), Err(EPERM), b"mmap for execution");
    for flags in [MAP_SHARED, MAP_PRIVATE] {
        let page = map(fd, PROT_READ, flags).unwrap_or(0);
        checks.that(page > 0, b"mmap for reading");
        checks.is(
            call(SYS_MPROTECT, [page, PAGE, PROT_READ | PROT_EXEC, 0, 0]),
            Err(EACCES),
            b"mprotect for execution",
        );
        checks.is(call(SYS_MUNMAP, [page, PAGE, 0, 0, 0]), Ok(0), b"munmap");
    }
    // A file of the boot archive, through a noexec bind.
    checks.is(mkdir(b"/b\0"), Ok(0), b"mkdir /b");
    checks.is(bind(b"/\0", b"/b\0", 0), Ok(0), b"bind the boot root");
    checks.is(change(b"/b\0", MS_REMOUNT | MS_BIND | MS_NOEXEC), Ok(0), b"make it noexec");
    let init = open(b"/b/init\0", 0).unwrap_or(-1);
    let page = map(init, PROT_READ, MAP_PRIVATE).unwrap_or(0);
    close(init);
    checks.that(page > 0, b"map a boot file");
    if page > 0 {
        // SAFETY: The page is mapped for reading.
        let byte = unsafe { core::ptr::read_volatile(page as *const u8) };
        checks.that(byte == 0x7f, b"the boot file reads as an ELF file");
    }
    checks.is(
        call(SYS_MPROTECT, [page, PAGE, PROT_READ | PROT_EXEC, 0, 0]),
        Err(EACCES),
        b"mprotect of a boot file for execution",
    );
    checks.is(umount(b"/b\0", 0), Ok(0), b"umount the bind of the boot root");

    let created = open(b"/n/created\0", O_CREAT_RDWR).unwrap_or(-1);
    checks.is(call(SYS_WRITE, [created, b"x".as_ptr() as c_long, 1, 0, 0]), Ok(1), b"write a new file");
    checks.is(map(created, PROT_READ | PROT_EXEC, MAP_PRIVATE), Err(EPERM), b"mmap of a new file for execution");
    close(created);

    // An untouched file mapping retains its inode across unlink, close, fork, and child exit (#616).
    static UNLINKED_MAP: core::sync::atomic::AtomicUsize =
        core::sync::atomic::AtomicUsize::new(0);
    let unlinked_fd = open(b"/n/unlinked\0", O_CREAT_RDWR).unwrap_or(-1);
    checks.that(unlinked_fd >= 0, b"create /n/unlinked");
    let mut two_pages = [b'A'; 4096];
    checks.is(
        call(SYS_WRITE, [unlinked_fd, two_pages.as_ptr() as c_long, PAGE, 0, 0]),
        Ok(PAGE),
        b"write page 0 of unlinked file",
    );
    two_pages.fill(b'B');
    checks.is(
        call(SYS_WRITE, [unlinked_fd, two_pages.as_ptr() as c_long, PAGE, 0, 0]),
        Ok(PAGE),
        b"write page 1 of unlinked file",
    );
    let unlinked_map = call(
        SYS_MMAP,
        [0, 2 * PAGE, PROT_READ, MAP_PRIVATE, unlinked_fd],
    )
    .unwrap_or(0);
    checks.that(unlinked_map > 0, b"map two untouched pages of /n/unlinked");
    UNLINKED_MAP.store(unlinked_map.cast_unsigned() as usize, core::sync::atomic::Ordering::Release);
    checks.is(
        call(SYS_UNLINK, [text(b"/n/unlinked\0"), 0, 0, 0, 0]),
        Ok(0),
        b"unlink mapped file before first touch",
    );
    close(unlinked_fd);
    let child_ok = finished(start(0, |child_checks| {
        let addr = UNLINKED_MAP.load(core::sync::atomic::Ordering::Acquire);
        if addr != 0 {
            // SAFETY: Page 0 was mapped for reading; first touch happens in the forked child.
            let b0 = unsafe { core::ptr::read_volatile(addr as *const u8) };
            child_checks.that(b0 == b'A', b"forked child reads untouched page 0 after unlink+close");
        }
    }));
    checks.that(child_ok, b"forked child reads unlinked mapped file and exits");
    if unlinked_map > 0 {
        // SAFETY: Page 1 was never touched before child exit; parent's own inode hold keeps it live.
        let b1 = unsafe { core::ptr::read_volatile((unlinked_map + PAGE) as *const u8) };
        checks.that(b1 == b'B', b"parent reads untouched page 1 after child exit");
        checks.is(call(SYS_MUNMAP, [unlinked_map, 2 * PAGE, 0, 0, 0]), Ok(0), b"munmap unlinked file");
    }

    // The page is not touched before the file, the mount and another namespace have gone.
    let page = map(fd, PROT_READ, MAP_SHARED).unwrap_or(0);
    checks.that(page > 0, b"map the file");
    close(fd);
    checks.is(umount(b"/n\0", MNT_DETACH), Ok(0), b"detach the mapped filesystem");
    checks.that(finished(start(CLONE_NEWUSER | CLONE_NEWNS, |_| ())), b"a namespace ends");
    if page > 0 {
        // SAFETY: The page is mapped for reading, and a file page keeps its file alive.
        let byte = unsafe { core::ptr::read_volatile(page as *const u8) };
        checks.that(byte == b'x', b"the mapping still reads the file");
    }
}

/// The uid that is root inside keeps its powers there only until it leaves that uid.
fn leaves_root(checks: &mut Checks) {
    checks.is(unshare(CLONE_NEWUSER | CLONE_NEWNS), Ok(0), b"root enters a namespace");
    let file = open(b"/proc/self/uid_map\0", O_RDWR).unwrap_or(-1);
    checks.is(call(SYS_WRITE, [file, b"0 0 1".as_ptr() as c_long, 5, 0, 0]), Ok(5), b"map root");
    close(file);
    checks.is(mount(b"none\0", b"/work/a\0", b"tmpfs\0", 0), Ok(0), b"root inside mounts");
    checks.is(call(SYS_SETRESUID, [USER, USER, USER, 0, 0]), Ok(0), b"leave root");
    checks.is(mount(b"none\0", b"/work/a\0", b"tmpfs\0", 0), Err(EPERM), b"no mount after leaving root");
    checks.is(umount(b"/work/a\0", MNT_DETACH), Err(EPERM), b"no umount after leaving root");
}

/// Mounts and detaches filesystems that a file mapping keeps, until no more fit. Then unmaps the files,
/// after which there must be room again. Returns how many fitted. (A process has too few descriptors
/// to keep them all with open files.)
fn fill(checks: &mut Checks, target: &[u8], file: &[u8]) -> usize {
    let mut pages = [0; 300];
    let mut count = 0;
    let last = loop {
        let mounted = mount(b"none\0", target, b"tmpfs\0", 0);
        if mounted.is_err() || count == pages.len() {
            break mounted;
        }
        let fd = open(file, O_CREAT_RDWR).unwrap_or(-1);
        pages[count] = map(fd, PROT_READ, MAP_SHARED).unwrap_or(0);
        close(fd);
        let _ = umount(target, MNT_DETACH);
        count += 1;
    };
    checks.is(last, Err(ENOSPC), b"the filesystems run out");
    for page in &pages[..count] {
        checks.is(call(SYS_MUNMAP, [*page, PAGE, 0, 0, 0]), Ok(0), b"unmap a file");
    }
    checks.is(mount(b"none\0", target, b"tmpfs\0", 0), Ok(0), b"unmapping the files makes room");
    checks.is(umount(target, MNT_DETACH), Ok(0), b"umount the last one");
    count
}

fn fill_as_user(checks: &mut Checks) {
    checks.is(call(SYS_SETUID, [USER, 0, 0, 0, 0]), Ok(0), b"setuid");
    checks.is(unshare(CLONE_NEWUSER | CLONE_NEWNS), Ok(0), b"a namespace to fill");
    let count = fill(checks, b"/work/a\0", b"/work/a/f\0");
    checks.that((100..=192).contains(&count), b"a user cannot take every filesystem");
}

fn fill_as_root(checks: &mut Checks) {
    let count = fill(checks, b"/m\0", b"/m/f\0");
    checks.that(count > 192, b"root can use the reserve");
}

fn reclaim(checks: &mut Checks) {
    checks.is(call(SYS_SETUID, [USER, 0, 0, 0, 0]), Ok(0), b"setuid");
    for _ in 0..80 {
        let child = start(CLONE_NEWUSER | CLONE_NEWNS, |checks| {
            checks.is(mount(b"none\0", b"/work/a\0", b"tmpfs\0", 0), Ok(0), b"a mount in the loop");
            checks.is(probe(b"/work/a/f\0", O_CREAT_RDWR), Ok(0), b"a file in the loop");
        });
        if !finished(child) {
            checks.that(false, b"80 namespaces in a row");
            break;
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let mut checks = Checks(0);
    for directory in [&b"/proc\0"[..], b"/work\0"] {
        let _ = mkdir(directory);
    }
    checks.is(mount(b"proc\0", b"/proc\0", b"proc\0", 0), Ok(0), b"mount /proc");
    checks.is(
        call(
            SYS_MOUNT,
            [text(b"none\0"), text(b"/work\0"), text(b"tmpfs\0"), MS_NOSUID, text(b"mode=1777\0")],
        ),
        Ok(0),
        b"mount /work",
    );
    checks.is(probe(b"/work/file\0", O_CREAT_RDWR), Ok(0), b"create /work/file");
    checks.is(mkdir(b"/work/a\0"), Ok(0), b"mkdir /work/a");
    root_checks(&mut checks);
    for (label, body) in [
        (&b"mount calls of a plain user"[..], plain_user_checks as fn(&mut Checks)),
        (b"a sandbox beside its parent", side_by_side),
        (b"reclaim", reclaim),
        (b"mapped files", mapped_files),
        (b"leaving root", leaves_root),
        (b"filling as a user", fill_as_user),
        (b"filling as root", fill_as_root),
    ] {
        checks.that(finished(start(0, body)), label);
    }
    if checks.0 == 0 {
        say(b"HATOS K31 mount namespaces: PASS\n");
        0
    } else {
        say(b"HATOS K31 mount namespaces: FAIL\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K31 mount namespaces: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
