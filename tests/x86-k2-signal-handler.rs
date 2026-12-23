//! Static musl /init for the x86-64 UEFI smoke of contract K2
//! (specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `scripts/smoke-x86-rust-uefi.py` runs this with `HATOS_X86_SMOKE_CONTRACT=k2`. Each child
//! installs a handler with the raw Linux x86-64 `rt_sigaction` layout and takes one fault:
//!
//! - SIGSEGV with `SA_SIGINFO | SA_ONSTACK`: `si_addr` and `si_code` are checked, the handler
//!   runs on the alternate stack, and it sets `uc_mcontext.gregs[REG_RIP]` to resume elsewhere.
//! - SIGSEGV with `SA_NODEFER`: a second fault inside the handler is delivered.
//! - SIGSEGV without `SA_NODEFER`: the same second fault ends the process, because the signal
//!   is blocked while its handler runs.
//! - SIGSEGV with `SA_RESETHAND`: the handler returns, the faulting instruction runs again, and
//!   the second fault ends the process because the disposition was reset.
//! - SIGILL, SIGFPE and SIGTRAP: `si_code` is checked (ILL_ILLOPN, FPE_INTDIV and SI_KERNEL),
//!   and `si_addr` is the faulting instruction for SIGILL and SIGFPE.
//!
//! The parent also checks that `rt_sigaction` refuses SIGKILL and SIGSTOP with EINVAL.
#![no_std]
#![no_main]

use core::{
    arch::{asm, naked_asm},
    ffi::{c_char, c_int, c_long, c_void},
    panic::PanicInfo,
    ptr,
    sync::atomic::{AtomicUsize, Ordering},
};

#[link(name = "c")]
unsafe extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn fork() -> c_int;
    fn write(fd: c_int, data: *const u8, length: usize) -> isize;
    fn _exit(status: c_int) -> !;
    fn __errno_location() -> *mut c_int;
}

fn errno() -> c_int {
    // SAFETY: musl returns a pointer to this thread's errno, which is always valid.
    unsafe { *__errno_location() }
}

const RT_SIGACTION: c_long = 13;
const RT_SIGPROCMASK: c_long = 14;
const WAIT4: c_long = 61;
const SIGALTSTACK: c_long = 131;
const EINVAL: c_long = 22;
const SIG_SETMASK: c_long = 2;
const SIGILL: usize = 4;
const SIGTRAP: usize = 5;
const SIGFPE: usize = 8;
const SIGSEGV: usize = 11;
const SIGKILL: c_long = 9;
const SIGSTOP: c_long = 19;

const SA_SIGINFO: u64 = 0x4;
const SA_ONSTACK: u64 = 0x0800_0000;
const SA_RESTORER: u64 = 0x0400_0000;
const SA_NODEFER: u64 = 0x4000_0000;
const SA_RESETHAND: u64 = 0x8000_0000;

const SEGV_MAPERR: i32 = 1;
const ILL_ILLOPN: i32 = 2;
const FPE_INTDIV: i32 = 1;
const SI_KERNEL: i32 = 0x80;

/// REG_RIP in the Linux `gregs` order (`arch/x86/include/uapi/asm/sigcontext.h`).
const REG_RIP: usize = 16;
const ALT_STACK_SIZE: usize = 16 * 1024;

/// The kernel's `struct sigaction` for x86-64: handler, flags, restorer and a one-word mask.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code, reason = "fields are read by the kernel through a pointer")]
struct SigAction {
    handler: usize,
    flags: u64,
    restorer: usize,
    mask: u64,
}

/// `stack_t`.
#[repr(C)]
#[allow(dead_code, reason = "fields are read by the kernel through a pointer")]
struct StackT {
    sp: *mut c_void,
    flags: c_int,
    size: usize,
}

/// The first 16 bytes of `siginfo_t`, plus `_sigfault._addr` at offset 16.
#[repr(C)]
#[allow(dead_code, reason = "fields are read by the kernel through a pointer")]
struct SigInfo {
    signo: c_int,
    errno: c_int,
    code: c_int,
    padding: c_int,
    addr: usize,
    rest: [u8; 104],
}

/// `ucontext_t` with `uc_mcontext.gregs` at offset 40.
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

