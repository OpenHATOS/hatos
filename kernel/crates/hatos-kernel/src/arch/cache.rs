//! `AArch64` cache maintenance helpers required on bare-metal Cortex-A53 silicon.
#![expect(
    unsafe_code,
    reason = "AArch64 cache maintenance instructions require inline assembly"
)]

use core::arch::asm;

/// Cortex-A53 cache line size in bytes (64 B for both D-cache and I-cache).
const CACHE_LINE_BYTES: usize = 64;

/// Clean the data cache to Point of Coherency (`dc cvac`) for `[addr, addr + len)`.
///
/// Required on real Raspberry Pi 3 B hardware after writing secondary-CPU spin-table
/// addresses or DMA/Mailbox buffers before issuing `sev` or notifying a peripheral.
#[allow(dead_code)]
pub fn clean_dcache_poc(addr: usize, len: usize) {
    let start = addr & !(CACHE_LINE_BYTES - 1);
    let end = addr.saturating_add(len);
    let mut current = start;
    while current < end {
        // SAFETY: `dc cvac` cleans the cache line containing `current` without modifying data.
        unsafe {
            asm!("dc cvac, {0}", in(reg) current, options(nostack, preserves_flags));
        }
        current = current.saturating_add(CACHE_LINE_BYTES);
    }
    // SAFETY: Data synchronization barrier ensures cache cleans complete before subsequent ops.
    unsafe {
        asm!("dsb sy", options(nostack, preserves_flags));
    }
}

/// Synchronize data and instruction caches (`dc cvau` + `ic ivau`) for `[addr, addr + len)`.
///
/// Required on real Cortex-A53 hardware after loading executable ELF segments into RAM
/// so instruction fetches observe newly written machine code.
#[allow(dead_code)]
pub fn sync_icache_range(addr: usize, len: usize) {
    let start = addr & !(CACHE_LINE_BYTES - 1);
    let end = addr.saturating_add(len);

    let mut current = start;
    while current < end {
        // SAFETY: `dc cvau` cleans D-cache to Point of Unification for `current`.
        unsafe {
            asm!("dc cvau, {0}", in(reg) current, options(nostack, preserves_flags));
        }
        current = current.saturating_add(CACHE_LINE_BYTES);
    }
    // SAFETY: Ensure D-cache cleans are visible to I-cache before invalidating.
    unsafe {
        asm!("dsb ish", options(nostack, preserves_flags));
    }

    current = start;
    while current < end {
        // SAFETY: `ic ivau` invalidates I-cache line for `current`.
        unsafe {
            asm!("ic ivau, {0}", in(reg) current, options(nostack, preserves_flags));
        }
        current = current.saturating_add(CACHE_LINE_BYTES);
    }
    // SAFETY: Complete I-cache invalidation and flush the instruction pipeline.
    unsafe {
        asm!("dsb ish", "isb", options(nostack, preserves_flags));
    }
}
