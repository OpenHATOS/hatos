//! Physical 4 KiB page-frame bitmap allocator supporting up to 1 GiB of RAM.

use crate::dtb::PhysRange;

/// Standard `AArch64` page size (4 KiB).
pub const PAGE_SIZE: usize = 4096;
/// Maximum physical RAM tracked by the static bitmap (1 GiB = 262,144 frames).
pub const MAX_FRAMES: usize = (1024 * 1024 * 1024) / PAGE_SIZE;
const BITMAP_WORDS: usize = MAX_FRAMES / 64;

/// Static-storage bitmap allocator tracking free (`1`) vs. allocated/reserved (`0`) 4 KiB frames.
pub struct FrameAllocator {
    free_bitmap: [u64; BITMAP_WORDS],
    total_frames: usize,
    free_frames: usize,
    next_word: usize,
}

impl Default for FrameAllocator {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameAllocator {
    /// Create an empty allocator with all frames marked unavailable until [`Self::init`].
    #[must_use]
    #[expect(
        clippy::large_stack_arrays,
        reason = "FrameAllocator is initialized in static BSS before the kernel heap exists"
    )]
    pub const fn new() -> Self {
        Self {
            free_bitmap: [0; BITMAP_WORDS],
            total_frames: 0,
            free_frames: 0,
            next_word: 0,
        }
    }

    /// Initialize usable frames from DTB `/memory` regions and carve out all `reserved` ranges.
    ///
    /// Frame 0 (`0x0..0x1000`) is always reserved to protect the BCM2837 spin-table mailboxes.
    pub fn init(&mut self, memory: &[PhysRange], reserved: &[PhysRange]) {
        self.free_bitmap.fill(0);
        self.total_frames = 0;
        self.free_frames = 0;
        self.next_word = 0;

        for region in memory {
            let start = align_up(region.base, PAGE_SIZE as u64);
            let end = align_down(region.base.saturating_add(region.size), PAGE_SIZE as u64);
            let mut addr = start;
            while addr < end {
                if let Some(frame) = addr_to_frame(addr)
                    && !self.is_free(frame)
                {
                    self.mark_free(frame);
                    self.total_frames += 1;
                    self.free_frames += 1;
                }
                addr = addr.saturating_add(PAGE_SIZE as u64);
            }
        }

        // Always reserve frame 0 (BCM2837 spin-table mailboxes at 0xd8..0xf0).
        self.reserve_range(PhysRange {
            base: 0,
            size: PAGE_SIZE as u64,
        });

        for range in reserved {
            self.reserve_range(*range);
        }
    }

    /// Mark every frame intersecting `range` as unavailable.
    pub fn reserve_range(&mut self, range: PhysRange) {
        if range.size == 0 {
            return;
        }
        let start = align_down(range.base, PAGE_SIZE as u64);
        let end = align_up(range.base.saturating_add(range.size), PAGE_SIZE as u64);
        let mut addr = start;
        while addr < end {
            if let Some(frame) = addr_to_frame(addr)
                && self.is_free(frame)
            {
                self.mark_used(frame);
                self.free_frames -= 1;
            }
            addr = addr.saturating_add(PAGE_SIZE as u64);
        }
    }

    /// Allocate a single 4 KiB physical page frame and return its physical address.
    pub fn alloc_frame(&mut self) -> Option<u64> {
        if self.free_frames == 0 {
            return None;
        }
        for step in 0..BITMAP_WORDS {
            let idx = (self.next_word + step) % BITMAP_WORDS;
            let word = self.free_bitmap[idx];
            if word != 0 {
                let bit = word.trailing_zeros() as usize;
                let frame = idx * 64 + bit;
                self.mark_used(frame);
                self.free_frames -= 1;
                self.next_word = idx;
                return Some((frame as u64) * (PAGE_SIZE as u64));
            }
        }
        None
    }

    /// Allocate `count` physically contiguous 4 KiB frames and return the base physical address.
    pub fn alloc_contiguous(&mut self, count: usize) -> Option<u64> {
        if count == 0 {
            return None;
        }
        if count == 1 {
            return self.alloc_frame();
        }
        if count > self.free_frames {
            return None;
        }

        let mut run_start = 0usize;
        let mut run_len = 0usize;
        for frame in 0..MAX_FRAMES {
            if self.is_free(frame) {
                if run_len == 0 {
                    run_start = frame;
                }
                run_len += 1;
                if run_len == count {
                    for f in run_start..run_start + count {
                        self.mark_used(f);
                    }
                    self.free_frames -= count;
                    return Some((run_start as u64) * (PAGE_SIZE as u64));
                }
            } else {
                run_len = 0;
            }
        }
        None
    }

    /// Return a previously allocated 4 KiB physical page frame to the free pool.
    pub fn free_frame(&mut self, phys_addr: u64) {
        if !phys_addr.is_multiple_of(PAGE_SIZE as u64) {
            return;
        }
        if let Some(frame) = addr_to_frame(phys_addr)
            && frame > 0
            && !self.is_free(frame)
        {
            self.mark_free(frame);
            self.free_frames += 1;
            self.next_word = self.next_word.min(frame / 64);
        }
    }

    /// Return `(total_bytes, free_bytes)` tracked by the allocator.
    #[must_use]
    pub const fn memory_bytes(&self) -> (u64, u64) {
        (
            (self.total_frames as u64) * (PAGE_SIZE as u64),
            (self.free_frames as u64) * (PAGE_SIZE as u64),
        )
    }

    #[inline]
    fn is_free(&self, frame: usize) -> bool {
        (self.free_bitmap[frame / 64] & (1u64 << (frame % 64))) != 0
    }

    #[inline]
    fn mark_free(&mut self, frame: usize) {
        self.free_bitmap[frame / 64] |= 1u64 << (frame % 64);
    }

    #[inline]
    fn mark_used(&mut self, frame: usize) {
        self.free_bitmap[frame / 64] &= !(1u64 << (frame % 64));
    }
}

