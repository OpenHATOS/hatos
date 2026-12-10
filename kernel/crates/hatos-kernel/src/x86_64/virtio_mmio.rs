//! Supervisor-only MMIO aperture for modern `VirtIO` PCI devices.
#![expect(
    unsafe_code,
    reason = "supervisor page tables for PCI register mappings"
)]

use core::{mem::size_of, ptr::addr_of_mut};

use super::pci::Region;

const PAGE_SIZE: u64 = 4096;
const APERTURE_DIRECTORY: usize = 510;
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
        || tables.addr() + size_of::<Tables>() > super::user::USER_BASE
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
