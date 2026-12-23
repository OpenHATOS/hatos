//! `AArch64` EL1 exception vector table, trap frame layout, and `uaccess` fault fixups.
#![expect(
    unsafe_code,
    reason = "Exception vector table setup and VBAR_EL1 configuration require inline assembly"
)]

use crate::{arch, drivers, kprintln, sched, syscall};
use core::arch::{asm, global_asm};

/// Exception Class for `SVC` instruction executed in `AArch64` EL0.
const EC_SVC64: u64 = 0x15;
/// Exception Class for Data Abort from lower EL (EL0).
const EC_DATA_ABORT_LOWER: u64 = 0x24;
/// Exception Class for Data Abort from same EL (EL1 `uaccess` writing to `CoW` user page).
const EC_DATA_ABORT_SAME: u64 = 0x25;

const EC_INSN_ABORT_LOWER: u64 = 0x20;

fn retry_user_abort(frame: &TrapFrame, execute: bool) -> Result<bool, i64> {
    let esr = frame.esr_el1;
    if !kernel_core::pmap::retryable_abort(esr & 0x3f, frame.far_el1, arch::uaccess::USER_VA_LIMIT)
    {
        return Ok(false);
    }
    sched::handle_user_fault(
        frame.far_el1,
        !execute && esr & (1 << 6) != 0,
        execute,
        frame.sp_el0,
    )
}

/// Saved CPU register context pushed onto the kernel stack on every exception or IRQ.
///
/// Layout MUST match the `stp`/`ldp` offsets in `exceptions.rs` assembly (288 bytes total).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TrapFrame {
    pub regs: [u64; 31],
    pub sp_el0: u64,
    pub elr_el1: u64,
    pub spsr_el1: u64,
    pub esr_el1: u64,
    pub far_el1: u64,
}

/// Entry in `.ex_table` mapping a faulting `uaccess` instruction address to its recovery label.
#[repr(C)]
struct FixupEntry {
    fault_pc: usize,
    fixup_pc: usize,
}

unsafe extern "C" {
    static __exception_vectors: u8;
    static __ex_table_start: FixupEntry;
    static __ex_table_end: FixupEntry;
}

/// Install the kernel exception vector table (`VBAR_EL1`) on the calling CPU core.
pub fn init() {
    let vbar = (&raw const __exception_vectors) as usize;
    // SAFETY: `__exception_vectors` is 2 KiB-aligned and lives permanently in `.text`.
    unsafe {
        asm!(
            "msr vbar_el1, {0}",
            "isb",
            in(reg) vbar,
            options(nostack, preserves_flags),
        );
    }
}

fn lookup_fixup(pc: usize) -> Option<usize> {
    let start = &raw const __ex_table_start;
    let end = &raw const __ex_table_end;
    let count = (end as usize).saturating_sub(start as usize) / core::mem::size_of::<FixupEntry>();
    for idx in 0..count {
        // SAFETY: `[__ex_table_start, __ex_table_end)` is a static linker-generated table of `FixupEntry`.
        let entry = unsafe { &*start.add(idx) };
        if entry.fault_pc == pc {
            return Some(entry.fixup_pc);
        }
    }
    None
}

#[unsafe(no_mangle)]
extern "C" fn handle_el1_sync(frame: &mut TrapFrame) {
    let ec = (frame.esr_el1 >> 26) & 0x3f;
    if ec == EC_DATA_ABORT_SAME && retry_user_abort(frame, false) == Ok(true) {
        return;
    }
    let pc = usize::try_from(frame.elr_el1).unwrap_or(0);
    if let Some(fixup) = lookup_fixup(pc) {
        frame.elr_el1 = fixup as u64;
        return;
    }
    kprintln!(
        "FATAL EL1 SYNC cpu={} ec={:#x} esr={:#x} far={:#x} elr={:#x}",
        arch::cpu_id(),
        ec,
        frame.esr_el1,
        frame.far_el1,
        frame.elr_el1
    );
    arch::halt_forever()
}

#[unsafe(no_mangle)]
extern "C" fn handle_el1_irq(_frame: &mut TrapFrame) {
    let _ = drivers::irq::dispatch();
}

#[unsafe(no_mangle)]
extern "C" fn handle_el0_sync(frame: &mut TrapFrame) {
    let ec = (frame.esr_el1 >> 26) & 0x3f;
    if ec == EC_SVC64 {
        // Keep peripheral IRQs (e.g. PL011 UART RX) serviced during slow syscalls
        // such as serial console writes or `execve` ELF loading; `RESTORE_TRAP_FRAME`
        // masks IRQs before restoring `ELR_EL1`/`SPSR_EL1`.
        sched::account_user_time();
        arch::irq_enable();
        syscall::dispatch(frame);
        sched::account_sys_time();
        sched::deliver_pending_signals(frame);
        let _ = arch::irq_save_disable();
        return;
    }
    if matches!(ec, EC_DATA_ABORT_LOWER | EC_INSN_ABORT_LOWER) {
        match retry_user_abort(frame, ec == EC_INSN_ABORT_LOWER) {
            Ok(true) => return,
            Err(error) => {
                if error == -kernel_core::abi::errno::ENOMEM {
                    kprintln!(
                        "HATOS-kernel: user page fault failed (pid {}, errno {})",
                        sched::current_pid(),
                        -error
                    );
                    sched::exit_group(9);
                }
                // Past-EOF file-mapping faults and backing I/O errors deliver synchronous SIGBUS,
                // consulting any registered unblocked handler before falling back to exit_group(7).
                sched::deliver_sync_sigbus(frame, frame.far_el1);
                return;
            }
            Ok(false) => (),
        }
    }
    kprintln!(
        "EL0 FAULT pid={} cpu={} ec={:#x} esr={:#x} far={:#x} elr={:#x} sp_el0={:#x}",
        sched::current_pid(),
        arch::cpu_id(),
        ec,
        frame.esr_el1,
        frame.far_el1,
        frame.elr_el1,
        frame.sp_el0
    );
    sched::exit_group(11) // SIGSEGV
}

