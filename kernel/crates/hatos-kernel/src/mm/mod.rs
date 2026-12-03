//! Physical memory management, direct `PhysMap` translation, and kernel heap (`#[global_allocator]`).
#![expect(
    unsafe_code,
    reason = "Direct physical-to-virtual mapping, zeroing raw frames, and GlobalAlloc require unsafe"
)]

pub mod vm;

use crate::sync::IrqSpinLock;
use core::{
    alloc::{GlobalAlloc, Layout},
    ptr::NonNull,
    sync::atomic::{AtomicU16, Ordering},
};
use kernel_core::{
    dtb::PhysRange,
    frame::{FrameAllocator, PAGE_SIZE},
};
use linked_list_allocator::Heap;

/// Base virtual address of the direct linear physical memory map in `TTBR1_EL1`.
pub const PHYS_OFFSET: u64 = 0xffff_ff80_0000_0000;

/// Initial kernel heap size carved from physical RAM (192 MiB).
pub const KERNEL_HEAP_BYTES: usize = 192 * 1024 * 1024;

/// Maximum number of 4 KiB physical frames tracked with Copy-on-Write reference counts (1 GiB).
const MAX_REF_FRAMES: usize = 262_144;

static FRAME_ALLOCATOR: IrqSpinLock<FrameAllocator> = IrqSpinLock::new(FrameAllocator::new());
static FRAME_REFS: [AtomicU16; MAX_REF_FRAMES] = [const { AtomicU16::new(0) }; MAX_REF_FRAMES];

struct KernelHeap(IrqSpinLock<Heap>);

#[global_allocator]
static GLOBAL_ALLOCATOR: KernelHeap = KernelHeap(IrqSpinLock::new(Heap::empty()));

// SAFETY: `GLOBAL_ALLOCATOR` serializes all `Heap` operations behind `IrqSpinLock`.
unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.0
            .lock()
            .allocate_first_fit(layout)
            .map_or(core::ptr::null_mut(), NonNull::as_ptr)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if let Some(non_null) = NonNull::new(ptr) {
            // SAFETY: Caller upholds `GlobalAlloc::dealloc` contract for `ptr` and `layout`.
            unsafe {
                self.0.lock().deallocate(non_null, layout);
            }
        }
    }
}

/// Convert a physical address to its higher-half `TTBR1_EL1` direct-map virtual address.
#[inline]
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    reason = "hatos-kernel targets 64-bit AArch64 where usize is 64 bits"
)]
pub const fn phys_to_virt(pa: u64) -> usize {
    (pa.wrapping_add(PHYS_OFFSET)) as usize
}

/// Convert a higher-half `TTBR1_EL1` direct-map virtual address back to its physical address.
#[inline]
#[must_use]
pub const fn virt_to_phys(va: u64) -> u64 {
    va.wrapping_sub(PHYS_OFFSET)
}

/// Initialize the physical frame allocator from DTB ranges and reserve the kernel heap.
///
/// # Panics
/// Panics if the physical memory map cannot satisfy the initial kernel heap.
pub fn init(memory: &[PhysRange], reserved: &[PhysRange]) {
    let heap_pa = {
        let mut frames = FRAME_ALLOCATOR.lock();
        frames.init(memory, reserved);
        frames
            .alloc_contiguous(KERNEL_HEAP_BYTES / PAGE_SIZE)
            .expect("insufficient physical RAM for kernel heap")
    };
    let heap_ptr = phys_to_virt(heap_pa) as *mut u8;
    // SAFETY: `heap_pa..heap_pa + KERNEL_HEAP_BYTES` is uniquely owned RAM mapped in PhysMap.
    unsafe {
        GLOBAL_ALLOCATOR.0.lock().init(heap_ptr, KERNEL_HEAP_BYTES);
    }
}

/// Allocate one 4 KiB physical frame with reference count `1` and zero its contents.
#[must_use]
pub fn alloc_zeroed_frame() -> Option<u64> {
    let pa = FRAME_ALLOCATOR.lock().alloc_frame()?;
    if let Ok(idx) = usize::try_from(pa / PAGE_SIZE as u64)
        && idx < MAX_REF_FRAMES
    {
        FRAME_REFS[idx].store(1, Ordering::Release);
    }
    let va = phys_to_virt(pa) as *mut u8;
    // SAFETY: `pa` is a freshly allocated, uniquely owned 4 KiB RAM page mapped in PhysMap.
    unsafe {
        va.write_bytes(0, PAGE_SIZE);
    }
    Some(pa)
}

/// Increment the Copy-on-Write share count for physical frame `pa`.
pub fn inc_frame_ref(pa: u64) {
    if let Ok(idx) = usize::try_from(pa / PAGE_SIZE as u64)
        && idx < MAX_REF_FRAMES
    {
        let prev = FRAME_REFS[idx].fetch_add(1, Ordering::AcqRel);
        debug_assert!(prev < u16::MAX);
    }
}

/// Read the current Copy-on-Write share count for physical frame `pa`.
#[must_use]
pub fn frame_ref_count(pa: u64) -> u16 {
    if let Ok(idx) = usize::try_from(pa / PAGE_SIZE as u64)
        && idx < MAX_REF_FRAMES
    {
        FRAME_REFS[idx].load(Ordering::Acquire)
    } else {
        1
    }
}

/// Decrement the reference count of `pa` and return it to the frame allocator when it reaches `0`.
pub fn free_frame(pa: u64) {
    if let Ok(idx) = usize::try_from(pa / PAGE_SIZE as u64)
        && idx < MAX_REF_FRAMES
    {
        let prev = FRAME_REFS[idx].fetch_sub(1, Ordering::AcqRel);
        if prev == 0 {
            FRAME_REFS[idx].store(0, Ordering::Release);
            return;
        }
        if prev > 1 {
            return;
        }
    }
    FRAME_ALLOCATOR.lock().free_frame(pa);
}

/// Return `(total_bytes, free_bytes)` of physical RAM tracked by the frame allocator.
#[must_use]
pub fn memory_bytes() -> (u64, u64) {
    FRAME_ALLOCATOR.lock().memory_bytes()
}
