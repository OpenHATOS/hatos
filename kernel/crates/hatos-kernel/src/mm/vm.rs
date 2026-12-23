//! Per-process user virtual address space (`VmSpace`), ELF64 mapping, and initial stack setup.
#![expect(
    unsafe_code,
    reason = "Populating freshly allocated user RAM frames through PhysMap requires raw slice writes"
)]

use crate::{
    arch::{
        self,
        pmap::{MapFlags, PageTable},
    },
    mm,
};
use alloc::{string::String, vec::Vec};
use kernel_core::{
    abi::{auxv, errno, map_flags, mremap, prot},
    elf::{self, ElfImage},
    frame::PAGE_SIZE,
    pagemap::PageMap,
    pmap::{
        DEFAULT_STACK_LIMIT, INITIAL_STACK_COMMIT, MmapError, MmapPlacement, STACK_GUARD_GAP,
        StackRegion, format_proc_maps, place_mmap_range,
    },
    swap::Slot,
};

/// Error returned by fallible [`VmSpace`] operations, distinguishing physical-frame
/// exhaustion (where caller-side reclaim outside the VM lock may help) from validation,
/// placement, argument-size, and kernel-heap errors (#50).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmError {
    /// Non-reclaimable error carrying a negative Linux errno.
    Errno(i64),
    /// A physical frame could not be allocated without reclaim while the VM lock was held.
    FrameExhausted,
}

impl VmError {
    /// Convert to a negative Linux errno for syscall returns.
    #[must_use]
    pub const fn into_errno(self) -> i64 {
        match self {
            Self::Errno(err) => err,
            Self::FrameExhausted => -errno::ENOMEM,
        }
    }
}

/// Top of initial EL0 user stack (256 KiB below this address).
pub const USER_STACK_TOP: u64 = 0x0000_007f_fff0_0000;
/// Read+execute signal return trampoline page (`mov x8, #139; svc #0`) mapped in every EL0 space.
pub const SIGRETURN_TRAMPOLINE_VA: u64 = 0x0000_007f_fff8_0000;
/// Base virtual address for anonymous `mmap()` allocations.
pub const MMAP_BASE: u64 = 0x0000_0010_0000_0000;

/// Metadata produced when loading a static ELF64 image into a [`VmSpace`].
#[derive(Debug, Clone, Copy)]
pub struct LoadedElf {
    pub entry: u64,
    pub phdr_vaddr: u64,
    pub phentsize: u16,
    pub phnum: u16,
}

#[derive(Debug, Clone, Copy)]
enum Backing {
    Resident(u64),
    Lazy,
    Swapped(Slot),
    /// Whole page strictly past a file mapping's EOF: unmapped in hardware, raises `SIGBUS` (#47).
    Sigbus,
}

/// One 4 KiB page of a user address space.
#[derive(Debug, Clone, Copy)]
struct VmPage {
    backing: Backing,
    flags: MapFlags,
    owned: bool,
    cow: bool,
    file_backed: bool,
}

impl VmPage {
    fn frame(self) -> Option<u64> {
        match self.backing {
            Backing::Resident(pa) => Some(pa),
            _ => None,
        }
    }

    fn release(self) {
        match self.backing {
            Backing::Resident(pa) if self.owned => mm::free_frame(pa),
            Backing::Swapped(slot) => mm::swap::release(slot),
            _ => (),
        }
    }

    fn hardware_flags(self) -> MapFlags {
        if self.cow {
            self.flags - MapFlags::WRITE
        } else {
            self.flags
        }
    }
}

/// Owned EL0 virtual address space tracking mapped physical frames, `brk`, and `mmap` regions.
pub struct VmSpace {
    page_table: PageTable,
    pages: PageMap<VmPage>,
    brk_start: u64,
    brk_current: u64,
    mmap_cursor: u64,
    reclaim_cursor: u64,
    stack: StackRegion,
}

impl VmSpace {
    /// Allocate an empty user address space.
    #[must_use]
    pub fn new() -> Option<Self> {
        Some(Self {
            page_table: PageTable::new()?,
            pages: PageMap::new(),
            brk_start: 0,
            brk_current: 0,
            mmap_cursor: MMAP_BASE,
            reclaim_cursor: 0,
            stack: StackRegion {
                top: 0,
                bottom: 0,
                limit: DEFAULT_STACK_LIMIT,
            },
        })
    }

    /// Activate this address space's `TTBR0_EL1` on the calling CPU core.
    pub fn activate(&self) {
        self.page_table.activate();
    }

    /// Physical address of this address space's L1 page-table root (`TTBR0_EL1`).
    #[must_use]
    pub const fn root_pa(&self) -> u64 {
        self.page_table.root_pa()
    }

    /// Number of resident 4 KiB user pages currently mapped in this address space (RSS).
    #[must_use]
    pub fn mapped_page_count(&self) -> usize {
        self.pages
            .values()
            .filter(|page| page.frame().is_some())
            .count()
    }

    /// Total number of reserved 4 KiB virtual pages (including lazy, swapped, and past-EOF
    /// `Sigbus` pages) tracked in this address space for `RLIMIT_AS` accounting.
    #[must_use]
    pub fn reserved_page_count(&self) -> usize {
        self.pages.len()
    }

    /// Number of currently reserved virtual pages within `[start, end)`.
    #[must_use]
    pub fn count_pages_in(&self, start: u64, end: u64) -> usize {
        self.pages.range(start..end).len()
    }

    /// Copy-on-Write clone all mapped user pages into an independent child [`VmSpace`] for `fork()`.
    ///
    /// Read-only pages (`.text`, `.rodata`) are shared directly with zero copying; writable
    /// pages are downgraded to read-only in both parent and child and copied lazily on write.
    ///
    /// # Errors
    /// Returns [`VmError::FrameExhausted`] if a physical page-table frame could not be
    /// allocated without reclaim, or [`VmError::Errno`] (`-ENOMEM`) on heap/swap exhaustion.
    pub fn clone_cow(&mut self) -> Result<Self, VmError> {
        let mut child = Self::new().ok_or(VmError::FrameExhausted)?;
        child.brk_start = self.brk_start;
        child.brk_current = self.brk_current;
        child.mmap_cursor = self.mmap_cursor;
        child.stack = self.stack;

        let mut downgraded: Vec<(u64, bool, bool)> = Vec::new();
        if downgraded.try_reserve(self.pages.len()).is_err() {
            return Err(VmError::Errno(-errno::ENOMEM));
        }
        if child.pages.try_reserve(self.pages.len()).is_err() {
            return Err(VmError::Errno(-errno::ENOMEM));
        }

        let mut failure: Option<VmError> = None;
        for (&page_va, page) in &mut self.pages {
            match page.backing {
                Backing::Lazy | Backing::Sigbus => (),
                Backing::Swapped(slot) => {
                    if !mm::swap::retain(slot) {
                        failure = Some(VmError::Errno(-errno::ENOMEM));
                        break;
                    }
                }
                Backing::Resident(pa) => {
                    if page.owned {
                        let prev_cow = page.cow;
                        let cow_flags = page.flags - MapFlags::WRITE;
                        let need_downgrade = page.flags != cow_flags && !page.cow;
                        if need_downgrade
                            && self.page_table.update_flags(page_va, cow_flags).is_none()
                        {
                            failure = Some(VmError::Errno(-errno::ENOMEM));
                            break;
                        }
                        page.cow = true;
                        downgraded.push((page_va, prev_cow, need_downgrade));
                    }
                    if child
                        .page_table
                        .map_page(page_va, pa, page.hardware_flags())
                        .is_none()
                    {
                        failure = Some(VmError::FrameExhausted);
                        break;
                    }
                    if page.owned {
                        mm::inc_frame_ref(pa);
                    }
                }
            }
            if child
                .pages
                .try_insert_within_capacity(page_va, *page)
                .is_err()
            {
                failure = Some(VmError::Errno(-errno::ENOMEM));
                break;
            }
        }

        if let Some(err) = failure {
            drop(child);
            for (page_va, prev_cow, pte_downgraded) in downgraded {
                if let Some(page) = self.pages.get_mut(page_va) {
                    page.cow = prev_cow;
                    if pte_downgraded && !prev_cow {
                        let _ = self.page_table.update_flags(page_va, page.hardware_flags());
                    }
                }
            }
            return Err(err);
        }
        Ok(child)
    }

