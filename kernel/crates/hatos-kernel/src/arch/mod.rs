//! `AArch64` architecture primitives and bare-metal CPU helpers.
#![expect(
    unsafe_code,
    reason = "AArch64 system register reads, barriers, and IRQ masks require inline assembly"
)]

pub mod boot;
pub mod cache;
pub mod context;
pub mod exceptions;
pub mod pmap;
pub mod smp;
pub mod uaccess;

use core::arch::asm;

/// Read the current Exception Level (0, 1, 2, or 3).
#[must_use]
pub fn current_el() -> u64 {
    let val: u64;
    // SAFETY: Reading `CurrentEL` has no side effects in EL1+.
    unsafe {
        asm!("mrs {0}, CurrentEL", out(reg) val, options(nomem, nostack, preserves_flags));
    }
    (val >> 2) & 0x3
}

/// Read the physical core ID (`MPIDR_EL1 & 0xff`).
#[must_use]
pub fn cpu_id() -> usize {
    let val: u64;
    // SAFETY: Reading `MPIDR_EL1` has no side effects.
    unsafe {
        asm!("mrs {0}, mpidr_el1", out(reg) val, options(nomem, nostack, preserves_flags));
    }
    usize::try_from(val & 0xff).unwrap_or(0)
}

/// Read the ARM Generic Timer frequency (`CNTFRQ_EL0`) in Hz.
#[must_use]
pub fn cntfrq_el0() -> u64 {
    let val: u64;
    // SAFETY: Reading `CNTFRQ_EL0` has no side effects.
    unsafe {
        asm!("mrs {0}, cntfrq_el0", out(reg) val, options(nomem, nostack, preserves_flags));
    }
    val
}

/// Read the ARM Generic Timer physical counter (`CNTPCT_EL0`).
#[must_use]
pub fn cntpct_el0() -> u64 {
    let val: u64;
    // SAFETY: Reading `CNTPCT_EL0` has no side effects.
    unsafe {
        asm!("mrs {0}, cntpct_el0", out(reg) val, options(nomem, nostack, preserves_flags));
    }
    val
}

/// Full system data synchronization barrier (`dsb sy`).
#[inline]
pub fn dsb_sy() {
    // SAFETY: `dsb sy` is a pure memory ordering barrier.
    unsafe {
        asm!("dsb sy", options(nostack, preserves_flags));
    }
}

/// Enable local CPU IRQs (`daifclr #2`).
#[inline]
pub fn irq_enable() {
    // SAFETY: Unmasking IRQs in EL1 after installing `VBAR_EL1` and IRQ handlers.
    unsafe {
        asm!("msr daifclr, #2", options(nomem, nostack, preserves_flags));
    }
}

/// Save current `DAIF` interrupt mask bits and mask IRQs (`daifset #2`).
#[inline]
#[must_use]
pub fn irq_save_disable() -> u64 {
    let daif: u64;
    // SAFETY: Reading DAIF and masking IRQs in EL1 is architecturally defined.
    unsafe {
        asm!(
            "mrs {0}, daif",
            "msr daifset, #2",
            out(reg) daif,
            options(nomem, nostack, preserves_flags),
        );
    }
    daif
}

/// Restore previously saved `DAIF` interrupt mask bits.
#[inline]
pub fn irq_restore(daif: u64) {
    // SAFETY: Writing previously captured DAIF bits restores prior interrupt state.
    unsafe {
        asm!("msr daif, {0}", in(reg) daif, options(nomem, nostack, preserves_flags));
    }
}

/// Wait for an event or interrupt (`wfe`).
#[inline]
pub fn wfe() {
    // SAFETY: `wfe` is a benign low-power wait hint.
    unsafe {
        asm!("wfe", options(nomem, nostack, preserves_flags));
    }
}

/// Wait for an interrupt (`wfi`).
#[inline]
pub fn wfi() {
    // SAFETY: `wfi` is a benign low-power idle hint.
    unsafe {
        asm!("wfi", options(nomem, nostack, preserves_flags));
    }
}

/// Halt the calling CPU core indefinitely with IRQs masked.
pub fn halt_forever() -> ! {
    let _ = irq_save_disable();
    loop {
        wfe();
    }
}
