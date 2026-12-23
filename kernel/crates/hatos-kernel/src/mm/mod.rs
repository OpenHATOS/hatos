//! Physical memory management, direct `PhysMap` translation, and kernel heap (`#[global_allocator]`).
#![expect(
    unsafe_code,
    reason = "Direct physical-to-virtual mapping, zeroing raw frames, and GlobalAlloc require unsafe"
)]

pub mod swap;
pub mod vm;

use crate::sync::IrqSpinLock;
use alloc::{format, string::String};
use core::{
    alloc::{GlobalAlloc, Layout},
    ptr::NonNull,
    sync::atomic::{AtomicU16, AtomicU64, Ordering},
};
use kernel_core::{
    dtb::PhysRange,
    frame::{FrameAllocator, PAGE_SIZE},
    oom::PageCache,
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
static PAGE_CACHE: IrqSpinLock<PageCache> = IrqSpinLock::new(PageCache::new());
static OOM_KILLS: AtomicU64 = AtomicU64::new(0);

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
///
/// May invoke page-cache eviction or OOM victim selection (`SCHEDULER` -> `VmSpace` lock order).
/// Callers that hold any `VmSpace` lock (or `SCHEDULER`) MUST call [`try_alloc_zeroed_frame`]
/// instead, and perform any reclaim outside the lock (#50).
#[must_use]
pub fn alloc_zeroed_frame() -> Option<u64> {
    try_alloc_zeroed_frame().or_else(|| {
        let _ = try_reclaim_or_oom();
        try_alloc_zeroed_frame()
    })
}

/// Non-reclaiming physical frame allocation: allocates and zeroes one 4 KiB frame with
/// reference count `1`, returning `None` immediately on frame exhaustion without acquiring
/// `PAGE_CACHE`, `SCHEDULER`, or any other task's `VmSpace` lock (#50).
#[must_use]
pub fn try_alloc_zeroed_frame() -> Option<u64> {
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

/// Allocate a faulting user page outside its address-space lock. Reclaim
/// starts before exhaustion to leave frames available for page tables.
pub fn alloc_user_frame() -> Option<u64> {
    const LOW_WATERMARK: u64 = 4 * 1024 * 1024;
    if memory_bytes().1 < LOW_WATERMARK {
        let _ = swap::reclaim();
    }
    alloc_zeroed_frame()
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

/// Reclaim clean [`PageCache`] entries, page out anonymous frames to active swap, or invoke
/// the OOM killer on the largest eligible task.
///
/// Must only be called when NO `VmSpace` lock and NO `SCHEDULER` lock is held (#50).
pub fn try_reclaim_or_oom() -> bool {
    try_reclaim_frames(1)
}

/// Reclaim clean [`PageCache`] entries or swap out anonymous pages until at least
/// `target_frames` physical frames are free (capped per call), falling back to OOM victim
/// selection only if neither page-cache eviction nor swap reclaim frees any frame.
///
/// Must only be called when NO `VmSpace` lock and NO `SCHEDULER` lock is held (#50).
pub fn try_reclaim_frames(target_frames: usize) -> bool {
    let target_bytes = (target_frames as u64).saturating_mul(PAGE_SIZE as u64);
    let max_steps = target_frames.clamp(1, 512);
    let mut made_progress = false;
    for _ in 0..max_steps {
        if made_progress && memory_bytes().1 >= target_bytes {
            return true;
        }
        if PAGE_CACHE.lock().evict_clean(16) > 0 {
            made_progress = true;
            continue;
        }
        if swap::reclaim() {
            made_progress = true;
            continue;
        }
        break;
    }
    if made_progress {
        return true;
    }
    if let Some(victim_pid) = crate::sched::oom_kill_largest() {
        OOM_KILLS.fetch_add(1, Ordering::Relaxed);
        crate::kprintln!("oom: killed pid={victim_pid} to reclaim physical frames");
        return true;
    }
    false
}

/// Format `/proc/vmstat` reporting frame allocator, page cache, swap slots, and OOM kill counts.
#[must_use]
pub fn vmstat_text() -> String {
    let (total_bytes, free_bytes) = memory_bytes();
    let pg = PAGE_CACHE.lock().stats();
    let (swap_total, swap_used) = swap::counts();
    format!(
        "nr_total_frames {}\nnr_free_frames {}\npage_cache_pages {}\npage_cache_hits {}\npage_cache_misses {}\npage_cache_evictions {}\nswap_slots_used {}\nswap_slots_total {}\noom_kills {}\n",
        total_bytes / PAGE_SIZE as u64,
        free_bytes / PAGE_SIZE as u64,
        pg.cached_pages,
        pg.hits,
        pg.misses,
        pg.evictions,
        swap_used,
        swap_total,
        OOM_KILLS.load(Ordering::Relaxed),
    )
}

/// Allocate a 2 MiB-aligned, 2 MiB contiguous physical region and remap its `TTBR1_EL1`
/// 2 MiB L2 block descriptor to `Attr2` (Normal Non-Cacheable) for hardware-coherent DMA
/// shared with `VideoCore` (`VCHIQ` slot memory, pagelists, and bulk staging buffers).
///
/// Must be called while the returned block is not used by any other kernel allocation
/// (such as during single-core early driver initialization).
#[must_use]
pub fn alloc_coherent_2m() -> Option<u64> {
    const BLOCK_2M_USIZE: usize = 2 * 1024 * 1024;
    const BLOCK_2M: u64 = BLOCK_2M_USIZE as u64;
    const FRAMES_2M: usize = BLOCK_2M_USIZE / PAGE_SIZE;
    // Normal-NC (Attr2), ISH, AF=1, PXN=1, UXN=1, L2 Block (bits 1:0 = 0b01).
    const L2_NORMAL_NC_BLOCK: u64 = 0x0060_0000_0000_0709;

    unsafe extern "C" {
        static mut __boot_pgt_l2_0: [u64; 512];
    }

    let aligned_pa = {
        let mut frames = FRAME_ALLOCATOR.lock();
        let raw_pa = frames.alloc_contiguous(FRAMES_2M * 2)?;
        let aligned = (raw_pa + (BLOCK_2M - 1)) & !(BLOCK_2M - 1);
        let raw_end = raw_pa + BLOCK_2M * 2;
        let aligned_end = aligned + BLOCK_2M;

        // Release prefix and suffix frames outside the 2 MiB-aligned block.
        let mut p = raw_pa;
        while p < aligned {
            frames.free_frame(p);
            p += PAGE_SIZE as u64;
        }
        let mut p = aligned_end;
        while p < raw_end {
            frames.free_frame(p);
            p += PAGE_SIZE as u64;
        }
        if aligned >= 0x3c00_0000 {
            let mut p = aligned;
            while p < aligned_end {
                frames.free_frame(p);
                p += PAGE_SIZE as u64;
            }
            return None;
        }
        aligned
    };

    let va = phys_to_virt(aligned_pa);
    // Flush and invalidate any stale cache lines before switching the L2 block to Normal-NC.
    crate::arch::cache::clean_invalidate_dcache_poc(va, BLOCK_2M_USIZE);

    let l2_idx = usize::try_from(aligned_pa >> 21).ok()?;
    if l2_idx >= 480 {
        return None;
    }

    // SAFETY: `aligned_pa..aligned_pa+2MiB` is uniquely owned by this caller, clean of cache
    // lines, and `l2_idx < 480` indexes a valid 2 MiB RAM block in `TTBR1_EL1` `__boot_pgt_l2_0`.
    unsafe {
        let entry_ptr = (&raw mut __boot_pgt_l2_0).cast::<u64>().add(l2_idx);
        entry_ptr.write_volatile(aligned_pa | L2_NORMAL_NC_BLOCK);
        core::arch::asm!(
            "dsb ishst",
            "tlbi vmalle1is",
            "dsb ish",
            "isb",
            options(nostack, preserves_flags)
        );
        (va as *mut u8).write_bytes(0, BLOCK_2M_USIZE);
    }
    crate::arch::dsb_sy();
    Some(aligned_pa)
}
