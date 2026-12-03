//! `AArch64` kernel-thread context switching with eager EL0 FP/NEON and `TPIDR_EL0` preservation.
#![expect(
    unsafe_code,
    reason = "Context switching directly saves and restores CPU registers, stack pointers, and NEON state"
)]

use core::arch::global_asm;

/// Saved callee-saved GPRs, kernel stack pointer, user TLS (`TPIDR_EL0`), and full NEON state.
///
/// Field offsets MUST match `switch_context` assembly below.
#[repr(C, align(16))]
#[derive(Debug, Clone)]
pub struct CpuContext {
    /// `x19` through `x29` (frame pointer) and `x30` (link register): offsets `0..96`.
    pub gprs: [u64; 12],
    /// Kernel stack pointer `sp`: offset `96`.
    pub sp: u64,
    /// User thread-local storage pointer `TPIDR_EL0`: offset `104`.
    pub tpidr_el0: u64,
    /// Floating-point control register `FPCR`: offset `112`.
    pub fpcr: u64,
    /// Floating-point status register `FPSR`: offset `120`.
    pub fpsr: u64,
    /// Full 32×128-bit NEON/FP registers `q0..q31`: offsets `128..640`.
    pub neon: [u128; 32],
}

impl Default for CpuContext {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuContext {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            gprs: [0; 12],
            sp: 0,
            tpidr_el0: 0,
            fpcr: 0,
            fpsr: 0,
            neon: [0; 32],
        }
    }
}

unsafe extern "C" {
    /// Switch execution from `old` context to `new` context.
    pub fn switch_context(old: *mut CpuContext, new: *const CpuContext);
    /// Initial trampoline for newly created / forked tasks returning to EL0 via `TrapFrame`.
    pub fn child_ret_from_fork();
}

global_asm!(
    r#"
    .section .text
    .arch_extension fp
    .global switch_context
    .type switch_context, %function
switch_context:
    /* Save callee-saved x19..x30, sp, tpidr_el0, fpcr, fpsr into *x0. */
    stp     x19, x20, [x0, #(0 * 8)]
    stp     x21, x22, [x0, #(2 * 8)]
    stp     x23, x24, [x0, #(4 * 8)]
    stp     x25, x26, [x0, #(6 * 8)]
    stp     x27, x28, [x0, #(8 * 8)]
    stp     x29, x30, [x0, #(10 * 8)]
    mov     x9, sp
    mrs     x10, tpidr_el0
    stp     x9, x10, [x0, #(12 * 8)]
    mrs     x11, fpcr
    mrs     x12, fpsr
    stp     x11, x12, [x0, #(14 * 8)]

    /* Eagerly save all 32 NEON registers q0..q31 into x0 + 128. */
    add     x9, x0, #128
    stp     q0,  q1,  [x9, #(0 * 16)]
    stp     q2,  q3,  [x9, #(2 * 16)]
    stp     q4,  q5,  [x9, #(4 * 16)]
    stp     q6,  q7,  [x9, #(6 * 16)]
    stp     q8,  q9,  [x9, #(8 * 16)]
    stp     q10, q11, [x9, #(10 * 16)]
    stp     q12, q13, [x9, #(12 * 16)]
    stp     q14, q15, [x9, #(14 * 16)]
    stp     q16, q17, [x9, #(16 * 16)]
    stp     q18, q19, [x9, #(18 * 16)]
    stp     q20, q21, [x9, #(20 * 16)]
    stp     q22, q23, [x9, #(22 * 16)]
    stp     q24, q25, [x9, #(24 * 16)]
    stp     q26, q27, [x9, #(26 * 16)]
    stp     q28, q29, [x9, #(28 * 16)]
    stp     q30, q31, [x9, #(30 * 16)]

    /* Restore NEON q0..q31, fpcr, fpsr, tpidr_el0, sp, x19..x30 from *x1. */
    add     x9, x1, #128
    ldp     q0,  q1,  [x9, #(0 * 16)]
    ldp     q2,  q3,  [x9, #(2 * 16)]
    ldp     q4,  q5,  [x9, #(4 * 16)]
    ldp     q6,  q7,  [x9, #(6 * 16)]
    ldp     q8,  q9,  [x9, #(8 * 16)]
    ldp     q10, q11, [x9, #(10 * 16)]
    ldp     q12, q13, [x9, #(12 * 16)]
    ldp     q14, q15, [x9, #(14 * 16)]
    ldp     q16, q17, [x9, #(16 * 16)]
    ldp     q18, q19, [x9, #(18 * 16)]
    ldp     q20, q21, [x9, #(20 * 16)]
    ldp     q22, q23, [x9, #(22 * 16)]
    ldp     q24, q25, [x9, #(24 * 16)]
    ldp     q26, q27, [x9, #(26 * 16)]
    ldp     q28, q29, [x9, #(28 * 16)]
    ldp     q30, q31, [x9, #(30 * 16)]

    ldp     x11, x12, [x1, #(14 * 8)]
    msr     fpcr, x11
    msr     fpsr, x12
    ldp     x9, x10, [x1, #(12 * 8)]
    mov     sp, x9
    msr     tpidr_el0, x10
    ldp     x19, x20, [x1, #(0 * 8)]
    ldp     x21, x22, [x1, #(2 * 8)]
    ldp     x23, x24, [x1, #(4 * 8)]
    ldp     x25, x26, [x1, #(6 * 8)]
    ldp     x27, x28, [x1, #(8 * 8)]
    ldp     x29, x30, [x1, #(10 * 8)]
    ret
    .arch_extension nofp

    /* Newly spawned or forked task entry: release scheduler lock, then eret via TrapFrame at sp. */
    .global child_ret_from_fork
    .type child_ret_from_fork, %function
child_ret_from_fork:
    bl      sched_after_switch
    msr     daifset, #2
    ldp     x11, x12, [sp, #(32 * 8)]
    msr     elr_el1, x11
    msr     spsr_el1, x12
    ldp     x30, x10, [sp, #(30 * 8)]
    msr     sp_el0, x10
    ldp     x0,  x1,  [sp, #(0 * 8)]
    ldp     x2,  x3,  [sp, #(2 * 8)]
    ldp     x4,  x5,  [sp, #(4 * 8)]
    ldp     x6,  x7,  [sp, #(6 * 8)]
    ldp     x8,  x9,  [sp, #(8 * 8)]
    ldp     x10, x11, [sp, #(10 * 8)]
    ldp     x12, x13, [sp, #(12 * 8)]
    ldp     x14, x15, [sp, #(14 * 8)]
    ldp     x16, x17, [sp, #(16 * 8)]
    ldp     x18, x19, [sp, #(18 * 8)]
    ldp     x20, x21, [sp, #(20 * 8)]
    ldp     x22, x23, [sp, #(22 * 8)]
    ldp     x24, x25, [sp, #(24 * 8)]
    ldp     x26, x27, [sp, #(26 * 8)]
    ldp     x28, x29, [sp, #(28 * 8)]
    add     sp, sp, #288
    eret
"#
);
