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

pub(super) const HEAP_BYTES: usize = if cfg!(feature = "x86-desktop-memory") {
    832 * 1024 * 1024
} else {
    512 * 1024 * 1024
};
pub(super) const HEAP_PAGES: usize = HEAP_BYTES / 4096;

pub(super) const HEAP_ARENAS: usize = if cfg!(feature = "x86-cosmic-memory") {
    50
} else if cfg!(feature = "x86-desktop-memory") {
    22
} else {
    1
};

struct Allocator(UnsafeCell<[Heap; HEAP_ARENAS]>);

// SAFETY: Only the boot CPU accesses the heap, with interrupts masked.
unsafe impl Sync for Allocator {}

// SAFETY: Heap methods receive exclusive access on the sole CPU. The heap
// manages the reserved, disjoint range given to init before allocations.
unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The allocator cannot be reentered with interrupts masked.
        unsafe { &mut *self.0.get() }
            .iter_mut()
            .find_map(|heap| heap.allocate_first_fit(layout).ok())
            .map_or(core::ptr::null_mut(), NonNull::as_ptr)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: GlobalAlloc requires a live allocation matching this layout.
        let heaps = unsafe { &mut *self.0.get() };
        let address = ptr.addr();
        let heap = heaps
            .iter_mut()
            .find(|heap| (heap.bottom().addr()..heap.top().addr()).contains(&address))
            .unwrap_or_else(|| super::fail("unknown arena on heap free"));
        // SAFETY: The pointer is a live allocation in the selected arena.
        unsafe { heap.deallocate(NonNull::new_unchecked(ptr), layout) };
    }
}

#[global_allocator]
static ALLOCATOR: Allocator = Allocator(UnsafeCell::new([const { Heap::empty() }; HEAP_ARENAS]));

/// Initialize the arenas with disjoint writable ranges of `HEAP_BYTES` each.
pub(super) unsafe fn init(bases: &[u64; HEAP_ARENAS]) {
    // SAFETY: The caller supplies and exclusively owns the mapped range.
    for (heap, &base) in unsafe { &mut *ALLOCATOR.0.get() }.iter_mut().zip(bases) {
        // SAFETY: Each base starts one disjoint reserved arena.
        unsafe { heap.init(base as *mut u8, HEAP_BYTES) };
    }
}