/// Calls the handler's checks on entry: how many times it ran and where its frame sits.
static CALLS: AtomicUsize = AtomicUsize::new(0);
/// The alternate stack's bounds, so the handler can check where it runs.
static ALT_LOW: AtomicUsize = AtomicUsize::new(0);
static ALT_HIGH: AtomicUsize = AtomicUsize::new(0);

/// Saved non-local jump buffer for testing `siglongjmp` across > 64 distinct signal frames (#46).
#[repr(C)]
struct JmpBuf {
    rbx: u64,
    rbp: u64,
    r12: u64,
    r13: u64,
    r14: u64,
    r15: u64,
    rsp: u64,
    rip: u64,
}

static mut LONGJMP_BUF: JmpBuf = JmpBuf {
    rbx: 0,
    rbp: 0,
    r12: 0,
    r13: 0,
    r14: 0,
    r15: 0,
    rsp: 0,
    rip: 0,
};
static LAST_LONGJMP_FRAME: AtomicUsize = AtomicUsize::new(usize::MAX);
static DISTINCT_LONGJMP_FRAMES: AtomicUsize = AtomicUsize::new(0);

#[unsafe(naked)]
unsafe extern "C" fn save_jmp(_buf: *mut JmpBuf) -> i32 {
    naked_asm!(
        "mov [rdi + 0], rbx",
        "mov [rdi + 8], rbp",
        "mov [rdi + 16], r12",
        "mov [rdi + 24], r13",
        "mov [rdi + 32], r14",
        "mov [rdi + 40], r15",
        "lea rax, [rsp + 8]",
        "mov [rdi + 48], rax",
        "mov rax, [rsp]",
        "mov [rdi + 56], rax",
        "xor eax, eax",
        "ret",
    )
}

#[unsafe(naked)]
unsafe extern "C" fn do_longjmp(_buf: *const JmpBuf, _val: i32) -> ! {
    naked_asm!(
        "mov rbx, [rdi + 0]",
        "mov rbp, [rdi + 8]",
        "mov r12, [rdi + 16]",
        "mov r13, [rdi + 24]",
        "mov r14, [rdi + 32]",
        "mov r15, [rdi + 40]",
        "mov rsp, [rdi + 48]",
        "mov eax, esi",
        "jmp qword ptr [rdi + 56]",
    )
}

fn say(message: &[u8]) {
    // SAFETY: The buffer is readable for its whole length, and fd 1 is the console.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

/// Restorer: `rt_sigreturn`. The kernel returns here through the handler's return address.
#[unsafe(naked)]
unsafe extern "C" fn restorer() {
    naked_asm!("mov eax, 15", "syscall")
}

/// Where a handler that redirects RIP resumes. Exits the child with success.
unsafe extern "C" fn resume_ok() -> ! {
    // SAFETY: Ends this child only.
    unsafe { _exit(0) }
}

/// Installs `handler` for `signal` with the given flags, through the raw kernel layout.
fn install(signal: usize, handler: unsafe extern "C" fn(c_int, *mut SigInfo, *mut UContext), flags: u64) -> c_long {
    let action = SigAction {
        handler: handler as usize,
        flags: flags | SA_SIGINFO | SA_RESTORER,
        restorer: restorer as *const () as usize,
        mask: 0,
    };
    // SAFETY: The action is a complete kernel sigaction for an 8-byte mask.
    unsafe { syscall(RT_SIGACTION, signal as c_long, &raw const action, ptr::null::<SigAction>(), 8 as c_long) }
}

/// Sets the alternate stack for the calling thread.
fn use_alternate_stack(base: *mut c_void) -> c_long {
    let stack = StackT {
        sp: base,
        flags: 0,
        size: ALT_STACK_SIZE,
    };
    ALT_LOW.store(base as usize, Ordering::Relaxed);
    ALT_HIGH.store(base as usize + ALT_STACK_SIZE, Ordering::Relaxed);
    // SAFETY: The stack record is complete and the buffer is writable for its size.
    unsafe { syscall(SIGALTSTACK, &raw const stack, ptr::null_mut::<StackT>()) }
}

fn on_alternate_stack() -> bool {
    let marker = 0_u8;
    let address = core::hint::black_box(&marker) as *const u8 as usize;
    address >= ALT_LOW.load(Ordering::Relaxed) && address < ALT_HIGH.load(Ordering::Relaxed)
}

/// SIGSEGV handler for the first child: checks the fault record, then resumes at `resume_ok`.
unsafe extern "C" fn segv_resume(signal: c_int, info: *mut SigInfo, context: *mut UContext) {
    // SAFETY: The kernel passes a complete siginfo_t and ucontext_t for this frame.
    let (info, context) = unsafe { (&*info, &mut *context) };
    let calls = CALLS.fetch_add(1, Ordering::Relaxed) + 1;
    let ok = signal == SIGSEGV as c_int
        && info.code == SEGV_MAPERR
        && info.addr == 0x10
        && calls == 1
        && on_alternate_stack();
    if !ok {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(3) }
    }
    context.gregs[REG_RIP] = resume_ok as *const () as usize as u64;
}

