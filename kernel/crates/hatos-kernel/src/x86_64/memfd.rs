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
            let replacement = Allocation::new(size)?;
            if let Some(current) = &self.backing {
                // SAFETY: Distinct live allocations cover the retained file bytes.
                unsafe {
                    ptr::copy_nonoverlapping(
                        current.base().as_ptr(),
                        replacement.base.as_ptr(),
                        self.length,
                    );
                }
                refresh = Rc::strong_count(current) > 1;
                current.allocation.replace(replacement);
            } else {
                self.backing = Some(Rc::new(Backing {
                    allocation: RefCell::new(replacement),
                    writable_maps: Cell::new(0),
                }));
            }
        } else if let Some(backing) = &self.backing {
            let start = length.min(self.length);
            let end = length.max(self.length);
            // SAFETY: The old and new file sizes fit within the allocation.
            unsafe {
                backing
                    .base()
                    .as_ptr()
                    .add(start)
                    .write_bytes(0, end - start);
            };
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
        let base = match whence {
            0 => 0,
            1 => self.offset,
            2 => self.length,
            _ => return Err(-errno::EINVAL),
        };
        let position = i64::try_from(base)
            .map_err(|_| -errno::EOVERFLOW)?
            .checked_add(offset)
            .ok_or(-errno::EOVERFLOW)?;
        self.offset = usize::try_from(position).map_err(|_| -errno::EINVAL)?;
        Ok(position)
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
