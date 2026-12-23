//! Per-process address spaces (ADR 0005, contract K3).
//!
//! A process's user window is `USER_BASE..USER_END`: 128 GiB under PML4 slot `USER_SLOT`.
//! The process owns the PDPT of that slot, and one page directory for each gigabyte and one
//! page table for each 2 MiB it has touched. The region map
//! ([`kernel_core::vmspace::VmSpace`]) holds the reservations, the protections and the commit
//! charge, so a reservation has no table and no frame. A frame comes from the pool when a
//! committed page is first touched.
//!
//! Every table and frame lies below [`IDENTITY_END`], so the kernel reaches any space through
//! the identity map, installed or not. That is how a fork or an ELF load fills a space before it
//! is installed. The installed space is also reachable through user addresses, which is how the
//! dispatcher reads and writes the current process (see `user::user_buffer`).
#![expect(
    unsafe_code,
    reason = "Page tables and frames are reached through physical addresses, and CR3 is reloaded"
)]

use alloc::{collections::BTreeSet, vec::Vec};
use core::{
    arch::asm,
    ptr::{addr_of, addr_of_mut, copy_nonoverlapping},
};

use kernel_core::filemap::{FileId, FileRuns, Run};
use kernel_core::stack;
use kernel_core::vmspace::{
    Placement, Prot, Region, VmError, VmSpace, X86_PTE_PRESENT, X86_PTE_SHARED, X86_PTE_USER,
    X86_PTE_WRITE, x86_indices, x86_leaf_flags,
};

use super::{fail, fs, gop, lazy, user};

const PAGE: usize = 4096;
/// Bits of a table entry that hold the address of the next table or the frame.
const ADDRESS: u64 = 0x000f_ffff_ffff_f000;
/// Bit 63 of a leaf entry: instruction fetch is forbidden.
const NX: u64 = 1 << 63;
/// Accessed and dirty bits, which the CPU sets and a copy does not keep.
const ACCESSED_DIRTY: u64 = (1 << 5) | (1 << 6);
/// PML4 slot of the user window. Slot 0 holds the identity map and the device apertures, and
/// slot 1 the lazy heap, so slot 2 belongs to user space alone.
const USER_SLOT: usize = 2;
/// Start of the user window: the first address of [`USER_SLOT`].
pub(super) const USER_BASE: usize = USER_SLOT << 39;
/// Size of the user window. Reservations inside it cost nothing until they are committed.
pub(super) const USER_SIZE: usize = 128 << 30;
/// End of the user window and start of the framebuffer aperture.
pub(super) const USER_END: usize = USER_BASE + USER_SIZE;
/// Index of the framebuffer aperture in the PDPT, the first entry after the window.
const APERTURE_INDEX: usize = (USER_END >> 30) & 511;
/// Most bytes one process may commit (contract K3). A commit beyond it returns `ENOMEM`.
const COMMIT_LIMIT: u64 = 4 << 30;
/// Physical memory below this address is identity mapped. Frames and tables come from below it.
pub(super) const IDENTITY_END: usize = if cfg!(feature = "x86-desktop-memory") {
    64 << 32
} else {
    1 << 32
};

/// The kernel's PML4. Each space's PDPT is linked into slot [`USER_SLOT`] while it is installed.
static mut KERNEL_ROOT: *mut u64 = core::ptr::null_mut();

/// Records the kernel's PML4 and clears its user slot. Called once, before any space exists.
///
/// # Safety
/// `root` must be the PML4 that the kernel loads into CR3, in identity-mapped memory.
pub(super) unsafe fn init(root: *mut u64) {
    // SAFETY: Boot is single-threaded and no space is installed yet.
    unsafe {
        *addr_of_mut!(KERNEL_ROOT) = root;
        root.add(USER_SLOT).write(0);
    }
}

/// Links `space` into the kernel's PML4 and flushes the translations. A placeholder space
/// (no PDPT) clears the slot.
pub(super) fn install(space: &Space) {
    // SAFETY: `init` ran, so the root is the kernel's PML4.
    let root = unsafe { *addr_of!(KERNEL_ROOT) };
    let entry = if space.pdpt == 0 {
        0
    } else {
        space.pdpt | X86_PTE_PRESENT | X86_PTE_WRITE | X86_PTE_USER
    };
    write(slot(root as u64, USER_SLOT), entry);
    flush_all();
}

