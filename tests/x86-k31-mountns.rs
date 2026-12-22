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
const SYS_SCHED_YIELD: c_long = 24;
const SYS_CLONE: c_long = 56;
const SYS_WAIT4: c_long = 61;
const SYS_CHDIR: c_long = 80;
const SYS_FCHDIR: c_long = 81;
const SYS_MKDIR: c_long = 83;
const SYS_READLINK: c_long = 89;
const SYS_CHMOD: c_long = 90;
const SYS_SETUID: c_long = 105;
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

const O_CREAT_RDWR: c_long = 0o102;
const O_DIRECTORY: c_long = 0o200_000;
const EPERM: c_int = 1;
const ENOENT: c_int = 2;
const EBUSY: c_int = 16;
const EINVAL: c_int = 22;
const EROFS: c_int = 30;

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

/// Whether the caller's mount table holds `needle`.
fn mountinfo_has(path: &[u8], needle: &[u8]) -> bool {
    let mut buffer = [0_u8; 4096];
    let Ok(fd) = open(path, 0) else { return false };
    let mut length = 0;
    while let Ok(count) = call(
        SYS_READ,
        [fd, buffer[length..].as_mut_ptr() as c_long, (buffer.len() - length) as c_long, 0, 0],
    ) {
        if count == 0 {
            break;
        }
        length += count as usize;
    }
    close(fd);
    contains(&buffer[..length], needle)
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
    checks.that(!mountinfo_has(b"/proc/self/mountinfo\0", b"newroot"), b"its mounts are not in the parent's table");
    checks.is(probe(b"/work/a/newroot\0", 0), Err(ENOENT), b"its files are not in the parent's tree");
    checks.is(probe(b"/work/go\0", O_CREAT_RDWR), Ok(0), b"the read-only bind does not bind the parent");
    checks.that(finished(child), b"the sandbox passes");
    checks.that(mount_link(&mut after) == length && before == after, b"the parent stays in its namespace");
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