const fn align_down(addr: u64, align: u64) -> u64 {
    addr & !(align - 1)
}

const fn align_up(addr: u64, align: u64) -> u64 {
    addr.saturating_add(align - 1) & !(align - 1)
}

fn addr_to_frame(addr: u64) -> Option<usize> {
    let frame = usize::try_from(addr / (PAGE_SIZE as u64)).ok()?;
    (frame < MAX_FRAMES).then_some(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocates_reserves_and_frees_frames() {
        let mut alloc = FrameAllocator::new();
        let mem = [PhysRange {
            base: 0,
            size: 16 * PAGE_SIZE as u64,
        }];
        let reserved = [PhysRange {
            base: 0x2000,
            size: 0x2000,
        }];
        alloc.init(&mem, &reserved);

        // 16 total frames, minus frame 0 (spin-table) and frames 2..4 (reserved) = 13 free.
        assert_eq!(
            alloc.memory_bytes(),
            (16 * PAGE_SIZE as u64, 13 * PAGE_SIZE as u64)
        );
        let f1 = alloc.alloc_frame().expect("frame 1");
        assert_eq!(f1, 0x1000);
        let f2 = alloc.alloc_frame().expect("frame 4");
        assert_eq!(f2, 0x4000);

        alloc.free_frame(f1);
        assert_eq!(alloc.alloc_frame(), Some(0x1000));
    }

    #[test]
    fn allocates_contiguous_runs() {
        let mut alloc = FrameAllocator::new();
        let mem = [PhysRange {
            base: 0,
            size: 32 * PAGE_SIZE as u64,
        }];
        let reserved = [PhysRange {
            base: 0x3000,
            size: 0x1000,
        }];
        alloc.init(&mem, &reserved);

        let run = alloc.alloc_contiguous(4).expect("contiguous 4 frames");
        assert_eq!(run, 0x4000);
    }
}