/// Whether `address` lies in the user window.
pub(super) fn in_window(address: usize) -> bool {
    (USER_BASE..USER_END).contains(&address)
}

/// Outcome of attempting to resolve a user-mode page fault (#465).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FaultOutcome {
    /// The faulting page is now mapped with the required permissions.
    Resolved,
    /// Unmapped address or permission violation: deliver `SIGSEGV`.
    Segv,
    /// File-backed mapping fault (past EOF or I/O error): deliver `SIGBUS` with `si_code`.
    Bus(i32),
}

/// One process's address space: its region map, the PDPT that the installed slot points at,
/// and its program break.
pub(super) struct Space {
    /// Physical address of the PDPT. Zero for a placeholder that owns nothing.
    pdpt: u64,
    regions: VmSpace,
    /// The file pages among the regions. Their frames come from the file cache on first touch.
    files: FileRuns,
    /// Distinct files whose inodes this space currently holds retained (one ref per distinct
    /// `FileId` in `files`), so unlinked and closed mapped files stay readable until unmapped
    /// or the process exits (#616).
    retained: BTreeSet<FileId>,
    /// Program break as an absolute user address, kept with the space it belongs to.
    pub(super) program_break: usize,
}

impl Space {
    /// A placeholder that owns no tables. It may be swapped in and out, and never installed.
    pub(super) const EMPTY: Self = Self {
        pdpt: 0,
        regions: VmSpace::empty(),
        files: FileRuns::new(),
        retained: BTreeSet::new(),
        program_break: 0,
    };

    /// A new empty space: a zeroed PDPT that shares the framebuffer aperture.
    pub(super) fn new() -> Result<Self, i64> {
        let pdpt = lazy::allocate_frame().ok_or(-kernel_core::abi::errno::ENOMEM)?;
        let space = Self {
            pdpt,
            regions: VmSpace::new(USER_BASE as u64, USER_END as u64, COMMIT_LIMIT)
                .map_err(vm_error)?,
            files: FileRuns::new(),
            retained: BTreeSet::new(),
            program_break: 0,
        };
        write(
            slot(pdpt, APERTURE_INDEX),
            gop::aperture_directory() | X86_PTE_PRESENT | X86_PTE_WRITE | X86_PTE_USER,
        );
        Ok(space)
    }

    fn release_unmapped_inodes(&mut self) {
        if self.retained.is_empty() {
            return;
        }
        let live: BTreeSet<FileId> = self.files.file_ids().collect();
        let dropped: Vec<FileId> = self
            .retained
            .iter()
            .copied()
            .filter(|file| !live.contains(file))
            .collect();
        for file in dropped {
            self.retained.remove(&file);
            fs::release_mapped_file(file);
        }
    }

    /// Exclusive upper bound for advisory (`Placement::Any`) mappings so non-fixed hints near
    /// the main-thread stack cannot block stack growth (#545).
    fn stack_advisory_end(&self) -> u64 {
        let Some(committed) = self.regions.region_at((USER_END - PAGE) as u64) else {
            return USER_END as u64;
        };
        if !committed.prot.is_committed() || committed.end != USER_END as u64 {
            return USER_END as u64;
        }
        stack::advisory_ceiling(committed.start, committed.end, user::stack_soft_limit())
    }

    /// Maps `length` bytes with `prot` and returns the start address. Frames that the new
    /// region replaces are returned to the pool, so a `MAP_FIXED` range starts empty.
    pub(super) fn map(
        &mut self,
        placement: Placement,
        length: u64,
        prot: Prot,
    ) -> Result<u64, i64> {
        let advisory_end = self.stack_advisory_end();
        let start = self
            .regions
            .map_below(placement, length, prot, advisory_end)
            .map_err(vm_error)?;
        let end = start + round_up(length)?;
        if self.files.overlaps(start, end) {
            self.files.clear(start, end);
            self.release_unmapped_inodes();
        }
        self.release(start as usize, end as usize);
        Ok(start)
    }