/// SIGSEGV handler for the nested-fault children. The first entry faults again inside the handler.
unsafe extern "C" fn segv_nested(signal: c_int, info: *mut SigInfo, context: *mut UContext) {
    // SAFETY: The kernel passes a complete siginfo_t and ucontext_t for this frame.
    let (info, context) = unsafe { (&*info, &mut *context) };
    let calls = CALLS.fetch_add(1, Ordering::Relaxed) + 1;
    if signal != SIGSEGV as c_int {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(3) }
    }
    if calls == 1 {
        if info.addr != 0x10 {
            // SAFETY: Ends this child with a distinct failure status.
            unsafe { _exit(4) }
        }
        // SAFETY: Deliberate second fault, while this handler runs. The kernel decides
        // whether the signal is delivered again (SA_NODEFER) or the process ends.
        unsafe { ptr::write_volatile(0x20 as *mut u8, 1) };
        // SAFETY: Ends this child with a distinct failure status, reached only if the
        // nested fault was not delivered and returned.
        unsafe { _exit(5) }
    }
    if info.addr != 0x20 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(6) }
    }
    context.gregs[REG_RIP] = resume_ok as *const () as usize as u64;
}

/// SIGSEGV handler for SA_RESETHAND: returns normally, so the faulting write runs again.
unsafe extern "C" fn segv_return(_: c_int, info: *mut SigInfo, _: *mut UContext) {
    // SAFETY: The kernel passes a complete siginfo_t for this frame.
    let info = unsafe { &*info };
    let calls = CALLS.fetch_add(1, Ordering::Relaxed) + 1;
    if calls != 1 || info.addr != 0x30 {
        // Reached again only if the disposition was not reset to the default.
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(7) }
    }
}

/// SIGILL handler: `ud2` gives ILL_ILLOPN with `si_addr` at the faulting instruction.
unsafe extern "C" fn ill_resume(_: c_int, info: *mut SigInfo, context: *mut UContext) {
    // SAFETY: The kernel passes a complete siginfo_t and ucontext_t for this frame.
    let (info, context) = unsafe { (&*info, &mut *context) };
    if info.code != ILL_ILLOPN || info.addr as u64 != context.gregs[REG_RIP] {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(8) }
    }
    context.gregs[REG_RIP] = resume_ok as *const () as usize as u64;
}

/// SIGFPE handler: integer divide gives FPE_INTDIV with `si_addr` at the faulting instruction.
unsafe extern "C" fn fpe_resume(_: c_int, info: *mut SigInfo, context: *mut UContext) {
    // SAFETY: The kernel passes a complete siginfo_t and ucontext_t for this frame.
    let (info, context) = unsafe { (&*info, &mut *context) };
    if info.code != FPE_INTDIV || info.addr as u64 != context.gregs[REG_RIP] {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(9) }
    }
    context.gregs[REG_RIP] = resume_ok as *const () as usize as u64;
}

/// SIGTRAP handler: `int3` gives SI_KERNEL. The trap resumes after the breakpoint.
unsafe extern "C" fn trap_resume(_: c_int, info: *mut SigInfo, context: *mut UContext) {
    // SAFETY: The kernel passes a complete siginfo_t and ucontext_t for this frame.
    let (info, context) = unsafe { (&*info, &mut *context) };
    if info.code != SI_KERNEL {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(10) }
    }
    context.gregs[REG_RIP] = resume_ok as *const () as usize as u64;
}

