//! Static musl /init for the x86-64 UEFI smoke of contract K29
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k29`. It checks:
//!
//! - `setitimer(ITIMER_REAL)` runs the SIGALRM handler once the delay has passed, and an interval
//!   timer runs it again at least twice more. A one-shot timer runs it once.
//! - `alarm` returns the time left before it, in whole seconds rounded up. `getitimer` reports the
//!   time left, and `setitimer` returns the old value. A zero value cancels, and a cancelled timer
//!   never fires.
//! - A blocking `read` on an empty pipe is interrupted by SIGALRM and returns EINTR.
//! - A fork child has no timer. A child whose SIGALRM has its default action is ended by it, and
//!   `wait4` reports death by SIGALRM. The failure record names SIGALRM.
//! - `execve` preserves the timer, as Linux does: the new image reads `getitimer` as nonzero.
//! - ITIMER_VIRTUAL and ITIMER_PROF are EINVAL, a bad timeval is EINVAL, an unreadable new value
//!   or an unwritable old value is EFAULT, and none of the refused calls arms a timer.
//!
//! The fixture is one program. When `execve` runs it again with the argument `k29-exec`, it only
//! reads its timer and exits.
#![no_std]
#![no_main]

use core::{
    arch::naked_asm,
    ffi::{c_char, c_int, c_long, c_ulong, c_void},
    panic::PanicInfo,
    ptr,
    sync::atomic::{AtomicI32, AtomicUsize, Ordering},
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn fork() -> c_int;
    fn pipe(fds: *mut c_int) -> c_int;
    fn read(fd: c_int, buffer: *mut u8, length: usize) -> isize;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn pthread_create(
        thread: *mut c_ulong,
        attr: *const c_void,
        start: extern "C" fn(*mut c_void) -> *mut c_void,
        arg: *mut c_void,
    ) -> c_int;
    fn pthread_join(thread: c_ulong, value: *mut *mut c_void) -> c_int;
    fn _exit(status: c_int) -> !;
    fn __errno_location() -> *mut c_int;
}

const RT_SIGACTION: c_long = 13;
const RT_SIGPROCMASK: c_long = 14;
const PAUSE: c_long = 34;
const GETPID: c_long = 39;
const SETITIMER: c_long = 38;
const GETITIMER: c_long = 36;
const ALARM: c_long = 37;
const WAIT4: c_long = 61;
const KILL: c_long = 62;
const RT_SIGSUSPEND: c_long = 130;
const GETTID: c_long = 186;
const EXECVE: c_long = 59;
const CLOCK_GETTIME: c_long = 228;

const ITIMER_REAL: c_long = 0;
const ITIMER_VIRTUAL: c_long = 1;
const ITIMER_PROF: c_long = 2;
const CLOCK_MONOTONIC: c_long = 1;

const SIGUSR1: c_int = 10;
const SIGUSR2: c_int = 12;
const SIGALRM: c_int = 14;
const SIG_DFL: usize = 0;
const SIG_IGN: usize = 1;
const SIG_BLOCK: c_long = 0;
const SIG_UNBLOCK: c_long = 1;
const SA_SIGINFO: u64 = 0x4;
const SA_RESTORER: u64 = 0x0400_0000;
const EINTR: c_int = 4;
const EFAULT: c_int = 14;
const EINVAL: c_int = 22;

const NS: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;

/// The alarm handler's runs. Each fork child has its own copy.
static ALARM_RUNS: AtomicUsize = AtomicUsize::new(0);
static ALARM_TID: AtomicI32 = AtomicI32::new(0);
static USR1_RUNS: AtomicUsize = AtomicUsize::new(0);
static THREAD_CHECK_OK: AtomicUsize = AtomicUsize::new(0);

/// The kernel's `struct timeval`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Timeval {
    sec: i64,
    usec: i64,
}

/// The kernel's `struct itimerval`: the interval comes first.
#[repr(C)]
#[derive(Clone, Copy)]
struct ITimerVal {
    interval: Timeval,
    value: Timeval,
}

const ZERO_TIME: Timeval = Timeval { sec: 0, usec: 0 };
static ZERO_TIMER: ITimerVal = ITimerVal {
    interval: ZERO_TIME,
    value: ZERO_TIME,
};

#[repr(C)]
struct Timespec {
    sec: i64,
    nsec: i64,
}

/// The kernel's `struct sigaction` for x86-64: handler, flags, restorer and a one-word mask.
#[repr(C)]
struct SigAction {
    handler: usize,
    flags: u64,
    restorer: usize,
    mask: u64,
}

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

fn check(name: &[u8], passed: bool) -> bool {
    let prefix: &[u8] = if passed { b"ok: " } else { b"FAIL: " };
    say(prefix);
    say(name);
    say(b"\n");
    passed
}

fn errno() -> c_int {
    // SAFETY: musl returns a pointer to this thread's errno, which is always valid.
    unsafe { *__errno_location() }
}

/// Restorer: `rt_sigreturn`. The kernel returns here through the handler's return address.
#[unsafe(naked)]
unsafe extern "C" fn restorer() {
    naked_asm!("mov eax, 15", "syscall")
}

/// The SIGALRM handler. It counts runs and records which thread ran it.
unsafe extern "C" fn on_alarm(_signal: c_int, _info: *mut c_void, _context: *mut c_void) {
    // SAFETY: gettid takes no arguments and reads no user memory.
    let tid = unsafe { syscall(GETTID) } as i32;
    ALARM_TID.store(tid, Ordering::Relaxed);
    ALARM_RUNS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_usr1(_signal: c_int, _info: *mut c_void, _context: *mut c_void) {
    USR1_RUNS.fetch_add(1, Ordering::Relaxed);
}

fn runs() -> usize {
    ALARM_RUNS.load(Ordering::Relaxed)
}

/// Sets `signal` to `handler`: `SIG_DFL`, `SIG_IGN`, or a handler with the kernel's restorer.
fn set_signal_action(signal: c_int, handler: usize) -> c_long {
    let action = if handler == SIG_DFL || handler == SIG_IGN {
        SigAction {
            handler,
            flags: 0,
            restorer: 0,
            mask: 0,
        }
    } else {
        SigAction {
            handler,
            flags: SA_SIGINFO | SA_RESTORER,
            restorer: restorer as *const () as usize,
            mask: 0,
        }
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

/// Sets SIGALRM to `handler`: `SIG_DFL`, or `on_alarm` with the kernel's restorer.
fn set_alarm_action(handler: usize) -> c_long {
    set_signal_action(SIGALRM, handler)
}

fn pause_call() -> c_long {
    // SAFETY: pause(2) takes no arguments and touches no user memory.
    unsafe { syscall(PAUSE) }
}

/// Monotonic time in nanoseconds.
fn now_ns() -> u64 {
    let mut now = Timespec { sec: 0, nsec: 0 };
    // SAFETY: `now` is a writable struct timespec for the call.
    unsafe { syscall(CLOCK_GETTIME, CLOCK_MONOTONIC, &raw mut now) };
    now.sec.unsigned_abs() * NS + now.nsec.unsigned_abs()
}

fn timeval_ms(ms: u64) -> Timeval {
    Timeval {
        sec: (ms * MS / NS).cast_signed(),
        usec: ((ms * MS % NS) / 1000).cast_signed(),
    }
}

/// `setitimer(which, new, old)`. Returns the raw result, -1 with errno set on failure.
fn setitimer(which: c_long, new: *const ITimerVal, old: *mut ITimerVal) -> c_long {
    // SAFETY: The kernel reads `new` and writes `old` only when they are not null, and reports a
    // bad address as EFAULT. Callers pass live locals, or a deliberately bad address for EFAULT.
    unsafe { syscall(SETITIMER, which, new, old) }
}

/// `getitimer(which, current)`. Returns the raw result, -1 with errno set on failure.
fn getitimer(which: c_long, current: *mut ITimerVal) -> c_long {
    // SAFETY: The kernel writes `current` only, and reports a bad address as EFAULT.
    unsafe { syscall(GETITIMER, which, current) }
}

fn alarm(seconds: c_long) -> c_long {
    // SAFETY: alarm takes an integer and reads no user memory.
    unsafe { syscall(ALARM, seconds) }
}

/// Cancels ITIMER_REAL, and returns the result.
fn disarm() -> bool {
    setitimer(ITIMER_REAL, &raw const ZERO_TIMER, ptr::null_mut()) == 0
}

fn getpid() -> c_long {
    // SAFETY: getpid takes no arguments and reads no user memory.
    unsafe { syscall(GETPID) }
}

/// Makes system calls until `done` holds or `limit_ns` has passed, and reports whether `done`
/// held. A system call is where a pending signal is taken, so this loop lets a handler run.
fn pump_until(limit_ns: u64, done: impl Fn() -> bool) -> bool {
    let start = now_ns();
    loop {
        if done() {
            return true;
        }
        if now_ns().saturating_sub(start) >= limit_ns {
            return done();
        }
        getpid();
    }
}

/// Makes system calls for `ns` nanoseconds, so that a timer that is not cancelled can fire.
fn pump_for(ns: u64) {
    let _ = pump_until(ns, || false);
}

/// Waits for `pid` and returns its status. Interrupted waits are retried.
fn wait_status(pid: c_int) -> c_int {
    let mut status: c_int = 0;
    loop {
        // SAFETY: `status` is a writable int, and the rusage pointer is null.
        let result = unsafe {
            syscall(
                WAIT4,
                c_long::from(pid),
                &raw mut status,
                0 as c_long,
                ptr::null_mut::<c_void>(),
            )
        };
        if result == -1 && errno() == EINTR {
            continue;
        }
        return if result == -1 { -1 } else { status };
    }
}

/// Whether a wait status is a normal exit with `code`.
fn exited_with(status: c_int, code: c_int) -> bool {
    status & 0x7f == 0 && (status >> 8) & 0xff == code
}

/// Whether a wait status is death by `signal`.
fn killed_by(status: c_int, signal: c_int) -> bool {
    let number = status & 0x7f;
    number != 0 && number != 0x7f && number == signal
}

/// Whether `argv[index]` is the NUL-terminated string `expected`.
fn arg_is(argv: *const *const c_char, index: usize, expected: &[u8]) -> bool {
    // SAFETY: The caller passes argc, and index is below argc, so argv[index] is an entry.
    let arg = unsafe { *argv.add(index) };
    if arg.is_null() {
        return false;
    }
    for (offset, &byte) in expected.iter().enumerate() {
        // SAFETY: The kernel passes NUL-terminated strings, and the loop stops at the first
        // mismatch, so every byte read lies inside the string.
        if unsafe { *arg.add(offset) } as u8 != byte {
            return false;
        }
    }
    // SAFETY: The string ends after `expected`, because the loop above matched all of it.
    unsafe { *arg.add(expected.len()) == 0 }
}

/// Exec mode: the fixture ran again through `execve`. It reads its timer, which must still run.
fn exec_check() -> ! {
    let mut current = ZERO_TIMER;
    let read = getitimer(ITIMER_REAL, &raw mut current) == 0;
    let preserved = read
        && (current.value.sec > 0 || current.value.usec > 0)
        && current.value.sec <= 5;
    // SAFETY: Ends the exec'd image.
    unsafe { _exit(if preserved { 0 } else { 1 }) }
}

fn check_fires_after_delay() -> bool {
    disarm();
    let before = runs();
    let start = now_ns();
    let value = ITimerVal {
        interval: ZERO_TIME,
        value: timeval_ms(20),
    };
    if setitimer(ITIMER_REAL, &raw const value, ptr::null_mut()) != 0 {
        return false;
    }
    let fired = pump_until(5 * NS, || runs() > before);
    let late_enough = now_ns() - start >= 20 * MS;
    // A one-shot timer runs the handler once, however long the process keeps making calls.
    pump_for(60 * MS);
    fired && late_enough && runs() == before + 1
}

fn check_interval_repeats() -> bool {
    disarm();
    let before = runs();
    let value = ITimerVal {
        interval: timeval_ms(10),
        value: timeval_ms(10),
    };
    if setitimer(ITIMER_REAL, &raw const value, ptr::null_mut()) != 0 {
        return false;
    }
    // The first expiry and at least two repeats.
    let repeated = pump_until(10 * NS, || runs() >= before + 3);
    let cancelled = disarm();
    repeated && cancelled
}

fn check_alarm_values() -> bool {
    disarm();
    let first = alarm(10);
    let whole = alarm(0);
    let cleared = alarm(0);
    let rounded = alarm(3) == 0 && alarm(0) == 3;
    first == 0 && whole == 10 && cleared == 0 && rounded && alarm(0) == 0
}

fn check_getitimer_and_old_value() -> bool {
    disarm();
    let mut old = ZERO_TIMER;
    let five_seconds = ITimerVal {
        interval: ZERO_TIME,
        value: timeval_ms(5000),
    };
    let six_seconds = ITimerVal {
        interval: ZERO_TIME,
        value: timeval_ms(6000),
    };
    // Nothing armed: the old value is zero.
    let first = setitimer(ITIMER_REAL, &raw const five_seconds, &raw mut old) == 0
        && old.value.sec == 0
        && old.value.usec == 0;
    let mut current = ZERO_TIMER;
    let read_ok = getitimer(ITIMER_REAL, &raw mut current) == 0;
    // About 5 s are left: 4 whole seconds and a fraction, or exactly 5 seconds.
    let left_ok = (current.value.sec == 4 && current.value.usec > 0)
        || (current.value.sec == 5 && current.value.usec == 0);
    let read = read_ok && left_ok && current.interval.sec == 0 && current.interval.usec == 0;
    // Re-arming returns the time left: about 5 s, so a whole 4 or 5 seconds.
    let rearm = setitimer(ITIMER_REAL, &raw const six_seconds, &raw mut old) == 0
        && (4..=5).contains(&old.value.sec);
    let mut later = ZERO_TIMER;
    let read_again =
        getitimer(ITIMER_REAL, &raw mut later) == 0 && (5..=6).contains(&later.value.sec);
    let cancel = setitimer(ITIMER_REAL, &raw const ZERO_TIMER, &raw mut old) == 0
        && (5..=6).contains(&old.value.sec);
    let zero_after = getitimer(ITIMER_REAL, &raw mut current) == 0
        && current.value.sec == 0
        && current.value.usec == 0;
    first && read && rearm && read_again && cancel && zero_after
}

fn check_cancel_stops_it() -> bool {
    disarm();
    let before = runs();
    // A short interval that would keep firing if the cancel did not stop it.
    let value = ITimerVal {
        interval: timeval_ms(100),
        value: timeval_ms(500),
    };
    if setitimer(ITIMER_REAL, &raw const value, ptr::null_mut()) != 0 {
        return false;
    }
    let cancelled = disarm();
    let mut current = ZERO_TIMER;
    let zero = getitimer(ITIMER_REAL, &raw mut current) == 0
        && current.value.sec == 0
        && current.value.usec == 0
        && current.interval.sec == 0
        && current.interval.usec == 0;
    pump_for(700 * MS);
    cancelled && zero && runs() == before
}

fn check_read_interrupted() -> bool {
    disarm();
    let mut fds = [0 as c_int; 2];
    // SAFETY: `fds` is a writable array of two descriptors.
    if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
        return false;
    }
    let before = runs();
    let value = ITimerVal {
        interval: ZERO_TIME,
        value: timeval_ms(30),
    };
    if setitimer(ITIMER_REAL, &raw const value, ptr::null_mut()) != 0 {
        return false;
    }
    let mut byte: u8 = 0;
    // The write end stays open, so the read waits for data that never comes.
    // SAFETY: `byte` is a writable byte, and the descriptor is the read end of the pipe.
    let result = unsafe { read(fds[0], &raw mut byte, 1) };
    let interrupted = result == -1 && errno() == EINTR;
    // SAFETY: Both descriptors are open and are closed once.
    unsafe {
        close(fds[0]);
        close(fds[1]);
    }
    interrupted && runs() == before + 1
}

fn check_fork_child_has_no_timer() -> bool {
    disarm();
    let value = ITimerVal {
        interval: ZERO_TIME,
        value: timeval_ms(200),
    };
    if setitimer(ITIMER_REAL, &raw const value, ptr::null_mut()) != 0 {
        return false;
    }
    // SAFETY: fork takes no arguments. The child runs only the code below, then exits.
    let pid = unsafe { fork() };
    if pid < 0 {
        return false;
    }
    if pid == 0 {
        let mut current = ZERO_TIMER;
        let zero = getitimer(ITIMER_REAL, &raw mut current) == 0
            && current.value.sec == 0
            && current.value.usec == 0;
        let before = runs();
        pump_for(300 * MS);
        // SAFETY: Ends the child.
        unsafe { _exit(if zero && runs() == before { 0 } else { 1 }) }
    }
    // The parent cancels its own timer, so its wait is not interrupted by it.
    let cancelled = disarm();
    cancelled && exited_with(wait_status(pid), 0)
}

fn check_default_action_ends_process() -> bool {
    // SAFETY: fork takes no arguments. The child either dies by SIGALRM or exits with 3.
    let pid = unsafe { fork() };
    if pid < 0 {
        return false;
    }
    if pid == 0 {
        set_alarm_action(SIG_DFL);
        let value = ITimerVal {
            interval: ZERO_TIME,
            value: timeval_ms(20),
        };
        setitimer(ITIMER_REAL, &raw const value, ptr::null_mut());
        pause_call();
        // SAFETY: Ends the child. It is reached only if SIGALRM did not end it.
        unsafe { _exit(3) }
    }
    killed_by(wait_status(pid), SIGALRM)
}

fn check_pause_interrupted_by_alarm() -> bool {
    disarm();
    let before = runs();
    let start = now_ns();
    let value = ITimerVal {
        interval: ZERO_TIME,
        value: timeval_ms(30),
    };
    if setitimer(ITIMER_REAL, &raw const value, ptr::null_mut()) != 0 {
        return false;
    }
    let result = pause_call();
    let elapsed = now_ns().saturating_sub(start);
    result == -1 && errno() == EINTR && runs() == before + 1 && elapsed >= 30 * MS
}

fn check_pause_respects_mask_and_ignored() -> bool {
    disarm();
    let mut ready = [0 as c_int; 2];
    // SAFETY: `ready` holds two pipe file descriptors.
    if unsafe { pipe(ready.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: fork takes no arguments. The child verifies pause() ignores SIG_IGN and blocked
    // signals, wakes on SIGALRM, and preserves its signal mask.
    let pid = unsafe { fork() };
    if pid < 0 {
        // SAFETY: Both descriptors are open.
        unsafe {
            close(ready[0]);
            close(ready[1]);
        }
        return false;
    }
    if pid == 0 {
        // SAFETY: The child only writes one readiness byte and closes both descriptors.
        unsafe { close(ready[0]) };
        let usr1_bit: u64 = 1 << (SIGUSR1 - 1);
        let mut old_mask: u64 = 0;
        let setup_ok = set_signal_action(SIGUSR2, SIG_IGN) == 0
            && set_signal_action(SIGUSR1, on_usr1 as *const () as usize) == 0
            // SAFETY: Both mask pointers refer to valid 8-byte u64 locals.
            && unsafe {
                syscall(
                    RT_SIGPROCMASK,
                    SIG_BLOCK,
                    &raw const usr1_bit,
                    &raw mut old_mask,
                    8 as c_long,
                )
            } == 0;
        let before_alarm = runs();
        let start = now_ns();
        let value = ITimerVal {
            interval: ZERO_TIME,
            value: timeval_ms(200),
        };
        let armed = setup_ok && setitimer(ITIMER_REAL, &raw const value, ptr::null_mut()) == 0;
        // Signal the parent that handlers/mask/timer are armed before entering pause().
        // SAFETY: One byte is written to the pipe.
        let signaled = unsafe { write(ready[1], b"r".as_ptr(), 1) } == 1;
        // SAFETY: Close write end.
        unsafe { close(ready[1]) };
        let res = pause_call();
        let elapsed = now_ns().saturating_sub(start);
        let mut after_mask: u64 = 0;
        // SAFETY: Read current mask without changing it.
        let mask_ok = unsafe {
            syscall(
                RT_SIGPROCMASK,
                SIG_BLOCK,
                ptr::null::<u64>(),
                &raw mut after_mask,
                8 as c_long,
            )
        } == 0;
        let usr1_still_blocked =
            (after_mask & usr1_bit) != 0 && USR1_RUNS.load(Ordering::Relaxed) == 0;
        // Unblock SIGUSR1 and confirm the pending signal is delivered now.
        // SAFETY: Valid 8-byte mask pointer.
        let unblocked = unsafe {
            syscall(
                RT_SIGPROCMASK,
                SIG_UNBLOCK,
                &raw const usr1_bit,
                ptr::null_mut::<u64>(),
                8 as c_long,
            )
        } == 0;
        let usr1_delivered = pump_until(NS, || USR1_RUNS.load(Ordering::Relaxed) == 1);
        let ok = armed
            && signaled
            && res == -1
            && errno() == EINTR
            && runs() == before_alarm + 1
            && elapsed >= 180 * MS
            && mask_ok
            && usr1_still_blocked
            && unblocked
            && usr1_delivered;
        // SAFETY: Ends the child with pass/fail status.
        unsafe { _exit(if ok { 0 } else { 1 }) }
    }
    // Parent waits until the child has set up its mask and timer, then sends ignored SIGUSR2
    // and blocked SIGUSR1 while the child is in pause().
    // SAFETY: Close unused write end and read one byte.
    unsafe { close(ready[1]) };
    let mut byte = 0_u8;
    // SAFETY: `byte` is writable.
    let synced = unsafe { read(ready[0], &raw mut byte, 1) } == 1;
    // SAFETY: Close read end.
    unsafe { close(ready[0]) };
    let sent_ignored = unsafe { syscall(KILL, c_long::from(pid), c_long::from(SIGUSR2)) } == 0;
    let sent_blocked = unsafe { syscall(KILL, c_long::from(pid), c_long::from(SIGUSR1)) } == 0;
    synced && sent_ignored && sent_blocked && exited_with(wait_status(pid), 0)
}

fn check_exec_preserves_timer() -> bool {
    static PATH: &[u8] = b"/exec-child\0";
    static ARG: &[u8] = b"k29-exec\0";
    // SAFETY: fork takes no arguments. The child either execs the fixture or exits with 9.
    let pid = unsafe { fork() };
    if pid < 0 {
        return false;
    }
    if pid == 0 {
        let value = ITimerVal {
            interval: ZERO_TIME,
            value: timeval_ms(5000),
        };
        setitimer(ITIMER_REAL, &raw const value, ptr::null_mut());
        let arguments: [*const c_char; 3] =
            [PATH.as_ptr().cast(), ARG.as_ptr().cast(), ptr::null()];
        let environment: [*const c_char; 1] = [ptr::null()];
        // SAFETY: The path and the argument vectors are NUL-terminated and live until exec.
        unsafe {
            syscall(
                EXECVE,
                PATH.as_ptr(),
                arguments.as_ptr(),
                environment.as_ptr(),
            );
            _exit(9)
        }
    }
    exited_with(wait_status(pid), 0)
}

fn check_refusals() -> bool {
    disarm();
    let one_second = ITimerVal {
        interval: ZERO_TIME,
        value: Timeval { sec: 1, usec: 0 },
    };
    let mut current = ZERO_TIMER;
    let virtual_refused = setitimer(ITIMER_VIRTUAL, &raw const one_second, ptr::null_mut()) == -1
        && errno() == EINVAL;
    let prof_refused =
        setitimer(ITIMER_PROF, &raw const one_second, ptr::null_mut()) == -1 && errno() == EINVAL;
    let get_virtual_refused =
        getitimer(ITIMER_VIRTUAL, &raw mut current) == -1 && errno() == EINVAL;
    let get_prof_refused = getitimer(ITIMER_PROF, &raw mut current) == -1 && errno() == EINVAL;

    let bad_address = 0x10 as *const ITimerVal;
    let unreadable =
        setitimer(ITIMER_REAL, bad_address, ptr::null_mut()) == -1 && errno() == EFAULT;
    let unwritable_current =
        getitimer(ITIMER_REAL, 0x10 as *mut ITimerVal) == -1 && errno() == EFAULT;
    // A zero value with an unwritable old value: the disarm is done, then the write fails.
    let unwritable_old = setitimer(ITIMER_REAL, &raw const ZERO_TIMER, 0x10 as *mut ITimerVal)
        == -1
        && errno() == EFAULT;

    let bad_usec = ITimerVal {
        interval: ZERO_TIME,
        value: Timeval {
            sec: 1,
            usec: 1_000_000,
        },
    };
    let negative_usec = ITimerVal {
        interval: ZERO_TIME,
        value: Timeval { sec: 1, usec: -1 },
    };
    let negative_sec = ITimerVal {
        interval: ZERO_TIME,
        value: Timeval { sec: -1, usec: 0 },
    };
    let bad_interval = ITimerVal {
        interval: Timeval {
            sec: 0,
            usec: 1_000_000,
        },
        value: Timeval { sec: 1, usec: 0 },
    };
    let usec_einval =
        setitimer(ITIMER_REAL, &raw const bad_usec, ptr::null_mut()) == -1 && errno() == EINVAL;
    let negative_usec_einval = setitimer(ITIMER_REAL, &raw const negative_usec, ptr::null_mut())
        == -1
        && errno() == EINVAL;
    let negative_sec_einval =
        setitimer(ITIMER_REAL, &raw const negative_sec, ptr::null_mut()) == -1 && errno() == EINVAL;
    let interval_einval =
        setitimer(ITIMER_REAL, &raw const bad_interval, ptr::null_mut()) == -1 && errno() == EINVAL;

    // None of the refused calls armed the timer.
    let still_disarmed = getitimer(ITIMER_REAL, &raw mut current) == 0
        && current.value.sec == 0
        && current.value.usec == 0;
    virtual_refused
        && prof_refused
        && get_virtual_refused
        && get_prof_refused
        && unreadable
        && unwritable_current
        && unwritable_old
        && usec_einval
        && negative_usec_einval
        && negative_sec_einval
        && interval_einval
        && still_disarmed
}

fn check_null_new_value_disarms() -> bool {
    disarm();
    let value = ITimerVal {
        interval: ZERO_TIME,
        value: timeval_ms(5000),
    };
    if setitimer(ITIMER_REAL, &raw const value, ptr::null_mut()) != 0 {
        return false;
    }
    let mut old = ZERO_TIMER;
    // A null new value is an all-zero value, so it disarms; the old value is returned.
    let disarmed = setitimer(ITIMER_REAL, ptr::null(), &raw mut old) == 0;
    let had_time = old.value.sec >= 4;
    let mut current = ZERO_TIMER;
    let zero = getitimer(ITIMER_REAL, &raw mut current) == 0
        && current.value.sec == 0
        && current.value.usec == 0;
    disarmed && had_time && zero
}

extern "C" fn itimer_worker(_arg: *mut c_void) -> *mut c_void {
    // SAFETY: gettid takes no arguments.
    let my_tid = unsafe { syscall(GETTID) } as i32;
    // 1. Must observe the 4-second timer armed by the main thread.
    let mut seen = ZERO_TIMER;
    let saw_parent_timer = getitimer(ITIMER_REAL, &raw mut seen) == 0 && (3..=4).contains(&seen.value.sec);

    // 2. Replace it with a 30 ms timer; old value must report the main thread's ~4 s timer.
    let mut old = ZERO_TIMER;
    let short = ITimerVal {
        interval: ZERO_TIME,
        value: timeval_ms(30),
    };
    let replaced = setitimer(ITIMER_REAL, &raw const short, &raw mut old) == 0
        && (3..=4).contains(&old.value.sec);

    // 3. Atomically unblock SIGALRM via rt_sigsuspend while main keeps SIGALRM blocked.
    //    rt_sigsuspend restores SIGALRM to blocked on return, preventing this worker from
    //    consuming the exit timer armed in step 4 before exiting.
    let empty_mask: u64 = 0;
    let before = runs();
    // SAFETY: `empty_mask` is a valid readable 8-byte signal set.
    let suspended =
        unsafe { syscall(RT_SIGSUSPEND, &raw const empty_mask, 8 as c_long) } == -1
            && errno() == EINTR;
    let delivered_here = runs() == before + 1 && ALARM_TID.load(Ordering::Relaxed) == my_tid;
    let mut after = ZERO_TIMER;
    let disarmed_after = getitimer(ITIMER_REAL, &raw mut after) == 0
        && after.value.sec == 0
        && after.value.usec == 0;

    // 4. With SIGALRM still blocked on both worker and main, arm an exit timer and exit;
    //    the main thread must receive SIGALRM after pthread_join.
    let exit_timer = ITimerVal {
        interval: ZERO_TIME,
        value: timeval_ms(80),
    };
    let rearmed = setitimer(ITIMER_REAL, &raw const exit_timer, ptr::null_mut()) == 0;
    let ok = saw_parent_timer
        && replaced
        && suspended
        && delivered_here
        && disarmed_after
        && rearmed;
    THREAD_CHECK_OK.store(usize::from(ok), Ordering::Release);
    ptr::null_mut()
}

fn check_process_shared_itimer() -> bool {
    disarm();
    THREAD_CHECK_OK.store(0, Ordering::Release);
    let alarm_bit: u64 = 1 << (SIGALRM - 1);
    // Block SIGALRM on the main thread so the worker thread receives the first expiry.
    // SAFETY: `alarm_bit` is a valid 8-byte signal mask.
    if unsafe {
        syscall(
            RT_SIGPROCMASK,
            SIG_BLOCK,
            &raw const alarm_bit,
            ptr::null_mut::<u64>(),
            8 as c_long,
        )
    } != 0
    {
        return false;
    }
    let four_seconds = ITimerVal {
        interval: ZERO_TIME,
        value: timeval_ms(4000),
    };
    if setitimer(ITIMER_REAL, &raw const four_seconds, ptr::null_mut()) != 0 {
        return false;
    }
    let mut thread: c_ulong = 0;
    // SAFETY: `thread` is writable and `itimer_worker` needs no argument.
    let created =
        unsafe { pthread_create(&raw mut thread, ptr::null(), itimer_worker, ptr::null_mut()) }
            == 0;
    let joined = created && unsafe { pthread_join(thread, ptr::null_mut()) } == 0;
    let worker_ok = THREAD_CHECK_OK.load(Ordering::Acquire) == 1;

    // The worker armed an 80 ms timer while SIGALRM was blocked on both threads, then exited.
    // Atomically unblock SIGALRM via rt_sigsuspend so the expiry cannot be missed.
    let before = runs();
    let empty_mask: u64 = 0;
    // SAFETY: `empty_mask` is a valid readable 8-byte signal set.
    let main_woke = unsafe { syscall(RT_SIGSUSPEND, &raw const empty_mask, 8 as c_long) } == -1
        && errno() == EINTR
        && runs() == before + 1;
    // Restore SIGALRM unblocked for subsequent checks.
    // SAFETY: `alarm_bit` is a valid 8-byte signal mask.
    let unblocked = unsafe {
        syscall(
            RT_SIGPROCMASK,
            SIG_UNBLOCK,
            &raw const alarm_bit,
            ptr::null_mut::<u64>(),
            8 as c_long,
        )
    } == 0;
    disarm();
    created && joined && worker_ok && main_woke && unblocked
}

#[unsafe(no_mangle)]
extern "C" fn main(argc: c_int, argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    if argc == 2 && arg_is(argv, 1, b"k29-exec") {
        exec_check();
    }
    let installed = set_alarm_action(on_alarm as *const () as usize) == 0;
    let mut passed = installed;
    passed &= check(
        b"setitimer runs SIGALRM once the delay has passed; a one-shot timer runs it once",
        check_fires_after_delay(),
    );
    passed &= check(
        b"an interval timer repeats: the first expiry and at least two more",
        check_interval_repeats(),
    );
    passed &= check(
        b"alarm returns the previous time left in whole seconds, rounded up",
        check_alarm_values(),
    );
    passed &= check(
        b"setitimer returns the old value; getitimer reports the time left",
        check_getitimer_and_old_value(),
    );
    passed &= check(
        b"a zero value cancels the timer, and a cancelled timer never fires",
        check_cancel_stops_it(),
    );
    passed &= check(
        b"a blocking read is interrupted by SIGALRM and returns EINTR",
        check_read_interrupted(),
    );
    passed &= check(
        b"pause(2) waits for SIGALRM, runs the handler, and returns EINTR",
        check_pause_interrupted_by_alarm(),
    );
    passed &= check(
        b"pause(2) ignores SIG_IGN and blocked signals and preserves the signal mask",
        check_pause_respects_mask_and_ignored(),
    );
    passed &= check(
        b"a fork child has no timer",
        check_fork_child_has_no_timer(),
    );
    passed &= check(
        b"SIGALRM with its default action ends the process; wait4 reports it",
        check_default_action_ends_process(),
    );
    passed &= check(
        b"execve clears the timer: the new image reads it as zero",
        check_exec_preserves_timer(),
    );
    passed &= check(
        b"ITIMER_VIRTUAL and ITIMER_PROF are EINVAL; bad timevals are EINVAL; bad pointers EFAULT",
        check_refusals(),
    );
    passed &= check(
        b"a null new value disarms and returns the old value",
        check_null_new_value_disarms(),
    );
    passed &= check(
        b"ITIMER_REAL is shared across threads of one process and survives thread exit (#586)",
        check_process_shared_itimer(),
    );
    if passed {
        say(b"HATOS K29 itimer: PASS\n");
        // SAFETY: Ends the fixture.
        unsafe { _exit(0) }
    }
    say(b"HATOS K29 itimer: FAIL\n");
    // SAFETY: Ends the fixture.
    unsafe { _exit(1) }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K29 itimer: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