    fn map_uncharged(&mut self, placement: Placement, length: u64, prot: Prot) -> Result<u64, i64> {
        let advisory_end = self.stack_advisory_end();
        let start = self
            .regions
            .map_uncharged_below(placement, length, prot, advisory_end)
            .map_err(vm_error)?;
        let end = start + round_up(length)?;
        if self.files.overlaps(start, end) {
            self.files.clear(start, end);
            self.release_unmapped_inodes();
        }
        self.release(start as usize, end as usize);
        Ok(start)
    }

    /// Removes a range. Its frames return to the pool.
    pub(super) fn unmap(&mut self, address: u64, length: u64) -> Result<(), i64> {
        self.regions.unmap(address, length).map_err(vm_error)?;
        let end = address + round_up(length)?;
        if self.files.overlaps(address, end) {
            self.files.clear(address, end);
            self.release_unmapped_inodes();
        }
        self.release(address as usize, end as usize);
        Ok(())
    }

    /// Sets the protection of a mapped range. Decommitting (`PROT_NONE`) returns the frames. A
    /// shared file mapping cannot become writable, and a file from a `noexec` mount cannot become
    /// executable (`EACCES`, as on Linux).
    pub(super) fn protect(&mut self, address: u64, length: u64, prot: Prot) -> Result<(), i64> {
        if prot.bits() & 2 != 0
            && self
                .files
                .any_shared(address, address.saturating_add(round_up(length)?))
        {
            return Err(-kernel_core::abi::errno::EACCES);
        }
        if prot.bits() & Prot::EXEC.bits() != 0
            && self
                .files
                .any_noexec(address, address.saturating_add(round_up(length)?))
        {
            return Err(-kernel_core::abi::errno::EACCES);
        }
        self.regions
            .protect(address, length, prot)
            .map_err(vm_error)?;
        let start = address as usize;
        let end = start + round_up(length)? as usize;
        if prot.is_committed() {
            let _ = visit(self.pdpt, start, end, |address, value, entry| {
                if value & X86_PTE_PRESENT != 0 {
                    let shared = value & X86_PTE_SHARED != 0;
                    write(
                        entry,
                        (value & ADDRESS) | x86_leaf_flags(prot, shared) | (value & lazy::CACHED),
                    );
                    invalidate(address);
                }
                Some(())
            });
        } else {
            self.release(start, end);
        }
        Ok(())
    }

    /// Drops the frames of a mapped range and keeps its regions, so the next access reads zeros
    /// (`madvise` `MADV_DONTNEED`). The range must be fully mapped.
    pub(super) fn discard(&mut self, address: u64, length: u64) -> Result<(), i64> {
        if !self.regions.is_covered(address, length) {
            return Err(-kernel_core::abi::errno::ENOMEM);
        }
        let end = address + round_up(length)?;
        self.release(address as usize, end as usize);
        Ok(())
    }

