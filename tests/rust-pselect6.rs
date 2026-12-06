//! AArch64 guest fixture verifying Linux `pselect6` (syscall 72) and `select()` semantics.

use std::{
    ffi::{c_int, c_long, c_void},
    io,
    sync::atomic::{AtomicUsize, Ordering},
};

const SYS_PSELECT6: c_long = 72;
const FD_SETSIZE: usize = 1024;
const FD_WORDS: usize = FD_SETSIZE / 64;

const EINTR: i32 = 4;
const EBADF: i32 = 9;
const EFAULT: i32 = 14;
const EINVAL: i32 = 22;

const SIGUSR1: c_int = 10;
const SIGUSR2: c_int = 12;
const SIGTERM: c_int = 15;
const SIG_BLOCK: c_int = 0;
const SIG_SETMASK: c_int = 2;

const AF_UNIX: c_int = 1;
const SOCK_STREAM: c_int = 1;

#[repr(C)]
#[derive(Clone, Copy)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Timeval {
    tv_sec: i64,
    tv_usec: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FdSet {
    fds_bits: [u64; FD_WORDS],
}

impl FdSet {
    const fn empty() -> Self {
        Self {
            fds_bits: [0; FD_WORDS],
        }
    }

    fn set(&mut self, fd: c_int) {
        let idx = usize::try_from(fd).unwrap();
        self.fds_bits[idx / 64] |= 1u64 << (idx % 64);
    }