    /// Attempt to grow the main-thread stack downward to cover `fault_va` under `rlim_stack`.
    ///
    /// Returns `Ok(true)` if the stack grew, `Ok(false)` if the fault address is not an
    /// eligible stack growth, or `Err(-ENOMEM)` if page-map metadata allocation failed (#50).
    ///
    /// # Errors
    /// Returns `-ENOMEM` when kernel heap exhaustion prevents reserving stack page metadata.
    pub fn try_grow_stack(
        &mut self,
        fault_va: u64,
        sp_el0: u64,
        rlim_stack: u64,
    ) -> Result<bool, i64> {
        let Some(new_bottom) = self.stack.can_grow_to(fault_va, sp_el0, rlim_stack) else {
            return Ok(false);
        };
        let guard_start = new_bottom.saturating_sub(STACK_GUARD_GAP);
        if self.pages.has_any_in(guard_start, self.stack.bottom) {
            return Ok(false);
        }
        self.reserve_zeroed_range(
            new_bottom,
            self.stack.bottom,
            MapFlags::USER | MapFlags::READ | MapFlags::WRITE,
        )?;
        self.stack.bottom = new_bottom;
        self.stack.limit = StackRegion::effective_limit(rlim_stack);
        Ok(true)
    }

    /// Whether an allowed access must allocate and populate a user frame.
    pub fn needs_frame(&self, address: u64, write: bool, execute: bool) -> bool {
        self.pages.get(align_down(address)).is_some_and(|page| {
            let access = if execute {
                MapFlags::EXEC
            } else if write {
                MapFlags::WRITE
            } else {
                MapFlags::READ
            };
            !matches!(page.backing, Backing::Sigbus)
                && page.frame().is_none()
                && page.flags.contains(MapFlags::USER | access)
        })
    }

    /// Whether an otherwise permitted user access hits a file-backed page strictly past EOF
    /// and must deliver `SIGBUS` (#47).
    #[must_use]
    pub fn is_sigbus_access(&self, address: u64, write: bool, execute: bool) -> bool {
        self.pages.get(align_down(address)).is_some_and(|page| {
            let access = if execute {
                MapFlags::EXEC
            } else if write {
                MapFlags::WRITE
            } else {
                MapFlags::READ
            };
            matches!(page.backing, Backing::Sigbus) && page.flags.contains(MapFlags::USER | access)
        })
    }

    /// Whether a write fault at `address` requires a fresh physical frame to privatize a
    /// shared Copy-on-Write page.
    #[must_use]
    pub fn needs_cow_frame(&self, address: u64) -> bool {
        let Some(&page) = self.pages.get(align_down(address)) else {
            return false;
        };
        let Some(pa) = page.frame() else {
            return false;
        };
        user_write_permitted(page.flags, false) && page.cow && mm::frame_ref_count(pa) > 1
    }

    /// Install a prepared frame for a nonresident mapping. The caller owns
    /// the frame until this succeeds, including when another thread faulted first.
    pub fn install_page(&mut self, address: u64, pa: u64) -> Result<bool, i64> {
        let va = align_down(address);
        let Some(page) = self.pages.get_mut(va) else {
            return Ok(false);
        };
        if page.frame().is_some() {
            return Ok(false);
        }
        if let Backing::Swapped(slot) = page.backing {
            mm::swap::read_page(slot, pa)?;
        }
        if page.flags.contains(MapFlags::EXEC) {
            arch::cache::clean_dcache_pou(mm::phys_to_virt(pa), PAGE_SIZE);
            arch::cache::invalidate_icache_all_is();
        }
        self.page_table
            .map_page(va, pa, page.flags)
            .ok_or(-errno::ENOMEM)?;
        if let Backing::Swapped(slot) = page.backing {
            mm::swap::release(slot);
        }
        page.backing = Backing::Resident(pa);
        page.cow = false;
        Ok(true)
    }

    pub(super) fn first_swapped(&self) -> Option<u64> {
        self.pages
            .iter()
            .find_map(|&(va, page)| matches!(page.backing, Backing::Swapped(_)).then_some(va))
    }

    pub(super) fn restore_if_swapped(&mut self, va: u64, pa: u64) -> Result<bool, i64> {
        if self
            .pages
            .get(va)
            .is_some_and(|page| matches!(page.backing, Backing::Swapped(_)))
        {
            self.install_page(va, pa)
        } else {
            Ok(false)
        }
    }

    /// Reclaim one private user page. Removing the leaf and broadcasting the
    /// invalidation before I/O prevents either user CPU from modifying the frame.
    pub fn reclaim_page(&mut self) -> bool {
        let eligible = |page: &VmPage| {
            page.owned && page.frame().is_some_and(|pa| mm::frame_ref_count(pa) == 1)
        };
        let Some(&(va, page)) = self
            .pages
            .range(self.reclaim_cursor..)
            .chain(self.pages.range(..self.reclaim_cursor))
            .find(|(_, page)| eligible(page))
        else {
            return false;
        };
        self.reclaim_cursor = va + PAGE_SIZE as u64;
        let Some(pa) = self.page_table.suspend_page(va) else {
            return false;
        };
        if let Ok(slot) = mm::swap::write_page(pa) {
            self.pages
                .get_mut(va)
                .expect("reclaim holds the address space")
                .backing = Backing::Swapped(slot);
            mm::free_frame(pa);
            true
        } else {
            // suspend_page leaves each level allocated for failure rollback.
            self.page_table
                .map_page(va, pa, page.hardware_flags())
                .expect("suspended leaf has tables");
            false
        }
    }

    /// Recheck a leaf after synchronizing with concurrent VM updates.
    pub fn retry_user_fault(&mut self, va: u64, write: bool, execute: bool) -> bool {
        if write && self.resolve_cow_fault(va) {
            return true;
        }
        self.page_table.user_access_permitted(va, write, execute)
    }

    /// Resolve a Copy-on-Write write permission fault at `fault_va` using a zeroed frame
    /// `new_pa` allocated outside the VM lock (#50).
    ///
    /// Returns `(resolved, consumed_frame)`. If `consumed_frame` is `false`, the caller retains
    /// ownership of `new_pa` and must release it.
    pub fn resolve_cow_fault_with_frame(&mut self, fault_va: u64, new_pa: u64) -> (bool, bool) {
        let page_va = align_down(fault_va);
        let Some(&page) = self.pages.get(page_va) else {
            return (false, false);
        };
        let Some(pa) = page.frame() else {
            return (false, false);
        };
        if !user_write_permitted(page.flags, false) {
            return (false, false);
        }
        if !page.cow {
            // A sibling thread sharing this `VmSpace` already resolved the CoW fault concurrently.
            arch::pmap::tlbi_all();
            return (self.page_table.user_write_permitted(page_va), false);
        }
        if mm::frame_ref_count(pa) <= 1 {
            if self.page_table.update_flags(page_va, page.flags).is_none() {
                return (false, false);
            }
            if let Some(entry) = self.pages.get_mut(page_va) {
                entry.cow = false;
            }
            return (self.page_table.user_write_permitted(page_va), false);
        }
        let src_ptr = mm::phys_to_virt(pa) as *const u8;
        let dst_ptr = mm::phys_to_virt(new_pa) as *mut u8;
        // SAFETY: Both `pa` and `new_pa` are valid 4 KiB kernel-owned frames in `PhysMap`.
        unsafe {
            core::ptr::copy_nonoverlapping(src_ptr, dst_ptr, PAGE_SIZE);
        }
        if page.flags.contains(MapFlags::EXEC) {
            arch::cache::clean_dcache_pou(mm::phys_to_virt(new_pa), PAGE_SIZE);
            arch::cache::invalidate_icache_all_is();
        }
        if self
            .page_table
            .map_page(page_va, new_pa, page.flags)
            .is_none()
        {
            return (false, false);
        }
        if let Some(entry) = self.pages.get_mut(page_va) {
            entry.backing = Backing::Resident(new_pa);
            entry.cow = false;
        }
        mm::free_frame(pa);
        (self.page_table.user_write_permitted(page_va), true)
    }

