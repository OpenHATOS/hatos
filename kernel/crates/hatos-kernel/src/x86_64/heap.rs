//! Global heap for the single-core UEFI bring-up.
#![expect(
    unsafe_code,
    reason = "The kernel heap operates on firmware-reserved pages"
)]

use core::{
    alloc::{GlobalAlloc, Layout},
    cell::UnsafeCell,
    ptr::NonNull,
};
use linked_list_allocator::Heap;

pub(super) const HEAP_BYTES: usize = 512 * 1024 * 1024;
pub(super) const HEAP_PAGES: usize = HEAP_BYTES / 4096;

struct Allocator(UnsafeCell<Heap>);

// SAFETY: Only the boot CPU accesses the heap, with interrupts masked.
unsafe impl Sync for Allocator {}

// SAFETY: Heap methods receive exclusive access on the sole CPU. The heap
// manages the reserved, disjoint range given to init before allocations.
unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The allocator cannot be reentered with interrupts masked.
        unsafe { (*self.0.get()).allocate_first_fit(layout) }
            .map_or(core::ptr::null_mut(), NonNull::as_ptr)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: GlobalAlloc requires a live allocation matching this layout.
        unsafe { (*self.0.get()).deallocate(NonNull::new_unchecked(ptr), layout) };
    }
}

#[global_allocator]
static ALLOCATOR: Allocator = Allocator(UnsafeCell::new(Heap::empty()));

/// Initialize once with `HEAP_BYTES` of writable and permanently mapped RAM.
pub(super) unsafe fn init(base: *mut u8) {
    // SAFETY: The caller supplies and exclusively owns the mapped range.
    unsafe { (*ALLOCATOR.0.get()).init(base, HEAP_BYTES) };
}
