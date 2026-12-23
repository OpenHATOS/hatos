//! `AArch64` guest fixture for the Linux signal frame (#140):
//!
//! 1. A handler that overwrites every FP/NEON register leaves the interrupted thread's
//!    `v0..v31`, `FPCR` and `FPSR` unchanged.
//! 2. An `SA_SIGINFO` handler receives `siginfo_t` and `ucontext_t` with musl's `AArch64`
//!    layout, and its edits to `pc`, registers, `v5` and `uc_sigmask` take effect.
//! 3. A handler installed without `SA_RESTORER` returns through the kernel trampoline.
//! 4. `rt_sigreturn` accepts a well-formed hand-built frame and ends the process with
//!    `SIGSEGV` for each frame that differs from it in one forged field.
//! 5. A signal whose frame cannot be written below `sp` ends the process with `SIGSEGV`.

use core::arch::asm;
use std::{
    ffi::{c_int, c_long},
    sync::atomic::{AtomicU64, Ordering},
};

const SYS_KILL: u64 = 129;
const SYS_RT_SIGACTION: c_long = 134;
const SYS_RT_SIGPROCMASK: c_long = 135;
const SIG_BLOCK: c_long = 0;
const SIG_SETMASK: c_long = 2;
const SIGHUP: c_int = 1;
const SIGUSR1: c_int = 10;
const SIGSEGV: c_int = 11;
const SIGUSR2: c_int = 12;
const SA_SIGINFO: c_int = 4;
const SS_DISABLE: c_int = 2;
const FPSIMD_MAGIC: u32 = 0x4650_8001;
/// FPCR.RMode = toward plus infinity; FPSR.QC.
const FPCR_PATTERN: u64 = 1 << 22;
const FPSR_PATTERN: u64 = 1 << 27;
const EDITED_V5: u128 = 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210;

/// musl's `struct sigaction`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Sigaction {
    sa_handler: usize,
    sa_mask: [u64; 16],
    sa_flags: c_int,
    sa_restorer: usize,
}

/// musl's `AArch64` `siginfo_t`, up to the fields of a `kill` signal.
#[repr(C)]
struct SigInfo {
    si_signo: c_int,
    si_errno: c_int,
    si_code: c_int,
    pad: c_int,
    si_pid: c_int,
    si_uid: u32,
}

#[repr(C)]
struct StackT {
    ss_sp: u64,
    ss_flags: c_int,
    ss_size: u64,
}

#[repr(C, align(16))]
struct Fpsimd {
    magic: u32,
    size: u32,
    fpsr: u32,
    fpcr: u32,
    vregs: [u128; 32],
}

/// musl's `AArch64` `mcontext_t`; `__reserved` starts with the `fpsimd_context`.
#[repr(C, align(16))]
struct MContext {
    fault_address: u64,
    regs: [u64; 31],
    sp: u64,
    pc: u64,
    pstate: u64,
    fpsimd: Fpsimd,
}

/// musl's `AArch64` `ucontext_t`.
#[repr(C)]
struct UContext {
    uc_flags: u64,
    uc_link: u64,
    uc_stack: StackT,
    uc_sigmask: [u64; 16],
    uc_mcontext: MContext,
}

unsafe extern "C" {
    fn syscall(n: c_long, ...) -> c_long;
    fn sigaction(sig: c_int, act: *const Sigaction, oldact: *mut Sigaction) -> c_int;
    fn getpid() -> c_int;
    fn fork() -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn _exit(status: c_int) -> !;
}

static HANDLED: AtomicU64 = AtomicU64::new(0);
/// `pc`, `sp`, `x29` and `x30` of the interrupted `svc`, recorded by `check_context_edits`.
static EXPECT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Size of the kernel's `rt_sigframe`; the frame record sits just above it.
const FRAME_SIZE: u64 = 4688;

fn fail(message: &str) -> ! {
    println!("sigframe failure: {message}");
    println!("SIGFRAME TEST FAIL");
    // SAFETY: Terminates the fixture with a failure status.
    unsafe { _exit(1) }
}

fn check(ok: bool, what: &str) {
    if !ok {
        fail(what);
    }
}