    /// Resolve a Copy-on-Write write permission fault at `fault_va` without invoking reclaim or
    /// OOM under the VM lock (#50).
    ///
    /// Returns `true` if the faulting page was a writable `CoW` page and has now been
    /// privatized/made writable so the faulting instruction can be retried.
    pub fn resolve_cow_fault(&mut self, fault_va: u64) -> bool {
        let page_va = align_down(fault_va);
        let Some(&page) = self.pages.get(page_va) else {
            return false;
        };
        let Some(pa) = page.frame() else { return false };
        if !user_write_permitted(page.flags, false) {
            return false;
        }
        if !page.cow {
            // A sibling thread sharing this `VmSpace` already resolved the CoW fault concurrently.
            arch::pmap::tlbi_all();
            return self.page_table.user_write_permitted(page_va);
        }
        if mm::frame_ref_count(pa) <= 1 {
            if self.page_table.update_flags(page_va, page.flags).is_none() {
                return false;
            }
            if let Some(entry) = self.pages.get_mut(page_va) {
                entry.cow = false;
            }
            return self.page_table.user_write_permitted(page_va);
        }
        let Some(new_pa) = mm::try_alloc_zeroed_frame() else {
            return false;
        };
        let (resolved, consumed) = self.resolve_cow_fault_with_frame(fault_va, new_pa);
        if !consumed {
            mm::free_frame(new_pa);
        }
        resolved
    }

    /// Map one zeroed 4 KiB user page at `va_page` with `flags` (upgrading flags if already mapped).
    fn ensure_page(&mut self, va_page: u64, flags: MapFlags) -> Result<u64, VmError> {
        let aligned = align_down(va_page);
        let flags = normalize_flags(flags);
        if let Some(&existing) = self.pages.get(aligned) {
            let merged = normalize_flags(existing.flags | flags);
            self.set_page_flags(aligned, merged)
                .ok_or(VmError::Errno(-errno::ENOMEM))?;
            return existing.frame().ok_or(VmError::Errno(-errno::ENOMEM));
        }
        // Reserve metadata slot before allocating a physical frame or installing a PTE (#50).
        self.pages
            .try_reserve(1)
            .map_err(|_| VmError::Errno(-errno::ENOMEM))?;
        let pa = mm::try_alloc_zeroed_frame().ok_or(VmError::FrameExhausted)?;
        if self.page_table.map_page(aligned, pa, flags).is_none() {
            mm::free_frame(pa);
            return Err(VmError::FrameExhausted);
        }
        self.pages
            .try_insert_within_capacity(
                aligned,
                VmPage {
                    backing: Backing::Resident(pa),
                    flags,
                    owned: true,
                    cow: false,
                    file_backed: false,
                },
            )
            .expect("pre-reserved ensure_page slot");
        Ok(pa)
    }

    fn set_page_flags(&mut self, va: u64, flags: MapFlags) -> Option<()> {
        Self::update_page_flags(&mut self.page_table, va, self.pages.get_mut(va)?, flags)
    }

    fn update_page_flags(
        page_table: &mut PageTable,
        va: u64,
        page: &mut VmPage,
        flags: MapFlags,
    ) -> Option<()> {
        let existing = *page;
        let flags = normalize_flags(flags);
        let Some(pa) = page.frame() else {
            page.flags = flags;
            return Some(());
        };
        let cow = kernel_core::pmap::needs_cow(
            existing.owned,
            existing.owned && mm::frame_ref_count(pa) > 1,
            existing.cow,
        );
        let hw_flags = if cow { flags - MapFlags::WRITE } else { flags };
        page_table.update_flags(va, hw_flags)?;
        *page = VmPage {
            flags,
            cow,
            ..existing
        };
        Some(())
    }

    /// Map a zeroed anonymous range `[start_va, start_va + len)`.
    fn map_zeroed_range(
        &mut self,
        start_va: u64,
        len: u64,
        flags: MapFlags,
    ) -> Result<(), VmError> {
        if len == 0 {
            return Ok(());
        }
        let mut page = align_down(start_va);
        let end = align_up(
            start_va
                .checked_add(len)
                .ok_or(VmError::Errno(-errno::EINVAL))?,
        );
        let mut changed: Vec<(u64, Option<VmPage>)> = Vec::new();
        let count = usize::try_from((end - page) / PAGE_SIZE as u64)
            .map_err(|_| VmError::Errno(-errno::ENOMEM))?;
        changed
            .try_reserve(count)
            .map_err(|_| VmError::Errno(-errno::ENOMEM))?;
        self.pages
            .try_reserve(count)
            .map_err(|_| VmError::Errno(-errno::ENOMEM))?;
        while page < end {
            let previous = self.pages.get(page).copied();
            if let Err(err) = self.ensure_page(page, flags) {
                for (va, old) in changed.into_iter().rev() {
                    if let Some(old) = old {
                        let hw = if old.cow {
                            old.flags - MapFlags::WRITE
                        } else {
                            old.flags
                        };
                        let _ = self.page_table.update_flags(va, hw);
                        let _ = self.pages.try_insert_within_capacity(va, old);
                    } else {
                        self.unmap_single(va);
                    }
                }
                return Err(err);
            }
            changed.push((page, previous));
            page += PAGE_SIZE as u64;
        }
        Ok(())
    }

    /// Write kernel bytes into already-mapped user virtual addresses via the direct `PhysMap`.
    pub fn write_user_bytes(&mut self, va: u64, data: &[u8]) -> Option<()> {
        self.write_bytes(va, data, false)
    }

    /// Initialize mapped image pages without requiring user write permission.
    fn write_image_bytes(&mut self, va: u64, data: &[u8]) -> Option<()> {
        self.write_bytes(va, data, true)
    }

    fn write_bytes(&mut self, mut va: u64, mut data: &[u8], image_init: bool) -> Option<()> {
        if data.is_empty() {
            return Some(());
        }
        let end = va.checked_add(u64::try_from(data.len()).ok()?)?;
        let mut page = align_down(va);
        while page < end {
            let entry = self.pages.get(page)?;
            if !image_init && !entry.flags.contains(MapFlags::WRITE) {
                return None;
            }
            if entry.frame().is_none() {
                if matches!(entry.backing, Backing::Sigbus) {
                    return None;
                }
                let pa = mm::try_alloc_zeroed_frame()?;
                if self.install_page(page, pa) != Ok(true) {
                    mm::free_frame(pa);
                    return None;
                }
            } else if entry.cow && !self.resolve_cow_fault(page) {
                return None;
            }
            page = page.checked_add(PAGE_SIZE as u64)?;
        }
        while !data.is_empty() {
            let page_va = align_down(va);
            let page_off = usize::try_from(va & (PAGE_SIZE as u64 - 1)).ok()?;
            let pa = self.pages.get(page_va)?.frame()?;
            let chunk = data.len().min(PAGE_SIZE - page_off);
            let dst = (mm::phys_to_virt(pa) + page_off) as *mut u8;
            // SAFETY: `pa` is a kernel-owned RAM page mapped in `PhysMap` and `page_off + chunk <= PAGE_SIZE`.
            unsafe {
                core::ptr::copy_nonoverlapping(data.as_ptr(), dst, chunk);
            }
            va += chunk as u64;
            data = &data[chunk..];
        }
        Some(())
    }