/// SIGSEGV handler that leaves via `siglongjmp` without calling `rt_sigreturn` (#46).
unsafe extern "C" fn segv_longjmp(signal: c_int, info: *mut SigInfo, context: *mut UContext) {
    // SAFETY: The kernel passes a complete siginfo_t and ucontext_t for this frame.
    let info = unsafe { &*info };
    if signal != SIGSEGV as c_int || info.code != SEGV_MAPERR || info.addr != 0x40 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(23) }
    }
    let frame_addr = context as usize;
    let prev = LAST_LONGJMP_FRAME.swap(frame_addr, Ordering::Relaxed);
    if frame_addr < prev {
        DISTINCT_LONGJMP_FRAMES.fetch_add(1, Ordering::Relaxed);
    }
    let empty_mask: u64 = 0;
    // SAFETY: Restores the unblocked signal mask before jumping out of the handler, as
    // `siglongjmp` does, without calling `rt_sigreturn`.
    let rc = unsafe {
        syscall(
            RT_SIGPROCMASK,
            SIG_SETMASK,
            &raw const empty_mask,
            ptr::null_mut::<u64>(),
            8 as c_long,
        )
    };
    if rc != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(24) }
    }
    // SAFETY: `LONGJMP_BUF` was initialized by `save_jmp` on an active outer stack frame.
    unsafe { do_longjmp(&raw const LONGJMP_BUF, 1) }
}

/// Final SIGSEGV handler used after 80 `siglongjmp` recoveries to confirm normal `rt_sigreturn`.
unsafe extern "C" fn segv_resume_direct(signal: c_int, info: *mut SigInfo, context: *mut UContext) {
    // SAFETY: The kernel passes a complete siginfo_t and ucontext_t for this frame.
    let (info, context) = unsafe { (&*info, &mut *context) };
    if signal != SIGSEGV as c_int || info.code != SEGV_MAPERR || info.addr != 0x50 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(25) }
    }
    context.gregs[REG_RIP] = resume_ok as *const () as usize as u64;
}

#[inline(never)]
fn recurse_and_fault(depth: usize) -> ! {
    let mut pad = [0_u8; 64];
    core::hint::black_box(&mut pad);
    if depth > 0 {
        recurse_and_fault(depth - 1);
    }
    // SAFETY: Deliberate write to an unmapped address; caught by `segv_longjmp`.
    unsafe { ptr::write_volatile(0x40 as *mut u8, 1) };
    // SAFETY: Unreachable unless the fault was not delivered.
    unsafe { _exit(26) }
}

/// Leaves 80 signal handlers at distinct stack addresses via `siglongjmp` (> 64) and then
/// confirms a final signal still returns cleanly through `rt_sigreturn` (#46).
fn child_siglongjmp_distinct_frames() -> ! {
    const ROUNDS: usize = 80;
    if install(SIGSEGV, segv_longjmp, 0) != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(27) }
    }
    for round in 0..ROUNDS {
        // SAFETY: Single-threaded child; `LONGJMP_BUF` is valid until this iteration finishes.
        if unsafe { save_jmp(&raw mut LONGJMP_BUF) } == 0 {
            recurse_and_fault(round);
        }
    }
    if DISTINCT_LONGJMP_FRAMES.load(Ordering::Relaxed) != ROUNDS {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(28) }
    }
    if install(SIGSEGV, segv_resume_direct, 0) != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(29) }
    }
    // SAFETY: Final fault that returns normally through `rt_sigreturn` to `resume_ok`.
    unsafe { ptr::write_volatile(0x50 as *mut u8, 1) };
    // SAFETY: Unreachable unless the final fault was not delivered.
    unsafe { _exit(30) }
}

fn child_bad_address() -> ! {
    let alternate = [0_u8; ALT_STACK_SIZE];
    let base = alternate.as_ptr() as *mut c_void;
    if use_alternate_stack(base) != 0 || install(SIGSEGV, segv_resume, SA_ONSTACK) != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(11) }
    }
    // SAFETY: Deliberate write to an unmapped address. The handler redirects RIP.
    unsafe { ptr::write_volatile(0x10 as *mut u8, 1) };
    // SAFETY: Reached only if the fault was not delivered.
    unsafe { _exit(12) }
}

fn child_nested(no_defer: bool) -> ! {
    let flags = if no_defer { 0 } else { SA_NODEFER };
    if install(SIGSEGV, segv_nested, flags) != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(13) }
    }
    // SAFETY: Deliberate write to an unmapped address. The handler faults again.
    unsafe { ptr::write_volatile(0x10 as *mut u8, 1) };
    // SAFETY: Reached only if neither fault was delivered.
    unsafe { _exit(14) }
}