    /// Resizes or moves the mapping at `[old, old + old_length)` to `new_length` bytes, as
    /// `mremap` does. Shrinking unmaps the tail. Growing extends the mapping in place when the
    /// space after it is free. Otherwise, when `may_move` is set, the mapping moves to `fixed`
    /// or to a free place, and its frames move with their pages, so no bytes are copied.
    /// Returns the new start address.
    pub(super) fn remap(
        &mut self,
        old: u64,
        old_length: u64,
        new_length: u64,
        may_move: bool,
        fixed: Option<u64>,
    ) -> Result<u64, i64> {
        let old_length = round_up(old_length)?;
        let new_length = round_up(new_length)?;
        let prot = self
            .regions
            .uniform_protection(old, old_length)
            .ok_or(-kernel_core::abi::errno::EFAULT)?;
        if new_length <= old_length && fixed.is_none() {
            if new_length < old_length {
                self.unmap(old + new_length, old_length - new_length)?;
            }
            return Ok(old);
        }
        let tail = old + old_length;
        // A file mapping moves rather than grows in place, so the new tail is never file pages.
        // Also keep in-place growth below the stack's advisory ceiling (#545).
        let growth = new_length - old_length;
        if fixed.is_none()
            && !self.files.overlaps(old, tail)
            && tail
                .checked_add(growth)
                .is_some_and(|end| end <= self.stack_advisory_end())
            && self
                .regions
                .map(Placement::FixedNoReplace(tail), growth, prot)
                .is_ok()
        {
            return Ok(old);
        }
        if !may_move {
            return Err(-kernel_core::abi::errno::ENOMEM);
        }
        if let Some(dest) = fixed
            && dest < tail
            && old < dest + new_length
        {
            return Err(-kernel_core::abi::errno::EINVAL);
        }
        // The grown mapping is charged once the old one has given up its charge, so the limit
        // check subtracts only the source's actual charged bytes and compares against the
        // destination's charge before moving any frames (#465).
        let old_charged = self.regions.committed_in_range(old, old_length);
        let charged = self.regions.any_charged(old, old_length);
        let new_charged = if charged && prot.is_committed() {
            new_length
        } else {
            0
        };
        if self.regions.committed().saturating_sub(old_charged) + new_charged > self.regions.limit()
        {
            return Err(-kernel_core::abi::errno::ENOMEM);
        }
        let placement = match fixed {
            Some(dest) => Placement::Fixed(dest),
            None => Placement::Any { hint: None },
        };
        // The new range starts uncommitted, so it takes no charge yet.
        let dest = if charged {
            self.map(placement, new_length, Prot::NONE)?
        } else {
            self.map_uncharged(placement, new_length, Prot::NONE)?
        };
        // Only the pages that survive a shrink move; the tail is released with the old range.
        let pages = (old_length.min(new_length) / PAGE as u64) as usize;
        for page in 0..pages {
            if leaf(self.pdpt, dest as usize + page * PAGE, true).is_none() {
                let _ = self.unmap(dest, new_length);
                return Err(-kernel_core::abi::errno::ENOMEM);
            }
        }
        // The file runs of the surviving pages move with them. Their cache references move too.
        // A mapping that grows past a run which reaches its end continues the file there, as on
        // Linux. The runs past a shrink stay until the unmap below clears them.
        let survives = old + old_length.min(new_length);
        let mut moved_runs = self.files.take(old, survives);
        if new_length > old_length
            && let Some(&(start, last)) = moved_runs.last()
            && start + last.length == survives
        {
            moved_runs.push((
                survives,
                Run {
                    length: new_length - old_length,
                    offset: last.offset + last.length,
                    ..last
                },
            ));
        }
        for page in 0..pages {
            let Some(source) = leaf(self.pdpt, old as usize + page * PAGE, false) else {
                continue;
            };
            let value = read(source);
            if value == 0 {
                continue;
            }
            // The destination tables exist: the loop above made them.
            let target = leaf(self.pdpt, dest as usize + page * PAGE, true)
                .unwrap_or_else(|| fail("mremap lost a page table"));
            write(target, value);
            write(source, 0);
        }
        for (start, run) in moved_runs {
            self.files.insert(dest + (start - old), run);
        }
        flush_all();
        self.unmap(old, old_length)?;
        self.protect(dest, new_length, prot)?;
        Ok(dest)
    }