    /// Load a static `AArch64` ELF64 executable into this address space and sync I-cache.
    ///
    /// # Errors
    /// Returns [`VmError::Errno`] (`-EINVAL`) for malformed ELF images, [`VmError::FrameExhausted`]
    /// when physical frames are exhausted, or [`VmError::Errno`] (`-ENOMEM`) on heap exhaustion.
    pub fn load_elf(&mut self, elf_bytes: &[u8]) -> Result<LoadedElf, VmError> {
        // Build in a separate address space so every failure drops all partial mappings.
        if !self.pages.is_empty() {
            return Err(VmError::Errno(-errno::EINVAL));
        }
        let image: ElfImage = elf::parse(elf_bytes).map_err(|_| VmError::Errno(-errno::EINVAL))?;
        let mut staged = Self::new().ok_or(VmError::FrameExhausted)?;
        let loaded = staged.load_elf_inner(elf_bytes, &image)?;
        *self = staged;
        Ok(loaded)
    }

    fn load_elf_inner(&mut self, elf_bytes: &[u8], image: &ElfImage) -> Result<LoadedElf, VmError> {
        for seg in image.segments() {
            let mut flags = MapFlags::USER | MapFlags::READ;
            if seg.write {
                flags |= MapFlags::WRITE;
            }
            if seg.exec {
                flags |= MapFlags::EXEC;
            }
            self.map_zeroed_range(seg.vaddr, seg.memsz as u64, flags)?;
            let src = &elf_bytes[seg.offset..seg.offset + seg.filesz];
            self.write_image_bytes(seg.vaddr, src)
                .ok_or(VmError::Errno(-errno::EINVAL))?;

            // Bare-metal Cortex-A53 requirement: clean PIPT D-cache to PoU for executable pages,
            // then broadcast `ic ialluis` once below to clear all VIPT L1 I-cache color aliases.
            if seg.exec {
                let mut page = align_down(seg.vaddr);
                let end = align_up(seg.vaddr + seg.memsz as u64);
                while page < end {
                    if let Some(pa) = self.pages.get(page).and_then(|page| page.frame()) {
                        arch::cache::clean_dcache_pou(mm::phys_to_virt(pa), PAGE_SIZE);
                    }
                    page += PAGE_SIZE as u64;
                }
            }
        }
        arch::cache::invalidate_icache_all_is();

        let brk = align_up(image.highest_vaddr);
        self.brk_start = brk;
        self.brk_current = brk;

        Ok(LoadedElf {
            entry: image.entry,
            phdr_vaddr: image.phdr_vaddr,
            phentsize: image.phentsize,
            phnum: image.phnum,
        })
    }

    /// Compute the serialized `(frame_bytes, required_stack)` for `argv`/`envp`/`auxv`, returning
    /// `-E2BIG` if the initial stack commit cannot hold them (#50).
    fn check_initial_stack_bounds(
        argv: &[&str],
        envp: &[&str],
        aux_entries_len: usize,
    ) -> Result<u64, VmError> {
        let string_bytes = argv
            .iter()
            .chain(envp.iter())
            .try_fold(0_u64, |acc, s| {
                acc.checked_add(u64::try_from(s.len()).ok()?.checked_add(1)?)
            })
            .ok_or(VmError::Errno(-errno::E2BIG))?;
        let total_words = 1_usize
            .checked_add(argv.len())
            .and_then(|n| n.checked_add(1))
            .and_then(|n| n.checked_add(envp.len()))
            .and_then(|n| n.checked_add(1))
            .and_then(|n| n.checked_add(aux_entries_len * 2))
            .ok_or(VmError::Errno(-errno::E2BIG))?;
        let frame_bytes = u64::try_from(total_words)
            .ok()
            .and_then(|w| w.checked_mul(8))
            .ok_or(VmError::Errno(-errno::E2BIG))?;
        // 16 bytes for AT_RANDOM + strings + up to 15 bytes alignment + table + up to 8 bytes 16-byte alignment.
        let required_stack = 16_u64
            .checked_add(string_bytes)
            .and_then(|n| n.checked_add(15))
            .and_then(|n| n.checked_add(frame_bytes))
            .and_then(|n| n.checked_add(8))
            .ok_or(VmError::Errno(-errno::E2BIG))?;
        if required_stack > INITIAL_STACK_COMMIT {
            return Err(VmError::Errno(-errno::E2BIG));
        }
        Ok(frame_bytes)
    }

    /// Map the EL0 stack and populate `argc`, `argv`, `envp`, and `auxv` for `musl` `_start`.
    ///
    /// # Errors
    /// Returns [`VmError::Errno`] (`-E2BIG`) if the serialized argument/environment block exceeds
    /// the initial stack commit, [`VmError::FrameExhausted`] on physical frame exhaustion, or
    /// [`VmError::Errno`] (`-ENOMEM`) on kernel heap exhaustion.
    pub fn setup_user_stack(
        &mut self,
        argv: &[&str],
        envp: &[&str],
        loaded: LoadedElf,
        random16: [u8; 16],
    ) -> Result<u64, VmError> {
        const AUX_ENTRIES_LEN: usize = 12;
        let frame_bytes = Self::check_initial_stack_bounds(argv, envp, AUX_ENTRIES_LEN)?;

        let stack_bottom = USER_STACK_TOP - INITIAL_STACK_COMMIT;
        self.map_zeroed_range(
            stack_bottom,
            INITIAL_STACK_COMMIT,
            MapFlags::USER | MapFlags::READ | MapFlags::WRITE,
        )?;
        self.stack = StackRegion {
            top: USER_STACK_TOP,
            bottom: stack_bottom,
            limit: DEFAULT_STACK_LIMIT,
        };
        // Map the AArch64 rt_sigreturn trampoline page (`mov x8, #139; svc #0`) for musl signal handlers.
        let tramp_pa = self.ensure_page(
            SIGRETURN_TRAMPOLINE_VA,
            MapFlags::USER | MapFlags::READ | MapFlags::EXEC,
        )?;
        let tramp_code: [u32; 2] = [0xd280_1168, 0xd400_0001];
        // SAFETY: `tramp_pa` is a freshly allocated 4 KiB page accessible through `PhysMap`.
        unsafe {
            let dst = mm::phys_to_virt(tramp_pa) as *mut u32;
            dst.write(tramp_code[0]);
            dst.add(1).write(tramp_code[1]);
        }
        arch::cache::clean_dcache_pou(mm::phys_to_virt(tramp_pa), 64);
        arch::cache::invalidate_icache_all_is();

        let mut sp = USER_STACK_TOP;

        // 1. Push 16 random bytes for AT_RANDOM.
        sp -= 16;
        let random_va = sp;
        self.write_user_bytes(random_va, &random16)
            .ok_or(VmError::Errno(-errno::E2BIG))?;

        // 2. Push NUL-terminated envp and argv strings.
        let mut env_ptrs = Vec::new();
        env_ptrs
            .try_reserve_exact(envp.len())
            .map_err(|_| VmError::Errno(-errno::ENOMEM))?;
        for &env in envp.iter().rev() {
            let bytes = env.as_bytes();
            sp -= (bytes.len() + 1) as u64;
            self.write_user_bytes(sp, bytes)
                .ok_or(VmError::Errno(-errno::E2BIG))?;
            self.write_user_bytes(sp + bytes.len() as u64, &[0])
                .ok_or(VmError::Errno(-errno::E2BIG))?;
            env_ptrs.push(sp);
        }
        env_ptrs.reverse();

        let mut arg_ptrs = Vec::new();
        arg_ptrs
            .try_reserve_exact(argv.len())
            .map_err(|_| VmError::Errno(-errno::ENOMEM))?;
        for &arg in argv.iter().rev() {
            let bytes = arg.as_bytes();
            sp -= (bytes.len() + 1) as u64;
            self.write_user_bytes(sp, bytes)
                .ok_or(VmError::Errno(-errno::E2BIG))?;
            self.write_user_bytes(sp + bytes.len() as u64, &[0])
                .ok_or(VmError::Errno(-errno::E2BIG))?;
            arg_ptrs.push(sp);
        }
        arg_ptrs.reverse();

        // 3. Build auxiliary vector, envp pointers, argv pointers, and argc (16-byte aligned SP).
        let aux_entries: [(u64, u64); AUX_ENTRIES_LEN] = [
            (auxv::AT_PHDR, loaded.phdr_vaddr),
            (auxv::AT_PHENT, u64::from(loaded.phentsize)),
            (auxv::AT_PHNUM, u64::from(loaded.phnum)),
            (auxv::AT_PAGESZ, PAGE_SIZE as u64),
            (auxv::AT_ENTRY, loaded.entry),
            (auxv::AT_UID, 0),
            (auxv::AT_EUID, 0),
            (auxv::AT_GID, 0),
            (auxv::AT_EGID, 0),
            (auxv::AT_SECURE, 0),
            (auxv::AT_RANDOM, random_va),
            (auxv::AT_NULL, 0),
        ];

        // Compute total u64 words so final `sp` is strictly 16-byte aligned.
        sp &= !0xf;
        sp -= frame_bytes;
        if !sp.is_multiple_of(16) {
            sp -= 8;
        }

        let mut cursor = sp;
        let mut push_u64 = |val: u64| -> Result<(), VmError> {
            self.write_user_bytes(cursor, &val.to_le_bytes())
                .ok_or(VmError::Errno(-errno::E2BIG))?;
            cursor += 8;
            Ok(())
        };

        push_u64(argv.len() as u64)?;
        for ptr in arg_ptrs {
            push_u64(ptr)?;
        }
        push_u64(0)?;
        for ptr in env_ptrs {
            push_u64(ptr)?;
        }
        push_u64(0)?;
        for (kind, val) in aux_entries {
            push_u64(kind)?;
            push_u64(val)?;
        }

        Ok(sp)
    }

