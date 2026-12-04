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
use alloc::{collections::BTreeMap, vec::Vec};
use kernel_core::{
    abi::{auxv, errno, mremap, prot},
    elf::{self, ElfError, ElfImage},
    frame::PAGE_SIZE,
};

/// Top of initial EL0 user stack (256 KiB below this address).
pub const USER_STACK_TOP: u64 = 0x0000_007f_fff0_0000;
/// Read+execute signal return trampoline page (`mov x8, #139; svc #0`) mapped in every EL0 space.
pub const SIGRETURN_TRAMPOLINE_VA: u64 = 0x0000_007f_fff8_0000;
/// Initial EL0 user stack size (256 KiB).
pub const USER_STACK_SIZE: u64 = 256 * 1024;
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

/// One mapped 4 KiB page inside a [`VmSpace`].
#[derive(Debug, Clone, Copy)]
struct VmPage {
    pa: u64,
    flags: MapFlags,
    owned: bool,
    cow: bool,
}

/// Owned EL0 virtual address space tracking mapped physical frames, `brk`, and `mmap` regions.
pub struct VmSpace {
    page_table: PageTable,
    pages: BTreeMap<u64, VmPage>,
    brk_start: u64,
    brk_current: u64,
    mmap_cursor: u64,
}

impl VmSpace {
    /// Allocate an empty user address space.
    #[must_use]
    pub fn new() -> Option<Self> {
        Some(Self {
            page_table: PageTable::new()?,
            pages: BTreeMap::new(),
            brk_start: 0,
            brk_current: 0,
            mmap_cursor: MMAP_BASE,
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

    /// Number of resident 4 KiB user pages currently mapped in this address space.
    #[must_use]
    pub fn mapped_page_count(&self) -> usize {
        self.pages.len()
    }

    /// Copy-on-Write clone all mapped user pages into an independent child [`VmSpace`] for `fork()`.
    ///
    /// Read-only pages (`.text`, `.rodata`) are shared directly with zero copying; writable
    /// pages are downgraded to read-only in both parent and child and copied lazily on write.
    #[must_use]
    pub fn clone_cow(&mut self) -> Option<Self> {
        let mut child = Self::new()?;
        child.brk_start = self.brk_start;
        child.brk_current = self.brk_current;
        child.mmap_cursor = self.mmap_cursor;

        for (&page_va, page) in &mut self.pages {
            if !page.owned {
                child.page_table.map_page(page_va, page.pa, page.flags)?;
                child.pages.insert(page_va, *page);
                continue;
            }
            let is_writable = page.flags.contains(MapFlags::WRITE);
            let hw_flags = if is_writable {
                page.flags - MapFlags::WRITE
            } else {
                page.flags
            };
            if is_writable && !page.cow {
                self.page_table.update_flags(page_va, hw_flags)?;
            }
            page.cow = true;
            child.page_table.map_page(page_va, page.pa, hw_flags)?;
            mm::inc_frame_ref(page.pa);
            child.pages.insert(
                page_va,
                VmPage {
                    pa: page.pa,
                    flags: page.flags,
                    owned: true,
                    cow: true,
                },
            );
        }
        Some(child)
    }

    /// Recheck a leaf after synchronizing with concurrent VM updates.
    pub fn retry_user_fault(&mut self, va: u64, write: bool, execute: bool) -> bool {
        if write && self.resolve_cow_fault(va) {
            return true;
        }
        self.page_table.user_access_permitted(va, write, execute)
    }

    /// Resolve a Copy-on-Write write permission fault at `fault_va`.
    ///
    /// Returns `true` if the faulting page was a writable `CoW` page and has now been
    /// privatized/made writable so the faulting instruction can be retried.
    pub fn resolve_cow_fault(&mut self, fault_va: u64) -> bool {
        let page_va = align_down(fault_va);
        let Some(&page) = self.pages.get(&page_va) else {
            return false;
        };
        if !user_write_permitted(page.flags, false) {
            return false;
        }
        if !page.cow {
            // A sibling thread sharing this `VmSpace` already resolved the CoW fault concurrently.
            arch::pmap::tlbi_all();
            return self.page_table.user_write_permitted(page_va);
        }
        if mm::frame_ref_count(page.pa) <= 1 {
            if self.page_table.update_flags(page_va, page.flags).is_none() {
                return false;
            }
            if let Some(entry) = self.pages.get_mut(&page_va) {
                entry.cow = false;
            }
            return self.page_table.user_write_permitted(page_va);
        }
        let Some(new_pa) = mm::alloc_zeroed_frame() else {
            return false;
        };
        let src_ptr = mm::phys_to_virt(page.pa) as *const u8;
        let dst_ptr = mm::phys_to_virt(new_pa) as *mut u8;
        // SAFETY: Both `page.pa` and `new_pa` are valid 4 KiB kernel-owned frames in `PhysMap`.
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
            mm::free_frame(new_pa);
            return false;
        }
        if let Some(entry) = self.pages.get_mut(&page_va) {
            entry.pa = new_pa;
            entry.cow = false;
        }
        mm::free_frame(page.pa);
        self.page_table.user_write_permitted(page_va)
    }

    /// Map one zeroed 4 KiB user page at `va_page` with `flags` (upgrading flags if already mapped).
    pub fn ensure_page(&mut self, va_page: u64, flags: MapFlags) -> Option<u64> {
        let aligned = align_down(va_page);
        let flags = normalize_flags(flags);
        if let Some(&existing) = self.pages.get(&aligned) {
            let merged = normalize_flags(existing.flags | flags);
            self.set_page_flags(aligned, merged)?;
            return Some(existing.pa);
        }
        let pa = mm::alloc_zeroed_frame()?;
        if self.page_table.map_page(aligned, pa, flags).is_none() {
            mm::free_frame(pa);
            return None;
        }
        self.pages.insert(
            aligned,
            VmPage {
                pa,
                flags,
                owned: true,
                cow: false,
            },
        );
        Some(pa)
    }

    fn set_page_flags(&mut self, va: u64, flags: MapFlags) -> Option<()> {
        Self::update_page_flags(&mut self.page_table, va, self.pages.get_mut(&va)?, flags)
    }

    fn update_page_flags(
        page_table: &mut PageTable,
        va: u64,
        page: &mut VmPage,
        flags: MapFlags,
    ) -> Option<()> {
        let existing = *page;
        let flags = normalize_flags(flags);
        let cow = kernel_core::pmap::needs_cow(
            existing.owned,
            existing.owned && mm::frame_ref_count(existing.pa) > 1,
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
    pub fn map_zeroed_range(&mut self, start_va: u64, len: u64, flags: MapFlags) -> Option<()> {
        if len == 0 {
            return Some(());
        }
        let mut page = align_down(start_va);
        let end = align_up(start_va.checked_add(len)?);
        let mut changed: Vec<(u64, Option<VmPage>)> = Vec::new();
        let count = usize::try_from((end - page) / PAGE_SIZE as u64).ok()?;
        changed.try_reserve(count).ok()?;
        while page < end {
            let previous = self.pages.get(&page).copied();
            if self.ensure_page(page, flags).is_none() {
                for (va, old) in changed.into_iter().rev() {
                    if let Some(old) = old {
                        let hw = if old.cow {
                            old.flags - MapFlags::WRITE
                        } else {
                            old.flags
                        };
                        let _ = self.page_table.update_flags(va, hw);
                        self.pages.insert(va, old);
                    } else {
                        self.unmap_single(va);
                    }
                }
                return None;
            }
            changed.push((page, previous));
            page += PAGE_SIZE as u64;
        }
        Some(())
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
            let entry = self.pages.get(&page)?;
            if !image_init && !entry.flags.contains(MapFlags::WRITE) {
                return None;
            }
            if entry.cow && !self.resolve_cow_fault(page) {
                return None;
            }
            page = page.checked_add(PAGE_SIZE as u64)?;
        }
        while !data.is_empty() {
            let page_va = align_down(va);
            let page_off = usize::try_from(va & (PAGE_SIZE as u64 - 1)).ok()?;
            let pa = self.pages.get(&page_va)?.pa;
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
    /// Returns [`ElfError`] if ELF parsing fails or memory allocation is exhausted.
    pub fn load_elf(&mut self, elf_bytes: &[u8]) -> Result<LoadedElf, ElfError> {
        // Build in a separate address space so every failure drops all partial mappings.
        if !self.pages.is_empty() {
            return Err(ElfError::InvalidSegment);
        }
        let mut staged = Self::new().ok_or(ElfError::InvalidSegment)?;
        let loaded = staged.load_elf_inner(elf_bytes)?;
        *self = staged;
        Ok(loaded)
    }

    fn load_elf_inner(&mut self, elf_bytes: &[u8]) -> Result<LoadedElf, ElfError> {
        let image: ElfImage = elf::parse(elf_bytes)?;
        for seg in image.segments() {
            let mut flags = MapFlags::USER | MapFlags::READ;
            if seg.write {
                flags |= MapFlags::WRITE;
            }
            if seg.exec {
                flags |= MapFlags::EXEC;
            }
            self.map_zeroed_range(seg.vaddr, seg.memsz as u64, flags)
                .ok_or(ElfError::InvalidSegment)?;
            let src = &elf_bytes[seg.offset..seg.offset + seg.filesz];
            self.write_image_bytes(seg.vaddr, src)
                .ok_or(ElfError::InvalidSegment)?;

            // Bare-metal Cortex-A53 requirement: clean PIPT D-cache to PoU for executable pages,
            // then broadcast `ic ialluis` once below to clear all VIPT L1 I-cache color aliases.
            if seg.exec {
                let mut page = align_down(seg.vaddr);
                let end = align_up(seg.vaddr + seg.memsz as u64);
                while page < end {
                    if let Some(p) = self.pages.get(&page) {
                        arch::cache::clean_dcache_pou(mm::phys_to_virt(p.pa), PAGE_SIZE);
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

    /// Map the EL0 stack and populate `argc`, `argv`, `envp`, and `auxv` for `musl` `_start`.
    pub fn setup_user_stack(
        &mut self,
        argv: &[&str],
        envp: &[&str],
        loaded: LoadedElf,
        random16: [u8; 16],
    ) -> Option<u64> {
        let stack_bottom = USER_STACK_TOP - USER_STACK_SIZE;
        self.map_zeroed_range(
            stack_bottom,
            USER_STACK_SIZE,
            MapFlags::USER | MapFlags::READ | MapFlags::WRITE,
        )?;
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
        self.write_user_bytes(random_va, &random16)?;

        // 2. Push NUL-terminated envp and argv strings.
        let mut env_ptrs = Vec::with_capacity(envp.len());
        for &env in envp.iter().rev() {
            let bytes = env.as_bytes();
            sp -= (bytes.len() + 1) as u64;
            self.write_user_bytes(sp, bytes)?;
            self.write_user_bytes(sp + bytes.len() as u64, &[0])?;
            env_ptrs.push(sp);
        }
        env_ptrs.reverse();

        let mut arg_ptrs = Vec::with_capacity(argv.len());
        for &arg in argv.iter().rev() {
            let bytes = arg.as_bytes();
            sp -= (bytes.len() + 1) as u64;
            self.write_user_bytes(sp, bytes)?;
            self.write_user_bytes(sp + bytes.len() as u64, &[0])?;
            arg_ptrs.push(sp);
        }
        arg_ptrs.reverse();

        // 3. Build auxiliary vector, envp pointers, argv pointers, and argc (16-byte aligned SP).
        let aux_entries: [(u64, u64); 12] = [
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
        let total_words = 1 + arg_ptrs.len() + 1 + env_ptrs.len() + 1 + aux_entries.len() * 2;
        sp &= !0xf;
        let frame_bytes = (total_words * 8) as u64;
        sp -= frame_bytes;
        if !sp.is_multiple_of(16) {
            sp -= 8;
        }

        let mut cursor = sp;
        let mut push_u64 = |val: u64| -> Option<()> {
            self.write_user_bytes(cursor, &val.to_le_bytes())?;
            cursor += 8;
            Some(())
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

        Some(sp)
    }

    /// Adjust the process heap break (`brk`), returning the current break address.
    pub fn set_brk(&mut self, requested: u64) -> u64 {
        if requested == 0 || requested < self.brk_start {
            return self.brk_current;
        }
        let new_end = align_up(requested);
        if new_end > self.brk_current {
            let len = new_end - self.brk_current;
            if self
                .map_zeroed_range(
                    self.brk_current,
                    len,
                    MapFlags::USER | MapFlags::READ | MapFlags::WRITE,
                )
                .is_none()
            {
                return self.brk_current;
            }
            self.brk_current = new_end;
        } else if new_end < self.brk_current {
            let mut page = new_end;
            while page < self.brk_current {
                self.unmap_single(page);
                page += PAGE_SIZE as u64;
            }
            self.brk_current = new_end;
        }
        self.brk_current
    }

    /// Allocate and map an anonymous `mmap` region.
    pub fn mmap_anon(
        &mut self,
        addr_hint: u64,
        len: u64,
        prot_bits: u64,
        fixed: bool,
    ) -> Option<u64> {
        let aligned_len = len.max(1).checked_next_multiple_of(PAGE_SIZE as u64)?;
        let flags = prot_to_flags(prot_bits);
        let base = if fixed && addr_hint != 0 {
            align_down(addr_hint)
        } else {
            self.find_vacant(self.mmap_cursor, aligned_len)?
        };
        let end = base.checked_add(aligned_len)?;
        if end > crate::arch::uaccess::USER_VA_LIMIT {
            return None;
        }
        self.map_zeroed_range(base, aligned_len, flags)?;
        if !fixed || addr_hint == 0 {
            self.mmap_cursor = end;
        }
        Some(base)
    }

    /// Map a contiguous physical device/framebuffer range (`owned = false`) into user space.
    pub fn mmap_device(
        &mut self,
        addr_hint: u64,
        len: u64,
        phys_base: u64,
        prot_bits: u64,
        fixed: bool,
        nocache: bool,
    ) -> Option<u64> {
        let aligned_len = len.max(1).checked_next_multiple_of(PAGE_SIZE as u64)?;
        let mut flags = prot_to_flags(prot_bits);
        if nocache {
            flags |= MapFlags::NOCACHE;
        }
        let base = if fixed && addr_hint != 0 {
            align_down(addr_hint)
        } else {
            self.find_vacant(self.mmap_cursor, aligned_len)?
        };
        let end = base.checked_add(aligned_len)?;
        if end > crate::arch::uaccess::USER_VA_LIMIT {
            return None;
        }
        if !fixed || addr_hint == 0 {
            self.mmap_cursor = end;
        }
        let mut offset = 0u64;
        while offset < aligned_len {
            let va = base.checked_add(offset)?;
            let pa = align_down(phys_base.checked_add(offset)?);
            self.unmap_single(va);
            self.page_table.map_page(va, pa, flags)?;
            self.pages.insert(
                va,
                VmPage {
                    pa,
                    flags,
                    owned: false,
                    cow: false,
                },
            );
            offset += PAGE_SIZE as u64;
        }
        Some(base)
    }

    fn find_vacant(&self, start: u64, len: u64) -> Option<u64> {
        kernel_core::pmap::find_vacant_range(
            start,
            len,
            PAGE_SIZE as u64,
            crate::arch::uaccess::USER_VA_LIMIT,
            self.pages.range(start..).map(|(&page, _)| page),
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
        while let Some((&page, _)) = self.pages.range(start..end).next() {
            self.unmap_single(page);
        }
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
        for (&va, page) in self.pages.range_mut(start..end) {
            let next_flags = if page.flags.contains(MapFlags::NOCACHE) {
                flags | MapFlags::NOCACHE
            } else {
                flags
            };
            Self::update_page_flags(&mut self.page_table, va, page, next_flags)
                .ok_or(-errno::ENOMEM)?;
        }
        Ok(())
    }

    /// Resize or relocate an existing virtual memory mapping (`mremap`).
    ///
    /// # Errors
    /// Returns `-EINVAL`, `-EFAULT`, or `-ENOMEM`.
    pub fn mremap(
        &mut self,
        old_addr: u64,
        old_size: u64,
        new_size: u64,
        flags: u64,
        new_addr: u64,
    ) -> Result<u64, i64> {
        let page_sz = PAGE_SIZE as u64;
        if !old_addr.is_multiple_of(page_sz) || new_size == 0 {
            return Err(-errno::EINVAL);
        }
        if (flags & !(mremap::MAYMOVE | mremap::FIXED | mremap::DONTUNMAP)) != 0 {
            return Err(-errno::EINVAL);
        }
        let fixed = (flags & mremap::FIXED) != 0;
        let maymove = (flags & mremap::MAYMOVE) != 0;
        if (fixed && !maymove) || (flags & mremap::DONTUNMAP) != 0 {
            return Err(-errno::EINVAL);
        }

        let old_len = if old_size == 0 { 0 } else { align_up(old_size) };
        let new_len = align_up(new_size);
        let old_end = old_addr.checked_add(old_len).ok_or(-errno::EFAULT)?;
        if new_len == 0 {
            return Err(-errno::ENOMEM);
        }

        let first_page = self.pages.get(&old_addr).copied();
        if old_len > 0 && first_page.is_none() {
            return Err(-errno::EFAULT);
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
            ) && self.pages.range(old_end..new_end).next().is_none()
            {
                self.map_zeroed_rollback(old_end, new_end, grow_flags)?;
                if old_end == self.mmap_cursor {
                    self.mmap_cursor = new_end;
                }
                return Ok(old_addr);
            }
            if !maymove {
                return Err(-errno::ENOMEM);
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
    ) -> Result<u64, i64> {
        let page_sz = PAGE_SIZE as u64;
        let old_end = old_addr + old_len;
        let dst_base = if fixed {
            if !new_addr.is_multiple_of(page_sz) {
                return Err(-errno::EINVAL);
            }
            new_addr
        } else {
            self.find_vacant(self.mmap_cursor, new_len)
                .ok_or(-errno::ENOMEM)?
        };
        let dst_end = dst_base.checked_add(new_len).ok_or(-errno::ENOMEM)?;
        if dst_end > crate::arch::uaccess::USER_VA_LIMIT
            || (dst_end > old_addr && dst_base < old_end)
        {
            return Err(-errno::EINVAL);
        }

        // Staged leaves are visible to siblings; writes to copied leaves affect the source frame,
        // so all fallible allocation happens before the first leaf is installed.
        let mut staged: Vec<(u64, Option<VmPage>, Option<VmPage>, bool)> = Vec::new();
        let copied_len = old_len.min(new_len);
        let source_count = self.pages.range(old_addr..old_addr + copied_len).count();
        let destination_count = self.pages.range(dst_base..dst_end).count();
        let growth_count =
            usize::try_from((new_len - copied_len) / page_sz).map_err(|_| -errno::ENOMEM)?;
        let capacity = source_count
            .checked_add(destination_count)
            .and_then(|n| n.checked_add(growth_count))
            .ok_or(-errno::ENOMEM)?;
        staged.try_reserve(capacity).map_err(|_| -errno::ENOMEM)?;
        // Allocate every growth frame and destination page table before the
        // first destination leaf becomes visible: once a sibling thread can
        // write through a staged alias, nothing may fail and roll back.
        let growth = self.reserve_remap(dst_base, old_addr, copied_len, new_len, growth_count)?;
        let mut growth = growth.into_iter();
        let mut off = 0;
        while off < new_len {
            let dst = dst_base + off;
            let previous = self.pages.get(&dst).copied();
            let mut allocated = false;
            let next = if off < old_len.min(new_len) {
                self.pages.get(&(old_addr + off)).copied()
            } else if let Some(pa) = growth.next() {
                allocated = true;
                Some(VmPage {
                    pa,
                    flags: normalize_flags(grow_flags),
                    owned: true,
                    cow: false,
                })
            } else {
                // Unreachable: `growth_count` covers every page past `copied_len`.
                self.rollback_remap(&staged);
                return Err(-errno::ENOMEM);
            };
            if let Some(page) = next {
                let hw = if page.cow {
                    page.flags - MapFlags::WRITE
                } else {
                    page.flags
                };
                if self.page_table.map_page(dst, page.pa, hw).is_none() {
                    // Unreachable after `reserve_tables`; kept as a safe fallback.
                    if allocated {
                        mm::free_frame(page.pa);
                    }
                    growth.by_ref().for_each(mm::free_frame);
                    self.rollback_remap(&staged);
                    return Err(-errno::ENOMEM);
                }
            } else if previous.is_some() {
                // Defer holes until commit, keeping the old table available for rollback.
            }
            if previous.is_some() || next.is_some() {
                staged.push((dst, previous, next, allocated));
            }
            off += page_sz;
        }
        for (dst, previous, next, _) in staged {
            if let Some(old) = previous {
                self.pages.remove(&dst);
                if next.is_none() {
                    let _ = self.page_table.unmap_page(dst);
                }
                if old.owned {
                    mm::free_frame(old.pa);
                }
            }
            if let Some(page) = next {
                self.pages.insert(dst, page);
            }
        }
        // Transfer source references to the staged destination; do not free them.
        let mut off = 0;
        while off < old_len.min(new_len) {
            let src = old_addr + off;
            if self.pages.remove(&src).is_some() {
                let _ = self.page_table.unmap_page(src);
            }
            off += page_sz;
        }
        if new_len < old_len {
            self.unmap_range(old_addr + new_len, old_end);
        }
        if !fixed {
            self.mmap_cursor = dst_end;
        }
        Ok(dst_base)
    }

    /// Allocate `growth_count` zeroed frames and the page tables for every
    /// destination page that will receive a leaf (copied pages present in the
    /// source, and all growth pages). On failure, free the frames and any
    /// tables this preflight left empty.
    fn reserve_remap(
        &mut self,
        dst_base: u64,
        old_addr: u64,
        copied_len: u64,
        new_len: u64,
        growth_count: usize,
    ) -> Result<Vec<u64>, i64> {
        let page_sz = PAGE_SIZE as u64;
        let mut growth: Vec<u64> = Vec::new();
        growth
            .try_reserve(growth_count)
            .map_err(|_| -errno::ENOMEM)?;
        let release = |frames: &[u64]| frames.iter().for_each(|&pa| mm::free_frame(pa));
        for _ in 0..growth_count {
            let Some(pa) = mm::alloc_zeroed_frame() else {
                release(&growth);
                return Err(-errno::ENOMEM);
            };
            growth.push(pa);
        }
        let installs = |pages: &BTreeMap<u64, VmPage>, off: u64| {
            off >= copied_len || pages.contains_key(&(old_addr + off))
        };
        let mut off = 0;
        while off < new_len {
            if installs(&self.pages, off)
                && self.page_table.reserve_tables(dst_base + off).is_none()
            {
                let mut undo = 0;
                while undo < off {
                    if installs(&self.pages, undo) {
                        self.page_table.release_empty_tables(dst_base + undo);
                    }
                    undo += page_sz;
                }
                release(&growth);
                return Err(-errno::ENOMEM);
            }
            off += page_sz;
        }
        Ok(growth)
    }

    fn rollback_remap(&mut self, staged: &[(u64, Option<VmPage>, Option<VmPage>, bool)]) {
        for &(va, previous, next, allocated) in staged.iter().rev() {
            if next.is_some() {
                if let Some(old) = previous {
                    let hw = if old.cow {
                        old.flags - MapFlags::WRITE
                    } else {
                        old.flags
                    };
                    // The staged leaf keeps its page-table hierarchy allocated.
                    let _ = self.page_table.map_page(va, old.pa, hw);
                } else {
                    let _ = self.page_table.unmap_page(va);
                }
            }
            if allocated && let Some(page) = next {
                mm::free_frame(page.pa);
            }
        }
    }

    fn map_zeroed_rollback(&mut self, start: u64, end: u64, flags: MapFlags) -> Result<(), i64> {
        let page_sz = PAGE_SIZE as u64;
        let mut page = start;
        while page < end {
            if self.ensure_page(page, flags).is_none() {
                self.unmap_range(start, page);
                return Err(-errno::ENOMEM);
            }
            page += page_sz;
        }
        Ok(())
    }

    fn unmap_range(&mut self, start: u64, end: u64) {
        let page_sz = PAGE_SIZE as u64;
        let mut page = start;
        while page < end {
            self.unmap_single(page);
            page += page_sz;
        }
    }

    fn unmap_single(&mut self, page_va: u64) {
        if let Some(page) = self.pages.remove(&page_va) {
            let _ = self.page_table.unmap_page(page_va);
            if page.owned {
                mm::free_frame(page.pa);
            }
        }
    }
}

impl Drop for VmSpace {
    fn drop(&mut self) {
        for page in self.pages.values() {
            if page.owned {
                mm::free_frame(page.pa);
            }
        }
        self.pages.clear();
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