    /// The regions of this space in address order. `/proc/self/maps` lists them.
    pub(super) fn regions(&self) -> impl Iterator<Item = Region> + '_ {
        self.regions.regions()
    }

    /// Resolves an access that faulted or that the kernel is about to make.
    ///
    /// `present` is the hardware P bit. A present page that faults can only be a write to a
    /// read-only entry or a fetch from a non-executable one, and neither can be repaired here.
    pub(super) fn fault(&mut self, address: usize, writing: bool, present: bool) -> FaultOutcome {
        if present && !writing {
            return FaultOutcome::Segv;
        }
        self.resolve(address, writing)
    }

    /// Makes every page of `[address, address + length)` accessible for a read or a write.
    /// Frames are allocated and shared pages are copied, so a kernel path may then use the
    /// user addresses directly.
    pub(super) fn prepare(&mut self, address: usize, length: usize, writing: bool) -> bool {
        let end = address + length;
        let mut page = address & !(PAGE - 1);
        while page < end {
            if self.resolve(page.max(address), writing) != FaultOutcome::Resolved {
                return false;
            }
            page += PAGE;
        }
        true
    }

    /// Unmaps every present PTE (both cached and private CoW) for `file` at whole-page file
    /// offsets `>= first_byte_offset` so pages past EOF after a truncate release their frames and
    /// fault with `SIGBUS` on access (#465).
    pub(super) fn invalidate_file_pages_from(&mut self, file: FileId, first_byte_offset: u64) {
        if !self.retained.contains(&file) {
            return;
        }
        for (vstart, vend) in self.files.file_ranges_from(file, first_byte_offset) {
            let _ = visit(
                self.pdpt,
                vstart as usize,
                vend as usize,
                |address, value, entry| {
                    if value & X86_PTE_PRESENT != 0 {
                        drop_frame(value);
                        write(entry, 0);
                        invalidate(address);
                    }
                    Some(())
                },
            );
        }
    }

    /// Whether a page of this space is of a file on `filesystem`.
    pub(super) fn uses_filesystem(&self, filesystem: kernel_core::mount::FsId) -> bool {
        self.files.uses(filesystem)
    }

    /// Maps `length` bytes of `file` from file byte `offset` as file pages. A page takes its
    /// frame from the file cache when it is first touched, so the mapping costs no frame (research
    /// R4). A shared mapping stays read-only, and a write to a private one copies its page.
    pub(super) fn map_file(
        &mut self,
        placement: Placement,
        length: u64,
        prot: Prot,
        (file, noexec): (FileId, bool),
        offset: u64,
        shared: bool,
    ) -> Result<u64, i64> {
        let length = round_up(length)?;
        let newly_retained = if self.retained.contains(&file) {
            false
        } else {
            fs::retain_mapped_file(file)?;
            self.retained.insert(file);
            true
        };
        let advisory_end = self.stack_advisory_end();
        let start = match self
            .regions
            .map_uncharged_below(placement, length, prot, advisory_end)
            .map_err(vm_error)
        {
            Ok(start) => start,
            Err(error) => {
                if newly_retained {
                    self.retained.remove(&file);
                    fs::release_mapped_file(file);
                }
                return Err(error);
            }
        };
        self.release(start as usize, (start + length) as usize);
        let overlapped = self.files.overlaps(start, start + length);
        self.files.insert(
            start,
            Run {
                length,
                file,
                offset,
                shared,
                noexec,
            },
        );
        if overlapped {
            self.release_unmapped_inodes();
        }
        Ok(start)
    }

    /// The entry, with its frame, for a page that has no translation yet. A page of a file run
    /// is the file cache's frame: read-only, shared and cached. Any other page is a zeroed frame.
    fn fill(&mut self, address: usize, prot: Prot) -> Result<u64, FaultOutcome> {
        let page = (address & !(PAGE - 1)) as u64;
        if let Some((file, offset, _)) = self.files.at(page) {
            let frame = lazy::file_frame(file, offset / PAGE as u64, |buffer| {
                fs::read_file(file, offset as usize, buffer)
            })
            .map_err(|error| match error {
                lazy::FileFrameError::Eof => FaultOutcome::Bus(kernel_core::fault::BUS_ADRERR),
                lazy::FileFrameError::Io => FaultOutcome::Bus(kernel_core::fault::BUS_OBJERR),
                lazy::FileFrameError::NoMemory => FaultOutcome::Segv,
            })?;
            return Ok(frame | x86_leaf_flags(prot, true) | lazy::CACHED);
        }
        let frame = lazy::allocate_frame().ok_or(FaultOutcome::Segv)?;
        Ok(frame | x86_leaf_flags(prot, false))
    }

    /// Maps the page at `address` to the kernel-image page at `physical`, read-only and shared.
    /// A write to it copies the page (research R4). Returns false if `address` is not committed.
    pub(super) fn alias(&mut self, address: usize, physical: u64, prot: Prot) -> bool {
        if !self
            .regions
            .region_at(address as u64)
            .is_some_and(|region| region.prot.is_committed())
        {
            return false;
        }
        let Some(entry) = leaf(self.pdpt, address, true) else {
            return false;
        };
        let old = read(entry);
        if old & X86_PTE_PRESENT != 0 {
            drop_frame(old);
        }
        write(entry, (physical & ADDRESS) | x86_leaf_flags(prot, true));
        invalidate(address);
        true
    }

    /// Copies `bytes` to `address`, ignoring the protection, and allocates the frames it needs.
    /// Used to fill a space before it is installed (ELF load and file mappings).
    pub(super) fn write(&mut self, address: usize, bytes: &[u8]) -> Result<(), i64> {
        let mut done = 0;
        while done < bytes.len() {
            let at = address + done;
            let count = (PAGE - at % PAGE).min(bytes.len() - done);
            let physical = self.frame(at).ok_or(-kernel_core::abi::errno::ENOMEM)?;
            // SAFETY: `frame` returned a frame of this kernel in the identity map, and the
            // source slice is `count` bytes long from `done`.
            unsafe {
                copy_nonoverlapping(bytes[done..].as_ptr(), physical as *mut u8, count);
            }
            done += count;
        }
        Ok(())
    }

    /// Fills this empty space from `parent` for a fork: the region map, the break, and a copy
    /// of every resident frame. A shared page stays shared. A reservation has no frame to copy.
    pub(super) fn copy_from(&mut self, parent: &Space) -> Result<(), i64> {
        for &file in &parent.retained {
            fs::retain_mapped_file(file)?;
            self.retained.insert(file);
        }
        self.regions = parent.regions.clone();
        self.files = parent.files.clone();
        self.program_break = parent.program_break;
        let child = self.pdpt;
        let copied = visit(parent.pdpt, USER_BASE, USER_END, |address, value, _| {
            if value & X86_PTE_PRESENT == 0 {
                return Some(());
            }
            let entry = leaf(child, address, true)?;
            let flags = (value & 0xfff & !ACCESSED_DIRTY) | (value & NX);
            if value & X86_PTE_SHARED != 0 {
                if value & lazy::CACHED != 0 {
                    lazy::ref_cached(value & ADDRESS);
                }
                write(entry, (value & ADDRESS) | flags);
                return Some(());
            }
            let frame = lazy::allocate_frame()?;
            // SAFETY: Both are distinct frames of this kernel in the identity map, a page each.
            unsafe { copy_nonoverlapping((value & ADDRESS) as *const u8, frame as *mut u8, PAGE) };
            write(entry, frame | flags);
            Some(())
        });
        copied.ok_or(-kernel_core::abi::errno::ENOMEM)
    }

    /// Grows the main-thread stack downward when an access at `address` lands in unmapped space
    /// below the stack, within the soft `RLIMIT_STACK` and at least `GUARD_GAP` above the highest
    /// mapping below the stack (contract K5, #545). Any other access is left alone.
    fn grow_stack_if_needed(&mut self, address: usize) {
        if self.regions.region_at(address as u64).is_some() {
            return;
        }
        // The main-thread stack is the committed region that ends at the top of the user window.
        let Some(committed) = self.regions.region_at((USER_END - PAGE) as u64) else {
            return;
        };
        if !committed.prot.is_committed() || committed.end != USER_END as u64 {
            return;
        }
        let floor_below = self
            .regions
            .region_below(committed.start)
            .map_or(USER_BASE as u64, |region| region.end);
        let limit = user::stack_soft_limit();
        if let Some(page) = stack::growth_start(
            address as u64,
            committed.start,
            committed.end,
            limit,
            floor_below,
        ) {
            // A failed commit (over COMMIT_LIMIT) leaves the space unchanged.
            let _ = self.regions.map(
                Placement::FixedNoReplace(page),
                committed.start - page,
                Prot::READ_WRITE,
            );
        }
    }

    /// Resolves one access to the page at `address` under the region's protection.
    fn resolve(&mut self, address: usize, writing: bool) -> FaultOutcome {
        self.grow_stack_if_needed(address);
        let Some(Region { prot, .. }) = self.regions.region_at(address as u64) else {
            return FaultOutcome::Segv;
        };
        if !prot.is_committed() || (writing && prot.bits() & 2 == 0) {
            return FaultOutcome::Segv;
        }
        let Some(entry) = leaf(self.pdpt, address, true) else {
            return FaultOutcome::Segv;
        };
        if read(entry) & X86_PTE_PRESENT == 0 {
            // A missing translation is not cached, so no flush is needed. A write then goes on
            // below, which copies a shared page.
            let bits = match self.fill(address, prot) {
                Ok(bits) => bits,
                Err(outcome) => return outcome,
            };
            write(entry, bits);
        }
        let value = read(entry);
        if !writing || value & X86_PTE_WRITE != 0 {
            return FaultOutcome::Resolved;
        }
        if value & X86_PTE_SHARED != 0 {
            return if copy_on_write(entry, address, prot) {
                FaultOutcome::Resolved
            } else {
                FaultOutcome::Segv
            };
        }
        write(entry, (value & ADDRESS) | x86_leaf_flags(prot, false));
        invalidate(address);
        FaultOutcome::Resolved
    }

    /// The physical address of the byte at `address`, giving its page a frame if it has none.
    fn frame(&mut self, address: usize) -> Option<u64> {
        self.grow_stack_if_needed(address);
        let prot = self.regions.region_at(address as u64)?.prot;
        if !prot.is_committed() {
            return None;
        }
        let entry = leaf(self.pdpt, address, true)?;
        if read(entry) & X86_PTE_PRESENT == 0 {
            let bits = self.fill(address, prot).ok()?;
            write(entry, bits);
        }
        if read(entry) & X86_PTE_SHARED != 0 {
            copy_on_write(entry, address, prot).then_some(())?;
        }
        Some((read(entry) & ADDRESS) + (address % PAGE) as u64)
    }

    /// Releases the frames of the pages in `[start, end)` and clears their entries.
    fn release(&mut self, start: usize, end: usize) {
        let _ = visit(self.pdpt, start, end, |address, value, entry| {
            if value & X86_PTE_PRESENT != 0 {
                drop_frame(value);
                write(entry, 0);
                invalidate(address);
            }
            Some(())
        });
    }
}