    /// Adjust the process heap break (`brk`), returning the current break address.
    pub fn set_brk(&mut self, requested: u64) -> u64 {
        if requested == 0 || requested < self.brk_start {
            return self.brk_current;
        }
        let Some(new_end) = requested.checked_next_multiple_of(PAGE_SIZE as u64) else {
            return self.brk_current;
        };
        if new_end > crate::arch::uaccess::USER_VA_LIMIT {
            return self.brk_current;
        }
        if new_end > self.brk_current {
            if self.pages.has_any_in(self.brk_current, new_end) {
                return self.brk_current;
            }
            if self
                .reserve_zeroed_range(
                    self.brk_current,
                    new_end,
                    MapFlags::USER | MapFlags::READ | MapFlags::WRITE,
                )
                .is_err()
            {
                return self.brk_current;
            }
        } else if new_end < self.brk_current {
            self.unmap_range(new_end, self.brk_current);
        }
        self.brk_current = new_end;
        self.brk_current
    }

    /// Allocate and map an anonymous `mmap` region.
    ///
    /// # Errors
    /// `-EINVAL` for invalid length or unaligned `MAP_FIXED*` address, `-EEXIST` for
    /// `MAP_FIXED_NOREPLACE` overlap, or `-ENOMEM` when no vacant range fits.
    pub fn mmap_anon(
        &mut self,
        addr_hint: u64,
        len: u64,
        prot_bits: u64,
        flags: u64,
    ) -> Result<u64, i64> {
        let placement = if (flags & map_flags::FIXED_NOREPLACE) != 0 {
            MmapPlacement::FixedNoReplace
        } else if (flags & map_flags::FIXED) != 0 {
            MmapPlacement::Fixed
        } else {
            MmapPlacement::Free { hint: addr_hint }
        };
        let mut used_cursor = false;
        let (base, end) = place_mmap_range(
            addr_hint,
            len,
            PAGE_SIZE as u64,
            crate::arch::uaccess::USER_VA_LIMIT,
            placement,
            |s, e| self.pages.has_any_in(s, e),
            |aligned| {
                used_cursor = true;
                self.find_vacant(self.mmap_cursor, aligned)
                    .or_else(|| self.find_vacant(MMAP_BASE, aligned))
            },
        )
        .map_err(|err| match err {
            MmapError::Invalid => -errno::EINVAL,
            MmapError::Exists => -errno::EEXIST,
            MmapError::NoMem => -errno::ENOMEM,
        })?;
        let page_count =
            usize::try_from((end - base) / PAGE_SIZE as u64).map_err(|_| -errno::ENOMEM)?;
        // Reserve metadata before unmapping any existing MAP_FIXED range so OOM leaves
        // existing mappings intact (#50).
        self.pages
            .try_reserve(page_count)
            .map_err(|_| -errno::ENOMEM)?;
        let map_flags_hw = prot_to_flags(prot_bits);
        if matches!(placement, MmapPlacement::Fixed) {
            self.unmap_range(base, end);
        }
        self.reserve_zeroed_range(base, end, map_flags_hw)?;
        if used_cursor {
            self.mmap_cursor = if end >= crate::arch::uaccess::USER_VA_LIMIT {
                MMAP_BASE
            } else {
                end
            };
        }
        Ok(base)
    }

    /// Dry-run placement validation for a file-backed `mmap` before staging frames (#47).
    ///
    /// # Errors
    /// Returns `-EINVAL`, `-EEXIST`, or `-ENOMEM`.
    pub fn validate_file_mmap_placement(
        &self,
        addr_hint: u64,
        aligned_len: u64,
        placement: MmapPlacement,
    ) -> Result<(u64, u64), i64> {
        place_mmap_range(
            addr_hint,
            aligned_len,
            PAGE_SIZE as u64,
            crate::arch::uaccess::USER_VA_LIMIT,
            placement,
            |s, e| self.pages.has_any_in(s, e),
            |aligned| {
                self.find_vacant(self.mmap_cursor, aligned)
                    .or_else(|| self.find_vacant(MMAP_BASE, aligned))
            },
        )
        .map_err(|err| match err {
            MmapError::Invalid => -errno::EINVAL,
            MmapError::Exists => -errno::EEXIST,
            MmapError::NoMem => -errno::ENOMEM,
        })
    }

