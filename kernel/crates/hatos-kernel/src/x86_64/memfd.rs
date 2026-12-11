//! Anonymous, page-backed files for shared x86 userspace mappings.
#![expect(
    unsafe_code,
    reason = "page-aligned storage shared through userspace page tables"
)]

use alloc::{
    alloc::{Layout, alloc_zeroed, dealloc},
    rc::Rc,
};
use core::{
    cell::{Cell, RefCell},
    ptr::{self, NonNull},
};
use kernel_core::abi::{errno, open_flags};

const PAGE: usize = 4096;
const SEAL_SEAL: u32 = 1;
const SEAL_SHRINK: u32 = 2;
const SEAL_GROW: u32 = 4;
const SEAL_WRITE: u32 = 8;
const SEAL_FUTURE_WRITE: u32 = 16;

struct Allocation {
    base: NonNull<u8>,
    layout: Layout,
}

impl Allocation {
    fn new(size: usize) -> Result<Self, i64> {
        let layout = Layout::from_size_align(size, PAGE).map_err(|_| -errno::ENOMEM)?;
        // SAFETY: The caller requested a nonempty, page-rounded layout.
        let base = NonNull::new(unsafe { alloc_zeroed(layout) }).ok_or(-errno::ENOMEM)?;
        Ok(Self { base, layout })
    }
}

impl Drop for Allocation {
    fn drop(&mut self) {
        // SAFETY: The allocation has no references once its last owner drops.
        unsafe { dealloc(self.base.as_ptr(), self.layout) };
    }
}

struct Backing {
    allocation: RefCell<Allocation>,
    writable_maps: Cell<usize>,
}

impl Backing {
    fn base(&self) -> NonNull<u8> {
        self.allocation.borrow().base
    }
}

pub(super) struct Lease {
    backing: Rc<Backing>,
    writable: bool,
}

impl Lease {
    pub(super) fn base(&self) -> u64 {
        self.backing.base().as_ptr() as u64
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.writable {
            let count = &self.backing.writable_maps;
            count.set(count.get() - 1);
        }
    }
}

pub(super) struct MemFile {
    pub(super) inode: u64,
    pub(super) length: usize,
    pub(super) flags: u32,
    pub(super) offset: usize,
    seals: u32,
    backing: Option<Rc<Backing>>,
}

impl MemFile {
    pub(super) fn new(inode: u64, allow_sealing: bool) -> Self {
        Self {
            inode,
            length: 0,
            flags: open_flags::O_RDWR,
            offset: 0,
            seals: if allow_sealing { 0 } else { SEAL_SEAL },
            backing: None,
        }
    }

    // Return whether live page tables need to be refreshed after relocation.
    pub(super) fn resize(&mut self, length: usize, from_truncate: bool) -> Result<bool, i64> {
        if (length < self.length && self.seals & SEAL_SHRINK != 0)
            || (length > self.length && self.seals & SEAL_GROW != 0)
        {
            return Err(-errno::EPERM);
        }
        let size = length
            .checked_next_multiple_of(PAGE)
            .ok_or(-errno::ENOMEM)?;
        let capacity = self
            .backing
            .as_ref()
            .map_or(0, |backing| backing.allocation.borrow().layout.size());
        if let Some(current) = &self.backing
            && Rc::strong_count(current) > 1
            && (length < self.length || size > capacity && !from_truncate)
        {
            return Err(-errno::EBUSY);
        }
        let mut refresh = false;
        if size > capacity {
            // Only pages that already hold a frame need copying; absent pages
            // read as zero in the replacement. Reject a resize whose copy
            // cannot fit beside the source frames instead of halting later.
            let mut walker = super::lazy::Walker::new();
            let mut present: u64 = 0;
            if let Some(current) = &self.backing {
                // SAFETY: The retained bytes lie inside the live allocation.
                let source = unsafe { current.base().as_ptr() };
                let mut offset = 0;
                while offset < self.length {
                    // SAFETY: The page-aligned offset lies inside the file.
                    if walker.lookup(unsafe { source.add(offset) }).is_some() {
                        present += 1;
                    }
                    offset += PAGE;
                }
            }
            let (total, used) = super::lazy::usage();
            if present != 0 && used.saturating_add(present) > total {
                return Err(-errno::ENOMEM);
            }
            let replacement = Allocation::new(size)?;
            if let Some(current) = &self.backing {
                // SAFETY: Distinct live allocations cover the retained file
                // bytes; absent source pages are already zero.
                unsafe {
                    let source = current.base().as_ptr();
                    let destination = replacement.base.as_ptr();
                    let mut offset = 0;
                    while offset < self.length {
                        let count = (self.length - offset).min(PAGE);
                        if let Some((physical, _)) = walker.lookup(source.add(offset)) {
                            ptr::copy_nonoverlapping(
                                physical as *const u8,
                                destination.add(offset),
                                count,
                            );
                        }
                        offset += PAGE;
                    }
                }
                refresh = Rc::strong_count(current) > 1;
                current.allocation.replace(replacement);
            } else {
                self.backing = Some(Rc::new(Backing {
                    allocation: RefCell::new(replacement),
                    writable_maps: Cell::new(0),
                }));
            }
        } else if let Some(backing) = &self.backing
            && length > self.length
        {
            // Zero only pages that hold a frame; absent pages already read as
            // zero, and touching them would fault in frames for a sparse grow.
            // SAFETY: The grown bytes lie inside the live allocation.
            unsafe {
                let source = backing.base().as_ptr();
                let mut walker = super::lazy::Walker::new();
                let mut offset = self.length & !(PAGE - 1);
                while offset < length {
                    if let Some((physical, _)) = walker.lookup(source.add(offset)) {
                        let from = self.length.max(offset);
                        ptr::write_bytes(
                            (physical as *mut u8).add(from - offset),
                            0,
                            length - from,
                        );
                    }
                    offset += PAGE;
                }
            }
        }
        self.length = length;
        Ok(refresh)
    }