fn pattern(register: usize) -> u128 {
    let bytes = u128::from_le_bytes(core::array::from_fn(|byte| {
        (register * 16 + byte) as u8 ^ 0x5a
    }));
    // The bytes repeat every 16 registers; the register number in the top half keeps all 32 apart.
    bytes ^ ((register as u128) << 64)
}

extern "C" fn clobber_fp_handler(_sig: c_int) {
    // SAFETY: Overwrites registers that are all declared as clobbered.
    unsafe {
        asm!(
            ".irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
            "movi v\\n\\().16b, #0xa5",
            ".endr",
            "msr fpcr, xzr",
            "msr fpsr, xzr",
            out("v0") _, out("v1") _, out("v2") _, out("v3") _, out("v4") _, out("v5") _,
            out("v6") _, out("v7") _, out("v8") _, out("v9") _, out("v10") _, out("v11") _,
            out("v12") _, out("v13") _, out("v14") _, out("v15") _, out("v16") _,
            out("v17") _, out("v18") _, out("v19") _, out("v20") _, out("v21") _,
            out("v22") _, out("v23") _, out("v24") _, out("v25") _, out("v26") _,
            out("v27") _, out("v28") _, out("v29") _, out("v30") _, out("v31") _,
            options(nostack),
        );
    }
    HANDLED.fetch_add(1, Ordering::SeqCst);
}

/// Load the pattern registers, signal ourselves from the same asm block, and read them back.
fn raise_with_fp_pattern(pid: c_int) -> ([u128; 32], u64, u64) {
    let input: [u128; 32] = core::array::from_fn(pattern);
    let mut output = [0_u128; 32];
    let (fpcr, fpsr): (u64, u64);
    // SAFETY: Loads and stores 512 bytes through valid arrays around `kill(self, SIGUSR1)`,
    // then restores the default `FPCR`/`FPSR`.
    unsafe {
        asm!(
            ".irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
            "ldr q\\n, [{input}, #(\\n * 16)]",
            ".endr",
            "msr fpcr, {set_fpcr}",
            "msr fpsr, {set_fpsr}",
            "svc #0",
            ".irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
            "str q\\n, [{output}, #(\\n * 16)]",
            ".endr",
            "mrs {fpcr}, fpcr",
            "mrs {fpsr}, fpsr",
            "msr fpcr, xzr",
            "msr fpsr, xzr",
            input = in(reg) input.as_ptr(),
            output = in(reg) output.as_mut_ptr(),
            set_fpcr = in(reg) FPCR_PATTERN,
            set_fpsr = in(reg) FPSR_PATTERN,
            fpcr = out(reg) fpcr,
            fpsr = out(reg) fpsr,
            in("x8") SYS_KILL,
            inlateout("x0") u64::from(pid.cast_unsigned()) => _,
            in("x1") u64::from(SIGUSR1.cast_unsigned()),
            out("v0") _, out("v1") _, out("v2") _, out("v3") _, out("v4") _, out("v5") _,
            out("v6") _, out("v7") _, out("v8") _, out("v9") _, out("v10") _, out("v11") _,
            out("v12") _, out("v13") _, out("v14") _, out("v15") _, out("v16") _,
            out("v17") _, out("v18") _, out("v19") _, out("v20") _, out("v21") _,
            out("v22") _, out("v23") _, out("v24") _, out("v25") _, out("v26") _,
            out("v27") _, out("v28") _, out("v29") _, out("v30") _, out("v31") _,
            options(nostack),
        );
    }
    (output, fpcr, fpsr)
}