    /// Atomically publish pre-populated `MAP_PRIVATE` file-backed frames under the VM lock (#47).
    ///
    /// Each `Some(pa)` entry is mapped as an owned resident page with `prot_bits`; each `None`
    /// entry records a whole past-EOF `Backing::Sigbus` page. On `Ok(base)` ownership of every
    /// `Some(pa)` frame transfers to `self`. On `Err(_)` the caller retains ownership of all
    /// frames in `frames` and must free them (or retry on [`VmError::FrameExhausted`]).
    ///
    /// # Errors
    /// Returns [`VmError::FrameExhausted`] on page-table frame exhaustion, or [`VmError::Errno`]
    /// on placement, validation, or kernel-heap failure.
    pub fn publish_private_file_pages(
        &mut self,
        addr_hint: u64,
        aligned_len: u64,
        prot_bits: u64,
        placement: MmapPlacement,
        frames: &[Option<u64>],
    ) -> Result<u64, VmError> {
        let page_sz = PAGE_SIZE as u64;
        if usize::try_from(aligned_len / page_sz).ok() != Some(frames.len()) {
            return Err(VmError::Errno(-errno::EINVAL));
        }
        let mut used_cursor = false;
        let (base, end) = place_mmap_range(
            addr_hint,
            aligned_len,
            page_sz,
            crate::arch::uaccess::USER_VA_LIMIT,
            placement,
            |s, e| self.pages.has_any_in(s, e),
            |aligned| {
                used_cursor = true;
                self.find_vacant(self.mmap_cursor, aligned)
                    .or_else(|| self.find_vacant(MMAP_BASE, aligned))
            },
        )
        .map_err(|err| {
            VmError::Errno(match err {
                MmapError::Invalid => -errno::EINVAL,
                MmapError::Exists => -errno::EEXIST,
                MmapError::NoMem => -errno::ENOMEM,
            })
        })?;

        let mut next_entries = Vec::new();
        next_entries
            .try_reserve_exact(frames.len())
            .map_err(|_| VmError::Errno(-errno::ENOMEM))?;
        self.pages
            .try_reserve(frames.len())
            .map_err(|_| VmError::Errno(-errno::ENOMEM))?;

        // Reserve L2/L3 page tables for every resident frame before touching any leaf or
        // releasing any overwritten MAP_FIXED mapping.
        for (idx, frame) in frames.iter().enumerate() {
            if frame.is_none() {
                continue;
            }
            let va = base + (idx as u64) * page_sz;
            if self.page_table.reserve_tables(va).is_none() {
                for (prev_idx, prev_frame) in frames[..idx].iter().enumerate() {
                    if prev_frame.is_some() {
                        self.page_table
                            .release_empty_tables(base + (prev_idx as u64) * page_sz);
                    }
                }
                return Err(VmError::FrameExhausted);
            }
        }

        let hw_flags = prot_to_flags(prot_bits);
        for (idx, &frame) in frames.iter().enumerate() {
            let va = base + (idx as u64) * page_sz;
            let page = if let Some(pa) = frame {
                self.page_table
                    .map_page(va, pa, hw_flags)
                    .expect("pre-reserved file mmap page table");
                VmPage {
                    backing: Backing::Resident(pa),
                    flags: hw_flags,
                    owned: true,
                    cow: false,
                    file_backed: true,
                }
            } else {
                VmPage {
                    backing: Backing::Sigbus,
                    flags: hw_flags,
                    owned: false,
                    cow: false,
                    file_backed: true,
                }
            };
            next_entries.push((va, page));
        }

        // Release overwritten MAP_FIXED mappings atomically after installing resident leaves.
        for &(va, old) in self.pages.range(base..end) {
            let idx = usize::try_from((va - base) / page_sz).unwrap_or(frames.len());
            if frames.get(idx).copied().flatten().is_none() {
                let _ = self.page_table.unmap_page(va);
            }
            old.release();
        }
        self.pages
            .replace_range_within_capacity(base, end, &next_entries)
            .expect("pre-reserved file mmap page slots");
        if used_cursor {
            self.mmap_cursor = if end >= crate::arch::uaccess::USER_VA_LIMIT {
                MMAP_BASE
            } else {
                end
            };
        }
        Ok(base)
    }

    /// Format this address space's mapped pages in Linux `/proc/<pid>/maps` format.
    #[must_use]
    pub fn format_maps(&self) -> String {
        let mut out = String::new();
        let _ = format_proc_maps(
            &mut out,
            self.pages.iter().map(|&(va, page)| {
                let read = page.flags.contains(MapFlags::READ);
                let write = page.flags.contains(MapFlags::WRITE);
                let execute = page.flags.contains(MapFlags::EXEC);
                let shared = !page.owned && !matches!(page.backing, Backing::Sigbus);
                (va, read, write, execute, shared)
            }),
            PAGE_SIZE as u64,
        );
        out
    }

    /// Map a contiguous physical device/framebuffer range (`owned = false`) into user space.
    ///
    /// # Errors
    /// Returns [`VmError::FrameExhausted`] only when page-table frame allocation fails; invalid
    /// ranges, unavailable address space, and heap exhaustion return [`VmError::Errno`].
    pub fn mmap_device(
        &mut self,
        addr_hint: u64,
        len: u64,
        phys_base: u64,
        prot_bits: u64,
        fixed: bool,
        nocache: bool,
    ) -> Result<u64, VmError> {
        let aligned_len = len
            .max(1)
            .checked_next_multiple_of(PAGE_SIZE as u64)
            .ok_or(VmError::Errno(-errno::ENOMEM))?;
        let mut flags = prot_to_flags(prot_bits);
        if nocache {
            flags |= MapFlags::NOCACHE;
        }
        let base = if fixed && addr_hint != 0 {
            align_down(addr_hint)
        } else {
            self.find_vacant(self.mmap_cursor, aligned_len)
                .ok_or(VmError::Errno(-errno::ENOMEM))?
        };
        let end = base
            .checked_add(aligned_len)
            .ok_or(VmError::Errno(-errno::ENOMEM))?;
        if end > crate::arch::uaccess::USER_VA_LIMIT {
            return Err(VmError::Errno(-errno::ENOMEM));
        }
        let _ = phys_base
            .checked_add(aligned_len)
            .ok_or(VmError::Errno(-errno::ENOMEM))?;
        let page_count = usize::try_from(aligned_len / PAGE_SIZE as u64)
            .map_err(|_| VmError::Errno(-errno::ENOMEM))?;
        // Reserve page metadata, staging vector, and page tables before replacing any existing leaves (#50).
        let mut next_entries = Vec::new();
        next_entries
            .try_reserve_exact(page_count)
            .map_err(|_| VmError::Errno(-errno::ENOMEM))?;
        self.pages
            .try_reserve(page_count)
            .map_err(|_| VmError::Errno(-errno::ENOMEM))?;
        let mut reserved = 0u64;
        while reserved < aligned_len {
            if self.page_table.reserve_tables(base + reserved).is_none() {
                let mut undo = 0u64;
                while undo < reserved {
                    self.page_table.release_empty_tables(base + undo);
                    undo += PAGE_SIZE as u64;
                }
                return Err(VmError::FrameExhausted);
            }
            reserved += PAGE_SIZE as u64;
        }
        if !fixed || addr_hint == 0 {
            self.mmap_cursor = end;
        }
        let mut offset = 0u64;
        while offset < aligned_len {
            let va = base + offset;
            let pa = align_down(phys_base + offset);
            self.page_table
                .map_page(va, pa, flags)
                .expect("pre-reserved device page table");
            next_entries.push((
                va,
                VmPage {
                    backing: Backing::Resident(pa),
                    flags,
                    owned: false,
                    cow: false,
                    file_backed: false,
                },
            ));
            offset += PAGE_SIZE as u64;
        }
        for &(_, old) in self.pages.range(base..end) {
            old.release();
        }
        self.pages
            .replace_range_within_capacity(base, end, &next_entries)
            .expect("pre-reserved device page slots");
        Ok(base)
    }

    fn find_vacant(&self, start: u64, len: u64) -> Option<u64> {
        let ceiling = if self.stack.top != 0 {
            self.stack
                .reserved_floor(self.stack.limit)
                .min(crate::arch::uaccess::USER_VA_LIMIT)
        } else {
            crate::arch::uaccess::USER_VA_LIMIT
        };
        kernel_core::pmap::find_vacant_range(
            start,
            len,
            PAGE_SIZE as u64,
            ceiling,
            self.pages.range(start..).map(|&(page, _)| page),
        )
    }

    /// Validate a user `[addr, addr + len)` range and return page-aligned `(start, end)`.
    ///
    /// # Errors
    /// `-EINVAL` if `addr` is unaligned, the range overflows, or it leaves the user address space.
    fn checked_user_range(addr: u64, len: u64) -> Result<(u64, u64), i64> {
        if addr & (PAGE_SIZE as u64 - 1) != 0 {
            return Err(-errno::EINVAL);
        }
        let end = addr
            .checked_add(len)
            .and_then(|e| e.checked_next_multiple_of(PAGE_SIZE as u64))
            .ok_or(-errno::EINVAL)?;
        if end > crate::arch::uaccess::USER_VA_LIMIT {
            return Err(-errno::EINVAL);
        }
        Ok((addr, end))
    }