fn child_resethand() -> ! {
    if install(SIGSEGV, segv_return, SA_RESETHAND) != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(15) }
    }
    // SAFETY: The first write is handled and returns. The second write is not handled,
    // because the disposition was reset, and the process ends by SIGSEGV.
    unsafe { ptr::write_volatile(0x30 as *mut u8, 1) };
    // SAFETY: Reached only if the second write did not end the process.
    unsafe { _exit(16) }
}

fn child_illegal() -> ! {
    if install(SIGILL, ill_resume, 0) != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(17) }
    }
    // SAFETY: Deliberately executes an invalid opcode. The handler redirects RIP.
    unsafe { asm!("ud2") };
    // SAFETY: Reached only if the fault was not delivered.
    unsafe { _exit(18) }
}

fn child_divide() -> ! {
    if install(SIGFPE, fpe_resume, 0) != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(19) }
    }
    // SAFETY: Deliberately divides by zero. The handler redirects RIP.
    unsafe { asm!("xor edx, edx", "mov eax, 1", "div ecx", in("ecx") 0_u32, out("eax") _, out("edx") _) };
    // SAFETY: Reached only if the fault was not delivered.
    unsafe { _exit(20) }
}

fn child_breakpoint() -> ! {
    if install(SIGTRAP, trap_resume, 0) != 0 {
        // SAFETY: Ends this child with a distinct failure status.
        unsafe { _exit(21) }
    }
    // SAFETY: Deliberate breakpoint. The handler redirects RIP.
    unsafe { asm!("int3") };
    // SAFETY: Reached only if the trap was not delivered.
    unsafe { _exit(22) }
}

#[derive(Clone, Copy)]
enum Expect {
    Exit,
    Signal(c_int),
}

/// Forks a child that runs `body`, and checks its wait status against `expect`.
fn child_status_is(body: fn() -> !, expect: Expect) -> bool {
    // SAFETY: The child calls only `body`, which never returns.
    let child = unsafe { fork() };
    if child == 0 {
        body();
    }
    if child < 0 {
        return false;
    }
    let mut status: c_int = -1;
    // SAFETY: wait4 receives a valid pid and writable status storage.
    let waited = unsafe { syscall(WAIT4, c_long::from(child), &raw mut status, 0 as c_long, 0 as c_long) };
    if waited != c_long::from(child) {
        return false;
    }
    match expect {
        Expect::Exit => status == 0,
        Expect::Signal(signal) => status & 0x7f == signal && status >> 8 == 0,
    }
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, _argv: *const *const c_char, _env: *const *const c_char) -> c_int {
    let mut action = SigAction {
        handler: 0,
        flags: 0,
        restorer: 0,
        mask: 0,
    };
    action.handler = segv_resume as *const () as usize;
    let mut passed = true;
    // SAFETY: Each call passes a complete kernel sigaction for an 8-byte mask.
    unsafe {
        // musl's syscall() returns -1 with errno set, as the K8 fixture reads it.
        passed &= syscall(RT_SIGACTION, SIGKILL, &raw const action, ptr::null::<SigAction>(), 8 as c_long) == -1
            && errno() == EINVAL as c_int;
        passed &= syscall(RT_SIGACTION, SIGSTOP, &raw const action, ptr::null::<SigAction>(), 8 as c_long) == -1
            && errno() == EINVAL as c_int;
    }
    passed &= child_status_is(child_bad_address, Expect::Exit);
    passed &= child_status_is(|| child_nested(false), Expect::Exit);
    passed &= child_status_is(|| child_nested(true), Expect::Signal(SIGSEGV as c_int));
    passed &= child_status_is(child_resethand, Expect::Signal(SIGSEGV as c_int));
    passed &= child_status_is(child_illegal, Expect::Exit);
    passed &= child_status_is(child_divide, Expect::Exit);
    passed &= child_status_is(child_breakpoint, Expect::Exit);
    passed &= child_status_is(child_siglongjmp_distinct_frames, Expect::Exit);
    if passed {
        say(b"HATOS K2 signal handler: PASS\n");
        0
    } else {
        say(b"HATOS K2 signal handler: FAIL\n");
        1
    }
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    say(b"HATOS K2 signal handler: panic\n");
    // SAFETY: Ends the whole fixture after a failed assertion.
    unsafe { _exit(2) }
}
