//! `AArch64` 3-level 4 KiB user page-table management (`TTBR0_EL1`, 39-bit VA).
#![expect(
    unsafe_code,
    reason = "Hardware page-table allocation, descriptor writes, and TTBR0_EL1 switches require unsafe operations"
)]

use crate::mm;
use bitflags::bitflags;
use core::arch::asm;
use kernel_core::frame::PAGE_SIZE;

const ENTRIES_PER_TABLE: usize = 512;
const ADDR_MASK: u64 = 0x0000_ffff_ffff_f000;

bitflags! {
    /// Page mapping permissions for EL0 user address spaces.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct MapFlags: u64 {
        const READ    = 1 << 0;
        const WRITE   = 1 << 1;
        const EXEC    = 1 << 2;
        const USER    = 1 << 3;
        const NOCACHE = 1 << 4;
    }
}

/// Owned 3-level `TTBR0_EL1` page-table root for a single user address space.
pub struct PageTable {
    root_pa: u64,
}

impl PageTable {
    /// Allocate a zeroed L1 root page table frame without invoking reclaim under a VM lock (#50).
    #[must_use]
    pub fn new() -> Option<Self> {
        let root_pa = mm::try_alloc_zeroed_frame()?;
        Some(Self { root_pa })
    }

    /// Physical address loaded into `TTBR0_EL1`.
    #[must_use]
    pub const fn root_pa(&self) -> u64 {
        self.root_pa
    }

    /// Map one 4 KiB user virtual page `va` to physical page `pa` with `flags`.
    pub fn map_page(&mut self, va: u64, pa: u64, flags: MapFlags) -> Option<()> {
        let l1_idx = usize::try_from((va >> 30) & 0x1ff).ok()?;
        let l2_idx = usize::try_from((va >> 21) & 0x1ff).ok()?;
        let l3_idx = usize::try_from((va >> 12) & 0x1ff).ok()?;

        let l1 = table_mut(self.root_pa);
        let new_l2 = (l1[l1_idx] & 0b11) != 0b11;
        let l2_pa = ensure_table(&mut l1[l1_idx])?;
        let l2 = table_mut(l2_pa);
        let Some(l3_pa) = ensure_table(&mut l2[l2_idx]) else {
            if new_l2 {
                l1[l1_idx] = 0;
                tlbi_all();
                mm::free_frame(l2_pa);
            }
            return None;
        };
        let l3 = table_mut(l3_pa);

        // Break-before-make for a valid leaf replacement, including COW frame changes.
        if l3[l3_idx] & 1 != 0 {
            l3[l3_idx] = 0;
            tlbi_all();
        }
        l3[l3_idx] = (pa & ADDR_MASK) | leaf_attrs(flags);
        tlbi_all();
        Some(())
    }

    /// Allocate the L2/L3 tables that would hold `va` without installing a leaf,
    /// so a later `map_page(va, ..)` cannot fail. Tables are left in place even
    /// when empty; the next leaf in that range reuses them.
    pub fn reserve_tables(&mut self, va: u64) -> Option<()> {
        let l1_idx = usize::try_from((va >> 30) & 0x1ff).ok()?;
        let l2_idx = usize::try_from((va >> 21) & 0x1ff).ok()?;
        let l1 = table_mut(self.root_pa);
        let new_l2 = (l1[l1_idx] & 0b11) != 0b11;
        let l2_pa = ensure_table(&mut l1[l1_idx])?;
        if ensure_table(&mut table_mut(l2_pa)[l2_idx]).is_none() {
            if new_l2 {
                l1[l1_idx] = 0;
                tlbi_all();
                mm::free_frame(l2_pa);
            }
            return None;
        }
        Some(())
    }

    /// Detach and free the L3 table holding `va` (and then its L2 table) when
    /// it has no valid entries, undoing `reserve_tables` after a failed
    /// preflight. Tables that still hold any leaf are left untouched.
    pub fn release_empty_tables(&mut self, va: u64) {
        let (Ok(l1_idx), Ok(l2_idx)) = (
            usize::try_from((va >> 30) & 0x1ff),
            usize::try_from((va >> 21) & 0x1ff),
        ) else {
            return;
        };
        let l1_entry = table_ref(self.root_pa)[l1_idx];
        if (l1_entry & 0b11) != 0b11 {
            return;
        }
        let l2_pa = l1_entry & ADDR_MASK;
        let l2 = table_mut(l2_pa);
        let mut freed_l3 = None;
        if (l2[l2_idx] & 0b11) == 0b11 {
            let l3_pa = l2[l2_idx] & ADDR_MASK;
            if kernel_core::pmap::table_is_empty(table_mut(l3_pa)) {
                l2[l2_idx] = 0;
                freed_l3 = Some(l3_pa);
            }
        }
        let l2_empty = kernel_core::pmap::table_is_empty(l2);
        if l2_empty {
            table_mut(self.root_pa)[l1_idx] = 0;
        }
        if freed_l3.is_none() && !l2_empty {
            return;
        }
        // Complete the shootdown before reusing any detached table frame.
        tlbi_all();
        if let Some(l3_pa) = freed_l3 {
            mm::free_frame(l3_pa);
        }
        if l2_empty {
            mm::free_frame(l2_pa);
        }
    }