    /// Unmap `[addr, addr + len)` and release owned backing physical frames.
    ///
    /// # Errors
    /// `-EINVAL` for an unaligned, overflowing or out-of-user-space range.
    pub fn munmap(&mut self, addr: u64, len: u64) -> Result<(), i64> {
        if len == 0 {
            return Err(-errno::EINVAL);
        }
        let (start, end) = Self::checked_user_range(addr, len)?;
        self.unmap_range(start, end);
        Ok(())
    }

    /// Update page permissions over `[addr, addr + len)`.
    ///
    /// # Errors
    /// `-EINVAL` for an unaligned, overflowing or out-of-user-space range.
    pub fn mprotect(&mut self, addr: u64, len: u64, prot_bits: u64) -> Result<(), i64> {
        if len == 0 {
            return Ok(());
        }
        let (start, end) = Self::checked_user_range(addr, len)?;
        let flags = prot_to_flags(prot_bits);
        let mut synced_exec = false;
        for (&va, page) in self.pages.range_mut(start..end) {
            let next_flags = if page.flags.contains(MapFlags::NOCACHE) {
                flags | MapFlags::NOCACHE
            } else {
                flags
            };
            Self::update_page_flags(&mut self.page_table, va, page, next_flags)
                .ok_or(-errno::ENOMEM)?;
            if let Some(pa) = page.frame()
                && kernel_core::pmap::needs_icache_sync(page.flags.contains(MapFlags::EXEC), true)
            {
                arch::cache::clean_dcache_pou(mm::phys_to_virt(pa), PAGE_SIZE);
                synced_exec = true;
            }
        }
        if synced_exec {
            arch::cache::invalidate_icache_all_is();
        }
        Ok(())
    }

    /// Resize or relocate an existing virtual memory mapping (`mremap`).
    ///
    /// # Errors
    /// Returns [`VmError::FrameExhausted`] only when reserving destination page-table frames
    /// fails; validation, placement (e.g. blocked in-place growth without `MREMAP_MAYMOVE`),
    /// and kernel-heap failures return [`VmError::Errno`].
    pub fn mremap(
        &mut self,
        old_addr: u64,
        old_size: u64,
        new_size: u64,
        flags: u64,
        new_addr: u64,
    ) -> Result<u64, VmError> {
        let page_sz = PAGE_SIZE as u64;
        if !old_addr.is_multiple_of(page_sz) || new_size == 0 {
            return Err(VmError::Errno(-errno::EINVAL));
        }
        if (flags & !(mremap::MAYMOVE | mremap::FIXED | mremap::DONTUNMAP)) != 0 {
            return Err(VmError::Errno(-errno::EINVAL));
        }
        let fixed = (flags & mremap::FIXED) != 0;
        let maymove = (flags & mremap::MAYMOVE) != 0;
        if (fixed && !maymove) || (flags & mremap::DONTUNMAP) != 0 {
            return Err(VmError::Errno(-errno::EINVAL));
        }

        let old_len = if old_size == 0 { 0 } else { align_up(old_size) };
        let new_len = align_up(new_size);
        let old_end = old_addr
            .checked_add(old_len)
            .ok_or(VmError::Errno(-errno::EFAULT))?;
        if new_len == 0 {
            return Err(VmError::Errno(-errno::ENOMEM));
        }

        let first_page = self.pages.get(old_addr).copied();
        if old_len > 0 && first_page.is_none() {
            return Err(VmError::Errno(-errno::EFAULT));
        }
        if new_len > old_len
            && self
                .pages
                .range(old_addr..old_end)
                .any(|(_, page)| page.file_backed)
        {
            // File-backed snapshot mappings cannot synthesize new file pages on mremap growth;
            // shrinking and moving existing pages remain supported.
            return Err(VmError::Errno(-errno::ENOMEM));
        }
        let grow_flags = first_page
            .map_or(MapFlags::USER | MapFlags::READ | MapFlags::WRITE, |p| {
                p.flags
            });

        if !fixed && new_len <= old_len {
            self.unmap_range(old_addr + new_len, old_end);
            return Ok(old_addr);
        }

        if !fixed && new_len > old_len {
            if let Some(new_end) = kernel_core::pmap::extent_end(
                old_addr,
                new_len,
                crate::arch::uaccess::USER_VA_LIMIT,
            ) && !self.pages.has_any_in(old_end, new_end)
            {
                self.reserve_zeroed_range(old_end, new_end, grow_flags)
                    .map_err(VmError::Errno)?;
                if old_end == self.mmap_cursor {
                    self.mmap_cursor = new_end;
                }
                return Ok(old_addr);
            }
            if !maymove {
                return Err(VmError::Errno(-errno::ENOMEM));
            }
        }

        self.mremap_move(old_addr, old_len, new_len, fixed, new_addr, grow_flags)
    }

    fn mremap_move(
        &mut self,
        old_addr: u64,
        old_len: u64,
        new_len: u64,
        fixed: bool,
        new_addr: u64,
        grow_flags: MapFlags,
    ) -> Result<u64, VmError> {
        let page_sz = PAGE_SIZE as u64;
        let old_end = old_addr + old_len;
        let dst_base = if fixed {
            if !new_addr.is_multiple_of(page_sz) {
                return Err(VmError::Errno(-errno::EINVAL));
            }
            new_addr
        } else {
            self.find_vacant(self.mmap_cursor, new_len)
                .ok_or(VmError::Errno(-errno::ENOMEM))?
        };
        let dst_end = dst_base
            .checked_add(new_len)
            .ok_or(VmError::Errno(-errno::ENOMEM))?;
        if dst_end > crate::arch::uaccess::USER_VA_LIMIT
            || (dst_end > old_addr && dst_base < old_end)
        {
            return Err(VmError::Errno(-errno::EINVAL));
        }

        let staged_capacity =
            usize::try_from(new_len / page_sz).map_err(|_| VmError::Errno(-errno::ENOMEM))?;
        let mut next_entries = Vec::new();
        next_entries
            .try_reserve(staged_capacity)
            .map_err(|_| VmError::Errno(-errno::ENOMEM))?;
        // Reserve metadata capacity for every destination page before reserving page tables
        // or exposing any new leaf so publication cannot fail or panic on heap OOM (#50).
        self.pages
            .try_reserve(staged_capacity)
            .map_err(|_| VmError::Errno(-errno::ENOMEM))?;
        let copied_len = old_len.min(new_len);
        self.reserve_remap(dst_base, old_addr, copied_len)?;
        let mut off = 0;
        let mut synced_exec = false;
        while off < new_len {
            let dst = dst_base + off;
            let next = if off < copied_len {
                self.pages.get(old_addr + off).copied()
            } else {
                Some(VmPage {
                    backing: Backing::Lazy,
                    flags: normalize_flags(grow_flags),
                    owned: true,
                    cow: false,
                    file_backed: false,
                })
            };
            if let Some(page) = next {
                if let Some(pa) = page.frame() {
                    if kernel_core::pmap::needs_icache_sync(
                        page.flags.contains(MapFlags::EXEC),
                        true,
                    ) {
                        arch::cache::clean_dcache_pou(mm::phys_to_virt(pa), PAGE_SIZE);
                        synced_exec = true;
                    }
                    // All resident destination leaves have reserved page tables.
                    self.page_table
                        .map_page(dst, pa, page.hardware_flags())
                        .expect("reserved remap leaf");
                }
                next_entries.push((dst, page));
            }
            off += page_sz;
        }
        if synced_exec {
            arch::cache::invalidate_icache_all_is();
        }
        // Release overwritten destination pages in one linear scan, unmapping any leaf
        // that was not replaced by a resident source page above.
        let mut next_idx = 0usize;
        for &(dst, old) in self.pages.range(dst_base..dst_end) {
            while next_idx < next_entries.len() && next_entries[next_idx].0 < dst {
                next_idx += 1;
            }
            let replaced_by_resident = next_idx < next_entries.len()
                && next_entries[next_idx].0 == dst
                && next_entries[next_idx].1.frame().is_some();
            if !replaced_by_resident {
                let _ = self.page_table.unmap_page(dst);
            }
            old.release();
        }
        self.pages
            .replace_range_within_capacity(dst_base, dst_end, &next_entries)
            .expect("pre-reserved remap page slots");
        // Transfer source references to the staged destination; do not free them.
        for (src, page) in self.pages.drain_range(old_addr, old_addr + copied_len) {
            if page.frame().is_some() {
                let _ = self.page_table.unmap_page(src);
            } else {
                self.page_table.release_empty_tables(src);
            }
        }
        if new_len < old_len {
            self.unmap_range(old_addr + new_len, old_end);
        }
        if !fixed {
            self.mmap_cursor = dst_end;
        }
        Ok(dst_base)
    }

