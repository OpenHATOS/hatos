//! AArch64 guest fixture verifying stateless `rt_sigreturn` and `siglongjmp` (#46):
//!
//! 1. Leaves 80 signal handlers (> 64) at strictly distinct stack addresses via `siglongjmp`
//!    (unblocking the signal with `rt_sigprocmask` and jumping back without calling
//!    `rt_sigreturn`), proving abandoned signal frames do not exhaust any bounded record table.
//! 2. Delivers a subsequent signal (`SIGUSR2`) that returns normally through the `rt_sigreturn`
//!    trampoline, verifying normal `rt_sigreturn` and signal-mask restoration still succeed.
//! 3. Verifies forged `rt_sigreturn` calls (misaligned `SP`, privileged `SPSR_EL1`, and kernel
//!    `ELR_EL1`) are still rejected with `SIGSEGV`.

use core::arch::{asm, naked_asm};
use std::{
    ffi::{c_int, c_long},
    sync::atomic::{AtomicUsize, Ordering},
};

const SYS_RT_SIGPROCMASK: c_long = 135;
const SIG_SETMASK: c_long = 2;

const SIGUSR1: c_int = 10;
const SIGSEGV: c_int = 11;
const SIGUSR2: c_int = 12;

#[repr(C)]
#[derive(Clone, Copy)]
struct Sigaction {
    sa_handler: usize,
    sa_mask: [u64; 16],
    sa_flags: c_int,
    sa_restorer: usize,
}

#[repr(C, align(16))]
struct JmpBuf([u64; 22]);

#[repr(C, align(16))]
struct ForgedFrame([u64; 64]);

unsafe extern "C" {
    fn syscall(n: c_long, ...) -> c_long;
    fn sigaction(sig: c_int, act: *const Sigaction, oldact: *mut Sigaction) -> c_int;
    fn getpid() -> c_int;
    fn kill(pid: c_int, sig: c_int) -> c_int;
    fn fork() -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn _exit(status: c_int) -> !;
}

static mut LONGJMP_BUF: JmpBuf = JmpBuf([0; 22]);
static LAST_HANDLER_SP: AtomicUsize = AtomicUsize::new(usize::MAX);
static DISTINCT_FRAMES: AtomicUsize = AtomicUsize::new(0);
static USR2_COUNT: AtomicUsize = AtomicUsize::new(0);

#[unsafe(naked)]
unsafe extern "C" fn save_jmp(_buf: *mut JmpBuf) -> i32 {
    naked_asm!(
        "stp x19, x20, [x0, #0]",
        "stp x21, x22, [x0, #16]",
        "stp x23, x24, [x0, #32]",
        "stp x25, x26, [x0, #48]",
        "stp x27, x28, [x0, #64]",
        "stp x29, x30, [x0, #80]",
        "mov x1, sp",
        "str x1, [x0, #96]",
        "stp d8, d9, [x0, #104]",
        "stp d10, d11, [x0, #120]",
        "stp d12, d13, [x0, #136]",
        "stp d14, d15, [x0, #152]",
        "mov w0, #0",
        "ret",
    )
}

#[unsafe(naked)]
unsafe extern "C" fn do_longjmp(_buf: *const JmpBuf, _val: i32) -> ! {
    naked_asm!(
        "ldp x19, x20, [x0, #0]",
        "ldp x21, x22, [x0, #16]",
        "ldp x23, x24, [x0, #32]",
        "ldp x25, x26, [x0, #48]",
        "ldp x27, x28, [x0, #64]",
        "ldp x29, x30, [x0, #80]",
        "ldr x2, [x0, #96]",
        "mov sp, x2",
        "ldp d8, d9, [x0, #104]",
        "ldp d10, d11, [x0, #120]",
        "ldp d12, d13, [x0, #136]",
        "ldp d14, d15, [x0, #152]",
        "mov w0, w1",
        "ret",
    )
}