    /// Update the permissions of an already-mapped 4 KiB page.
    pub fn update_flags(&mut self, va: u64, flags: MapFlags) -> Option<()> {
        let l1_idx = usize::try_from((va >> 30) & 0x1ff).ok()?;
        let l2_idx = usize::try_from((va >> 21) & 0x1ff).ok()?;
        let l3_idx = usize::try_from((va >> 12) & 0x1ff).ok()?;

        let l1_entry = table_ref(self.root_pa)[l1_idx];
        if (l1_entry & 0b11) != 0b11 {
            return None;
        }
        let l2_entry = table_ref(l1_entry & ADDR_MASK)[l2_idx];
        if (l2_entry & 0b11) != 0b11 {
            return None;
        }
        let l3 = table_mut(l2_entry & ADDR_MASK);
        if (l3[l3_idx] & 0b11) != 0b11 {
            return None;
        }
        let pa = l3[l3_idx] & ADDR_MASK;
        l3[l3_idx] = pa | leaf_attrs(flags);
        tlbi_all();
        Some(())
    }

    /// Check the effective EL0 write permission in the installed leaf descriptor.
    pub fn user_write_permitted(&self, va: u64) -> bool {
        self.user_access_permitted(va, true, false)
    }

    /// Check the installed leaf for the requested EL0 access.
    pub fn user_access_permitted(&self, va: u64, write: bool, execute: bool) -> bool {
        let l1 = table_ref(self.root_pa)[((va >> 30) & 0x1ff) as usize];
        if l1 & 3 != 3 {
            return false;
        }
        let l2 = table_ref(l1 & ADDR_MASK)[((va >> 21) & 0x1ff) as usize];
        if l2 & 3 != 3 {
            return false;
        }
        let leaf = table_ref(l2 & ADDR_MASK)[((va >> 12) & 0x1ff) as usize];
        kernel_core::pmap::leaf_permits_access(leaf, write, execute)
    }

    /// Invalidate a resident leaf and retain all table levels for restoration.
    pub fn suspend_page(&mut self, va: u64) -> Option<u64> {
        let l1_entry = table_ref(self.root_pa)[((va >> 30) & 0x1ff) as usize];
        if l1_entry & 3 != 3 {
            return None;
        }
        let l2_entry = table_ref(l1_entry & ADDR_MASK)[((va >> 21) & 0x1ff) as usize];
        if l2_entry & 3 != 3 {
            return None;
        }
        let leaf = &mut table_mut(l2_entry & ADDR_MASK)[((va >> 12) & 0x1ff) as usize];
        if *leaf & 3 != 3 {
            return None;
        }
        let pa = *leaf & ADDR_MASK;
        *leaf = 0;
        tlbi_all();
        Some(pa)
    }

    /// Unmap one 4 KiB user virtual page `va` and return its physical address if mapped.
    pub fn unmap_page(&mut self, va: u64) -> Option<u64> {
        let l1_idx = usize::try_from((va >> 30) & 0x1ff).ok()?;
        let l2_idx = usize::try_from((va >> 21) & 0x1ff).ok()?;
        let l3_idx = usize::try_from((va >> 12) & 0x1ff).ok()?;

        let l1_entry = table_ref(self.root_pa)[l1_idx];
        if (l1_entry & 0b11) != 0b11 {
            return None;
        }
        let l2_entry = table_ref(l1_entry & ADDR_MASK)[l2_idx];
        if (l2_entry & 0b11) != 0b11 {
            return None;
        }
        let l3 = table_mut(l2_entry & ADDR_MASK);
        if (l3[l3_idx] & 0b11) != 0b11 {
            return None;
        }
        let pa = l3[l3_idx] & ADDR_MASK;
        l3[l3_idx] = 0;
        let l3_empty = kernel_core::pmap::table_is_empty(l3);
        let l2_pa = l1_entry & ADDR_MASK;
        let l3_pa = l2_entry & ADDR_MASK;
        let mut l2_empty = false;
        if l3_empty {
            let l2 = table_mut(l2_pa);
            l2[l2_idx] = 0;
            l2_empty = kernel_core::pmap::table_is_empty(l2);
            if l2_empty {
                table_mut(self.root_pa)[l1_idx] = 0;
            }
        }
        // Complete the shootdown before reusing any detached table frame.
        tlbi_all();
        if l3_empty {
            mm::free_frame(l3_pa);
            if l2_empty {
                mm::free_frame(l2_pa);
            }
        }
        Some(pa)
    }