    /// Allocate every page table needed for resident source pages before any
    /// destination leaf is visible to another thread.
    fn reserve_remap(
        &mut self,
        dst_base: u64,
        old_addr: u64,
        copied_len: u64,
    ) -> Result<(), VmError> {
        for &(va, _) in self
            .pages
            .range(old_addr..old_addr + copied_len)
            .filter(|(_, page)| page.frame().is_some())
        {
            let destination = dst_base + (va - old_addr);
            if self.page_table.reserve_tables(destination).is_none() {
                for &(previous, _) in self
                    .pages
                    .range(old_addr..va)
                    .filter(|(_, page)| page.frame().is_some())
                {
                    self.page_table
                        .release_empty_tables(dst_base + (previous - old_addr));
                }
                return Err(VmError::FrameExhausted);
            }
        }
        Ok(())
    }

    fn reserve_zeroed_range(&mut self, start: u64, end: u64, flags: MapFlags) -> Result<(), i64> {
        if start >= end {
            return Ok(());
        }
        let count =
            usize::try_from((end - start) / PAGE_SIZE as u64).map_err(|_| -errno::ENOMEM)?;
        let page = VmPage {
            backing: Backing::Lazy,
            flags: normalize_flags(flags),
            owned: true,
            cow: false,
            file_backed: false,
        };
        self.pages
            .try_insert_range(start, count, PAGE_SIZE as u64, page)
            .map_err(|_| -errno::ENOMEM)
    }

    fn unmap_range(&mut self, start: u64, end: u64) {
        for (page_va, page) in self.pages.drain_range(start, end) {
            if page.frame().is_some() {
                let _ = self.page_table.unmap_page(page_va);
            } else {
                self.page_table.release_empty_tables(page_va);
            }
            page.release();
        }
    }

    fn unmap_single(&mut self, page_va: u64) {
        if let Some(page) = self.pages.remove(page_va) {
            if page.frame().is_some() {
                let _ = self.page_table.unmap_page(page_va);
            } else {
                self.page_table.release_empty_tables(page_va);
            }
            page.release();
        }
    }
}

impl Drop for VmSpace {
    fn drop(&mut self) {
        for page in self.pages.values() {
            page.release();
        }
        self.pages.clear();
    }
}

/// Stage owned zeroed physical frames outside any `VmSpace` lock and fill them from `read_into`,
/// returning one `Option<u64>` per page (`None` marks a whole page past EOF that raises `SIGBUS`).
///
/// Cleans D-cache to `PoU` and broadcasts I-cache invalidation when `PROT_EXEC` is requested.
/// On any error, frees every frame already allocated (#47).
///
/// # Errors
/// Returns `-ENOMEM`, `-EOVERFLOW`, or any I/O error from `read_into`.
pub fn stage_file_frames<F>(
    total_pages: usize,
    populated_pages: usize,
    populated_bytes: usize,
    prot_bits: u64,
    read_into: F,
) -> Result<Vec<Option<u64>>, i64>
where
    F: FnOnce(&mut dyn FnMut(usize, &[u8]) -> Result<(), i64>) -> Result<usize, i64>,
{
    let mut frames: Vec<Option<u64>> = Vec::new();
    frames
        .try_reserve_exact(total_pages)
        .map_err(|_| -errno::ENOMEM)?;
    for _ in 0..populated_pages {
        let Some(pa) = mm::alloc_user_frame() else {
            free_staged_frames(&frames);
            return Err(-errno::ENOMEM);
        };
        frames.push(Some(pa));
    }
    frames.resize(total_pages, None);

    let mut actual_bytes = 0usize;
    if populated_bytes > 0 {
        let mut sink = |pos: usize, chunk: &[u8]| -> Result<(), i64> {
            let mut written = 0usize;
            while written < chunk.len() {
                let cur = pos.checked_add(written).ok_or(-errno::EOVERFLOW)?;
                if cur >= populated_bytes {
                    break;
                }
                let page_idx = cur / PAGE_SIZE;
                let page_off = cur % PAGE_SIZE;
                let Some(Some(pa)) = frames.get(page_idx).copied() else {
                    break;
                };
                let take = (PAGE_SIZE - page_off)
                    .min(chunk.len() - written)
                    .min(populated_bytes - cur);
                let dst = (mm::phys_to_virt(pa) + page_off) as *mut u8;
                // SAFETY: `pa` is a freshly allocated, uniquely owned 4 KiB frame in `PhysMap`,
                // and `page_off + take <= PAGE_SIZE`.
                unsafe {
                    core::ptr::copy_nonoverlapping(chunk.as_ptr().add(written), dst, take);
                }
                written += take;
                actual_bytes = actual_bytes.max(cur + take);
            }
            Ok(())
        };
        if let Err(err) = read_into(&mut sink) {
            free_staged_frames(&frames);
            return Err(err);
        }
    }

    let actual_pages = actual_bytes.div_ceil(PAGE_SIZE).min(populated_pages);
    for slot in &mut frames[actual_pages..populated_pages] {
        if let Some(pa) = slot.take() {
            mm::free_frame(pa);
        }
    }

    if (prot_bits & prot::EXEC) != 0 && actual_pages > 0 {
        for pa in frames[..actual_pages].iter().flatten() {
            arch::cache::clean_dcache_pou(mm::phys_to_virt(*pa), PAGE_SIZE);
        }
        arch::cache::invalidate_icache_all_is();
    }
    Ok(frames)
}

/// Release every owned physical frame in a staged file-mmap vector that was not published (#47).
pub fn free_staged_frames(frames: &[Option<u64>]) {
    for &pa in frames.iter().flatten() {
        mm::free_frame(pa);
    }
}

fn prot_to_flags(prot_bits: u64) -> MapFlags {
    let mut flags = MapFlags::USER;
    if (prot_bits & prot::READ) != 0 {
        flags |= MapFlags::READ;
    }
    if (prot_bits & prot::WRITE) != 0 {
        flags |= MapFlags::WRITE;
    }
    if (prot_bits & prot::EXEC) != 0 {
        flags |= MapFlags::EXEC;
    }
    normalize_flags(flags)
}

fn normalize_flags(mut flags: MapFlags) -> MapFlags {
    let (read, _) = kernel_core::pmap::normalize_permissions(
        flags.contains(MapFlags::READ),
        flags.contains(MapFlags::WRITE),
    );
    if read {
        flags |= MapFlags::READ;
    }
    flags
}

fn user_write_permitted(flags: MapFlags, cow: bool) -> bool {
    kernel_core::pmap::user_write_permitted(
        flags.contains(MapFlags::USER),
        flags.contains(MapFlags::READ),
        flags.contains(MapFlags::WRITE),
        cow,
    )
}

const fn align_down(addr: u64) -> u64 {
    addr & !(PAGE_SIZE as u64 - 1)
}

const fn align_up(addr: u64) -> u64 {
    addr.saturating_add(PAGE_SIZE as u64 - 1) & !(PAGE_SIZE as u64 - 1)
}
