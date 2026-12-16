//! Static musl /init for the x86-64 UEFI smoke of contract K22
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k22`. The calls are
//! raw system calls. It checks:
//!
//! - `waitid(P_PID, pid, info, WEXITED)` reports an exited child in `siginfo_t`: `SIGCHLD`, the
//!   `CLD_EXITED` code, the pid, the uid and the exit status. The child is then reaped.
//! - `WNOWAIT` leaves the child waitable, so a second `waitid` reports it again, and `wait4`
//!   then finds no child.
//! - A child that kills itself with SIGKILL is reported as `CLD_KILLED` with status 9.
//! - `WNOHANG` returns 0 with a zeroed record while the child runs. A blocking `waitid` then
//!   reports it.
//! - `P_PGID` with id 0 selects the caller's group. A NULL `infop` is accepted.
//! - `waitid` refuses options without `WEXITED`, `WSTOPPED` or `WCONTINUED` and unknown bits
//!   with EINVAL, an unknown `idtype` with EINVAL, and a child that does not exist with ECHILD.
//! - `epoll_pwait` (281) takes a sigmask: it returns 0 when nothing is ready, EINVAL for a set
//!   size other than 8, and the number of ready events when one is ready.
//! - A signal that the `epoll_pwait` mask unblocks interrupts the wait and runs its handler,
//!   which records the caller's mask (blocked SIGUSR1), and the call returns EINTR. After every
//!   return the caller's mask is the one from before the call.
#![no_std]
#![no_main]

use core::{
    arch::naked_asm,
    ffi::{c_char, c_int, c_long, c_void},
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
    fn nanosleep(request: *const Timespec, remaining: *mut Timespec) -> c_int;
    fn __errno_location() -> *mut c_int;
    fn _exit(status: c_int) -> !;
}

/// The C `struct timespec` on x86-64.
#[repr(C)]
struct Timespec {
    seconds: c_long,
    nanoseconds: c_long,
}

const SYS_WAIT4: c_long = 61;
const SYS_KILL: c_long = 62;
const SYS_RT_SIGACTION: c_long = 13;
const SYS_RT_SIGPROCMASK: c_long = 14;
const SYS_GETPID: c_long = 39;
const SYS_EPOLL_CREATE1: c_long = 291;
const SYS_EPOLL_CTL: c_long = 233;
const SYS_EPOLL_PWAIT: c_long = 281;
const SYS_WAITID: c_long = 247;

const P_ALL: c_long = 0;
const P_PID: c_long = 1;
const P_PGID: c_long = 2;
const WNOHANG: c_long = 1;
const WEXITED: c_long = 4;
const WCONTINUED: c_long = 8;
const WSTOPPED: c_long = 2;
const WNOWAIT: c_long = 0x0100_0000;
const SIG_BLOCK: c_long = 0;
const SIG_SETMASK: c_long = 2;
const SIGKILL: c_long = 9;
const SIGCHLD: i32 = 17;
const SIGUSR1: c_int = 10;
const CLD_EXITED: i32 = 1;
const CLD_KILLED: i32 = 2;
const SA_SIGINFO: u64 = 0x4;
const SA_RESTORER: u64 = 0x0400_0000;
const ECHILD: c_int = 10;
const EINTR: c_int = 4;
const EINVAL: c_int = 22;
const EPOLL_CTL_ADD: c_long = 1;
const EPOLLIN: u32 = 1;
const MISSING_PID: c_long = 4000;
/// The bit that SIGUSR1 has in a signal set (signal `n` is bit `n - 1`).
const USR1: u64 = 1 << 9;
/// Children that sleep long enough for a `WNOHANG` check to see them running.
const SLEEP_NANOSECONDS: c_long = 300_000_000;

/// Counts the runs of the SIGUSR1 handler, and records the mask the frame saved.
static RUNS: AtomicUsize = AtomicUsize::new(0);
static SAVED_MASK: AtomicU64 = AtomicU64::new(0);
static SAVED_SIGNAL: AtomicI32 = AtomicI32::new(0);

/// The part of `ucontext_t` that the handler reads: `uc_sigmask` is at offset 296 on x86-64.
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

/// Makes one raw system call. A failed call returns -1 with errno set, as musl's `syscall` does.
fn sys(number: c_long, args: [c_long; 6]) -> c_long {
    clear_errno();
    // SAFETY: The caller passes the arguments that the call takes. Every pointer passed here
    // refers to a buffer that outlives the call.
    unsafe { syscall(number, args[0], args[1], args[2], args[3], args[4], args[5]) }
}

fn fails_with(result: c_long, code: c_int) -> bool {
    result == -1 && errno() == code
}

fn address<T>(value: *const T) -> c_long {
    value as c_long
}

fn check(failures: &mut u32, label: &[u8], passed: bool) {
    if !passed {
        say(b"HATOS K22 wait epoll: FAIL ");
        say(label);
        say(b"\n");
        *failures += 1;
    }
}

/// The fields of a `siginfo_t` that `waitid` fills for a child: signal, code, pid, uid and status.
fn child_record(info: &[u8; 128]) -> (i32, i32, i32, u32, i32) {
    let word = |at: usize| i32::from_ne_bytes([info[at], info[at + 1], info[at + 2], info[at + 3]]);
    (
        word(0),
        word(8),
        word(16),
        u32::from_ne_bytes([info[20], info[21], info[22], info[23]]),
        word(24),
    )
}

fn waitid(idtype: c_long, id: c_long, info: *mut [u8; 128], options: c_long) -> c_long {
    sys(SYS_WAITID, [idtype, id, address(info), options, 0, 0])
}

fn exit_now() -> ! {
    // SAFETY: _exit ends the calling process and does not return.
    unsafe { _exit(0) }
}

fn sleep(nanoseconds: c_long) {
    let request = Timespec {
        seconds: 0,
        nanoseconds,
    };
    // SAFETY: The request is a readable Timespec for the call, and no remainder is wanted.
    unsafe { nanosleep(&raw const request, ptr::null_mut()) };
}

/// Forks a child that exits with `status` after `pause` nanoseconds. Returns its pid.
fn spawn_exit(pause: c_long, status: c_int) -> c_long {
    // SAFETY: fork takes no arguments. The child only sleeps and exits.
    let pid = unsafe { fork() };
    if pid == 0 {
        sleep(pause);
        // SAFETY: _exit ends the child with the chosen status.
        unsafe { _exit(status) };
    }
    c_long::from(pid)
}

/// The restorer that returns from a signal handler with `rt_sigreturn` (15).
#[unsafe(naked)]
unsafe extern "C" fn restorer() {
    naked_asm!("mov eax, 15", "syscall")
}

/// Records one SIGUSR1 run and the mask that the frame saved for `rt_sigreturn`.
unsafe extern "C" fn record(signal: c_int, _info: *mut c_void, context: *mut UContext) {
    // SAFETY: The kernel passes the ucontext_t of this frame, valid until the handler returns.
    let saved = unsafe { (*context).sigmask };
    SAVED_MASK.store(saved, Ordering::SeqCst);
    SAVED_SIGNAL.store(signal, Ordering::SeqCst);
    RUNS.fetch_add(1, Ordering::SeqCst);
}

fn install_record() -> bool {
    let action = SigAction {
        handler: record as *const () as usize,
        flags: SA_SIGINFO | SA_RESTORER,
        restorer: restorer as *const () as usize,
        mask: 0,
    };
    // SAFETY: The action is a readable sigaction for the call, and no old action is wanted.
    let result = unsafe {
        syscall(
            SYS_RT_SIGACTION,
            c_long::from(SIGUSR1),
            &raw const action,
            ptr::null::<SigAction>(),
            8 as c_long,
        )
    };
    result == 0
}

/// The calling thread's signal mask, read without changing it.
fn current_mask() -> u64 {
    let mut mask: u64 = 0;
    sys(
        SYS_RT_SIGPROCMASK,
        [SIG_BLOCK, 0, address(&raw mut mask), 8, 0, 0],
    );
    mask
}

/// `waitid` for exited children.
fn waitid_checks(failures: &mut u32) {
    // A child that exits with 7 is reported with its pid and status, then reaped.
    let first = spawn_exit(0, 7);
    let mut info = [0xff_u8; 128];
    let result = waitid(P_PID, first, &raw mut info, WEXITED);
    let (signal, code, pid, uid, status) = child_record(&info);
    check(
        failures,
        b"waitid P_PID reports SIGCHLD, CLD_EXITED, the pid, uid 0 and status 7",
        result == 0
            && signal == SIGCHLD
            && code == CLD_EXITED
            && i64::from(pid) == first
            && uid == 0
            && status == 7,
    );

    // WNOWAIT leaves the child waitable: P_ALL reports it, a second waitid reports it again,
    // and then wait4 finds it already reaped.
    let second = spawn_exit(0, 3);
    let mut seen = [0xff_u8; 128];
    let result = waitid(P_ALL, 0, &raw mut seen, WEXITED | WNOWAIT);
    let (_, _, pid, _, status) = child_record(&seen);
    check(
        failures,
        b"waitid P_ALL with WNOWAIT reports the child",
        result == 0 && i64::from(pid) == second && status == 3,
    );
    let mut again = [0xff_u8; 128];
    let result = waitid(P_PID, second, &raw mut again, WEXITED);
    let (_, _, pid, _, status) = child_record(&again);
    check(
        failures,
        b"waitid after WNOWAIT reports the child again",
        result == 0 && i64::from(pid) == second && status == 3,
    );
    let mut wait_status: c_int = -1;
    check(
        failures,
        b"wait4 after waitid reaped the child finds none",
        fails_with(
            sys(SYS_WAIT4, [second, address(&raw mut wait_status), 0, 0, 0, 0]),
            ECHILD,
        ),
    );

    // A child that kills itself with SIGKILL is CLD_KILLED with the signal as its status.
    // SAFETY: fork takes no arguments. The child kills itself and does not return.
    let killed = unsafe { fork() };
    if killed == 0 {
        let me = sys(SYS_GETPID, [0; 6]);
        sys(SYS_KILL, [me, SIGKILL, 0, 0, 0, 0]);
        exit_now();
    }
    let mut info = [0xff_u8; 128];
    let result = waitid(P_PID, c_long::from(killed), &raw mut info, WEXITED);
    let (signal, code, pid, _, status) = child_record(&info);
    check(
        failures,
        b"waitid reports a SIGKILLed child as CLD_KILLED with status 9",
        result == 0
            && signal == SIGCHLD
            && code == CLD_KILLED
            && i64::from(pid) == c_long::from(killed)
            && status == 9,
    );

    // WNOHANG returns 0 with a zeroed record while the child runs; a blocking wait then reports it.
    let slow = spawn_exit(SLEEP_NANOSECONDS, 0);
    let mut info = [0xff_u8; 128];
    let result = waitid(P_PID, slow, &raw mut info, WEXITED | WNOHANG);
    let (_, _, pid, _, _) = child_record(&info);
    check(
        failures,
        b"waitid WNOHANG on a running child returns 0 with pid 0",
        result == 0 && pid == 0,
    );
    let mut info = [0xff_u8; 128];
    let result = waitid(P_PID, slow, &raw mut info, WEXITED);
    let (_, _, pid, _, status) = child_record(&info);
    check(
        failures,
        b"waitid blocks until the slow child exits",
        result == 0 && i64::from(pid) == slow && status == 0,
    );

    // P_PGID with id 0 selects the caller's group, which the child shares.
    let grouped = spawn_exit(0, 5);
    let mut info = [0xff_u8; 128];
    let result = waitid(P_PGID, 0, &raw mut info, WEXITED);
    let (_, _, pid, _, status) = child_record(&info);
    check(
        failures,
        b"waitid P_PGID 0 reports a child of the caller's group",
        result == 0 && i64::from(pid) == grouped && status == 5,
    );

    // A NULL infop is accepted, and the child is reaped.
    let plain = spawn_exit(0, 1);
    check(
        failures,
        b"waitid with a NULL infop reaps the child",
        waitid(P_PID, plain, ptr::null_mut(), WEXITED) == 0,
    );

    let mut info = [0_u8; 128];
    check(
        failures,
        b"waitid without WEXITED, WSTOPPED or WCONTINUED is EINVAL",
        fails_with(waitid(P_ALL, 0, &raw mut info, 0), EINVAL),
    );
    check(
        failures,
        b"waitid with an unknown option bit is EINVAL",
        fails_with(waitid(P_ALL, 0, &raw mut info, WEXITED | 0x10), EINVAL),
    );
    check(
        failures,
        b"waitid with an unknown idtype is EINVAL",
        fails_with(waitid(7, 0, &raw mut info, WEXITED), EINVAL),
    );
    check(
        failures,
        b"waitid for a pid that is not a child is ECHILD",
        fails_with(waitid(P_PID, MISSING_PID, &raw mut info, WEXITED), ECHILD),
    );
    check(
        failures,
        b"waitid with no children left is ECHILD",
        fails_with(waitid(P_ALL, 0, &raw mut info, WEXITED), ECHILD),
    );
    // A child that stops or continues is not reported (HATOS keeps no stop state), so an
    // option with only WSTOPPED or WCONTINUED and no child that exited is not an error.
    check(
        failures,
        b"waitid WSTOPPED alone with no children is ECHILD",
        fails_with(waitid(P_ALL, 0, &raw mut info, WSTOPPED | WCONTINUED), ECHILD),
    );
}

/// `epoll_pwait` with a sigmask.
fn epoll_checks(failures: &mut u32) {
    let epoll = sys(SYS_EPOLL_CREATE1, [0; 6]);
    check(failures, b"epoll_create1", epoll >= 0);
    let mut fds = [0 as c_int; 2];
    // SAFETY: The two descriptors are written into the two-element array.
    check(failures, b"pipe for epoll", unsafe { pipe(fds.as_mut_ptr()) } == 0);
    // `struct epoll_event` is packed on x86-64: the events word, then the 8-byte data word.
    let mut event = [0_u8; 12];
    event[..4].copy_from_slice(&EPOLLIN.to_le_bytes());
    event[4..12].copy_from_slice(&0x55_u64.to_le_bytes());
    check(
        failures,
        b"epoll_ctl adds the pipe",
        sys(
            SYS_EPOLL_CTL,
            [epoll, EPOLL_CTL_ADD, c_long::from(fds[0]), address(event.as_ptr()), 0, 0],
        ) == 0,
    );
    let mut out = [0_u8; 12 * 4];
    let empty: u64 = 0;
    check(
        failures,
        b"epoll_pwait with an empty mask and nothing ready returns 0",
        sys(
            SYS_EPOLL_PWAIT,
            [epoll, address(out.as_mut_ptr()), 4, 0, address(&raw const empty), 8],
        ) == 0,
    );
    check(
        failures,
        b"epoll_pwait refuses a set size other than 8 with EINVAL",
        fails_with(
            sys(
                SYS_EPOLL_PWAIT,
                [epoll, address(out.as_mut_ptr()), 4, 0, address(&raw const empty), 4],
            ),
            EINVAL,
        ),
    );
    // SAFETY: One byte is written from a readable one-byte array.
    unsafe { write(fds[1], b"x".as_ptr(), 1) };
    check(
        failures,
        b"epoll_pwait with a ready pipe returns 1",
        sys(
            SYS_EPOLL_PWAIT,
            [epoll, address(out.as_mut_ptr()), 4, 0, address(&raw const empty), 8],
        ) == 1,
    );
    let mut byte = [0_u8; 1];
    // SAFETY: The buffer is writable for its one byte.
    unsafe { read(fds[0], byte.as_mut_ptr(), 1) };

    // The mask of the caller: SIGUSR1 blocked. The handler records what the frame saved.
    let blocked: u64 = USR1;
    sys(SYS_RT_SIGPROCMASK, [SIG_SETMASK, address(&raw const blocked), 0, 8, 0, 0]);
    check(failures, b"install the SIGUSR1 handler", install_record());
    let before = current_mask();
    check(failures, b"SIGUSR1 blocked before the wait", before & USR1 != 0);

    // A ready pipe with the caller's mask restored after the call: the mask must come back.
    let unblock_all: u64 = 0;
    // SAFETY: One byte is written from a readable one-byte array.
    unsafe { write(fds[1], b"y".as_ptr(), 1) };
    check(
        failures,
        b"epoll_pwait with an unblocking mask returns the ready event",
        sys(
            SYS_EPOLL_PWAIT,
            [epoll, address(out.as_mut_ptr()), 4, 0, address(&raw const unblock_all), 8],
        ) == 1,
    );
    check(
        failures,
        b"the mask is the caller's after a ready return",
        current_mask() == before,
    );
    // SAFETY: The buffer is writable for its one byte.
    unsafe { read(fds[0], byte.as_mut_ptr(), 1) };

    // A child sends SIGUSR1 to this process after 100 ms. The wait runs with an empty mask, so
    // the signal is taken: the handler runs, and the call returns EINTR.
    let parent = sys(SYS_GETPID, [0; 6]);
    // SAFETY: fork takes no arguments. The child sleeps, signals the parent and exits.
    let sender = unsafe { fork() };
    if sender == 0 {
        sleep(100_000_000);
        sys(SYS_KILL, [parent, c_long::from(SIGUSR1), 0, 0, 0, 0]);
        exit_now();
    }
    RUNS.store(0, Ordering::SeqCst);
    let result = sys(
        SYS_EPOLL_PWAIT,
        [epoll, address(out.as_mut_ptr()), 4, 1000, address(&raw const unblock_all), 8],
    );
    if !fails_with(result, EINTR) {
        say(b"HATOS K22 wait epoll: wait returned ");
        say_number(result);
        say(b" errno ");
        say_number(c_long::from(errno()));
        say(b" handler runs ");
        say_number(c_long::from(RUNS.load(Ordering::SeqCst) as i32));
        say(b"\n");
    }
    check(
        failures,
        b"epoll_pwait is interrupted by a signal its mask unblocks, with EINTR",
        fails_with(result, EINTR),
    );
    check(
        failures,
        b"the handler ran once during the wait",
        RUNS.load(Ordering::SeqCst) == 1,
    );
    check(
        failures,
        b"the handler's frame saved the caller's mask, with SIGUSR1 blocked",
        SAVED_MASK.load(Ordering::SeqCst) & USR1 != 0
            && SAVED_SIGNAL.load(Ordering::SeqCst) == c_int::from(SIGUSR1),
    );
    check(
        failures,
        b"the caller's mask is restored after EINTR",
        current_mask() == before,
    );
    let mut status: c_int = 0;
    sys(SYS_WAIT4, [c_long::from(sender), address(&raw mut status), 0, 0, 0, 0]);
    // SAFETY: The descriptors came from pipe above.
    unsafe {
        close(fds[0]);
        close(fds[1]);
    }
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let mut failures = 0_u32;
    waitid_checks(&mut failures);
    // The epoll checks run in a child. `kill_task` refuses every signal to pid 1 (EPERM), and this
    // fixture is pid 1, so the signal test needs a process that is not init. The child reports
    // its failures through its exit status, and each failed check has already been printed.
    // SAFETY: fork takes no arguments. The child runs the checks and exits.
    let worker = unsafe { fork() };
    if worker == 0 {
        let mut worker_failures = 0_u32;
        epoll_checks(&mut worker_failures);
        // SAFETY: _exit ends the child with its failure count, capped to fit the status.
        unsafe { _exit(worker_failures.min(100) as c_int) };
    }
    let mut status: c_int = -1;
    sys(
        SYS_WAIT4,
        [c_long::from(worker), address(&raw mut status), 0, 0, 0, 0],
    );
    check(&mut failures, b"the epoll_pwait checks passed in their child", status == 0);
    if failures == 0 {
        say(b"HATOS K22 wait epoll: PASS\n");
        0
    } else {
        say(b"HATOS K22 wait epoll: FAIL\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K22 wait epoll: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