fn fail(message: &str) -> ! {
    println!("siglongjmp failure: {message}");
    println!("SIGLONGJMP TEST FAIL");
    // SAFETY: Terminates the fixture with a failure status.
    unsafe { _exit(1) }
}

extern "C" fn usr1_longjmp_handler(sig: c_int) {
    if sig != SIGUSR1 {
        // SAFETY: Terminates the fixture with a failure status.
        unsafe { _exit(2) }
    }
    let marker = 0_u8;
    let sp = core::hint::black_box(&marker) as *const u8 as usize;
    let prev = LAST_HANDLER_SP.swap(sp, Ordering::Relaxed);
    if sp < prev {
        DISTINCT_FRAMES.fetch_add(1, Ordering::Relaxed);
    }
    let empty_mask: u64 = 0;
    // SAFETY: Restores an empty signal mask before leaving the handler via `do_longjmp`
    // without calling `rt_sigreturn`.
    let rc = unsafe {
        syscall(
            SYS_RT_SIGPROCMASK,
            SIG_SETMASK,
            &raw const empty_mask,
            core::ptr::null_mut::<u64>(),
            8usize,
        )
    };
    if rc != 0 {
        // SAFETY: Terminates the fixture with a failure status.
        unsafe { _exit(3) }
    }
    // SAFETY: `LONGJMP_BUF` was initialized by `save_jmp` in the active parent frame.
    unsafe { do_longjmp(&raw const LONGJMP_BUF, 1) }
}

