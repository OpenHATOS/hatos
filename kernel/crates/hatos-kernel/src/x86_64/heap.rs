//! Global heap for the single-core UEFI kernel.
//!
//! The heap is one demand-paged virtual range (see `lazy`), so its size does
//! not depend on installed RAM. A small identity-mapped pool below 4 GiB,
//! reserved from firmware, serves device buffers that need a physical address
//! and contiguous pages.
#![expect(
    unsafe_code,
    reason = "The kernel heap operates on kernel-owned page ranges"
)]

use super::lazy;
use core::{
    alloc::{GlobalAlloc, Layout},
    cell::UnsafeCell,
    ptr::NonNull,
};
use linked_list_allocator::Heap;

/// Size of the identity-mapped device pool.
/// Two padded 1080p buffers alone exceed the small VM's 16 MiB pool.
pub(super) const DMA_BYTES: usize = if cfg!(any(
    feature = "x86-desktop-memory",
    feature = "x86-hardware"
)) {
    128 * 1024 * 1024
} else {
    16 * 1024 * 1024
};
/// Freed blocks of at least this size give their whole pages back to the pool.
const RELEASE_BYTES: usize = 64 * 1024;
const PAGE: usize = 4096;

struct Allocator {
    heap: UnsafeCell<Heap>,
    dma: UnsafeCell<Heap>,
}

// SAFETY: Only the boot CPU accesses the heaps, with interrupts masked.
unsafe impl Sync for Allocator {}

// SAFETY: Heap methods receive exclusive access on the sole CPU. Each heap
// manages a disjoint range given to `init` before allocations.
unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The allocator cannot be reentered with interrupts masked.
        unsafe { &mut *self.heap.get() }
            .allocate_first_fit(layout)
            .map_or(core::ptr::null_mut(), NonNull::as_ptr)
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Forwarded contract.
        let pointer = unsafe { self.alloc(layout) };
        if !pointer.is_null() {
            // SAFETY: The new block is unreferenced. Whole pages are released
            // and read as zero when touched.
            unsafe { lazy::zero(pointer, layout.size(), |_| {}) };
        }
        pointer
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if layout.size() >= RELEASE_BYTES {
            // Keep the first page: the allocator writes the hole's header there.
            let start = (ptr.addr() + PAGE).next_multiple_of(PAGE);
            let end = (ptr.addr() + layout.size()) & !(PAGE - 1);
            if end > start {
                // SAFETY: The block is being freed, so nothing refers to it.
                unsafe { lazy::zero(start as *mut u8, end - start, |_| {}) };
            }
        }
        // SAFETY: GlobalAlloc requires a live allocation matching this layout.
        unsafe { (&mut *self.heap.get()).deallocate(NonNull::new_unchecked(ptr), layout) };
    }
}

#[global_allocator]
static ALLOCATOR: Allocator = Allocator {
    heap: UnsafeCell::new(Heap::empty()),
    dma: UnsafeCell::new(Heap::empty()),
};

/// Starts the heap on the lazy region and the device pool at `dma`.
///
/// # Safety
/// The lazy region's fault handler must be installed, and `dma` must start
/// `DMA_BYTES` of identity-mapped memory that the kernel owns.
pub(super) unsafe fn init(dma: u64) {
    // SAFETY: Per the function contract.
    unsafe {
        (&mut *ALLOCATOR.heap.get()).init(lazy::BASE as *mut u8, lazy::BYTES);
        (&mut *ALLOCATOR.dma.get()).init(dma as *mut u8, DMA_BYTES);
    }
}

/// Allocates zeroed, physically contiguous memory below 4 GiB whose address is
/// also its physical address.
pub(super) fn dma_alloc(layout: Layout) -> Option<NonNull<u8>> {
    // SAFETY: The allocator cannot be reentered with interrupts masked.
    let pointer = unsafe { &mut *ALLOCATOR.dma.get() }
        .allocate_first_fit(layout)
        .ok()?;
    // SAFETY: The new block is unreferenced.
    unsafe { pointer.as_ptr().write_bytes(0, layout.size()) };
    Some(pointer)
}

/// Frees a `dma_alloc` block.
///
/// # Safety
/// `pointer` and `layout` must come from one `dma_alloc` call, not yet freed.
pub(super) unsafe fn dma_free(pointer: NonNull<u8>, layout: Layout) {
    // SAFETY: Per the function contract.
    unsafe { (&mut *ALLOCATOR.dma.get()).deallocate(pointer, layout) };
}
