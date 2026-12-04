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

/// Clean and invalidate the data cache to Point of Coherency (`dc civac`) for `[addr, addr + len)`.
///
/// Required around non-coherent DMA transfers (`VideoCore` Mailbox and DWC2 USB DMA buffers)
/// on real Cortex-A53 silicon so the CPU observes peripheral writes in DRAM.
pub fn clean_invalidate_dcache_poc(addr: usize, len: usize) {
    let start = addr & !(CACHE_LINE_BYTES - 1);
    let end = addr.saturating_add(len);
    let mut current = start;
    while current < end {
        // SAFETY: `dc civac` flushes dirty data to DRAM and invalidates the cache line.
        unsafe {
            asm!("dc civac, {0}", in(reg) current, options(nostack, preserves_flags));
        }
        current = current.saturating_add(CACHE_LINE_BYTES);
    }
    // SAFETY: Full system barrier ensures DMA coherency before/after peripheral access.
    unsafe {
        asm!("dsb sy", options(nostack, preserves_flags));
    }
}

/// Clean the data cache to Point of Unification (`dc cvau`) for `[addr, addr + len)`.
///
/// Cortex-A53's L1 D-cache is PIPT, so cleaning via the kernel `PhysMap` alias is exact.
pub fn clean_dcache_pou(addr: usize, len: usize) {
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
    // SAFETY: Ensure D-cache cleans are visible to I-cache across the Inner Shareable domain.
    unsafe {
        asm!("dsb ish", options(nostack, preserves_flags));
    }
}

/// Invalidate all L1 instruction caches across the Inner Shareable domain (`ic ialluis`).
///
/// Required on real Cortex-A53 silicon because its 32 KiB 2-way L1 I-cache is VIPT
/// (4 virtual color aliases with 4 KiB pages): `ic ivau` on a `PhysMap` VA can miss
/// stale user-VA aliases on other cores after frame reuse (`execve` / `fork`).
pub fn invalidate_icache_all_is() {
    // SAFETY: Broadcast I-cache invalidation + completion barrier across all SMP cores.
    unsafe {
        asm!(
            "dsb ish",
            "ic ialluis",
            "dsb ish",
            "isb",
            options(nostack, preserves_flags),
        );
    }
}

/// Synchronize data and instruction caches (`dc cvau` + `ic ialluis`) for `[addr, addr + len)`.
#[allow(dead_code)]
pub fn sync_icache_range(addr: usize, len: usize) {
    clean_dcache_pou(addr, len);
    invalidate_icache_all_is();
}
