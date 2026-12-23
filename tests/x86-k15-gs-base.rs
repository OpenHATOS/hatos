//! Static musl /init for the x86-64 UEFI smoke of contract K15
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k15`. It checks:
//!
//! - A new process has GS base 0. `arch_prctl(ARCH_SET_GS)` sets the base, `ARCH_GET_GS` reads
//!   it back, and `%gs:0` and `%gs:8` read and write the first two words at that address.
//! - A base at or above `TASK_SIZE_MAX` (0x7ffffffff000), including a non-canonical one,
//!   returns EPERM and leaves the base unchanged. The highest base below the limit is accepted.
//! - `ARCH_GET_GS` into an address that is not writable returns EFAULT.
//! - Three threads on the four processors, each with its own base, keep it across `sched_yield`
//!   and busy loops that the timer preempts. A new thread starts with its creator's base.
//! - Four threads spin in pure userspace (no syscalls, so timer preemption dispatches workers to
//!   application processors) and bracket `%gs:0`/`%gs:8` and `%fs:0` accesses with `cpuid` Local
//!   APIC ID reads (`cpu_before != 0 && cpu_after == cpu_before`), proving AP execution without
//!   `ap_fault` BSP fallback (#473).
//! - A fork child inherits the base. A change in the child does not reach the parent.
//! - An exec clears the base. The exec'd image is this binary with the argument
//!   `gs-after-exec`, which must read base 0.
//! - A SIGINT handler in a fork child sees the base and the marker at `%gs:0`, and the base
//!   is unchanged after `rt_sigreturn`. The child is needed because `kill` refuses PID 1, and
//!   HATOS delivers only the control signals (SIGINT among them) through it.
#![no_std]
#![no_main]

use core::{
    arch::{asm, naked_asm},
    ffi::{CStr, c_char, c_int, c_long, c_ulong, c_void},
    hint::spin_loop,
    panic::PanicInfo,
    ptr,
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn __errno_location() -> *mut c_int;
    fn _exit(status: c_int) -> !;
    fn waitpid(process: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn pthread_create(
        thread: *mut c_ulong,
        attributes: *const c_void,
        start: extern "C" fn(*mut c_void) -> *mut c_void,
        argument: *mut c_void,
    ) -> c_int;
    fn pthread_join(thread: c_ulong, result: *mut *mut c_void) -> c_int;
}

const FORK: c_long = 57;
const EXECVE: c_long = 59;
const GETPID: c_long = 39;
const KILL: c_long = 62;
const RT_SIGACTION: c_long = 13;
const SCHED_YIELD: c_long = 24;
const ARCH_PRCTL: c_long = 158;
const ARCH_SET_GS: c_long = 0x1001;
const ARCH_GET_GS: c_long = 0x1004;
const EPERM: c_int = 1;
const EFAULT: c_int = 14;
const SIGINT: c_long = 2;
const SA_SIGINFO: u64 = 0x4;
const SA_RESTORER: u64 = 0x0400_0000;
/// Linux `TASK_SIZE_MAX`: a base at or above this is refused with EPERM.
const TASK_SIZE_MAX: u64 = 0x0000_7fff_ffff_f000;
/// The highest base below the limit, which is accepted.
const TOP_OF_USER: u64 = TASK_SIZE_MAX - 0x1000;
const NON_CANONICAL: u64 = 0x0000_8000_0000_0000;
const HIGH_HALF: u64 = 0xffff_8000_0000_0000;
/// Argument that makes the exec'd image run the post-exec probe instead of the whole fixture.
const AFTER_EXEC: &CStr = c"gs-after-exec";
const ROUNDS: u64 = 200;
const SPIN: usize = 20_000;
const BUFFER_WORDS: usize = 8;
const BUFFER_COUNT: usize = 5;
/// Buffer 0: the main thread. Buffers 1..=3: worker threads. Buffer 4: the fork child.
const MAIN: usize = 0;
const CHILD: usize = 4;
/// Uninterrupted same-AP `%gs`/`%fs` checks required from each verified worker (#473).
const AP_REQUIRED_HITS: usize = 16;
/// Syscall-free spin bound while waiting for timer-driven AP loans (#473).
const AP_MAX_ITERS: u64 = 200_000;
const AP_SPIN_STEP: usize = 64;

/// One buffer per context. Word 0 holds the buffer's marker and word 1 is written through `%gs:8`.
#[repr(C, align(64))]
struct Buffers([AtomicU64; BUFFER_WORDS * BUFFER_COUNT]);

static BUFFERS: Buffers = Buffers([const { AtomicU64::new(0) }; BUFFER_WORDS * BUFFER_COUNT]);

/// The kernel's `struct sigaction` for x86-64: handler, flags, restorer and a one-word mask.
#[repr(C)]
struct SigAction {
    handler: usize,
    flags: u64,
    restorer: usize,
    mask: u64,
}

static SIGNAL_RUNS: AtomicUsize = AtomicUsize::new(0);
static SIGNAL_BASE: AtomicU64 = AtomicU64::new(0);
static SIGNAL_FIRST: AtomicU64 = AtomicU64::new(0);

static AP_READY: AtomicUsize = AtomicUsize::new(0);
static AP_VERIFIED: AtomicUsize = AtomicUsize::new(0);
static AP_DONE: AtomicBool = AtomicBool::new(false);
static AP_FAILED: AtomicBool = AtomicBool::new(false);

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

fn errno() -> c_int {
    // SAFETY: musl returns a pointer to this thread's errno, which is always valid.
    unsafe { *__errno_location() }
}

/// True when the call failed and left `errno` at `expected`.
fn refused(result: c_long, expected: c_int) -> bool {
    result == -1 && errno() == expected
}

/// Reports a check that failed by name, so a failing run says which request was refused.
fn check(name: &[u8], passed: bool) -> bool {
    if !passed {
        say(b"HATOS K15 check failed: ");
        say(name);
        say(b"\n");
    }
    passed
}

/// The address of buffer `index`: the value that `ARCH_SET_GS` takes for it.
fn buffer(index: usize) -> u64 {
    (&raw const BUFFERS.0[index * BUFFER_WORDS]) as u64
}

/// The marker that `%gs:0` must read while the base is buffer `index`.
fn marker(index: usize) -> u64 {
    0x4b15_0000 + index as u64
}

fn store_marker(index: usize) {
    BUFFERS.0[index * BUFFER_WORDS].store(marker(index), Ordering::Relaxed);
}

/// The base that the kernel reports for the calling thread, or `None` when the request fails.
fn gs_base() -> Option<u64> {
    let mut base: u64 = 0;
    // SAFETY: ARCH_GET_GS writes one u64 to the live local `base`.
    let result = unsafe { syscall(ARCH_PRCTL, ARCH_GET_GS, &raw mut base) };
    (result == 0).then_some(base)
}

fn set_gs_base(base: u64) -> c_long {
    // SAFETY: ARCH_SET_GS takes the base as a value and reads no user memory.
    unsafe { syscall(ARCH_PRCTL, ARCH_SET_GS, base as c_long) }
}

/// Reads `%gs:0`. Only call it while the base is a buffer that this fixture set.
/// Reads word 0 at `%gs:0`.
fn gs_first() -> u64 {
    let value: u64;
    // SAFETY: Callers check that the base is a buffer first, so this reads that buffer's word 0.
    unsafe { asm!("mov {value}, gs:[0]", value = out(reg) value, options(nostack, readonly, preserves_flags)) };
    value
}

/// Writes word 1 at `%gs:8`.
fn write_gs_second(value: u64) {
    // SAFETY: Callers set the GS base to their own buffer, so `%gs:8` is their owned word 1.
    unsafe { asm!("mov gs:[8], {value}", value = in(reg) value, options(nostack, preserves_flags)) };
}

/// Reads word 0 at `%fs:0` (musl's `pthread_self()` pointer on x86-64).
fn fs_first() -> u64 {
    let value: u64;
    // SAFETY: musl keeps `%fs` pointed at the calling thread's `struct __pthread` whose word 0 is self.
    unsafe { asm!("mov {value}, fs:[0]", value = out(reg) value, options(nostack, readonly, preserves_flags)) };
    value
}

/// Returns the executing CPU's Local APIC ID (`cpuid` leaf 1, `EBX[31:24]`).
/// On HATOS and QEMU x86-64 SMP, the BSP has APIC ID 0 and APs have non-zero APIC IDs (#473).
fn apic_id() -> u32 {
    let ebx: u32;
    // SAFETY: `cpuid` is an unprivileged user-mode instruction on x86-64. `rbx` is preserved
    // across `cpuid` via `xchg` because LLVM may reserve `rbx`.
    unsafe {
        asm!(
            "xchg rbx, {tmp}",
            "cpuid",
            "mov {ebx:e}, ebx",
            "xchg rbx, {tmp}",
            tmp = inout(reg) 0_u64 => _,
            inout("eax") 1_u32 => _,
            ebx = out(reg) ebx,
            out("ecx") _,
            out("edx") _,
            options(nostack, preserves_flags),
        );
    }
    ebx >> 24
}

/// True when the base is buffer `index` and `%gs:0` and `%gs:8` access that buffer. Writes
/// `round` through `%gs:8` and reads it back from the same buffer.
fn own_base_holds(index: usize, round: u64) -> bool {
    if gs_base() != Some(buffer(index)) {
        return false;
    }
    // SAFETY: The base is buffer `index`, so `%gs:8` is that buffer's word 1, which this context owns.
    unsafe { asm!("mov gs:[8], {round}", round = in(reg) round, options(nostack, preserves_flags)) };
    gs_first() == marker(index) && BUFFERS.0[index * BUFFER_WORDS + 1].load(Ordering::Relaxed) == round
}

fn busy() {
    for _ in 0..SPIN {
        spin_loop();
    }
}

fn yield_now() {
    // SAFETY: sched_yield takes no arguments and touches no user memory.
    unsafe { syscall(SCHED_YIELD) };
}

/// Reads and writes the thread's buffer through `%gs` with no system call before it. The timer
/// may have moved the thread to an application processor, so this checks that processor's GS base.
fn gs_access_holds(index: usize, round: u64) -> bool {
    // SAFETY: The thread set its base to buffer `index` before this call, so `%gs:8` is that
    // buffer's word 1, which only this thread uses.
    unsafe { asm!("mov gs:[8], {round}", round = in(reg) round, options(nostack, preserves_flags)) };
    gs_first() == marker(index) && BUFFERS.0[index * BUFFER_WORDS + 1].load(Ordering::Relaxed) == round
}

/// Runs `ROUNDS` rounds of the checks, with busy loops and yields between them. Each round checks
/// the base with a direct `%gs` access first, then through `ARCH_GET_GS`.
fn run_rounds(index: usize) -> bool {
    let mut passed = true;
    for round in 0..ROUNDS {
        busy();
        passed &= gs_access_holds(index, round);
        passed &= own_base_holds(index, round);
        yield_now();
    }
    passed
}

/// A new process starts with base 0.
fn check_initial() -> bool {
    gs_base() == Some(0)
}

/// ARCH_SET_GS sets the base, ARCH_GET_GS reads it, and `%gs:0`/`%gs:8` access the buffer.
fn check_set_and_read() -> bool {
    store_marker(MAIN);
    set_gs_base(buffer(MAIN)) == 0 && own_base_holds(MAIN, 0x5a)
}

/// A base at or above TASK_SIZE_MAX is refused with EPERM and the base does not change.
fn check_refused() -> bool {
    refused(set_gs_base(NON_CANONICAL), EPERM)
        & refused(set_gs_base(HIGH_HALF), EPERM)
        & refused(set_gs_base(TASK_SIZE_MAX), EPERM)
        && gs_base() == Some(buffer(MAIN))
}

/// The highest base below the limit is accepted.
fn check_top_of_user() -> bool {
    let accepted = set_gs_base(TOP_OF_USER) == 0 && gs_base() == Some(TOP_OF_USER);
    set_gs_base(buffer(MAIN)) == 0 && accepted
}

/// ARCH_GET_GS into an address that is not writable is EFAULT.
fn check_get_bad_pointer() -> bool {
    // SAFETY: The null pointer is refused before the kernel writes anything.
    let result = unsafe { syscall(ARCH_PRCTL, ARCH_GET_GS, ptr::null_mut::<u64>()) };
    refused(result, EFAULT)
}

extern "C" fn worker(argument: *mut c_void) -> *mut c_void {
    let index = argument as usize;
    store_marker(index);
    // The main thread set its base to buffer MAIN before it created this thread, so the new thread
    // starts with that base. The check fails if the kernel gives a new thread base 0.
    let mut passed = gs_base() == Some(buffer(MAIN)) && set_gs_base(buffer(index)) == 0;
    passed &= run_rounds(index);
    if passed { ptr::null_mut() } else { 1 as *mut c_void }
}

/// Three threads keep their own bases while they run on different processors.
fn check_threads() -> bool {
    store_marker(MAIN);
    let mut passed = set_gs_base(buffer(MAIN)) == 0;
    let mut first: c_ulong = 0;
    let mut second: c_ulong = 0;
    // SAFETY: Both thread records are live locals and the start routine is a valid function.
    let started = unsafe {
        pthread_create(&raw mut first, ptr::null(), worker, 1 as *mut c_void) == 0
            && pthread_create(&raw mut second, ptr::null(), worker, 2 as *mut c_void) == 0
    };
    if !started {
        return false;
    }
    passed &= run_rounds(MAIN);
    let mut first_result: *mut c_void = ptr::null_mut();
    let mut second_result: *mut c_void = ptr::null_mut();
    // SAFETY: Both threads were created above and are joined once each.
    let joined = unsafe {
        pthread_join(first, &raw mut first_result) == 0 && pthread_join(second, &raw mut second_result) == 0
    };
    passed && joined && first_result.is_null() && second_result.is_null()
}

extern "C" fn ap_worker(argument: *mut c_void) -> *mut c_void {
    let index = argument as usize;
    store_marker(index);
    if set_gs_base(buffer(index)) != 0 {
        AP_FAILED.store(true, Ordering::Release);
        AP_READY.fetch_add(1, Ordering::Release);
        return 1 as *mut c_void;
    }
    let expected_fs = fs_first();
    if expected_fs == 0 {
        AP_FAILED.store(true, Ordering::Release);
        AP_READY.fetch_add(1, Ordering::Release);
        return 1 as *mut c_void;
    }
    AP_READY.fetch_add(1, Ordering::Release);
    while AP_READY.load(Ordering::Acquire) < 4 && !AP_DONE.load(Ordering::Acquire) {
        spin_loop();
    }
    let mut ap_hits = 0usize;
    let mut iter = 1_u64;
    while iter <= AP_MAX_ITERS && !AP_DONE.load(Ordering::Acquire) {
        let cpu_before = apic_id();
        let gs_val = gs_first();
        write_gs_second(iter);
        let stored = BUFFERS.0[index * BUFFER_WORDS + 1].load(Ordering::Relaxed);
        let fs_val = fs_first();
        let cpu_after = apic_id();
        if gs_val != marker(index) || stored != iter || fs_val != expected_fs {
            AP_FAILED.store(true, Ordering::Release);
            return 1 as *mut c_void;
        }
        if cpu_before != 0 && cpu_after == cpu_before {
            ap_hits += 1;
            if ap_hits >= AP_REQUIRED_HITS {
                AP_VERIFIED.fetch_add(1, Ordering::AcqRel);
                break;
            }
        }
        for _ in 0..AP_SPIN_STEP {
            spin_loop();
        }
        iter += 1;
    }
    ptr::null_mut()
}

/// Proves that `%gs`- and `%fs`-relative user accesses actually execute on application
/// processors without bouncing back to the BSP through `ap_fault` (#473).
///
/// All four threads spin in pure userspace (no syscalls, which would call `parallel::rendezvous`
/// and park APs) until timer preemption (`parallel::launch`) dispatches the workers onto APs.
/// Checking `cpuid` Local APIC ID immediately before and after `%gs` and `%fs` accesses guarantees
/// that an unmapped/wrong AP base cannot hide behind an `ap_fault` retry on the BSP.
fn check_ap_handoff() -> bool {
    store_marker(MAIN);
    if set_gs_base(buffer(MAIN)) != 0 {
        return false;
    }
    let main_fs = fs_first();
    if main_fs == 0 {
        return false;
    }
    AP_READY.store(0, Ordering::Release);
    AP_VERIFIED.store(0, Ordering::Release);
    AP_DONE.store(false, Ordering::Release);
    AP_FAILED.store(false, Ordering::Release);

    let mut threads = [0 as c_ulong; 3];
    for (slot, thread) in threads.iter_mut().enumerate() {
        let index = slot + 1;
        // SAFETY: `thread` is a live local and `ap_worker` is a valid start routine.
        if unsafe { pthread_create(thread, ptr::null(), ap_worker, index as *mut c_void) } != 0 {
            AP_DONE.store(true, Ordering::Release);
            return false;
        }
    }

    AP_READY.fetch_add(1, Ordering::Release);
    while AP_READY.load(Ordering::Acquire) < 4 && !AP_FAILED.load(Ordering::Acquire) {
        spin_loop();
    }

    let mut iter = 1_u64;
    while iter <= AP_MAX_ITERS
        && AP_VERIFIED.load(Ordering::Acquire) < 2
        && !AP_FAILED.load(Ordering::Acquire)
    {
        write_gs_second(iter);
        if gs_first() != marker(MAIN)
            || BUFFERS.0[MAIN * BUFFER_WORDS + 1].load(Ordering::Relaxed) != iter
            || fs_first() != main_fs
        {
            AP_FAILED.store(true, Ordering::Release);
            break;
        }
        for _ in 0..AP_SPIN_STEP {
            spin_loop();
        }
        iter += 1;
    }
    AP_DONE.store(true, Ordering::Release);

    let mut joined = true;
    for thread in threads {
        let mut result: *mut c_void = ptr::null_mut();
        // SAFETY: Each thread handle was created above and is joined once.
        joined &= unsafe { pthread_join(thread, &raw mut result) } == 0 && result.is_null();
    }
    joined && !AP_FAILED.load(Ordering::Acquire) && AP_VERIFIED.load(Ordering::Acquire) >= 2
}

/// Waits for `pid` and returns true when it exited normally with status 0.
fn reaped_cleanly(pid: c_long) -> bool {
    let mut status: c_int = -1;
    // SAFETY: The status pointer refers to a live c_int for the duration of the call.
    let waited = unsafe { waitpid(pid as c_int, &raw mut status, 0) };
    waited == pid as c_int && status & 0x7f == 0 && (status >> 8) & 0xff == 0
}

/// A fork inherits the base; a change in the child does not reach the parent.
fn check_fork() -> bool {
    // SAFETY: fork takes no arguments. The child only checks its bases and exits.
    let pid = unsafe { syscall(FORK) };
    if pid == 0 {
        store_marker(CHILD);
        let inherited = gs_base() == Some(buffer(MAIN)) && gs_first() == marker(MAIN);
        let changed = set_gs_base(buffer(CHILD)) == 0 && own_base_holds(CHILD, 7);
        // SAFETY: The child ends here, without returning into the parent's code.
        unsafe { _exit(if inherited && changed { 0 } else { 1 }) }
    }
    if pid < 0 {
        return false;
    }
    reaped_cleanly(pid)
        && gs_base() == Some(buffer(MAIN))
        && gs_first() == marker(MAIN)
}

/// Exec clears the base: the new image starts with base 0.
fn check_exec_clears() -> bool {
    // SAFETY: fork takes no arguments. The child execs this binary with a probe argument.
    let pid = unsafe { syscall(FORK) };
    if pid == 0 {
        // A non-zero base before the exec, so that only the exec can clear it.
        let _ = set_gs_base(buffer(CHILD));
        let args = [c"/exec-child".as_ptr(), AFTER_EXEC.as_ptr(), ptr::null::<c_char>()];
        let env = [ptr::null::<c_char>()];
        // SAFETY: The pathname and the null-terminated argument and environment vectors are live.
        unsafe { syscall(EXECVE, c"/exec-child".as_ptr(), args.as_ptr(), env.as_ptr()) };
        // SAFETY: Reached only when exec failed; ends this child.
        unsafe { _exit(3) }
    }
    if pid < 0 {
        return false;
    }
    reaped_cleanly(pid)
}

/// The image that exec starts with the probe argument: the base must be 0.
fn after_exec() -> c_int {
    if gs_base() == Some(0) { 0 } else { 1 }
}

/// Restorer: `rt_sigreturn`. The kernel returns here through the handler's return address.
#[unsafe(naked)]
unsafe extern "C" fn restorer() {
    naked_asm!("mov eax, 15", "syscall")
}

/// SIGINT handler: records the base and `%gs:0` as the handler sees them.
extern "C" fn on_interrupt(_signal: c_int, _info: *mut c_void, _context: *mut c_void) {
    SIGNAL_RUNS.fetch_add(1, Ordering::Relaxed);
    let base = gs_base().unwrap_or(u64::MAX);
    SIGNAL_BASE.store(base, Ordering::Relaxed);
    if base == buffer(MAIN) {
        SIGNAL_FIRST.store(gs_first(), Ordering::Relaxed);
    }
}

/// Installs the SIGINT handler, sends SIGINT to the calling process and checks the base around
/// the delivery. The handler sees buffer MAIN, and the base is unchanged after `rt_sigreturn`.
fn signal_in_child() -> bool {
    store_marker(MAIN);
    let action = SigAction {
        handler: on_interrupt as *const () as usize,
        flags: SA_SIGINFO | SA_RESTORER,
        restorer: restorer as *const () as usize,
        mask: 0,
    };
    // SAFETY: The action is a complete kernel sigaction for an 8-byte mask.
    let sigaction = unsafe {
        syscall(RT_SIGACTION, SIGINT, &raw const action, ptr::null::<SigAction>(), 8 as c_long)
    };
    let installed = check(b"rt_sigaction installs a SIGINT handler", sigaction == 0);
    let based = check(b"ARCH_SET_GS before the signal succeeds", set_gs_base(buffer(MAIN)) == 0);
    // SAFETY: getpid takes no arguments.
    let pid = unsafe { syscall(GETPID) };
    // SAFETY: kill takes a pid and a signal number. The handler runs before this call returns.
    let sent = check(b"kill(SIGINT) to the child succeeds", unsafe { syscall(KILL, pid, SIGINT) } == 0);
    let ran = check(b"the SIGINT handler runs once", SIGNAL_RUNS.load(Ordering::Relaxed) == 1);
    let seen = check(b"the handler sees the base", SIGNAL_BASE.load(Ordering::Relaxed) == buffer(MAIN));
    let first = check(
        b"the handler sees the marker at %gs:0",
        SIGNAL_FIRST.load(Ordering::Relaxed) == marker(MAIN),
    );
    let after = check(
        b"the base is unchanged after rt_sigreturn",
        gs_base() == Some(buffer(MAIN)) && gs_first() == marker(MAIN),
    );
    installed & based & sent & ran & seen & first & after
}

/// Runs `signal_in_child` in a fork child, because `kill` refuses PID 1 and HATOS delivers only
/// the control signals through it.
fn check_signal() -> bool {
    // SAFETY: fork takes no arguments. The child runs the signal check and exits.
    let pid = unsafe { syscall(FORK) };
    if pid == 0 {
        let passed = signal_in_child();
        // SAFETY: The child ends here, without returning into the parent's code.
        unsafe { _exit(if passed { 0 } else { 1 }) }
    }
    pid >= 0 && reaped_cleanly(pid)
}

#[unsafe(no_mangle)]
extern "C" fn main(argc: c_int, argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    if argc >= 2 {
        // SAFETY: The kernel passes argc pointers in argv, and argv[1] is a NUL-terminated string.
        let mode = unsafe { CStr::from_ptr(*argv.add(1)) };
        if mode == AFTER_EXEC {
            return after_exec();
        }
    }
    let passed = check(b"a new process has GS base 0", check_initial())
        & check(b"ARCH_SET_GS sets the base; ARCH_GET_GS and %gs:0 and %gs:8 see it", check_set_and_read())
        & check(b"a base at or above TASK_SIZE_MAX is EPERM and the base is unchanged", check_refused())
        & check(b"the highest base below TASK_SIZE_MAX is accepted", check_top_of_user())
        & check(b"ARCH_GET_GS into an unwritable address is EFAULT", check_get_bad_pointer())
        & check(b"threads keep their own bases and start with their creator's", check_threads())
        & check(b"application processors execute %gs and %fs accesses without BSP fallback", check_ap_handoff())
        & check(b"a fork inherits the base and a change in the child stays there", check_fork())
        & check(b"exec clears the base", check_exec_clears())
        & check(b"a SIGINT handler in a fork child sees the base, and it is unchanged after sigreturn", check_signal());
    if passed {
        say(b"HATOS K15 GS base: PASS\n");
        // SAFETY: Ends the fixture.
        unsafe { _exit(0) }
    }
    say(b"HATOS K15 GS base: FAIL\n");
    // SAFETY: Ends the fixture.
    unsafe { _exit(1) }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K15 GS base: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
