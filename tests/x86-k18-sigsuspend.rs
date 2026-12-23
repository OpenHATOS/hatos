//! Static musl /init for the x86-64 UEFI smoke of contract K18
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k18`. It checks:
//!
//! - `rt_sigsuspend` in a fork child with SIGTERM blocked. The parent sends SIGUSR1, the handler
//!   runs with SIGUSR1 blocked, the frame records the mask from before the wait (SIGUSR2), and
//!   the call returns EINTR. The mask after the return is the one from before the wait.
//! - A blocked signal stays pending. A SIGUSR2 sent to a child that blocks it runs the handler
//!   only after the child unblocks it, and the handler's mask is the empty set.
//! - A signal that is ignored and not blocked does not end a wait. A later SIGUSR1 does.
//! - A signal that is pending and blocked when the wait starts is taken as soon as the wait
//!   unblocks it, and the call returns EINTR at once.
//! - A process that is not waiting takes SIGUSR1 at its next system call.
//! - SIGTERM with no handler ends a child waiting in `rt_sigsuspend`, and `wait4` reports death
//!   by SIGTERM. `kill(pid, 0)` finds the child.
//! - `rt_sigsuspend` refuses a set size other than 8 with EINVAL, and an unreadable set with EFAULT.
//! - `kill`, `tkill` and `tgkill` to a process or thread that does not exist return ESRCH.
//! - `tgkill` delivers SIGUSR2 to a thread waiting in `rt_sigsuspend`. The handler runs in that
//!   thread, and the thread returns EINTR.
//! - PID 1 (this fixture) receives handled self-signals (`tgkill`/`kill`) and root-child signals,
//!   ignores `SIG_DFL` and `SIGKILL` without dying, keeps a blocked `SIG_DFL` signal pending until
//!   a handler is installed and unblocked, and refuses unprivileged senders with EPERM (#573).
//! - `kill` reports `SI_USER` with `si_pid`/`si_uid` and `tgkill` reports `SI_TKILL`; ignored
//!   unblocked signals do not interrupt `nanosleep` or `futex` waits with EINTR; `rt_sigpending`
//!   and `rt_sigtimedwait` inspect/consume pending signals; and `rt_sigsuspend` called from inside
//!   a signal handler delivers a nested signal and returns EINTR (#478).
#![no_std]
#![no_main]

use core::{
    arch::{asm, naked_asm},
    ffi::{c_char, c_int, c_long, c_ulong, c_void},
    panic::PanicInfo,
    ptr,
    sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering},
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn fork() -> c_int;
    fn pipe(fds: *mut c_int) -> c_int;
    fn read(fd: c_int, buffer: *mut u8, length: usize) -> isize;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn _exit(status: c_int) -> !;
    fn __errno_location() -> *mut c_int;
    fn pthread_create(
        thread: *mut c_ulong,
        attributes: *const c_void,
        start: extern "C" fn(*mut c_void) -> *mut c_void,
        argument: *mut c_void,
    ) -> c_int;
    fn pthread_join(thread: c_ulong, result: *mut *mut c_void) -> c_int;
}

const WAIT4: c_long = 61;
const KILL: c_long = 62;
const RT_SIGACTION: c_long = 13;
const RT_SIGPROCMASK: c_long = 14;
const NANOSLEEP: c_long = 35;
const RT_SIGPENDING: c_long = 127;
const RT_SIGTIMEDWAIT: c_long = 128;
const RT_SIGSUSPEND: c_long = 130;
const SIGALTSTACK: c_long = 131;
const SA_ONSTACK: u64 = 0x0800_0000;
const SCHED_YIELD: c_long = 24;
const GETPID: c_long = 39;
const SETUID: c_long = 105;
const GETTID: c_long = 186;
const TKILL: c_long = 200;
const FUTEX: c_long = 202;
const TGKILL: c_long = 234;

const FUTEX_WAIT: c_long = 0;
const FUTEX_WAKE: c_long = 1;
const SI_USER: c_int = 0;
const SI_TKILL: c_int = -6;

const SIG_BLOCK: c_long = 0;
const SIG_UNBLOCK: c_long = 1;
const SIG_SETMASK: c_long = 2;
const SIGUSR1: c_int = 10;
const SIGUSR2: c_int = 12;
const SIGTERM: c_int = 15;
const SIGKILL: c_int = 9;
const SIGSTOP: c_int = 19;
const SIG_DFL: usize = 0;
const SIG_IGN: usize = 1;
const SA_SIGINFO: u64 = 0x4;
const SA_RESTORER: u64 = 0x0400_0000;
const EPERM: c_int = 1;
const EINTR: c_int = 4;
const EAGAIN: c_int = 11;
const ESRCH: c_int = 3;
const EFAULT: c_int = 14;
const EINVAL: c_int = 22;

/// Signal sets, one bit per signal (signal `n` is bit `n - 1`).
const USR1: u64 = 1 << 9;
const USR2: u64 = 1 << 11;
const TERM: u64 = 1 << 14;

/// A process id and thread id that no process holds in this fixture.
const MISSING: c_long = 4000;

/// Handler records, shared by the threads of one process. Each fork child has its own copy.
static RUNS: AtomicUsize = AtomicUsize::new(0);
static SEEN_SIGNAL: AtomicI32 = AtomicI32::new(0);
/// The mask the frame records to restore (`uc_sigmask`).
static SEEN_MASK: AtomicU64 = AtomicU64::new(0);
/// The blocked set read inside the handler.
static SEEN_INSIDE: AtomicU64 = AtomicU64::new(0);
static SEEN_TID: AtomicI32 = AtomicI32::new(0);
static SEEN_CODE: AtomicI32 = AtomicI32::new(-999);
static SEEN_PID: AtomicI32 = AtomicI32::new(-1);
static SEEN_UID: AtomicI32 = AtomicI32::new(-1);
static FUTEX_WORD: AtomicI32 = AtomicI32::new(0);
static FUTEX_RES: AtomicI32 = AtomicI32::new(-999);
static NESTED_SUSPEND_OK: AtomicUsize = AtomicUsize::new(0);
static NESTED_INNER_RUNS: AtomicUsize = AtomicUsize::new(0);
static ENTERED: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
struct SigInfo {
    si_signo: c_int,
    si_errno: c_int,
    si_code: c_int,
    _pad: c_int,
    si_pid: c_int,
    si_uid: u32,
    _rest: [u8; 104],
}
static RETURNED: AtomicUsize = AtomicUsize::new(0);
static WORKER_TID: AtomicI32 = AtomicI32::new(0);
static WORKER_OK: AtomicUsize = AtomicUsize::new(0);

/// `stack_t`-less `ucontext_t` for the Linux x86-64 layout; `uc_sigmask` is at offset 296.
#[repr(C)]
#[allow(dead_code, reason = "fields are read by the kernel through a pointer")]
struct UContext {
    flags: u64,
    link: u64,
    stack: [u64; 3],
    gregs: [u64; 23],
    fpstate: u64,
    reserved: [u64; 8],
    sigmask: u64,
}

/// The kernel's `struct sigaction` for x86-64: handler, flags, restorer and a one-word mask.
#[repr(C)]
#[allow(dead_code, reason = "fields are read by the kernel through a pointer")]
struct SigAction {
    handler: usize,
    flags: u64,
    restorer: usize,
    mask: u64,
}

type Handler = unsafe extern "C" fn(c_int, *mut c_void, *mut UContext);

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

fn errno() -> c_int {
    // SAFETY: musl returns a pointer to this thread's errno, which is always valid.
    unsafe { *__errno_location() }
}

/// Writes `value` in decimal. Used only in diagnostic lines.
fn say_int(value: c_long) {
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

fn check(name: &[u8], passed: bool) -> bool {
    let prefix: &[u8] = if passed { b"ok: " } else { b"FAIL: " };
    say(prefix);
    say(name);
    say(b"\n");
    passed
}

/// Restorer: `rt_sigreturn`. The kernel returns here through the handler's return address.
#[unsafe(naked)]
unsafe extern "C" fn restorer() {
    naked_asm!("mov eax, 15", "syscall")
}

/// Records one handler run: the signal, siginfo sender fields, the saved mask, the mask blocked
/// inside the handler, and the thread that ran it.
unsafe extern "C" fn record(signal: c_int, info: *mut c_void, context: *mut UContext) {
    // SAFETY: The kernel passes the siginfo_t and ucontext_t of this frame, valid until return.
    let saved = unsafe { (*context).sigmask };
    if !info.is_null() {
        // SAFETY: `info` points to the 128-byte Linux x86-64 `siginfo_t` in the signal frame.
        let siginfo = unsafe { &*(info.cast::<SigInfo>()) };
        SEEN_CODE.store(siginfo.si_code, Ordering::Relaxed);
        SEEN_PID.store(siginfo.si_pid, Ordering::Relaxed);
        SEEN_UID.store(siginfo.si_uid as c_int, Ordering::Relaxed);
    }
    let mut inside: u64 = 0;
    // SAFETY: `inside` is a writable 8-byte set, and a null set only reads the mask.
    unsafe { syscall(RT_SIGPROCMASK, SIG_BLOCK, ptr::null::<u64>(), &raw mut inside, 8 as c_long) };
    SEEN_SIGNAL.store(signal, Ordering::Relaxed);
    SEEN_MASK.store(saved, Ordering::Relaxed);
    SEEN_INSIDE.store(inside, Ordering::Relaxed);
    SEEN_TID.store(gettid(), Ordering::Relaxed);
    RUNS.fetch_add(1, Ordering::Relaxed);
}

/// Installs `handler` for `signal` with the raw Linux x86-64 `rt_sigaction` layout.
fn install(signal: c_int, handler: Handler) -> c_long {
    let action = SigAction {
        handler: handler as *const () as usize,
        flags: SA_SIGINFO | SA_RESTORER,
        restorer: restorer as *const () as usize,
        mask: 0,
    };
    // SAFETY: The action is a complete kernel sigaction for an 8-byte mask.
    unsafe {
        syscall(
            RT_SIGACTION,
            c_long::from(signal),
            &raw const action,
            ptr::null::<SigAction>(),
            8 as c_long,
        )
    }
}

/// Sets `signal` back to its default disposition (`SIG_DFL`).
fn reset_default(signal: c_int) -> c_long {
    let action = SigAction {
        handler: SIG_DFL,
        flags: 0,
        restorer: 0,
        mask: 0,
    };
    // SAFETY: The action is a complete kernel sigaction for an 8-byte mask.
    unsafe {
        syscall(
            RT_SIGACTION,
            c_long::from(signal),
            &raw const action,
            ptr::null::<SigAction>(),
            8 as c_long,
        )
    }
}

/// Sets `signal` to ignored.
fn ignore(signal: c_int) -> c_long {
    let action = SigAction {
        handler: SIG_IGN,
        flags: 0,
        restorer: 0,
        mask: 0,
    };
    // SAFETY: The action is a complete kernel sigaction for an 8-byte mask.
    unsafe {
        syscall(
            RT_SIGACTION,
            c_long::from(signal),
            &raw const action,
            ptr::null::<SigAction>(),
            8 as c_long,
        )
    }
}

fn set_mask(how: c_long, set: u64) -> c_long {
    // SAFETY: `set` is a readable 8-byte set for the duration of the call.
    unsafe { syscall(RT_SIGPROCMASK, how, &raw const set, ptr::null::<u64>(), 8 as c_long) }
}

fn current_mask() -> u64 {
    let mut mask: u64 = 0;
    // SAFETY: `mask` is a writable 8-byte set, and a null set only reads the mask.
    unsafe { syscall(RT_SIGPROCMASK, SIG_BLOCK, ptr::null::<u64>(), &raw mut mask, 8 as c_long) };
    mask
}

/// `rt_sigsuspend` with the set at `set`. Returns -1 with errno set when it returns.
///
/// # Safety
/// `set` must be readable for 8 bytes, or null for the EFAULT path.
unsafe fn suspend(set: *const u64) -> c_long {
    // SAFETY: The caller passes a readable set, or a bad address that the kernel refuses.
    unsafe { syscall(RT_SIGSUSPEND, set, 8 as c_long) }
}

fn kill(pid: c_long, signal: c_long) -> c_long {
    // SAFETY: kill takes two integers and reads no user memory.
    unsafe { syscall(KILL, pid, signal) }
}

fn gettid() -> c_int {
    // SAFETY: gettid takes no arguments and reads no user memory.
    unsafe { syscall(GETTID) as c_int }
}

fn getpid() -> c_long {
    // SAFETY: getpid takes no arguments and reads no user memory.
    unsafe { syscall(GETPID) }
}

fn yield_now() {
    // SAFETY: sched_yield takes no arguments and reads no user memory.
    unsafe { syscall(SCHED_YIELD) };
}

fn pipe_pair() -> Option<[c_int; 2]> {
    let mut fds: [c_int; 2] = [-1; 2];
    // SAFETY: `fds` holds the two descriptors that pipe writes.
    if unsafe { pipe(fds.as_mut_ptr()) } == 0 { Some(fds) } else { None }
}

/// Closes a pipe end this process holds, so that a dead peer reads as end of file.
fn close_end(fd: c_int) {
    // SAFETY: `fd` is a pipe end this process opened and has not closed.
    unsafe { close(fd) };
}

/// Writes one byte to `fd`, as the child's "ready" or the parent's "go".
fn signal_peer(fd: c_int) {
    let byte = 1_u8;
    // SAFETY: One readable byte, and the descriptor is a pipe end this process holds.
    unsafe { write(fd, &raw const byte, 1) };
}

/// Blocks until one byte arrives on `fd`. Returns false if the read fails.
fn wait_peer(fd: c_int) -> bool {
    let mut byte = 0_u8;
    // SAFETY: One writable byte, and the descriptor is a pipe end this process holds.
    unsafe { read(fd, &raw mut byte, 1) == 1 }
}

/// Reaps `child` and checks its wait status: `expect` is 0 for a normal exit, or the signal
/// number for death by that signal. The wait is bounded, so a child that never ends fails the
/// check instead of hanging the fixture: after the bound the child is killed.
fn reaped_with_status(child: c_int, expect: c_int) -> bool {
    const WNOHANG: c_long = 1;
    for _ in 0..100_000 {
        let mut status: c_int = -1;
        // SAFETY: wait4 receives a valid pid and writable status storage.
        let waited = unsafe { syscall(WAIT4, c_long::from(child), &raw mut status, WNOHANG, 0 as c_long) };
        if waited == c_long::from(child) {
            if status == expect {
                return true;
            }
            say(b"  child wait status ");
            say_int(c_long::from(status));
            say(b", expected ");
            say_int(c_long::from(expect));
            say(b"\n");
            return false;
        }
        if waited < 0 {
            say(b"  wait4 failed, errno ");
            say_int(c_long::from(errno()));
            say(b"\n");
            return false;
        }
        yield_now();
    }
    say(b"  child did not end within the bound; killed\n");
    kill(c_long::from(child), c_long::from(SIGKILL));
    false
}

/// Ends the check for `child`. A step that failed ends the child with SIGKILL first, so the
/// fixture never waits on a child that cannot finish. Returns whether the steps held and the
/// child ended with `expect`.
fn finish(child: c_int, steps_held: bool, expect: c_int) -> bool {
    if !steps_held {
        kill(c_long::from(child), c_long::from(SIGKILL));
    }
    let ended = reaped_with_status(child, expect);
    steps_held && ended
}

/// Forks. The child runs `body` and never returns from it. Returns the child's pid in the parent.
fn fork_child(body: fn() -> !) -> Option<c_int> {
    // SAFETY: The child calls only `body`, which never returns.
    let child = unsafe { fork() };
    if child == 0 {
        body();
    }
    (child > 0).then_some(child)
}

fn reset_records() {
    RUNS.store(0, Ordering::Relaxed);
    SEEN_SIGNAL.store(0, Ordering::Relaxed);
    SEEN_MASK.store(0, Ordering::Relaxed);
    SEEN_INSIDE.store(0, Ordering::Relaxed);
    SEEN_CODE.store(-999, Ordering::Relaxed);
    SEEN_PID.store(-1, Ordering::Relaxed);
    SEEN_UID.store(-1, Ordering::Relaxed);
}

/// Child: waits with SIGTERM blocked, and the original mask holds SIGUSR2.
fn child_suspend_wakes() -> ! {
    // The pipe ends are kept in statics, so a child that starts from fork reads them there.
    let ready = READY.load(Ordering::Relaxed);
    reset_records();
    // SIGUSR1 is blocked until the wait. Otherwise a signal the parent sends right after the
    // ready byte could be taken on the return from the write, before `rt_sigsuspend` starts.
    if install(SIGUSR1, record) != 0 || set_mask(SIG_SETMASK, USR1 | USR2) != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(11) }
    }
    signal_peer(ready);
    let temporary = TERM;
    // SAFETY: `temporary` is a readable 8-byte set.
    let result = unsafe { suspend(&raw const temporary) };
    if result != -1 || errno() != EINTR {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(12) }
    }
    if RUNS.load(Ordering::Relaxed) != 1 || SEEN_SIGNAL.load(Ordering::Relaxed) != SIGUSR1 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(13) }
    }
    if SEEN_MASK.load(Ordering::Relaxed) != USR1 | USR2 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(14) }
    }
    if SEEN_INSIDE.load(Ordering::Relaxed) != TERM | USR1 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(15) }
    }
    if current_mask() != USR1 | USR2 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(16) }
    }
    // SAFETY: Ends this child with success.
    unsafe { _exit(0) }
}

/// The pipe ends a child needs. The parent sets them before the fork, and the child reads them.
static READY: AtomicI32 = AtomicI32::new(-1);
static GO: AtomicI32 = AtomicI32::new(-1);

/// Whether `child` has ended, without waiting for it. An ended child is reaped.
fn ended_without_waiting(child: c_int) -> bool {
    const WNOHANG: c_long = 1;
    let mut status: c_int = -1;
    // SAFETY: wait4 receives a valid pid and writable status storage.
    let waited = unsafe { syscall(WAIT4, c_long::from(child), &raw mut status, WNOHANG, 0 as c_long) };
    waited != 0
}

fn check_suspend_wakes() -> bool {
    let Some(ready) = pipe_pair() else { return false };
    READY.store(ready[1], Ordering::Relaxed);
    let Some(child) = fork_child(child_suspend_wakes) else { return false };
    close_end(ready[1]);
    if !wait_peer(ready[0]) {
        return finish(child, false, 0);
    }
    // No signal has been sent, so the child must still be in rt_sigsuspend. A child that has
    // ended here returned from the call without a signal.
    for _ in 0..16 {
        yield_now();
    }
    if ended_without_waiting(child) {
        say(b"  child ended before any signal was sent\n");
        return finish(child, false, 0);
    }
    let sent = kill(c_long::from(child), c_long::from(SIGUSR1)) == 0;
    finish(child, sent, 0)
}

/// Child: SIGUSR2 is blocked, so a signal sent while it waits stays pending until it unblocks it.
fn child_blocked_pending() -> ! {
    let ready = READY.load(Ordering::Relaxed);
    let go = GO.load(Ordering::Relaxed);
    reset_records();
    if install(SIGUSR2, record) != 0 || set_mask(SIG_SETMASK, USR2) != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(21) }
    }
    signal_peer(ready);
    if !wait_peer(go) {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(22) }
    }
    if RUNS.load(Ordering::Relaxed) != 0 {
        // SAFETY: Ends this child with a distinct failure status. The handler ran while blocked.
        unsafe { _exit(23) }
    }
    if set_mask(SIG_UNBLOCK, USR2) != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(24) }
    }
    // The pending signal is taken on the return from the unblocking call.
    if RUNS.load(Ordering::Relaxed) != 1 || SEEN_SIGNAL.load(Ordering::Relaxed) != SIGUSR2 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(25) }
    }
    if SEEN_MASK.load(Ordering::Relaxed) != 0 || current_mask() != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(26) }
    }
    // SAFETY: Ends this child with success.
    unsafe { _exit(0) }
}

fn check_blocked_pending() -> bool {
    let (Some(ready), Some(go)) = (pipe_pair(), pipe_pair()) else { return false };
    READY.store(ready[1], Ordering::Relaxed);
    GO.store(go[0], Ordering::Relaxed);
    let Some(child) = fork_child(child_blocked_pending) else { return false };
    close_end(ready[1]);
    close_end(go[0]);
    let sent = wait_peer(ready[0]) && kill(c_long::from(child), c_long::from(SIGUSR2)) == 0;
    // The child is blocked and has the signal pending. "go" is written even when the send
    // failed, so the child is never left waiting on it.
    signal_peer(go[1]);
    finish(child, sent, 0)
}

/// Child: SIGUSR2 is ignored, so its arrival must not end the wait. SIGUSR1 ends it.
fn child_ignored_no_wake() -> ! {
    let ready = READY.load(Ordering::Relaxed);
    reset_records();
    // SIGUSR1 is blocked until the empty-set wait, for the same reason as in check 1.
    if install(SIGUSR1, record) != 0 || ignore(SIGUSR2) != 0 || set_mask(SIG_SETMASK, USR1) != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(31) }
    }
    signal_peer(ready);
    let empty: u64 = 0;
    // SAFETY: `empty` is a readable 8-byte set.
    let result = unsafe { suspend(&raw const empty) };
    if result != -1 || errno() != EINTR {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(32) }
    }
    // The ignored signal never runs a handler. The first run must be SIGUSR1.
    if RUNS.load(Ordering::Relaxed) != 1 || SEEN_SIGNAL.load(Ordering::Relaxed) != SIGUSR1 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(33) }
    }
    // SAFETY: Ends this child with success.
    unsafe { _exit(0) }
}

fn check_ignored_no_wake() -> bool {
    let Some(ready) = pipe_pair() else { return false };
    READY.store(ready[1], Ordering::Relaxed);
    let Some(child) = fork_child(child_ignored_no_wake) else { return false };
    close_end(ready[1]);
    let mut sent = wait_peer(ready[0]) && kill(c_long::from(child), c_long::from(SIGUSR2)) == 0;
    // The child must still be waiting: it yields to this parent a few times before SIGUSR1.
    for _ in 0..4 {
        yield_now();
    }
    sent = sent && kill(c_long::from(child), c_long::from(SIGUSR1)) == 0;
    finish(child, sent, 0)
}

/// Child: SIGUSR1 is blocked when the wait starts, and is already pending. The wait takes it at
/// once, so the call returns without waiting for another signal.
fn child_pending_first() -> ! {
    reset_records();
    if install(SIGUSR1, record) != 0 || set_mask(SIG_SETMASK, USR1) != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(41) }
    }
    if kill(getpid(), c_long::from(SIGUSR1)) != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(42) }
    }
    if RUNS.load(Ordering::Relaxed) != 0 {
        // SAFETY: Ends this child with a distinct failure status. A blocked signal ran.
        unsafe { _exit(43) }
    }
    let empty: u64 = 0;
    // SAFETY: `empty` is a readable 8-byte set.
    let result = unsafe { suspend(&raw const empty) };
    if result != -1 || errno() != EINTR {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(44) }
    }
    if RUNS.load(Ordering::Relaxed) != 1 || SEEN_SIGNAL.load(Ordering::Relaxed) != SIGUSR1 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(45) }
    }
    if SEEN_MASK.load(Ordering::Relaxed) != USR1 || current_mask() != USR1 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(46) }
    }
    // SAFETY: Ends this child with success.
    unsafe { _exit(0) }
}

fn check_pending_first() -> bool {
    let Some(child) = fork_child(child_pending_first) else { return false };
    finish(child, true, 0)
}

/// Child: a process that is not waiting takes SIGUSR1 at its next system call.
fn child_running() -> ! {
    let ready = READY.load(Ordering::Relaxed);
    reset_records();
    if install(SIGUSR1, record) != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(61) }
    }
    signal_peer(ready);
    for _ in 0..20_000 {
        if RUNS.load(Ordering::Relaxed) != 0 {
            break;
        }
        yield_now();
    }
    if RUNS.load(Ordering::Relaxed) != 1 || SEEN_SIGNAL.load(Ordering::Relaxed) != SIGUSR1 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(62) }
    }
    // SAFETY: Ends this child with success.
    unsafe { _exit(0) }
}

fn check_running() -> bool {
    let Some(ready) = pipe_pair() else { return false };
    READY.store(ready[1], Ordering::Relaxed);
    let Some(child) = fork_child(child_running) else { return false };
    close_end(ready[1]);
    let sent = wait_peer(ready[0]) && kill(c_long::from(child), c_long::from(SIGUSR1)) == 0;
    finish(child, sent, 0)
}

/// Child: waits with no handler for SIGTERM. The parent's SIGTERM ends it.
fn child_terminated() -> ! {
    let ready = READY.load(Ordering::Relaxed);
    signal_peer(ready);
    let empty: u64 = 0;
    // SAFETY: `empty` is a readable 8-byte set.
    unsafe { suspend(&raw const empty) };
    // Reached only if SIGTERM did not end the process.
    // SAFETY: Ends this child with a distinct failure status.
    unsafe { _exit(51) }
}

fn check_default_terminates() -> bool {
    let Some(ready) = pipe_pair() else { return false };
    READY.store(ready[1], Ordering::Relaxed);
    let Some(child) = fork_child(child_terminated) else { return false };
    close_end(ready[1]);
    let sent = wait_peer(ready[0])
        && kill(c_long::from(child), 0) == 0
        && kill(c_long::from(child), c_long::from(SIGTERM)) == 0;
    finish(child, sent, SIGTERM)
}

/// Child: the refusals. A set size other than 8 is EINVAL, and an unreadable set is EFAULT. Both
/// return without waiting, so the child exits 0 when they hold.
fn child_refusals() -> ! {
    let set: u64 = 0;
    // SAFETY: `set` is readable, and the size check refuses the call before it is read.
    let short = unsafe { syscall(RT_SIGSUSPEND, &raw const set, 4 as c_long) } == -1 && errno() == EINVAL;
    // SAFETY: Address 0x10 is not mapped, so the kernel refuses it with EFAULT and does not wait.
    let bad = unsafe { syscall(RT_SIGSUSPEND, 0x10_usize, 8 as c_long) } == -1 && errno() == EFAULT;
    // SAFETY: Ends this child with a result the parent checks.
    unsafe { _exit(if short && bad { 0 } else { 71 }) }
}

fn check_refusals() -> bool {
    let Some(child) = fork_child(child_refusals) else { return false };
    finish(child, true, 0)
}

/// `kill`, `tkill` and `tgkill` to a process or thread that does not exist return ESRCH.
fn check_missing() -> bool {
    // SAFETY: Each call takes integers and reads no user memory. Errors are read through errno.
    unsafe {
        let kill_missing = syscall(KILL, MISSING, c_long::from(SIGUSR1)) == -1 && errno() == ESRCH;
        let probe_missing = syscall(KILL, MISSING, 0 as c_long) == -1 && errno() == ESRCH;
        let tgkill_missing =
            syscall(TGKILL, getpid(), MISSING, c_long::from(SIGUSR1)) == -1 && errno() == ESRCH;
        let tkill_missing = syscall(TKILL, MISSING, c_long::from(SIGUSR1)) == -1 && errno() == ESRCH;
        kill_missing && probe_missing && tgkill_missing && tkill_missing
    }
}

/// Worker thread: waits in `rt_sigsuspend` until a SIGUSR2 is sent to it with tgkill.
extern "C" fn worker(_argument: *mut c_void) -> *mut c_void {
    WORKER_TID.store(gettid(), Ordering::Release);
    // Blocked before ENTERED, so a SIGUSR2 sent early stays pending until the wait.
    let masked = set_mask(SIG_SETMASK, USR2) == 0;
    ENTERED.store(1, Ordering::Release);
    let empty: u64 = 0;
    // SAFETY: `empty` is a readable 8-byte set.
    let result = unsafe { suspend(&raw const empty) };
    let ok = masked
        && result == -1
        && errno() == EINTR
        && RUNS.load(Ordering::Relaxed) == 1
        && SEEN_SIGNAL.load(Ordering::Relaxed) == SIGUSR2
        && SEEN_TID.load(Ordering::Relaxed) == WORKER_TID.load(Ordering::Acquire)
        && SEEN_MASK.load(Ordering::Relaxed) == USR2;
    WORKER_OK.store(usize::from(ok), Ordering::Release);
    RETURNED.store(1, Ordering::Release);
    ptr::null_mut()
}

fn check_tgkill_thread() -> bool {
    if install(SIGUSR2, record) != 0 {
        return false;
    }
    let mut thread: c_ulong = 0;
    // SAFETY: `thread` is writable, the attributes are the defaults, and `worker` takes no state.
    if unsafe { pthread_create(&raw mut thread, ptr::null(), worker, ptr::null_mut()) } != 0 {
        return false;
    }
    while ENTERED.load(Ordering::Acquire) == 0 {
        yield_now();
    }
    // Give the worker time to block, so the signal finds it waiting.
    for _ in 0..8 {
        yield_now();
    }
    let still_waiting = RETURNED.load(Ordering::Acquire) == 0;
    let tid = WORKER_TID.load(Ordering::Acquire);
    // SAFETY: tgkill takes integers and reads no user memory.
    let sent = unsafe { syscall(TGKILL, getpid(), c_long::from(tid), c_long::from(SIGUSR2)) } == 0;
    // SAFETY: The thread was created above, and its result pointer is not used.
    let joined = unsafe { pthread_join(thread, ptr::null_mut()) } == 0;
    still_waiting && sent && joined && WORKER_OK.load(Ordering::Acquire) == 1
}

/// PID 1 signal delivery rules matching Linux `SIGNAL_UNKILLABLE` (#573).
fn check_pid1_signals() -> bool {
    if getpid() != 1 || set_mask(SIG_SETMASK, 0) != 0 || install(SIGUSR1, record) != 0 {
        return false;
    }
    RUNS.store(0, Ordering::Relaxed);
    SEEN_SIGNAL.store(0, Ordering::Relaxed);

    // 1. Handled self-signals via tgkill (what musl raise() invokes) and kill(1, SIGUSR1).
    let tid = gettid();
    // SAFETY: tgkill takes integers and reads no user memory.
    let self_tgkill = unsafe { syscall(TGKILL, 1 as c_long, c_long::from(tid), c_long::from(SIGUSR1)) } == 0
        && RUNS.load(Ordering::Relaxed) == 1
        && SEEN_SIGNAL.load(Ordering::Relaxed) == SIGUSR1;
    let self_kill = kill(1, c_long::from(SIGUSR1)) == 0
        && RUNS.load(Ordering::Relaxed) == 2
        && SEEN_SIGNAL.load(Ordering::Relaxed) == SIGUSR1;

    // 2. Root child sending a handled signal to PID 1 delivers it.
    // SAFETY: fork takes no pointer arguments.
    let root_child = unsafe { fork() };
    if root_child == 0 {
        let ok = kill(1, c_long::from(SIGUSR1)) == 0;
        // SAFETY: Ends this child with its status.
        unsafe { _exit(if ok { 0 } else { 1 }) }
    }
    let child_reaped = root_child > 0 && reaped_with_status(root_child, 0);
    let from_root_child = child_reaped
        && RUNS.load(Ordering::Relaxed) == 3
        && SEEN_SIGNAL.load(Ordering::Relaxed) == SIGUSR1;

    // 3. Default-action signals, SIGKILL, and SIGSTOP to PID 1 succeed (0) and are ignored without dying.
    let reset_ok = reset_default(SIGUSR1) == 0;
    let dfl_self = kill(1, c_long::from(SIGUSR1)) == 0
        && kill(1, c_long::from(SIGKILL)) == 0
        && kill(1, c_long::from(SIGSTOP)) == 0;
    // SAFETY: fork takes no pointer arguments.
    let killer = unsafe { fork() };
    if killer == 0 {
        let ok = kill(1, c_long::from(SIGUSR1)) == 0
            && kill(1, c_long::from(SIGKILL)) == 0
            && kill(1, c_long::from(SIGSTOP)) == 0;
        // SAFETY: Ends this child with its status.
        unsafe { _exit(if ok { 0 } else { 2 }) }
    }
    let dfl_child = killer > 0 && reaped_with_status(killer, 0);
    let ignored_cleanly = RUNS.load(Ordering::Relaxed) == 3;

    // 4. An unprivileged child still gets EPERM when signalling PID 1.
    // SAFETY: fork takes no pointer arguments.
    let unpriv = unsafe { fork() };
    if unpriv == 0 {
        // SAFETY: setuid takes one integer uid and reads no user memory.
        let dropped = unsafe { syscall(SETUID, 1000 as c_long) } == 0;
        let refused = kill(1, c_long::from(SIGUSR1)) == -1 && errno() == EPERM;
        // SAFETY: Ends this child with its status.
        unsafe { _exit(if dropped && refused { 0 } else { 3 }) }
    }
    let unpriv_eperm = unpriv > 0 && reaped_with_status(unpriv, 0);

    // 5. Blocked SIG_DFL signal stays pending in PID 1; installing a handler and unblocking runs it.
    let blocked_pending = reset_default(SIGTERM) == 0
        && set_mask(SIG_SETMASK, TERM) == 0
        && kill(1, c_long::from(SIGTERM)) == 0
        && RUNS.load(Ordering::Relaxed) == 3
        && install(SIGTERM, record) == 0
        && set_mask(SIG_UNBLOCK, TERM) == 0
        && RUNS.load(Ordering::Relaxed) == 4
        && SEEN_SIGNAL.load(Ordering::Relaxed) == SIGTERM
        && reset_default(SIGTERM) == 0;

    self_tgkill
        && self_kill
        && from_root_child
        && reset_ok
        && dfl_self
        && dfl_child
        && ignored_cleanly
        && unpriv_eperm
        && blocked_pending
}

/// Check `kill` reports `SI_USER` + sender pid/uid and `tgkill` reports `SI_TKILL` (#478).
fn check_kill_siginfo() -> bool {
    let parent = getpid() as c_int;
    let Some(ready) = pipe_pair() else {
        return false;
    };
    READY.store(ready[1], Ordering::Relaxed);
    let child = fork_child(|| {
        reset_records();
        if install(SIGUSR1, record) != 0 || set_mask(SIG_SETMASK, USR1) != 0 {
            // SAFETY: Ends child with distinct failure code.
            unsafe { _exit(61) }
        }
        signal_peer(READY.load(Ordering::Relaxed));
        let empty = 0_u64;
        // SAFETY: `empty` is a readable 8-byte set.
        let r = unsafe { suspend(&raw const empty) };
        if r != -1
            || errno() != EINTR
            || SEEN_CODE.load(Ordering::Relaxed) != SI_USER
            || SEEN_PID.load(Ordering::Relaxed) != 1
            || SEEN_UID.load(Ordering::Relaxed) != 0
        {
            // SAFETY: Ends child with distinct failure code.
            unsafe { _exit(62) }
        }
        // Now send a self-tgkill and verify SI_TKILL + own pid/uid.
        reset_records();
        let me = getpid() as c_int;
        let tid = gettid();
        // SAFETY: tgkill takes three integers.
        let sent = unsafe { syscall(TGKILL, c_long::from(me), c_long::from(tid), c_long::from(SIGUSR1)) };
        let unblocked = set_mask(SIG_UNBLOCK, USR1);
        if sent != 0
            || unblocked != 0
            || RUNS.load(Ordering::Relaxed) != 1
            || SEEN_CODE.load(Ordering::Relaxed) != SI_TKILL
            || SEEN_PID.load(Ordering::Relaxed) != me
            || SEEN_UID.load(Ordering::Relaxed) != 0
        {
            // SAFETY: Ends child with distinct failure code.
            unsafe { _exit(63) }
        }
        // SAFETY: Ends child cleanly.
        unsafe { _exit(0) }
    });
    close_end(ready[1]);
    let Some(child) = child else {
        close_end(ready[0]);
        return false;
    };
    let ok = parent == 1 && wait_peer(ready[0]) && kill(c_long::from(child), c_long::from(SIGUSR1)) == 0;
    close_end(ready[0]);
    finish(child, ok, 0)
}

/// Check that an ignored, unblocked SIGUSR1 does not interrupt `nanosleep` with EINTR (#478).
fn check_ignored_no_eintr_nanosleep() -> bool {
    let Some(ready) = pipe_pair() else {
        return false;
    };
    READY.store(ready[1], Ordering::Relaxed);
    let child = fork_child(|| {
        if ignore(SIGUSR1) != 0 || set_mask(SIG_SETMASK, 0) != 0 {
            // SAFETY: Ends child with failure status.
            unsafe { _exit(71) }
        }
        signal_peer(READY.load(Ordering::Relaxed));
        let req: [i64; 2] = [0, 80_000_000];
        let mut rem: [i64; 2] = [0, 0];
        // SAFETY: Both timespecs are valid 16-byte stack buffers.
        let res = unsafe { syscall(NANOSLEEP, req.as_ptr(), rem.as_mut_ptr()) };
        if res != 0 {
            // SAFETY: Ends child with failure status (nanosleep was spuriously interrupted).
            unsafe { _exit(72) }
        }
        // SAFETY: Ends child cleanly.
        unsafe { _exit(0) }
    });
    close_end(ready[1]);
    let Some(child) = child else {
        close_end(ready[0]);
        return false;
    };
    let ok = wait_peer(ready[0])
        && {
            for _ in 0..8 {
                yield_now();
            }
            kill(c_long::from(child), c_long::from(SIGUSR1)) == 0
        };
    close_end(ready[0]);
    finish(child, ok, 0)
}

extern "C" fn futex_worker(_: *mut c_void) -> *mut c_void {
    WORKER_TID.store(gettid(), Ordering::Release);
    ENTERED.store(1, Ordering::Release);
    // SAFETY: FUTEX_WORD is a valid 4-byte atomic; NULL timeout waits until woken.
    let res = unsafe {
        syscall(
            FUTEX,
            &raw const FUTEX_WORD,
            FUTEX_WAIT,
            0 as c_long,
            0 as c_long,
            0 as c_long,
            0 as c_long,
        )
    };
    FUTEX_RES.store(if res == 0 { 0 } else { -errno() }, Ordering::Release);
    ptr::null_mut()
}

/// Check that an ignored, unblocked SIGUSR2 does not interrupt a `futex` wait with EINTR (#478).
fn check_ignored_no_eintr_futex() -> bool {
    let child = fork_child(|| {
        if ignore(SIGUSR2) != 0 || set_mask(SIG_SETMASK, 0) != 0 {
            // SAFETY: Ends child with failure status.
            unsafe { _exit(75) }
        }
        FUTEX_WORD.store(0, Ordering::Release);
        FUTEX_RES.store(-999, Ordering::Release);
        WORKER_TID.store(0, Ordering::Release);
        ENTERED.store(0, Ordering::Release);
        let mut thread: c_ulong = 0;
        // SAFETY: Valid pthread_create arguments.
        if unsafe { pthread_create(&raw mut thread, ptr::null(), futex_worker, ptr::null_mut()) }
            != 0
        {
            // SAFETY: Ends child with failure status.
            unsafe { _exit(76) }
        }
        while ENTERED.load(Ordering::Acquire) == 0 {
            yield_now();
        }
        for _ in 0..8 {
            yield_now();
        }
        let tid = WORKER_TID.load(Ordering::Acquire);
        let me = getpid();
        // Send ignored SIGUSR2 directly to the sleeping worker thread.
        // SAFETY: tgkill takes three integers.
        let sent = unsafe { syscall(TGKILL, me, c_long::from(tid), c_long::from(SIGUSR2)) };
        for _ in 0..8 {
            yield_now();
        }
        // Worker must still be blocked in futex (not woken by EINTR).
        let still_blocked = FUTEX_RES.load(Ordering::Acquire) == -999;
        FUTEX_WORD.store(1, Ordering::Release);
        // SAFETY: FUTEX_WAKE wakes the worker waiting on FUTEX_WORD.
        let _ = unsafe {
            syscall(
                FUTEX,
                &raw const FUTEX_WORD,
                FUTEX_WAKE,
                1 as c_long,
                0 as c_long,
                0 as c_long,
                0 as c_long,
            )
        };
        // SAFETY: Joins the created thread.
        let joined = unsafe { pthread_join(thread, ptr::null_mut()) } == 0;
        let ok = sent == 0 && still_blocked && joined && FUTEX_RES.load(Ordering::Acquire) == 0;
        // SAFETY: Ends child cleanly iff all assertions passed.
        unsafe { _exit(if ok { 0 } else { 77 }) }
    });
    let Some(child) = child else {
        return false;
    };
    finish(child, true, 0)
}

/// Check `rt_sigpending` (127) and `rt_sigtimedwait` (128) (#478).
fn check_sigpending_and_sigtimedwait() -> bool {
    let Some(ready) = pipe_pair() else {
        return false;
    };
    READY.store(ready[1], Ordering::Relaxed);
    let child = fork_child(|| {
        let mut pending: u64 = 0;
        // Refusals for rt_sigpending.
        // SAFETY: Bad size / null pointer tests.
        let bad_size = unsafe { syscall(RT_SIGPENDING, &raw mut pending, 4 as c_long) } == -1
            && errno() == EINVAL;
        // SAFETY: Null output pointer must fail with EFAULT.
        let bad_ptr = unsafe { syscall(RT_SIGPENDING, 0 as c_long, 8 as c_long) } == -1
            && errno() == EFAULT;
        if !bad_size || !bad_ptr {
            // SAFETY: Ends child with failure status.
            unsafe { _exit(81) }
        }
        // Block SIGUSR1 and SIGUSR2, ignore SIGTERM (unblocked).
        if set_mask(SIG_SETMASK, USR1 | USR2) != 0 || ignore(SIGTERM) != 0 {
            // SAFETY: Ends child with failure status.
            unsafe { _exit(82) }
        }
        let me = getpid();
        // Unblocked ignored SIGTERM must not appear in rt_sigpending.
        if kill(me, c_long::from(SIGTERM)) != 0 || kill(me, c_long::from(SIGUSR1)) != 0 {
            // SAFETY: Ends child with failure status.
            unsafe { _exit(83) }
        }
        // SAFETY: `pending` is a valid 8-byte output buffer.
        if unsafe { syscall(RT_SIGPENDING, &raw mut pending, 8 as c_long) } != 0
            || pending != USR1
        {
            // SAFETY: Ends child with failure status.
            unsafe { _exit(84) }
        }
        // Invalid timeout / size refusals on rt_sigtimedwait.
        let watched = USR1 | USR2;
        let bad_ts: [i64; 2] = [-1, 0];
        let mut info = SigInfo {
            si_signo: 0,
            si_errno: 0,
            si_code: -999,
            _pad: 0,
            si_pid: -1,
            si_uid: 99,
            _rest: [0; 104],
        };
        // SAFETY: Valid pointers; negative timeout must return EINVAL before consuming SIGUSR1.
        let bad_timeout = unsafe {
            syscall(
                RT_SIGTIMEDWAIT,
                &raw const watched,
                &raw mut info,
                bad_ts.as_ptr(),
                8 as c_long,
            )
        } == -1
            && errno() == EINVAL;
        // SAFETY: Zero timeout for unwatched-only signal USR2 returns EAGAIN.
        let zero_ts: [i64; 2] = [0, 0];
        let only_usr2 = USR2;
        let poll_eagain = unsafe {
            syscall(
                RT_SIGTIMEDWAIT,
                &raw const only_usr2,
                &raw mut info,
                zero_ts.as_ptr(),
                8 as c_long,
            )
        } == -1
            && errno() == EAGAIN;
        // Consume the pending SIGUSR1 immediately with rt_sigtimedwait.
        // SAFETY: Valid pointers for rt_sigtimedwait.
        let got1 = unsafe {
            syscall(
                RT_SIGTIMEDWAIT,
                &raw const watched,
                &raw mut info,
                zero_ts.as_ptr(),
                8 as c_long,
            )
        };
        if !bad_timeout
            || !poll_eagain
            || got1 != c_long::from(SIGUSR1)
            || info.si_signo != SIGUSR1
            || info.si_code != SI_USER
            || info.si_pid != me as c_int
            || info.si_uid != 0
        {
            // SAFETY: Ends child with failure status.
            unsafe { _exit(85) }
        }
        // Verify pending set is now empty, and short timeout expires with EAGAIN.
        let short_ts: [i64; 2] = [0, 5_000_000];
        // SAFETY: Valid pointers.
        let expired = unsafe {
            syscall(
                RT_SIGTIMEDWAIT,
                &raw const watched,
                ptr::null::<SigInfo>(),
                short_ts.as_ptr(),
                8 as c_long,
            )
        } == -1
            && errno() == EAGAIN;
        if !expired {
            // SAFETY: Ends child with failure status.
            unsafe { _exit(86) }
        }
        // Block in rt_sigtimedwait until parent sends SIGUSR2.
        signal_peer(READY.load(Ordering::Relaxed));
        let wait_ts: [i64; 2] = [2, 0];
        // SAFETY: Valid pointers.
        let got2 = unsafe {
            syscall(
                RT_SIGTIMEDWAIT,
                &raw const only_usr2,
                &raw mut info,
                wait_ts.as_ptr(),
                8 as c_long,
            )
        };
        if got2 != c_long::from(SIGUSR2)
            || info.si_signo != SIGUSR2
            || info.si_code != SI_USER
            || info.si_pid != 1
            || info.si_uid != 0
        {
            // SAFETY: Ends child with failure status.
            unsafe { _exit(87) }
        }
        // SAFETY: Ends child cleanly.
        unsafe { _exit(0) }
    });
    close_end(ready[1]);
    let Some(child) = child else {
        close_end(ready[0]);
        return false;
    };
    let ok = wait_peer(ready[0]) && kill(c_long::from(child), c_long::from(SIGUSR2)) == 0;
    close_end(ready[0]);
    finish(child, ok, 0)
}

#[repr(C)]
struct StackT {
    ss_sp: *mut u8,
    ss_flags: c_int,
    _pad: c_int,
    ss_size: usize,
}

#[repr(align(16))]
#[allow(dead_code, reason = "backing storage for sigaltstack")]
struct AltStack([u8; 16384]);

static mut ALT_STACK: AltStack = AltStack([0; 16384]);

/// Installs `handler` for `signal` with extra `flags` (such as `SA_ONSTACK`).
fn install_with_flags(signal: c_int, handler: Handler, extra_flags: u64) -> c_long {
    let action = SigAction {
        handler: handler as *const () as usize,
        flags: SA_SIGINFO | SA_RESTORER | extra_flags,
        restorer: restorer as *const () as usize,
        mask: 0,
    };
    // SAFETY: The action is a complete kernel sigaction for an 8-byte mask.
    unsafe {
        syscall(
            RT_SIGACTION,
            c_long::from(signal),
            &raw const action,
            ptr::null::<SigAction>(),
            8 as c_long,
        )
    }
}

unsafe extern "C" fn inner_usr2_handler(signal: c_int, _info: *mut c_void, _ctx: *mut UContext) {
    if signal == SIGUSR2 {
        NESTED_INNER_RUNS.fetch_add(1, Ordering::Relaxed);
    }
}

unsafe extern "C" fn outer_usr1_handler(signal: c_int, _info: *mut c_void, _ctx: *mut UContext) {
    if signal != SIGUSR1 {
        return;
    }
    signal_peer(READY.load(Ordering::Relaxed));
    // Wait for SIGUSR2 from inside the SIGUSR1 handler (running on the alternate stack) while
    // verifying the kernel preserves the 128-byte x86-64 red zone during nested delivery (#478).
    let mask_during_inner = USR1;
    let sentinel: u64 = 0x5a5a_a5a5_dead_beef;
    let after: u64;
    let ret: c_long;
    // SAFETY: `[rsp - 64]` is inside this frame's 128-byte x86-64 red zone on the 16 KiB
    // alternate stack, and `mask_during_inner` is a valid 8-byte signal set.
    unsafe {
        asm!(
            "mov [rsp - 64], {sentinel}",
            "syscall",
            "mov {after}, [rsp - 64]",
            sentinel = in(reg) sentinel,
            after = out(reg) after,
            inlateout("rax") RT_SIGSUSPEND => ret,
            in("rdi") &raw const mask_during_inner,
            in("rsi") 8_usize,
            out("rcx") _,
            out("r11") _,
        );
    }
    if ret == -c_long::from(EINTR)
        && after == sentinel
        && NESTED_INNER_RUNS.load(Ordering::Relaxed) == 1
    {
        NESTED_SUSPEND_OK.store(1, Ordering::Relaxed);
    }
}

/// Check `rt_sigsuspend` called from inside a signal handler on the alternate stack delivers a
/// nested signal, preserves the outer handler's red zone, and returns EINTR (#478).
fn check_nested_sigsuspend_in_handler() -> bool {
    let Some(ready) = pipe_pair() else {
        return false;
    };
    READY.store(ready[1], Ordering::Relaxed);
    let child = fork_child(|| {
        NESTED_SUSPEND_OK.store(0, Ordering::Relaxed);
        NESTED_INNER_RUNS.store(0, Ordering::Relaxed);
        let alt = StackT {
            // SAFETY: Single-threaded fork child owns its copy of `ALT_STACK`.
            ss_sp: (&raw mut ALT_STACK).cast::<u8>(),
            ss_flags: 0,
            _pad: 0,
            ss_size: size_of::<AltStack>(),
        };
        // SAFETY: `alt` is a valid `stack_t` describing the 16 KiB alternate stack.
        if unsafe { syscall(SIGALTSTACK, &raw const alt, ptr::null::<StackT>()) } != 0
            || install_with_flags(SIGUSR1, outer_usr1_handler, SA_ONSTACK) != 0
            || install_with_flags(SIGUSR2, inner_usr2_handler, SA_ONSTACK) != 0
            || set_mask(SIG_SETMASK, USR2) != 0
        {
            // SAFETY: Ends child with failure status.
            unsafe { _exit(91) }
        }
        if kill(getpid(), c_long::from(SIGUSR1)) != 0 {
            // SAFETY: Ends child with failure status.
            unsafe { _exit(92) }
        }
        let ok = NESTED_SUSPEND_OK.load(Ordering::Relaxed) == 1
            && NESTED_INNER_RUNS.load(Ordering::Relaxed) == 1
            && current_mask() == USR2;
        // SAFETY: Ends child cleanly iff nested suspend succeeded and restored the mask.
        unsafe { _exit(if ok { 0 } else { 93 }) }
    });
    close_end(ready[1]);
    let Some(child) = child else {
        close_end(ready[0]);
        return false;
    };
    let ok = wait_peer(ready[0]) && kill(c_long::from(child), c_long::from(SIGUSR2)) == 0;
    close_end(ready[0]);
    finish(child, ok, 0)
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let mut passed = true;
    passed &= check(b"rt_sigsuspend waits; SIGUSR1 runs the handler; EINTR; the mask is restored", check_suspend_wakes());
    passed &= check(b"a blocked signal stays pending until its mask is cleared", check_blocked_pending());
    passed &= check(b"an ignored signal does not end the wait; a later SIGUSR1 does", check_ignored_no_wake());
    passed &= check(b"a signal pending when the wait starts ends it at once", check_pending_first());
    passed &= check(b"a process that is not waiting takes SIGUSR1 at its next system call", check_running());
    passed &= check(b"SIGTERM with no handler ends a waiting process; wait4 reports it", check_default_terminates());
    passed &= check(b"rt_sigsuspend refuses a set size other than 8 and an unreadable set", check_refusals());
    passed &= check(b"kill, tkill and tgkill to a missing process or thread are ESRCH", check_missing());
    passed &= check(b"tgkill delivers to a thread waiting in rt_sigsuspend, which returns EINTR", check_tgkill_thread());
    passed &= check(b"PID 1 delivers handled signals, ignores SIG_DFL/SIGKILL, and rejects unprivileged EPERM", check_pid1_signals());
    passed &= check(b"kill reports SI_USER and tgkill reports SI_TKILL with sender pid and uid", check_kill_siginfo());
    passed &= check(b"ignored unblocked SIGUSR1 does not interrupt nanosleep with EINTR", check_ignored_no_eintr_nanosleep());
    passed &= check(b"ignored unblocked SIGUSR2 does not interrupt futex wait with EINTR", check_ignored_no_eintr_futex());
    passed &= check(b"rt_sigpending and rt_sigtimedwait inspect and consume pending signals", check_sigpending_and_sigtimedwait());
    passed &= check(b"rt_sigsuspend inside a handler delivers a nested signal and returns EINTR", check_nested_sigsuspend_in_handler());
    if passed {
        say(b"HATOS K18 sigsuspend: PASS\n");
        // SAFETY: Ends the fixture.
        unsafe { _exit(0) }
    }
    say(b"HATOS K18 sigsuspend: FAIL\n");
    // SAFETY: Ends the fixture.
    unsafe { _exit(1) }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K18 sigsuspend: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