impl Drop for Space {
    fn drop(&mut self) {
        self.files = FileRuns::new();
        for file in core::mem::take(&mut self.retained) {
            fs::release_mapped_file(file);
        }
        if self.pdpt != 0 {
            free_tree(self.pdpt);
        }
    }
}

/// Gives a shared page its own writable copy and maps it writable. The page is copied. A kernel
/// image page stays with the image, and a cached file page loses one reference.
fn copy_on_write(entry: *mut u64, address: usize, prot: Prot) -> bool {
    let value = read(entry);
    let Some(frame) = lazy::allocate_frame() else {
        return false;
    };
    // SAFETY: `value` maps a shared kernel-image page and `frame` is a new frame. Both are in the
    // identity map and do not overlap.
    unsafe { copy_nonoverlapping((value & ADDRESS) as *const u8, frame as *mut u8, PAGE) };
    write(entry, frame | x86_leaf_flags(prot, false));
    invalidate(address);
    drop_frame(value);
    true
}

/// Gives up the frame of an entry that was present. A cached file page loses one reference, a
/// kernel image page is kept, and a private frame returns to the pool.
fn drop_frame(value: u64) {
    if value & lazy::CACHED != 0 {
        lazy::unref(value & ADDRESS);
    } else if value & X86_PTE_SHARED == 0 {
        lazy::free_frame(value & ADDRESS);
    }
}