    pub(super) fn read_at(&self, offset: usize, output: &mut [u8]) -> usize {
        let count = output.len().min(self.length.saturating_sub(offset));
        if count != 0
            && let Some(backing) = &self.backing
        {
            // SAFETY: Both ranges are valid; the caller may supply an alias.
            unsafe {
                ptr::copy(
                    backing.base().as_ptr().add(offset),
                    output.as_mut_ptr(),
                    count,
                );
            };
        }
        count
    }

    pub(super) fn write(&mut self, input: &[u8]) -> Result<usize, i64> {
        let offset = if self.flags & open_flags::O_APPEND != 0 {
            self.length
        } else {
            self.offset
        };
        let count = self.write_at(offset, input)?;
        if count != 0 {
            self.offset = offset + count;
        }
        Ok(count)
    }

    pub(super) fn write_at(&mut self, offset: usize, input: &[u8]) -> Result<usize, i64> {
        if input.is_empty() {
            return Ok(0);
        }
        if self.seals & (SEAL_WRITE | SEAL_FUTURE_WRITE) != 0 {
            return Err(-errno::EPERM);
        }
        let offset = if self.flags & open_flags::O_APPEND != 0 {
            self.length
        } else {
            offset
        };
        let end = offset.checked_add(input.len()).ok_or(-errno::EFBIG)?;
        if end > self.length {
            self.resize(end, false)?;
        }
        let backing = self.backing.as_ref().ok_or(-errno::EIO)?;
        // SAFETY: The file allocation covers the requested range. copy handles aliases.
        unsafe {
            ptr::copy(
                input.as_ptr(),
                backing.base().as_ptr().add(offset),
                input.len(),
            );
        };
        Ok(input.len())
    }

    pub(super) fn seek(&mut self, offset: i64, whence: u64) -> Result<i64, i64> {
        super::fs::seek_offset(&mut self.offset, self.length, offset, whence)
    }

    pub(super) fn seals(&self) -> u32 {
        self.seals
    }

    pub(super) fn add_seals(&mut self, mask: u64) -> Result<(), i64> {
        const VALID: u32 = SEAL_SEAL | SEAL_SHRINK | SEAL_GROW | SEAL_WRITE | SEAL_FUTURE_WRITE;
        let mask = u32::try_from(mask).map_err(|_| -errno::EINVAL)?;
        if mask & !VALID != 0 {
            return Err(-errno::EINVAL);
        }
        if self.seals & SEAL_SEAL != 0 {
            return Err(-errno::EPERM);
        }
        if mask & SEAL_WRITE != 0
            && self
                .backing
                .as_ref()
                .is_some_and(|backing| backing.writable_maps.get() != 0)
        {
            return Err(-errno::EBUSY);
        }
        self.seals |= mask;
        Ok(())
    }

    pub(super) fn mapping(
        &self,
        offset: usize,
        length: usize,
        writable: bool,
    ) -> Result<Rc<Lease>, i64> {
        if writable && self.seals & (SEAL_WRITE | SEAL_FUTURE_WRITE) != 0 {
            return Err(-errno::EPERM);
        }
        let visible = self
            .length
            .checked_next_multiple_of(PAGE)
            .ok_or(-errno::EINVAL)?;
        if !offset.is_multiple_of(PAGE)
            || length == 0
            || offset.checked_add(length).is_none_or(|end| end > visible)
        {
            return Err(-errno::EINVAL);
        }
        let backing = Rc::clone(self.backing.as_ref().ok_or(-errno::EINVAL)?);
        if writable {
            let count = &backing.writable_maps;
            count.set(count.get() + 1);
        }
        Ok(Rc::new(Lease { backing, writable }))
    }
}