extern "C" fn usr2_return_handler(sig: c_int) {
    if sig == SIGUSR2 {
        USR2_COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

#[inline(never)]
fn recurse_and_raise(depth: usize, pid: c_int) {
    let mut pad = [0_u8; 64];
    core::hint::black_box(&mut pad);
    if depth > 0 {
        recurse_and_raise(depth - 1, pid);
        return;
    }
    // SAFETY: Sends SIGUSR1 to self; handled by `usr1_longjmp_handler`.
    let rc = unsafe { kill(pid, SIGUSR1) };
    if rc != 0 {
        fail("kill(self, SIGUSR1) failed");
    }
    fail("usr1_longjmp_handler returned instead of jumping out");
}

fn expect_segv_child(label: &str, body: fn() -> !) {
    // SAFETY: Forks a single-threaded child that only runs `body`.
    let pid = unsafe { fork() };
    if pid < 0 {
        fail(&format!("{label}: fork failed"));
    }
    if pid == 0 {
        body();
    }
    let mut status: c_int = 0;
    // SAFETY: Reaps the child we just forked.
    let waited = unsafe { waitpid(pid, &raw mut status, 0) };
    if waited != pid || (status & 0x7f) != SIGSEGV {
        fail(&format!(
            "{label}: expected SIGSEGV, got waited={waited} status={status:#x}"
        ));
    }
}

fn child_misaligned_sigreturn() -> ! {
    // SAFETY: Intentionally invokes `rt_sigreturn` (139) with a misaligned SP; kernel kills with SIGSEGV.
    unsafe {
        asm!(
            "mov x9, sp",
            "orr x9, x9, #8",
            "mov sp, x9",
            "mov x8, #139",
            "svc #0",
            options(noreturn)
        );
    }
}

fn invoke_forged_sigreturn(frame: &ForgedFrame) -> ! {
    let ptr = core::ptr::from_ref(frame) as u64;
    // SAFETY: Points SP at a 16-byte-aligned forged `UserSignalFrame` and invokes `rt_sigreturn`.
    unsafe {
        asm!(
            "mov sp, {ptr}",
            "mov x8, #139",
            "svc #0",
            ptr = in(reg) ptr,
            options(noreturn)
        );
    }
}

fn child_forged_el1_pstate() -> ! {
    let mut frame = ForgedFrame([0; 64]);
    // TrapFrame layout: regs[0..31], sp_el0 (31), elr_el1 (32), spsr_el1 (33).
    frame.0[31] = (&raw const frame) as usize as u64;
    frame.0[32] = (child_forged_el1_pstate as *const () as usize) as u64;
    frame.0[33] = 0x5; // EL1h — must be rejected with SIGSEGV.
    invoke_forged_sigreturn(&frame);
}

fn child_forged_kernel_elr() -> ! {
    let mut frame = ForgedFrame([0; 64]);
    frame.0[31] = (&raw const frame) as usize as u64;
    frame.0[32] = 0xffff_0000_0000_1000; // Kernel VA — must be rejected with SIGSEGV.
    frame.0[33] = 0; // Valid EL0t PSTATE.
    invoke_forged_sigreturn(&frame);
}

fn child_siglongjmp_and_sigreturn() -> ! {
    let usr1 = Sigaction {
        sa_handler: usr1_longjmp_handler as *const () as usize,
        sa_mask: [0; 16],
        sa_flags: 0,
        sa_restorer: 0,
    };
    let usr2 = Sigaction {
        sa_handler: usr2_return_handler as *const () as usize,
        sa_mask: [0; 16],
        sa_flags: 0,
        sa_restorer: 0,
    };
    // SAFETY: Installs valid handlers before raising signals.
    if unsafe { sigaction(SIGUSR1, &raw const usr1, core::ptr::null_mut()) } != 0 {
        fail("sigaction(SIGUSR1) failed");
    }
    // SAFETY: Installs valid handlers before raising signals.
    if unsafe { sigaction(SIGUSR2, &raw const usr2, core::ptr::null_mut()) } != 0 {
        fail("sigaction(SIGUSR2) failed");
    }

    // SAFETY: `getpid` has no preconditions.
    let pid = unsafe { getpid() };
    const ROUNDS: usize = 80;
    for round in 0..ROUNDS {
        // SAFETY: Single-threaded child; `LONGJMP_BUF` stays valid across the jump.
        if unsafe { save_jmp(&raw mut LONGJMP_BUF) } == 0 {
            recurse_and_raise(round, pid);
        }
    }
    let distinct = DISTINCT_FRAMES.load(Ordering::Relaxed);
    if distinct != ROUNDS {
        fail(&format!(
            "expected {ROUNDS} distinct abandoned signal frames, observed {distinct}"
        ));
    }

    // Deliver two normal SIGUSR2 signals returning through `rt_sigreturn` to verify the
    // signal mask and trampoline path still work cleanly after 80 abandoned frames.
    for expected in 1..=2 {
        // SAFETY: Sends SIGUSR2 to self; handled by `usr2_return_handler`.
        if unsafe { kill(pid, SIGUSR2) } != 0 {
            fail("kill(self, SIGUSR2) failed");
        }
        let got = USR2_COUNT.load(Ordering::Relaxed);
        if got != expected {
            fail(&format!("expected SIGUSR2 count {expected}, got {got}"));
        }
    }
    // SAFETY: Exits child cleanly with status 0.
    unsafe { _exit(0) }
}

fn main() {
    println!("SIGLONGJMP TEST BEGIN");
    // Run signal delivery in a non-PID-1 child (`kill` does not deliver to PID 1).
    // SAFETY: Forks a child to run `child_siglongjmp_and_sigreturn`.
    let pid = unsafe { fork() };
    if pid < 0 {
        fail("siglongjmp child fork failed");
    }
    if pid == 0 {
        child_siglongjmp_and_sigreturn();
    }
    let mut status: c_int = 0;
    // SAFETY: Reaps the child we just forked.
    let waited = unsafe { waitpid(pid, &raw mut status, 0) };
    if waited != pid || status != 0 {
        fail(&format!(
            "siglongjmp child failed: waited={waited} status={status:#x}"
        ));
    }

    // Verify forged or misaligned `rt_sigreturn` frames are still rejected with SIGSEGV.
    expect_segv_child("misaligned_sp", child_misaligned_sigreturn);
    expect_segv_child("forged_el1_pstate", child_forged_el1_pstate);
    expect_segv_child("forged_kernel_elr", child_forged_kernel_elr);

    println!("SIGLONGJMP TEST PASS");
}