/// Frees every table and private frame of a space, and then its PDPT. The aperture is shared
/// and is left alone.
fn free_tree(pdpt: u64) {
    for top in 0..USER_SIZE >> 30 {
        let directory_entry = read(slot(pdpt, top));
        if directory_entry & X86_PTE_PRESENT == 0 {
            continue;
        }
        let directory = directory_entry & ADDRESS;
        for middle in 0..512 {
            let table_entry = read(slot(directory, middle));
            if table_entry & X86_PTE_PRESENT == 0 {
                continue;
            }
            let table = table_entry & ADDRESS;
            for low in 0..512 {
                let value = read(slot(table, low));
                if value & X86_PTE_PRESENT != 0 {
                    drop_frame(value);
                }
            }
            lazy::free_frame(table);
        }
        lazy::free_frame(directory);
    }
    lazy::free_frame(pdpt);
}

/// The leaf entry for `address` under `pdpt`, creating the directory and table if `create` is set.
fn leaf(pdpt: u64, address: usize, create: bool) -> Option<*mut u64> {
    let [top, middle, low] = x86_indices(address as u64);
    let directory = next_table(slot(pdpt, top), create)?;
    let table = next_table(slot(directory, middle), create)?;
    Some(slot(table, low))
}

/// The table that `entry` points at. A missing table is created when `create` is set.
fn next_table(entry: *mut u64, create: bool) -> Option<u64> {
    let value = read(entry);
    if value & X86_PTE_PRESENT != 0 {
        return Some(value & ADDRESS);
    }
    if !create {
        return None;
    }
    let frame = lazy::allocate_frame()?;
    write(
        entry,
        frame | X86_PTE_PRESENT | X86_PTE_WRITE | X86_PTE_USER,
    );
    Some(frame)
}