    /// Translate a mapped 4 KiB virtual address `va` to its physical frame address.
    #[allow(dead_code)]
    #[must_use]
    pub fn translate(&self, va: u64) -> Option<u64> {
        let l1_idx = usize::try_from((va >> 30) & 0x1ff).ok()?;
        let l2_idx = usize::try_from((va >> 21) & 0x1ff).ok()?;
        let l3_idx = usize::try_from((va >> 12) & 0x1ff).ok()?;

        let l1_entry = table_ref(self.root_pa)[l1_idx];
        if (l1_entry & 0b11) != 0b11 {
            return None;
        }
        let l2_entry = table_ref(l1_entry & ADDR_MASK)[l2_idx];
        if (l2_entry & 0b11) != 0b11 {
            return None;
        }
        let l3_entry = table_ref(l2_entry & ADDR_MASK)[l3_idx];
        if (l3_entry & 0b11) != 0b11 {
            return None;
        }
        Some((l3_entry & ADDR_MASK) | (va & 0xfff))
    }

    /// Activate this page table in `TTBR0_EL1` on the calling CPU core.
    pub fn activate(&self) {
        // SAFETY: `self.root_pa` is a valid 4 KiB-aligned L1 page table.
        unsafe {
            asm!(
                "dsb ishst",
                "msr ttbr0_el1, {0}",
                "isb",
                "tlbi vmalle1is",
                "dsb ish",
                "isb",
                in(reg) self.root_pa,
                options(nostack, preserves_flags),
            );
        }
    }
}

impl Drop for PageTable {
    fn drop(&mut self) {
        let l1 = table_ref(self.root_pa);
        for &l1_entry in l1 {
            if (l1_entry & 0b11) == 0b11 {
                let l2_pa = l1_entry & ADDR_MASK;
                let l2 = table_ref(l2_pa);
                for &l2_entry in l2 {
                    if (l2_entry & 0b11) == 0b11 {
                        mm::free_frame(l2_entry & ADDR_MASK);
                    }
                }
                mm::free_frame(l2_pa);
            }
        }
        mm::free_frame(self.root_pa);
    }
}

/// Clear `TTBR0_EL1` to point at an empty zero page or disable low identity mappings once in higher half.
pub fn clear_boot_identity_map(zero_root_pa: u64) {
    // SAFETY: `zero_root_pa` is a valid 4 KiB-aligned empty L1 table.
    unsafe {
        asm!(
            "dsb ishst",
            "msr ttbr0_el1, {0}",
            "isb",
            "tlbi vmalle1is",
            "dsb ish",
            "isb",
            in(reg) zero_root_pa,
            options(nostack, preserves_flags),
        );
    }
}

/// Broadcast inner-shareable TLB invalidation across all Cortex-A53 cores.
#[inline]
pub fn tlbi_all() {
    // SAFETY: Standard AArch64 inner-shareable TLB shootdown sequence.
    unsafe {
        asm!(
            "dsb ishst",
            "tlbi vmalle1is",
            "dsb ish",
            "isb",
            options(nostack, preserves_flags),
        );
    }
}

fn ensure_table(entry: &mut u64) -> Option<u64> {
    if (*entry & 0b11) == 0b11 {
        return Some(*entry & ADDR_MASK);
    }
    // Non-reclaiming: page-table operations run under a VmSpace lock (#50).
    let next_pa = mm::try_alloc_zeroed_frame()?;
    *entry = (next_pa & ADDR_MASK) | 0b11;
    Some(next_pa)
}

fn leaf_attrs(flags: MapFlags) -> u64 {
    // Valid + Page (0b11), Access Flag (bit 10), Inner Shareable (0b11 << 8).
    let mut desc = 0b11u64 | (1 << 10) | (0b11 << 8);
    // MAIR index: Attr0 (Normal-WB) or Attr2 (Normal-NC).
    if flags.contains(MapFlags::NOCACHE) {
        desc |= 2 << 2;
    }
    // AP[2:1]: 0b01 = EL1/EL0 RW, 0b11 = EL1/EL0 RO, 0b00 = EL1 RW, 0b10 = EL1 RO.
    let ap = kernel_core::pmap::access_permissions(
        flags.contains(MapFlags::USER),
        flags.contains(MapFlags::READ),
        flags.contains(MapFlags::WRITE),
    );
    desc |= ap << 6;
    // Always PXN for user pages so EL1 never executes user memory.
    if flags.contains(MapFlags::USER) {
        desc |= 1 << 53;
    }
    if !flags.contains(MapFlags::EXEC) {
        desc |= 1 << 54; // UXN
    }
    desc
}

fn table_ref(pa: u64) -> &'static [u64; ENTRIES_PER_TABLE] {
    let va = mm::phys_to_virt(pa);
    debug_assert!(va.is_multiple_of(PAGE_SIZE));
    // SAFETY: `pa` is a valid allocated 4 KiB page-table frame mapped in the direct PhysMap.
    unsafe { &*(va as *const [u64; ENTRIES_PER_TABLE]) }
}

fn table_mut(pa: u64) -> &'static mut [u64; ENTRIES_PER_TABLE] {
    let va = mm::phys_to_virt(pa);
    debug_assert!(va.is_multiple_of(PAGE_SIZE));
    // SAFETY: Caller holds `&mut PageTable`, granting exclusive access to its tables.
    unsafe { &mut *(va as *mut [u64; ENTRIES_PER_TABLE]) }
}