extern "C" fn context_handler(sig: c_int, info: *const SigInfo, context: *mut UContext) {
    // SAFETY: The kernel passes pointers into the signal frame of this delivery.
    let (info, context) = unsafe { (&*info, &mut *context) };
    check(sig == SIGUSR1 && info.si_signo == SIGUSR1, "si_signo");
    check(info.si_errno == 0 && info.si_code == 0, "si_code is SI_USER");
    // SAFETY: `getpid` has no preconditions.
    check(info.si_pid == unsafe { getpid() } && info.si_uid == 0, "si_pid/si_uid");
    let info_va = core::ptr::from_ref(info) as u64;
    let context_va = core::ptr::from_ref(context) as u64;
    check(context_va == info_va + 128 && info_va % 16 == 0, "frame placement");
    check(context.uc_flags == 0 && context.uc_link == 0, "uc_flags/uc_link");
    check(
        context.uc_stack.ss_flags == SS_DISABLE
            && context.uc_stack.ss_sp == 0
            && context.uc_stack.ss_size == 0,
        "uc_stack",
    );
    check(context.uc_sigmask[0] == 1 << (SIGUSR2 - 1), "uc_sigmask");
    let machine = &mut context.uc_mcontext;
    check(machine.fault_address == 0, "fault_address");
    check(machine.regs[0] == 0, "x0 holds the kill result");
    check(machine.regs[1] == SIGUSR1 as u64, "x1");
    check(machine.regs[8] == SYS_KILL, "x8");
    check(machine.regs[20] == 0x2020 && machine.regs[21] == 0x2121, "x20/x21");
    let [pc, sp, x29, x30] = core::array::from_fn(|i| EXPECT[i].load(Ordering::SeqCst));
    check(machine.pc == pc, "pc");
    check(machine.sp == sp, "sp");
    check(info_va == ((sp - 16) & !15) - FRAME_SIZE, "frame below sp");
    // SAFETY: The kernel writes the `{ x29, x30 }` record just above the frame.
    let record = unsafe { *((info_va + FRAME_SIZE) as *const [u64; 2]) };
    check(record == [x29, x30], "frame record");
    check(machine.pstate & !0xf000_0000 == 0, "pstate is EL0t");
    check(
        machine.fpsimd.magic == FPSIMD_MAGIC && machine.fpsimd.size == 0x210,
        "fpsimd header",
    );
    check(machine.fpsimd.fpcr == FPCR_PATTERN as u32, "saved fpcr");
    check(machine.fpsimd.vregs[7] == pattern(7), "saved v7");

    machine.pc += 4;
    machine.regs[21] = 0x7777;
    machine.fpsimd.vregs[5] = EDITED_V5;
    context.uc_sigmask[0] |= 1 << (SIGHUP - 1);
    HANDLED.fetch_add(1, Ordering::SeqCst);
}

fn signal_mask(how: c_long, set: Option<u64>) -> u64 {
    let mut old = 0_u64;
    let set_ptr = set.as_ref().map_or(core::ptr::null(), core::ptr::from_ref);
    // SAFETY: Both pointers are null or valid 8-byte signal sets.
    let rc = unsafe { syscall(SYS_RT_SIGPROCMASK, how, set_ptr, &raw mut old, 8_usize) };
    check(rc == 0, "rt_sigprocmask");
    old
}

fn check_context_edits(pid: c_int) {
    signal_mask(SIG_BLOCK, Some(1 << (SIGUSR2 - 1)));
    let input: [u128; 32] = core::array::from_fn(pattern);
    let mut v5 = 0_u128;
    let (x21, x22): (u64, u64);
    // SAFETY: Signals ourselves with known registers; the handler skips one instruction.
    unsafe {
        asm!(
            "ldr q5, [{input}, #80]",
            "ldr q7, [{input}, #112]",
            "msr fpcr, {set_fpcr}",
            "adr {scratch}, 2f",
            "str {scratch}, [{expect}]",
            "mov {scratch}, sp",
            "str {scratch}, [{expect}, #8]",
            "stp x29, x30, [{expect}, #16]",
            "mov x22, #1",
            "svc #0",
            "2:",
            "mov x22, #2",
            "str q5, [{v5}]",
            "msr fpcr, xzr",
            input = in(reg) input.as_ptr(),
            v5 = in(reg) &raw mut v5,
            expect = in(reg) EXPECT.as_ptr(),
            set_fpcr = in(reg) FPCR_PATTERN,
            scratch = out(reg) _,
            in("x8") SYS_KILL,
            inlateout("x0") u64::from(pid.cast_unsigned()) => _,
            in("x1") u64::from(SIGUSR1.cast_unsigned()),
            inlateout("x20") 0x2020_u64 => _,
            inlateout("x21") 0x2121_u64 => x21,
            out("x22") x22,
            out("v5") _, out("v7") _,
            options(nostack),
        );
    }
    check(x22 == 1, "edited pc skips an instruction");
    check(x21 == 0x7777, "edited x21");
    check(v5 == EDITED_V5, "edited v5");
    let mask = signal_mask(SIG_SETMASK, Some(0));
    check(
        mask == (1 << (SIGUSR2 - 1)) | (1 << (SIGHUP - 1)),
        "edited uc_sigmask",
    );
}