/// Calls `visit(address, entry, slot)` for every entry of the tables that exist between `start` and
/// `end`. Absent directories and tables are skipped whole. Returns `None` when `visit` does.
fn visit(
    pdpt: u64,
    start: usize,
    end: usize,
    mut callback: impl FnMut(usize, u64, *mut u64) -> Option<()>,
) -> Option<()> {
    let mut address = start;
    while address < end {
        let [top, middle, _] = x86_indices(address as u64);
        let directory_entry = read(slot(pdpt, top));
        if directory_entry & X86_PTE_PRESENT == 0 {
            address = (address | ((1 << 30) - 1)) + 1;
            continue;
        }
        let table_entry = read(slot(directory_entry & ADDRESS, middle));
        if table_entry & X86_PTE_PRESENT == 0 {
            address = (address | ((1 << 21) - 1)) + 1;
            continue;
        }
        let table = table_entry & ADDRESS;
        let table_end = ((address | ((1 << 21) - 1)) + 1).min(end);
        while address < table_end {
            let entry = slot(table, x86_indices(address as u64)[2]);
            callback(address, read(entry), entry)?;
            address += PAGE;
        }
    }
    Some(())
}

/// The entry at `index` of the table at physical address `table`.
fn slot(table: u64, index: usize) -> *mut u64 {
    // The index is below 512 and the table is one 4 KiB frame, so the entry is inside it.
    (table as *mut u64).wrapping_add(index)
}

fn read(entry: *mut u64) -> u64 {
    // SAFETY: `entry` is an entry of a page-table frame of a live space, in the identity map.
    unsafe { entry.read() }
}

fn write(entry: *mut u64, value: u64) {
    // SAFETY: As for `read`. Only the dispatcher on the one active CPU changes tables, and the
    // other processors are parked while it does (`parallel::rendezvous`).
    unsafe { entry.write(value) };
}

/// Drops the translation for `address` on this CPU.
fn invalidate(address: usize) {
    // SAFETY: invlpg only invalidates a translation and reads no memory.
    unsafe { asm!("invlpg [{}]", in(reg) address, options(nostack, preserves_flags)) };
}

/// Reloads CR3, which drops every non-global translation on this CPU.
pub(super) fn flush_all() {
    // SAFETY: Reloading CR3 with its own value only flushes the TLB.
    unsafe {
        asm!("mov {root}, cr3", "mov cr3, {root}", root = out(reg) _, options(nostack, preserves_flags));
    }
}

fn round_up(length: u64) -> Result<u64, i64> {
    length
        .checked_next_multiple_of(PAGE as u64)
        .ok_or(-kernel_core::abi::errno::ENOMEM)
}

fn vm_error(error: VmError) -> i64 {
    -error.errno()
}