    fn is_set(&self, fd: c_int) -> bool {
        let idx = usize::try_from(fd).unwrap();
        (self.fds_bits[idx / 64] & (1u64 << (idx % 64))) != 0
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SigsetArgpack {
    ss: *const u64,
    ss_len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Sigaction {
    sa_handler: usize,
    sa_mask: [u64; 16],
    sa_flags: c_int,
    sa_restorer: usize,
}

unsafe extern "C" {
    fn syscall(n: c_long, ...) -> c_long;
    fn fork() -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn _exit(status: c_int) -> !;
    fn getpid() -> c_int;
    fn kill(pid: c_int, sig: c_int) -> c_int;
    fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;
    fn socketpair(domain: c_int, ty: c_int, protocol: c_int, sv: *mut c_int) -> c_int;
    fn dup3(oldfd: c_int, newfd: c_int, flags: c_int) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    fn nanosleep(req: *const Timespec, rem: *mut Timespec) -> c_int;
    fn select(
        nfds: c_int,
        readfds: *mut FdSet,
        writefds: *mut FdSet,
        exceptfds: *mut FdSet,
        timeout: *mut Timeval,
    ) -> c_int;
    fn sigaction(sig: c_int, act: *const Sigaction, oldact: *mut Sigaction) -> c_int;
    fn sigprocmask(how: c_int, set: *const [u64; 16], oldset: *mut [u64; 16]) -> c_int;
}

static HANDLER_CALLS: AtomicUsize = AtomicUsize::new(0);
static HANDLER_SAW_USR2_UNBLOCKED: AtomicUsize = AtomicUsize::new(0);
static NESTED_RESTORE_OK: AtomicUsize = AtomicUsize::new(0);
static RO_TS: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 50_000_000,
};

extern "C" fn usr1_handler(sig: c_int) {
    assert_eq!(sig, SIGUSR1);
    HANDLER_CALLS.fetch_add(1, Ordering::SeqCst);
    let mut cur = [0u64; 16];
    // SAFETY: `cur` is a valid writable sigset buffer.
    let rc = unsafe { sigprocmask(SIG_BLOCK, core::ptr::null(), &raw mut cur) };
    assert_eq!(rc, 0);
    let usr2_bit = 1u64 << (SIGUSR2 - 1);
    if (cur[0] & usr2_bit) == 0 {
        HANDLER_SAW_USR2_UNBLOCKED.fetch_add(1, Ordering::SeqCst);
    }

    // Nested pselect6 inside signal handler: install a distinct temp mask blocking SIGUSR2,
    // verify it returns 0 and restores the handler's own mask (cur[0]) before rt_sigreturn.
    let nested_mask = usr2_bit;
    let nested_arg = SigsetArgpack {
        ss: &raw const nested_mask,
        ss_len: 8,
    };
    let mut nested_ts = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let (ret, err) = raw_pselect6(
        0,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        &raw mut nested_ts,
        &raw const nested_arg,
    );
    assert_eq!((ret, err), (0, 0));
    let mut after_nested = [0u64; 16];
    // SAFETY: `after_nested` is a valid writable sigset buffer.
    assert_eq!(
        unsafe { sigprocmask(SIG_BLOCK, core::ptr::null(), &raw mut after_nested) },
        0
    );
    if after_nested[0] == cur[0] {
        NESTED_RESTORE_OK.fetch_add(1, Ordering::SeqCst);
    }
}

fn raw_pselect6(
    nfds: c_int,
    readfds: *mut FdSet,
    writefds: *mut FdSet,
    exceptfds: *mut FdSet,
    timeout: *mut Timespec,
    sigmask: *const SigsetArgpack,
) -> (c_long, i32) {
    // SAFETY: Invokes AArch64 Linux syscall 72 (`pselect6`) with 6 register arguments.
    let ret = unsafe {
        syscall(
            SYS_PSELECT6,
            nfds as c_long,
            readfds,
            writefds,
            exceptfds,
            timeout,
            sigmask,
        )
    };
    let err = if ret == -1 {
        io::Error::last_os_error().raw_os_error().unwrap_or(0)
    } else {
        0
    };
    (ret, err)
}

fn current_sigmask() -> u64 {
    let mut set = [0u64; 16];
    // SAFETY: `set` is a valid writable buffer for sigprocmask.
    let rc = unsafe { sigprocmask(SIG_BLOCK, core::ptr::null(), &raw mut set) };
    assert_eq!(rc, 0);
    set[0]
}

fn set_sigmask(mask: u64) {
    let mut set = [0u64; 16];
    set[0] = mask;
    // SAFETY: `set` is a valid readable sigset buffer.
    let rc = unsafe { sigprocmask(SIG_SETMASK, &raw const set, core::ptr::null_mut()) };
    assert_eq!(rc, 0);
}

fn test_hatos_fd_setsize_cap() {
    let mut ts = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    for bad_nfds in [(FD_SETSIZE + 1) as c_int, c_int::MAX] {
        let (ret, err) = raw_pselect6(
            bad_nfds,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            &raw mut ts,
            core::ptr::null(),
        );
        assert_eq!((ret, err), (-1, EINVAL));
    }
}

fn test_validation_and_efault() {
    let mut ts = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let (ret, err) = raw_pselect6(
        -1,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        &raw mut ts,
        core::ptr::null(),
    );
    assert_eq!((ret, err), (-1, EINVAL));

    for bad_ts in [
        Timespec {
            tv_sec: -1,
            tv_nsec: 0,
        },
        Timespec {
            tv_sec: 0,
            tv_nsec: -1,
        },
        Timespec {
            tv_sec: 0,
            tv_nsec: 1_000_000_000,
        },
    ] {
        let mut t = bad_ts;
        let (ret, err) = raw_pselect6(
            0,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            &raw mut t,
            core::ptr::null(),
        );
        assert_eq!((ret, err), (-1, EINVAL));
    }

    let dummy_mask = 0u64;
    let bad_argpack = SigsetArgpack {
        ss: &raw const dummy_mask,
        ss_len: 4,
    };
    let (ret, err) = raw_pselect6(
        0,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        &raw mut ts,
        &raw const bad_argpack,
    );
    assert_eq!((ret, err), (-1, EINVAL));

    // EFAULT on bad pointers.
    let (ret, err) = raw_pselect6(
        0,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        0x1000 as *const SigsetArgpack,
    );
    assert_eq!((ret, err), (-1, EFAULT));

    let bad_ss_argpack = SigsetArgpack {
        ss: 0x1000 as *const u64,
        ss_len: 8,
    };
    let (ret, err) = raw_pselect6(
        0,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        &raw const bad_ss_argpack,
    );
    assert_eq!((ret, err), (-1, EFAULT));

    let (ret, err) = raw_pselect6(
        0,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        0x1000 as *mut Timespec,
        core::ptr::null(),
    );
    assert_eq!((ret, err), (-1, EFAULT));

    let (ret, err) = raw_pselect6(
        1,
        0x1000 as *mut FdSet,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        &raw mut ts,
        core::ptr::null(),
    );
    assert_eq!((ret, err), (-1, EFAULT));
}

fn test_fd_sets_priority_high_fds_and_closed() {
    let mut sv = [0 as c_int; 2];
    // SAFETY: `sv` is a 2-element array.
    assert_eq!(
        unsafe { socketpair(AF_UNIX, SOCK_STREAM, 0, sv.as_mut_ptr()) },
        0
    );

    // Multi-set ready count: sv[0] is writable immediately; write a byte so it is also readable.
    let byte = 0x5au8;
    // SAFETY: `sv[1]` is an open socket FD.
    assert_eq!(
        unsafe { write(sv[1], (&raw const byte).cast::<c_void>(), 1) },
        1
    );

    let mut rfds = FdSet::empty();
    let mut wfds = FdSet::empty();
    rfds.set(sv[0]);
    wfds.set(sv[0]);
    let mut zero_ts = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let (ret, err) = raw_pselect6(
        sv[0] + 1,
        &raw mut rfds,
        &raw mut wfds,
        core::ptr::null_mut(),
        &raw mut zero_ts,
        core::ptr::null(),
    );
    assert_eq!((ret, err), (2, 0));
    assert!(rfds.is_set(sv[0]));
    assert!(wfds.is_set(sv[0]));

    // Drain sv[0] and test EBADF + preserving user fd_set when closed FD is alongside ready FD.
    let mut tmp = 0u8;
    // SAFETY: `sv[0]` has 1 byte ready.
    assert_eq!(
        unsafe { read(sv[0], (&raw mut tmp).cast::<c_void>(), 1) },
        1
    );

    let mut pfd = [0 as c_int; 2];
    // SAFETY: `pfd` is a 2-element array.
    assert_eq!(unsafe { pipe2(pfd.as_mut_ptr(), 0) }, 0);
    let closed_fd = pfd[1];
    // SAFETY: `closed_fd` is open.
    assert_eq!(unsafe { close(closed_fd) }, 0);

    let mut bad_wfds = FdSet::empty();
    bad_wfds.set(sv[0]); // ready for write
    bad_wfds.set(closed_fd); // closed -> must return EBADF and leave bad_wfds untouched
    let mut ebadf_ts = Timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    let (ret, err) = raw_pselect6(
        sv[0].max(closed_fd) + 1,
        core::ptr::null_mut(),
        &raw mut bad_wfds,
        core::ptr::null_mut(),
        &raw mut ebadf_ts,
        core::ptr::null(),
    );
    assert_eq!((ret, err), (-1, EBADF));
    assert!(bad_wfds.is_set(sv[0]));
    assert!(bad_wfds.is_set(closed_fd));
    assert!(
        ebadf_ts.tv_sec < 1 && (ebadf_ts.tv_sec > 0 || ebadf_ts.tv_nsec > 0),
        "expected nonzero timeout remaining writeback on EBADF, got {}s {}ns",
        ebadf_ts.tv_sec,
        ebadf_ts.tv_nsec
    );

    // Read-only timeout buffer: writeback fault is ignored and ready count is preserved.
    let mut ro_wfds = FdSet::empty();
    ro_wfds.set(sv[0]);
    let (ret, err) = raw_pselect6(
        sv[0] + 1,
        core::ptr::null_mut(),
        &raw mut ro_wfds,
        core::ptr::null_mut(),
        (&raw const RO_TS).cast_mut(),
        core::ptr::null(),
    );
    assert_eq!((ret, err), (1, 0));
    assert!(ro_wfds.is_set(sv[0]));

    // Pipe EOF: after write end closed, read end is readable (POLLHUP).
    let mut eof_rfds = FdSet::empty();
    eof_rfds.set(pfd[0]);
    let (ret, err) = raw_pselect6(
        pfd[0] + 1,
        &raw mut eof_rfds,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        &raw mut zero_ts,
        core::ptr::null(),
    );
    assert_eq!((ret, err), (1, 0));
    assert!(eof_rfds.is_set(pfd[0]));
    // SAFETY: `pfd[0]` is open.
    assert_eq!(unsafe { close(pfd[0]) }, 0);

    // High FDs across word boundaries: dup3 to fd 700 and fd 1023 (FD_SETSIZE - 1).
    // SAFETY: `sv[0]` is open.
    assert_eq!(unsafe { dup3(sv[0], 700, 0) }, 700);
    // SAFETY: `sv[0]` is open.
    assert_eq!(unsafe { dup3(sv[0], 1023, 0) }, 1023);
    // SAFETY: `close(1023)` closes 1023, leaving 700 open.
    assert_eq!(unsafe { close(1023) }, 0);

    // Partial last-word masking: bit 1023 is set in wfds (closed!), but nfds=701 ignores >= 701.
    let mut high_wfds = FdSet::empty();
    high_wfds.set(700);
    high_wfds.set(1023);
    let (ret, err) = raw_pselect6(
        701,
        core::ptr::null_mut(),
        &raw mut high_wfds,
        core::ptr::null_mut(),
        &raw mut zero_ts,
        core::ptr::null(),
    );
    assert_eq!((ret, err), (1, 0));
    assert!(high_wfds.is_set(700));

    // Re-open 1023 and test full FD_SETSIZE = 1024.
    // SAFETY: `sv[0]` is open.
    assert_eq!(unsafe { dup3(sv[0], 1023, 0) }, 1023);
    let mut full_wfds = FdSet::empty();
    full_wfds.set(700);
    full_wfds.set(1023);
    let (ret, err) = raw_pselect6(
        1024,
        core::ptr::null_mut(),
        &raw mut full_wfds,
        core::ptr::null_mut(),
        &raw mut zero_ts,
        core::ptr::null(),
    );
    assert_eq!((ret, err), (2, 0));
    assert!(full_wfds.is_set(700));
    assert!(full_wfds.is_set(1023));

    // musl select() wrapper test.
    let mut tv = Timeval {
        tv_sec: 0,
        tv_usec: 10_000,
    };
    let mut sel_wfds = FdSet::empty();
    sel_wfds.set(sv[0]);
    // SAFETY: Valid FdSet and Timeval pointers.
    let sel_ret = unsafe {
        select(
            sv[0] + 1,
            core::ptr::null_mut(),
            &raw mut sel_wfds,
            core::ptr::null_mut(),
            &raw mut tv,
        )
    };
    assert_eq!(sel_ret, 1);
    assert!(sel_wfds.is_set(sv[0]));

    // SAFETY: Clean up open FDs.
    unsafe {
        let _ = close(1023);
        let _ = close(700);
        let _ = close(sv[0]);
        let _ = close(sv[1]);
    }
}

fn test_timeout_writeback() {
    // 1. Timed out nfds == 0 writes remaining {0, 0}.
    let mut ts = Timespec {
        tv_sec: 0,
        tv_nsec: 20_000_000,
    };
    let (ret, err) = raw_pselect6(
        0,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        &raw mut ts,
        core::ptr::null(),
    );
    assert_eq!((ret, err), (0, 0));
    assert_eq!((ts.tv_sec, ts.tv_nsec), (0, 0));

    // 2. Early wakeup from child writing to pipe writes back 0 < rem < initial.
    let mut pfd = [0 as c_int; 2];
    // SAFETY: `pfd` is a 2-element array.
    assert_eq!(unsafe { pipe2(pfd.as_mut_ptr(), 0) }, 0);
    // SAFETY: `fork` creates child process.
    let child = unsafe { fork() };
    assert!(child >= 0);
    if child == 0 {
        let delay = Timespec {
            tv_sec: 0,
            tv_nsec: 30_000_000,
        };
        // SAFETY: Valid Timespec pointer.
        unsafe {
            let _ = nanosleep(&raw const delay, core::ptr::null_mut());
            let b = 1u8;
            let _ = write(pfd[1], (&raw const b).cast::<c_void>(), 1);
            _exit(0);
        }
    }

    let mut rfds = FdSet::empty();
    rfds.set(pfd[0]);
    let mut wake_ts = Timespec {
        tv_sec: 2,
        tv_nsec: 0,
    };
    let (ret, err) = raw_pselect6(
        pfd[0] + 1,
        &raw mut rfds,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        &raw mut wake_ts,
        core::ptr::null(),
    );
    assert_eq!((ret, err), (1, 0));
    assert!(rfds.is_set(pfd[0]));
    assert!(
        wake_ts.tv_sec < 2 && (wake_ts.tv_sec > 0 || wake_ts.tv_nsec > 0),
        "expected 0 < remaining < 2s, got {}s {}ns",
        wake_ts.tv_sec,
        wake_ts.tv_nsec
    );

    let mut status: c_int = 0;
    // SAFETY: Reap child.
    assert_eq!(unsafe { waitpid(child, &raw mut status, 0) }, child);
    assert_eq!(status, 0);
    // SAFETY: Close pipe FDs.
    unsafe {
        let _ = close(pfd[0]);
        let _ = close(pfd[1]);
    }
}

fn test_atomic_sigmask_and_eintr_races() {
    let sa = Sigaction {
        sa_handler: usr1_handler as *const () as usize,
        sa_mask: [0; 16],
        sa_flags: 0,
        sa_restorer: 0,
    };
    // SAFETY: Valid Sigaction struct for SIGUSR1.
    assert_eq!(
        unsafe { sigaction(SIGUSR1, &raw const sa, core::ptr::null_mut()) },
        0
    );

    let usr1_bit = 1u64 << (SIGUSR1 - 1);
    let usr2_bit = 1u64 << (SIGUSR2 - 1);
    let blocked_both = usr1_bit | usr2_bit;
    set_sigmask(blocked_both);
    assert_eq!(current_sigmask(), blocked_both);

    // Race 1: SIGUSR1 is already pending while blocked; pselect6 atomically unblocks both
    // SIGUSR1 and SIGUSR2. Must return -1/EINTR, deliver SIGUSR1 (handler sees SIGUSR2
    // unblocked), and restore blocked_both via rt_sigreturn.
    // SAFETY: Send SIGUSR1 to self while blocked.
    assert_eq!(unsafe { kill(getpid(), SIGUSR1) }, 0);
    assert_eq!(HANDLER_CALLS.load(Ordering::SeqCst), 0);

    let empty_mask = 0u64;
    let argpack = SigsetArgpack {
        ss: &raw const empty_mask,
        ss_len: 8,
    };
    let mut ts = Timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    let (ret, err) = raw_pselect6(
        0,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        &raw mut ts,
        &raw const argpack,
    );
    assert_eq!((ret, err), (-1, EINTR));
    assert_eq!(HANDLER_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(HANDLER_SAW_USR2_UNBLOCKED.load(Ordering::SeqCst), 1);
    assert_eq!(NESTED_RESTORE_OK.load(Ordering::SeqCst), 1);
    assert_eq!(current_sigmask(), blocked_both);

    // Race 2: Child posts SIGUSR1 asynchronously while parent calls pselect6 under the temporary
    // mask. Note: this exercises an independently posted asynchronous signal rather than
    // guaranteeing the parent is already in the sleeping state at the exact instant kill() runs.
    // SAFETY: `getpid` is an FFI call with no memory-safety preconditions.
    let parent_pid = unsafe { getpid() };
    // SAFETY: `fork` creates child process.
    let child = unsafe { fork() };
    assert!(child >= 0);
    if child == 0 {
        let delay = Timespec {
            tv_sec: 0,
            tv_nsec: 30_000_000,
        };
        // SAFETY: Sleep then signal parent.
        unsafe {
            let _ = nanosleep(&raw const delay, core::ptr::null_mut());
            let _ = kill(parent_pid, SIGUSR1);
            _exit(0);
        }
    }

    let mut ts2 = Timespec {
        tv_sec: 2,
        tv_nsec: 0,
    };
    let (ret, err) = raw_pselect6(
        0,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        &raw mut ts2,
        &raw const argpack,
    );
    assert_eq!((ret, err), (-1, EINTR));
    assert_eq!(HANDLER_CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(HANDLER_SAW_USR2_UNBLOCKED.load(Ordering::SeqCst), 2);
    assert_eq!(NESTED_RESTORE_OK.load(Ordering::SeqCst), 2);
    assert_eq!(current_sigmask(), blocked_both);
    assert!(
        ts2.tv_sec < 2 && (ts2.tv_sec > 0 || ts2.tv_nsec > 0),
        "expected 0 < remaining < 2s after EINTR, got {}s {}ns",
        ts2.tv_sec,
        ts2.tv_nsec
    );

    let mut status: c_int = 0;
    // SAFETY: Reap child.
    assert_eq!(unsafe { waitpid(child, &raw mut status, 0) }, child);
    assert_eq!(status, 0);

    // Non-EINTR paths with temporary sigmask also restore original mask (timeout=0 and EBADF).
    let mut zero_ts = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let (ret, err) = raw_pselect6(
        0,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        &raw mut zero_ts,
        &raw const argpack,
    );
    assert_eq!((ret, err), (0, 0));
    assert_eq!(current_sigmask(), blocked_both);

    let mut bad_fds = FdSet::empty();
    bad_fds.set(999);
    let (ret, err) = raw_pselect6(
        1000,
        &raw mut bad_fds,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        &raw mut zero_ts,
        &raw const argpack,
    );
    assert_eq!((ret, err), (-1, EBADF));
    assert_eq!(current_sigmask(), blocked_both);

    // SIG_IGN signal unblocked by temporary mask must NOT cause EINTR and must restore mask.
    let sa_ign = Sigaction {
        sa_handler: 1, // SIG_IGN
        sa_mask: [0; 16],
        sa_flags: 0,
        sa_restorer: 0,
    };
    // SAFETY: Valid Sigaction struct for SIGUSR2.
    assert_eq!(
        unsafe { sigaction(SIGUSR2, &raw const sa_ign, core::ptr::null_mut()) },
        0
    );
    // SAFETY: Send SIGUSR2 while blocked; temporary mask unblocks it.
    assert_eq!(unsafe { kill(getpid(), SIGUSR2) }, 0);
    let mut ign_ts = Timespec {
        tv_sec: 0,
        tv_nsec: 15_000_000,
    };
    let (ret, err) = raw_pselect6(
        0,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        &raw mut ign_ts,
        &raw const argpack,
    );
    assert_eq!((ret, err), (0, 0));
    assert_eq!(current_sigmask(), blocked_both);

    // Drain any pending ignored SIGUSR2 (signal 12 < SIGTERM 15) on EL0 return before queuing
    // SIGTERM so SIGTERM is the lowest-numbered deliverable signal during the regression check.
    set_sigmask(usr1_bit);

    // Ready FD + newly unblocked fatal-default signal (SIGTERM): pselect6 must return readiness
    // with the original mask restored rather than killing the process before checking FDs.
    let term_bit = 1u64 << (SIGTERM - 1);
    set_sigmask(blocked_both | term_bit);
    // SAFETY: `kill(getpid(), SIGTERM)` queues SIGTERM while it is blocked.
    assert_eq!(unsafe { kill(getpid(), SIGTERM) }, 0);
    let mut sv = [0 as c_int; 2];
    // SAFETY: `sv` is a 2-element array.
    assert_eq!(
        unsafe { socketpair(AF_UNIX, SOCK_STREAM, 0, sv.as_mut_ptr()) },
        0
    );
    let mut ready_wfds = FdSet::empty();
    ready_wfds.set(sv[0]);
    let (ret, err) = raw_pselect6(
        sv[0] + 1,
        core::ptr::null_mut(),
        &raw mut ready_wfds,
        core::ptr::null_mut(),
        &raw mut zero_ts,
        &raw const argpack,
    );
    assert_eq!((ret, err), (1, 0));
    assert!(ready_wfds.is_set(sv[0]));
    assert_eq!(current_sigmask(), blocked_both | term_bit);

    // Safely drain the pending SIGTERM by temporarily ignoring it and unblocking it, then restore
    // SIG_DFL and the original mask.
    let sa_dfl = Sigaction {
        sa_handler: 0, // SIG_DFL
        sa_mask: [0; 16],
        sa_flags: 0,
        sa_restorer: 0,
    };
    // SAFETY: Valid Sigaction structs for SIGTERM.
    unsafe {
        assert_eq!(
            sigaction(SIGTERM, &raw const sa_ign, core::ptr::null_mut()),
            0
        );
        set_sigmask(blocked_both);
        assert_eq!(
            sigaction(SIGTERM, &raw const sa_dfl, core::ptr::null_mut()),
            0
        );
        let _ = close(sv[0]);
        let _ = close(sv[1]);
    }
}

fn main() {
    println!("PSELECT6 TEST BEGIN");
    // Fork a worker child (PID 2) because HATOS sched::kill skips PID 1.
    // SAFETY: `fork` creates the worker child process.
    let pid = unsafe { fork() };
    assert!(pid >= 0, "fork failed");
    if pid == 0 {
        test_validation_and_efault();
        test_hatos_fd_setsize_cap();
        test_fd_sets_priority_high_fds_and_closed();
        test_timeout_writeback();
        test_atomic_sigmask_and_eintr_races();
        // SAFETY: Child exits with status 0 on success.
        unsafe { _exit(0) };
    }

    let mut status: c_int = 0;
    // SAFETY: Reap worker child.
    let waited = unsafe { waitpid(pid, &raw mut status, 0) };
    assert_eq!(waited, pid);
    assert_eq!(
        status, 0,
        "worker child failed with wait status {status:#x}"
    );
    println!("PSELECT6 TEST PASS");
}
