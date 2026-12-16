//! Supervisor-only MMIO aperture for modern `VirtIO` PCI devices.
#![expect(
    unsafe_code,
    reason = "supervisor page tables for PCI register mappings"
)]

use core::{
    mem::size_of,
    ptr::{addr_of_mut, read_volatile, write_volatile},
};

use super::pci::Region;

const PAGE_SIZE: u64 = 4096;
const APERTURE_DIRECTORY: usize = 508;
const APERTURE: u64 = (APERTURE_DIRECTORY as u64) << 30;

#[repr(C, align(4096))]
struct Tables([u64; 1024]);

static mut TABLES: Tables = Tables([0; 1024]);

/// Map a single, aligned capability region into its reserved aperture slot.
///
/// The caller owns the boot tables and maps each slot at most once, before
/// CR3 switches to these tables.
pub(super) unsafe fn map_region(root: *mut u64, region: Region, slot: usize) -> Option<u64> {
    let offset = region.base % PAGE_SIZE;
    let physical = region.base - offset;
    let tables = addr_of_mut!(TABLES).cast::<u64>();
    if slot >= 512
        || offset + u64::from(region.length) > PAGE_SIZE
        || !offset.is_multiple_of(4)
        || physical >= 1 << 52
        || tables.addr() + size_of::<Tables>() > super::vm::IDENTITY_END
    {
        return None;
    }
    // SAFETY: The assigned slot fits inside the aligned page table. The
    // caller leaves the aperture directory unused by other mappings.
    unsafe {
        let pages = tables.add(512);
        pages.add(slot).write(physical | (1 << 63) | 0x1b);
        tables.write(pages as u64 | 3);
        root.add(512 + APERTURE_DIRECTORY).write(tables as u64 | 3);
    }
    Some(APERTURE + slot as u64 * PAGE_SIZE + offset)
}

pub(super) const QUEUE_SIZE: u16 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Descriptor {
    pub(super) address: u64,
    pub(super) length: u32,
    pub(super) flags: u16,
    pub(super) next: u16,
}

#[repr(C)]
pub(super) struct Available {
    pub(super) flags: u16,
    pub(super) index: u16,
    pub(super) entries: [u16; 2],
}

#[repr(C)]
pub(super) struct Used {
    pub(super) flags: u16,
    pub(super) index: u16,
    pub(super) entries: [[u32; 2]; 2],
}

pub(super) fn wait(mut ready: impl FnMut() -> bool) -> bool {
    let Ok(start) = super::clock::gettime(1) else {
        return false;
    };
    for _ in 0..32_000_000 {
        if ready() {
            return true;
        }
        if super::clock::gettime(1).is_ok_and(|now| now[0] > start[0] + 1) {
            break;
        }
        core::hint::spin_loop();
    }
    false
}

pub(super) unsafe fn configure<const N: usize>(
    common: u64,
    notify: u64,
    notify_length: u32,
    notify_multiplier: u32,
    queues: [(u16, [u64; 3]); N],
) -> Option<[u64; N]> {
    let base = common;
    let status = (base + 20) as *mut u8;
    let get16 = |offset| {
        // SAFETY: The common capability covers the aligned register.
        unsafe { read_volatile((base + offset) as *const u16) }
    };
    let put16 = |offset, value| {
        // SAFETY: The common capability covers the aligned writable register.
        unsafe { write_volatile((base + offset) as *mut u16, value) };
    };
    let put32 = |offset, value| {
        // SAFETY: The common capability covers the aligned writable register.
        unsafe { write_volatile((base + offset) as *mut u32, value) };
    };
    let dma_address = |offset, ptr: u64| {
        let [low, high] = [ptr & u64::from(u32::MAX), ptr >> 32];
        put32(offset, u32::try_from(low).unwrap_or(0));
        put32(offset + 4, u32::try_from(high).unwrap_or(0));
    };
    // SAFETY: Register pointers address mapped PCI memory. The queue is
    // identity-mapped RAM below 4 GiB, reserved exclusively for this device,
    // and not released while it is available for DMA.
    unsafe {
        write_volatile(status, 0);
        if !wait(|| read_volatile(status) == 0) {
            return None;
        }
        write_volatile(status, 3);
        put32(0, 1);
        if read_volatile((base + 4) as *const u32) & 1 == 0 {
            return None;
        }
        put32(8, 0);
        put32(12, 0);
        put32(8, 1);
        put32(12, 1);
        write_volatile(status, 11);
        if read_volatile(status) & 8 == 0 {
            return None;
        }
        let mut doorbells = [0; N];
        for ((index, rings), doorbell) in queues.into_iter().zip(&mut doorbells) {
            put16(22, index);
            if get16(24) < QUEUE_SIZE {
                return None;
            }
            let offset = u32::from(get16(30)).checked_mul(notify_multiplier)?;
            if !offset.is_multiple_of(2) || offset.checked_add(2)? > notify_length {
                return None;
            }
            put16(24, QUEUE_SIZE);
            for (offset, address) in [32, 40, 48].into_iter().zip(rings) {
                dma_address(offset, address);
            }
            put16(28, 1);
            *doorbell = notify + u64::from(offset);
        }
        write_volatile(status, 15);
        Some(doorbells)
    }
}