extern "C" fn count_handler(_sig: c_int) {
    HANDLED.fetch_add(1, Ordering::SeqCst);
}

fn install(sig: c_int, handler: usize, flags: c_int) {
    let action = Sigaction {
        sa_handler: handler,
        sa_mask: [0; 16],
        sa_flags: flags,
        sa_restorer: 0,
    };
    // SAFETY: Installs a handler with the signature that `flags` selects.
    check(
        unsafe { sigaction(sig, &raw const action, core::ptr::null_mut()) } == 0,
        "sigaction",
    );
}

fn delivery_child() -> ! {
    // SAFETY: `getpid` has no preconditions.
    let pid = unsafe { getpid() };

    install(SIGUSR1, clobber_fp_handler as *const () as usize, 0);
    let (vregs, fpcr, fpsr) = raise_with_fp_pattern(pid);
    check(HANDLED.load(Ordering::SeqCst) == 1, "clobber handler ran");
    for (register, value) in vregs.iter().enumerate() {
        check(*value == pattern(register), &format!("v{register} restored"));
    }
    check(fpcr == FPCR_PATTERN, "fpcr restored");
    check(fpsr == FPSR_PATTERN, "fpsr restored");

    install(SIGUSR1, context_handler as *const () as usize, SA_SIGINFO);
    check_context_edits(pid);
    check(HANDLED.load(Ordering::SeqCst) == 2, "context handler ran");

    // A raw `rt_sigaction` without `SA_RESTORER`: the handler returns to the trampoline.
    let kernel_action: [u64; 4] = [count_handler as *const () as usize as u64, 0, 0, 0];
    // SAFETY: A complete Linux `AArch64` kernel `sigaction` and an 8-byte mask size.
    let rc = unsafe {
        syscall(
            SYS_RT_SIGACTION,
            c_long::from(SIGUSR2),
            kernel_action.as_ptr(),
            core::ptr::null_mut::<u64>(),
            8_usize,
        )
    };
    check(rc == 0, "raw rt_sigaction");
    // SAFETY: `kill(self, SIGUSR2)`, handled by `count_handler`.
    check(
        unsafe { syscall(SYS_KILL as c_long, pid, SIGUSR2) } == 0,
        "kill",
    );
    check(HANDLED.load(Ordering::SeqCst) == 3, "trampoline return");
    // SAFETY: Exits the child cleanly.
    unsafe { _exit(0) }
}

/// A `rt_sigframe` written by hand: indices are byte offsets divided by 8.
#[repr(C, align(16))]
struct Frame([u64; 600]);

const SP: usize = 70;
const PC: usize = 71;
const PSTATE: usize = 72;
const RECORD: usize = 74;
const TERMINATOR: usize = 140;

#[repr(C, align(16))]
struct ResumeStack([u8; 16384]);
static mut RESUME_STACK: ResumeStack = ResumeStack([0; 16384]);

extern "C" fn resumed() -> ! {
    // SAFETY: Exits the child that `rt_sigreturn` resumed here.
    unsafe { _exit(0) }
}

fn record(magic: u32, size: u32) -> u64 {
    u64::from(magic) | u64::from(size) << 32
}

fn valid_frame() -> Frame {
    let mut frame = Frame([0; 600]);
    frame.0[SP] = (&raw const RESUME_STACK) as u64 + 16384;
    frame.0[PC] = resumed as *const () as u64;
    frame.0[RECORD] = record(FPSIMD_MAGIC, 0x210);
    frame
}