#[unsafe(no_mangle)]
extern "C" fn handle_el0_irq(frame: &mut TrapFrame) {
    let timer_fired = drivers::irq::dispatch();
    if timer_fired {
        sched::on_timer_tick();
    }
    sched::deliver_pending_signals(frame);
}

#[unsafe(no_mangle)]
extern "C" fn handle_unexpected(frame: &mut TrapFrame) {
    kprintln!(
        "UNEXPECTED EXCEPTION cpu={} esr={:#x} far={:#x} elr={:#x}",
        arch::cpu_id(),
        frame.esr_el1,
        frame.far_el1,
        frame.elr_el1
    );
    arch::halt_forever()
}

global_asm!(
    r#"
    .macro SAVE_TRAP_FRAME
        sub     sp, sp, #288
        stp     x0,  x1,  [sp, #(0 * 8)]
        stp     x2,  x3,  [sp, #(2 * 8)]
        stp     x4,  x5,  [sp, #(4 * 8)]
        stp     x6,  x7,  [sp, #(6 * 8)]
        stp     x8,  x9,  [sp, #(8 * 8)]
        stp     x10, x11, [sp, #(10 * 8)]
        stp     x12, x13, [sp, #(12 * 8)]
        stp     x14, x15, [sp, #(14 * 8)]
        stp     x16, x17, [sp, #(16 * 8)]
        stp     x18, x19, [sp, #(18 * 8)]
        stp     x20, x21, [sp, #(20 * 8)]
        stp     x22, x23, [sp, #(22 * 8)]
        stp     x24, x25, [sp, #(24 * 8)]
        stp     x26, x27, [sp, #(26 * 8)]
        stp     x28, x29, [sp, #(28 * 8)]
        mrs     x10, sp_el0
        stp     x30, x10, [sp, #(30 * 8)]
        mrs     x11, elr_el1
        mrs     x12, spsr_el1
        stp     x11, x12, [sp, #(32 * 8)]
        mrs     x13, esr_el1
        mrs     x14, far_el1
        stp     x13, x14, [sp, #(34 * 8)]
    .endm

    .macro RESTORE_TRAP_FRAME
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
    .endm

    .macro VECTOR_ENTRY target
        .balign 128
        b       \target
    .endm

    .section .text
    .balign 2048
    .global __exception_vectors
__exception_vectors:
    /* Current EL with SP0 */
    VECTOR_ENTRY .Lvec_unexpected
    VECTOR_ENTRY .Lvec_unexpected
    VECTOR_ENTRY .Lvec_unexpected
    VECTOR_ENTRY .Lvec_unexpected

    /* Current EL with SPx (EL1h) */
    VECTOR_ENTRY .Lvec_el1_sync
    VECTOR_ENTRY .Lvec_el1_irq
    VECTOR_ENTRY .Lvec_unexpected
    VECTOR_ENTRY .Lvec_unexpected

    /* Lower EL using AArch64 (EL0_64) */
    VECTOR_ENTRY .Lvec_el0_sync
    VECTOR_ENTRY .Lvec_el0_irq
    VECTOR_ENTRY .Lvec_unexpected
    VECTOR_ENTRY .Lvec_unexpected

    /* Lower EL using AArch32 (unused) */
    VECTOR_ENTRY .Lvec_unexpected
    VECTOR_ENTRY .Lvec_unexpected
    VECTOR_ENTRY .Lvec_unexpected
    VECTOR_ENTRY .Lvec_unexpected

.Lvec_el1_sync:
    SAVE_TRAP_FRAME
    mov     x0, sp
    bl      handle_el1_sync
    RESTORE_TRAP_FRAME

.Lvec_el1_irq:
    SAVE_TRAP_FRAME
    mov     x0, sp
    bl      handle_el1_irq
    RESTORE_TRAP_FRAME

.Lvec_el0_sync:
    SAVE_TRAP_FRAME
    mov     x0, sp
    bl      handle_el0_sync
    RESTORE_TRAP_FRAME

.Lvec_el0_irq:
    SAVE_TRAP_FRAME
    mov     x0, sp
    bl      handle_el0_irq
    RESTORE_TRAP_FRAME

.Lvec_unexpected:
    SAVE_TRAP_FRAME
    mov     x0, sp
    bl      handle_unexpected
    RESTORE_TRAP_FRAME
"#
);