/// Call `rt_sigreturn` with `sp` at `frame + skew`, in a child, and return its wait status.
fn sigreturn_status(frame: &Frame, skew: u64) -> c_int {
    // SAFETY: Forks a single-threaded child that only makes the system call.
    let pid = unsafe { fork() };
    check(pid >= 0, "fork");
    if pid == 0 {
        // SAFETY: Either resumes at the frame's `pc` or ends this child.
        unsafe {
            asm!(
                "mov sp, {sp}",
                "mov x8, #139",
                "svc #0",
                sp = in(reg) core::ptr::from_ref(frame) as u64 + skew,
                options(noreturn)
            );
        }
    }
    let mut status = 0;
    // SAFETY: Reaps the child we just forked.
    check(unsafe { waitpid(pid, &raw mut status, 0) } == pid, "waitpid");
    status
}

fn check_forged_frames() {
    check(sigreturn_status(&valid_frame(), 0) == 0, "valid frame resumes");

    let cases: [(&str, usize, u64); 11] = [
        ("EL1h pstate", PSTATE, 0x5),
        ("masked IRQ pstate", PSTATE, 1 << 7),
        ("kernel pc", PC, 0xffff_0000_0000_1000),
        ("misaligned pc", PC, resumed as *const () as u64 + 2),
        ("kernel sp", SP, 0xffff_0000_0000_1000),
        ("no fpsimd record", RECORD, 0),
        ("unknown record", RECORD, record(0x1234_5678, 0x210)),
        ("short fpsimd record", RECORD, record(FPSIMD_MAGIC, 0x200)),
        ("oversized record", RECORD, record(FPSIMD_MAGIC, 0xffff_fff0)),
        ("terminator with a size", TERMINATOR, record(0, 16)),
        ("second fpsimd record", TERMINATOR, record(FPSIMD_MAGIC, 0x210)),
    ];
    for (label, index, value) in cases {
        let mut frame = valid_frame();
        frame.0[index] = value;
        let status = sigreturn_status(&frame, 0);
        check(status & 0x7f == SIGSEGV, &format!("{label}: status {status:#x}"));
    }
    let status = sigreturn_status(&valid_frame(), 8);
    check(status & 0x7f == SIGSEGV, "misaligned frame sp");
}

/// Signal a child whose `sp` leaves no writable room for the frame; the kernel ends it.
fn check_bad_signal_stack(sp: u64) {
    // SAFETY: Forks a single-threaded child that only makes system calls.
    let child = unsafe { fork() };
    check(child >= 0, "fork");
    if child == 0 {
        install(SIGUSR1, count_handler as *const () as usize, 0);
        // SAFETY: `getpid` has no preconditions.
        let pid = unsafe { getpid() };
        // SAFETY: The child never returns: delivery ends it, and `brk` does if it does not.
        unsafe {
            asm!(
                "mov sp, {sp}",
                "svc #0",
                "brk #0",
                sp = in(reg) sp,
                in("x8") SYS_KILL,
                in("x0") u64::from(pid.cast_unsigned()),
                in("x1") u64::from(SIGUSR1.cast_unsigned()),
                options(noreturn)
            );
        }
    }
    let mut status = 0;
    // SAFETY: Reaps the child we just forked.
    check(unsafe { waitpid(child, &raw mut status, 0) } == child, "waitpid");
    check(
        status & 0x7f == SIGSEGV,
        &format!("bad signal stack {sp:#x}: status {status:#x}"),
    );
}

fn main() {
    println!("SIGFRAME TEST BEGIN");
    // `kill` does not deliver to PID 1.
    // SAFETY: Forks a child to run `delivery_child`.
    let pid = unsafe { fork() };
    check(pid >= 0, "fork");
    if pid == 0 {
        delivery_child();
    }
    let mut status = 0;
    // SAFETY: Reaps the child we just forked.
    let waited = unsafe { waitpid(pid, &raw mut status, 0) };
    check(
        waited == pid && status == 0,
        &format!("delivery child status {status:#x}"),
    );
    check_forged_frames();
    // Too low to hold a frame, then an address that is not mapped.
    check_bad_signal_stack(64);
    check_bad_signal_stack(0x10_0000);
    println!("SIGFRAME TEST PASS");
}
