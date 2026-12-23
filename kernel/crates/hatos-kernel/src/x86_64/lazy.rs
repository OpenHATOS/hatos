//! Physical frame pool and the demand-paged kernel heap region.
//!
//! The kernel heap is a large virtual range above the identity map. A page gets
//! a zeroed frame from the pool on first touch, and `zero` gives whole pages
//! back, so the kernel uses the RAM that firmware reports and no more than the
//! pages that hold data. Frames come from the UEFI memory map read at
//! `ExitBootServices`; the pool needs no fixed RAM size.
#![expect(
    unsafe_code,
    reason = "Page tables, physical frames and the firmware memory map"
)]

use core::arch::asm;

use alloc::collections::BTreeMap;
use kernel_core::filemap::FileId;

const PAGE: usize = 4096;
/// Start of the lazy region: PML4 slot 1, above the first table's identity map
/// and user window.
pub(super) const BASE: usize = 512 << 30;
/// Virtual size of the lazy region. Only touched pages use RAM.
pub(super) const BYTES: usize = 128 << 30;
const PRESENT: u64 = 1;
const WRITE: u64 = 2;
const NX: u64 = 1 << 63;
/// Software bit: the frame belongs to the kernel image (a file in the root
/// archive). It is mapped read-only and copied on the first write.
const SHARED: u64 = 1 << 9;
/// Software bit 10: the frame is a page of the file cache (research R4). The cache counts the
/// entries that map it, and the frame returns to the pool with the last of them.
pub(super) const CACHED: u64 = 1 << 10;
const ADDRESS: u64 = 0x000f_ffff_ffff_f000;
const MAX_REGIONS: usize = 128;

struct Pool {
    /// Usable `[start, end)` physical ranges, page aligned.
    regions: [(u64, u64); MAX_REGIONS],
    count: usize,
    /// Region the bump cursor is in.
    current: usize,
    /// Head of the list of returned frames; each holds the next one's address.
    free: u64,
    total: u64,
    used: u64,
    /// The kernel's PML4.
    root: *mut u64,
}

static mut POOL: Pool = Pool {
    regions: [(0, 0); MAX_REGIONS],
    count: 0,
    current: 0,
    free: 0,
    total: 0,
    used: 0,
    root: core::ptr::null_mut(),
};

fn pool() -> &'static mut Pool {
    // SAFETY: One CPU runs the kernel with interrupts masked, and the page-fault
    // handler does not nest.
    unsafe { &mut *(&raw mut POOL) }
}

/// Builds the frame pool from the firmware memory map.
///
/// Conventional memory and boot-services memory below `limit` (the end of the
/// identity map) is used, except the first MiB and the range holding `stack`.
/// Loader memory holds the kernel image and its firmware allocations.
///
/// # Safety
/// `map` must be the final UEFI memory map, boot services must have exited, and
/// `root` must be the active PML4 whose identity map covers `limit`.
pub(super) unsafe fn init(map: &[u8], entry_size: usize, limit: u64, stack: u64, root: *mut u64) {
    let pool = pool();
    pool.root = root;
    for descriptor in map.chunks_exact(entry_size) {
        let field = |offset: usize| {
            u64::from_le_bytes(descriptor[offset..offset + 8].try_into().unwrap_or([0; 8]))
        };
        let kind = field(0) as u32;
        // EfiBootServicesCode, EfiBootServicesData, EfiConventionalMemory.
        if !matches!(kind, 3 | 4 | 7) {
            continue;
        }
        let start = field(8).max(1 << 20);
        let end = field(8)
            .saturating_add(field(24).saturating_mul(PAGE as u64))
            .min(limit);
        if start >= end || (start..end).contains(&stack) || pool.count == MAX_REGIONS {
            continue;
        }
        pool.regions[pool.count] = (start, end);
        pool.count += 1;
        pool.total += (end - start) / PAGE as u64;
    }
}

/// Frames in the pool and frames in use.
pub(super) fn usage() -> (u64, u64) {
    let pool = pool();
    (pool.total, pool.used)
}

/// A zeroed frame from the pool, below the identity map.
pub(super) fn allocate_frame() -> Option<u64> {
    let pool = pool();
    let frame = if pool.free != 0 {
        let frame = pool.free;
        // SAFETY: A free frame is identity mapped and holds the next free frame.
        pool.free = unsafe { (frame as *const u64).read() };
        frame
    } else {
        loop {
            if pool.current >= pool.count {
                return None;
            }
            let region = &mut pool.regions[pool.current];
            if region.0 < region.1 {
                let frame = region.0;
                region.0 += PAGE as u64;
                break frame;
            }
            pool.current += 1;
        }
    };
    // SAFETY: The frame is unused RAM inside the identity map.
    unsafe { (frame as *mut u8).write_bytes(0, PAGE) };
    pool.used += 1;
    Some(frame)
}

/// Returns a frame to the pool. The caller has unmapped it.
pub(super) fn free_frame(frame: u64) {
    let pool = pool();
    // SAFETY: The caller unmapped this identity-mapped frame.
    unsafe { (frame as *mut u64).write(pool.free) };
    pool.free = frame;
    pool.used -= 1;
}

/// Total and free bytes of the frame pool, for `sysinfo`.
pub(super) fn memory_bytes() -> (u64, u64) {
    let (total, used) = usage();
    (
        total * PAGE as u64,
        total.saturating_sub(used) * PAGE as u64,
    )
}

pub(super) fn contains(address: usize) -> bool {
    (BASE..BASE + BYTES).contains(&address)
}

/// The page-table entry for a lazy address, creating the tables above it if
/// `create` is set.
fn entry(address: usize, create: bool) -> Option<*mut u64> {
    let mut table = pool().root;
    for shift in [39, 30, 21] {
        // SAFETY: Each table is a mapped page of 512 entries.
        let slot = unsafe { table.add(address >> shift & 511) };
        // SAFETY: As above.
        let mut value = unsafe { slot.read() };
        if value & PRESENT == 0 {
            if !create {
                return None;
            }
            value = allocate_frame()? | PRESENT | WRITE;
            // SAFETY: As above.
            unsafe { slot.write(value) };
        }
        table = (value & ADDRESS) as *mut u64;
    }
    // SAFETY: The last table is a mapped page of 512 entries.
    Some(unsafe { table.add(address >> 12 & 511) })
}

/// Physical address of `pointer`, giving its page a frame if it has none.
/// Addresses outside the lazy region are identity mapped.
pub(super) fn resolve(pointer: *const u8) -> u64 {
    resolve_shared(pointer).0
}

/// As [`resolve`], and whether the page is a shared read-only file page.
pub(super) fn resolve_shared(pointer: *const u8) -> (u64, bool) {
    let address = pointer as usize;
    if !contains(address) {
        return (address as u64, false);
    }
    let Some(slot) = entry(address, true) else {
        out_of_memory()
    };
    // SAFETY: `entry` returned a live page-table entry.
    let mut value = unsafe { slot.read() };
    if value & PRESENT == 0 {
        let Some(frame) = allocate_frame() else {
            out_of_memory()
        };
        value = frame | PRESENT | WRITE | NX;
        // SAFETY: As above. A not-present entry is not cached by the TLB.
        unsafe { slot.write(value) };
    }
    (
        (value & ADDRESS) | (address & (PAGE - 1)) as u64,
        value & SHARED != 0,
    )
}

/// Gives a shared page its own writable copy. Returns `false` if the page at
/// `address` is not a present shared page.
pub(super) fn copy_on_write(address: usize) -> bool {
    if !contains(address) {
        return false;
    }
    let Some(slot) = entry(address, false) else {
        return false;
    };
    // SAFETY: `entry` returned a live page-table entry. Both frames are
    // identity mapped.
    unsafe {
        let value = slot.read();
        if value & PRESENT == 0 || value & SHARED == 0 {
            return false;
        }
        let Some(frame) = allocate_frame() else {
            out_of_memory()
        };
        core::ptr::copy_nonoverlapping((value & ADDRESS) as *const u8, frame as *mut u8, PAGE);
        slot.write(frame | PRESENT | WRITE | NX);
        asm!("invlpg [{}]", in(reg) address, options(nostack, preserves_flags));
    }
    true
}

/// Finds the physical address of pages that have a frame, reusing the last
/// page table across neighbouring pages.
pub(super) struct Walker {
    chunk: usize,
    table: Option<*const u64>,
}

impl Walker {
    pub(super) const fn new() -> Self {
        Self {
            chunk: usize::MAX,
            table: None,
        }
    }

    /// Physical address of `pointer` if its page has a frame, and whether it is
    /// a shared read-only file page. Addresses outside the lazy region are
    /// identity mapped.
    pub(super) fn lookup(&mut self, pointer: *const u8) -> Option<(u64, bool)> {
        let address = pointer as usize;
        if !contains(address) {
            return Some((address as u64, false));
        }
        if address >> 21 != self.chunk {
            self.chunk = address >> 21;
            // SAFETY: Entry 0 of the table is the start of its page.
            self.table = entry(address & !((1 << 21) - 1), false).map(<*mut u64>::cast_const);
        }
        // SAFETY: The table is a mapped page of 512 entries.
        let value = unsafe { self.table?.add(address >> 12 & 511).read() };
        (value & PRESENT != 0).then_some((
            (value & ADDRESS) | (address & (PAGE - 1)) as u64,
            value & SHARED != 0,
        ))
    }
}

/// Makes `length` bytes at `pointer` read as zero. Whole lazy pages give their
/// frames back to the pool. Calls `released` with each page address that lost
/// its frame.
///
/// # Safety
/// The range must be writable kernel memory that no reference covers.
pub(super) unsafe fn zero(pointer: *mut u8, length: usize, mut released: impl FnMut(usize)) {
    let start = pointer as usize;
    let end = start + length;
    if !contains(start) {
        // SAFETY: Per the function contract.
        unsafe { pointer.write_bytes(0, length) };
        return;
    }
    let first = start.next_multiple_of(PAGE).min(end);
    let last = (end & !(PAGE - 1)).max(first);
    // SAFETY: Per the function contract; the partial head and tail are written.
    unsafe {
        pointer.write_bytes(0, first - start);
        (last as *mut u8).write_bytes(0, end - last);
    }
    let mut page = first;
    while page < last {
        // Skip a whole 2 MiB table that was never created.
        let Some(slot) = entry(page, false) else {
            page = (page + (1 << 21)) & !((1 << 21) - 1);
            continue;
        };
        // SAFETY: `entry` returned a live page-table entry; the page is flushed
        // from the TLB before its frame is reused.
        unsafe {
            let value = slot.read();
            if value & PRESENT != 0 {
                slot.write(0);
                asm!("invlpg [{}]", in(reg) page, options(nostack, preserves_flags));
                if value & SHARED == 0 {
                    free_frame(value & ADDRESS);
                }
                released(page);
            }
        }
        page += PAGE;
    }
}

/// A page of a file, held in the cache while at least one entry maps it.
struct CachedPage {
    file: FileId,
    index: u64,
    references: u64,
}

/// The file cache: the frame of each file page by file and page index, and each cached frame's
/// page and reference count.
struct FileCache {
    by_page: BTreeMap<(FileId, u64), u64>,
    by_frame: BTreeMap<u64, CachedPage>,
}

static mut FILE_CACHE: FileCache = FileCache {
    by_page: BTreeMap::new(),
    by_frame: BTreeMap::new(),
};

fn file_cache() -> &'static mut FileCache {
    // SAFETY: One CPU runs the kernel with interrupts masked, and the page-fault handler does not
    // nest, so the cache is never borrowed twice.
    unsafe { &mut *(&raw mut FILE_CACHE) }
}

/// Why filling a cached file page failed (#465).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FileFrameError {
    /// The requested page starts at or past EOF (`SIGBUS` with `BUS_ADRERR`).
    Eof,
    /// Reading the backing file returned an error (`SIGBUS` with `BUS_OBJERR`).
    Io,
    /// The physical frame pool is exhausted.
    NoMemory,
}

/// The frame that holds page `index` of `file`. The first request reads the page with `read`,
/// and later requests share the frame. The caller receives one reference, which it drops with
/// [`unref`] when the entry that maps the frame goes away.
pub(super) fn file_frame(
    file: FileId,
    index: u64,
    read: impl FnOnce(&mut [u8]) -> Result<usize, i64>,
) -> Result<u64, FileFrameError> {
    let cache = file_cache();
    if let Some(&frame) = cache.by_page.get(&(file, index)) {
        if let Some(page) = cache.by_frame.get_mut(&frame) {
            page.references += 1;
        }
        return Ok(frame);
    }
    let frame = allocate_frame().ok_or(FileFrameError::NoMemory)?;
    // SAFETY: `frame` is a zeroed frame of the pool, in the identity map, and no entry refers to it
    // yet, so the kernel owns the page while it is read.
    let buffer = unsafe { core::slice::from_raw_parts_mut(frame as *mut u8, PAGE) };
    match read(buffer) {
        Ok(0) => {
            free_frame(frame);
            return Err(FileFrameError::Eof);
        }
        Ok(_) => {}
        Err(_) => {
            free_frame(frame);
            return Err(FileFrameError::Io);
        }
    }
    cache.by_page.insert((file, index), frame);
    cache.by_frame.insert(
        frame,
        CachedPage {
            file,
            index,
            references: 1,
        },
    );
    Ok(frame)
}

/// Updates any cached frames of `file` overlapping `[offset, offset + bytes.len())` in place so
/// live mappings stay coherent with `write(2)` / `pwrite(2)` (#465).
///
/// Snapshots every overlapping source slice before mutating any cached frame, so a self-write
/// whose `bytes` buffer is itself a mapping of `file` neither aliases `&mut [u8]` with `bytes`
/// nor overwrites later source pages before they are read.
pub(super) fn sync_file_write(file: FileId, offset: u64, bytes: &[u8]) {
    let Some((first_page, last_page)) =
        kernel_core::filemap::page_span(offset, bytes.len() as u64, PAGE as u64)
    else {
        return;
    };
    let cache = file_cache();
    let mut updates: alloc::vec::Vec<(u64, usize, alloc::vec::Vec<u8>)> = alloc::vec::Vec::new();
    for (&(_, page_index), &frame) in cache.by_page.range((file, first_page)..=(file, last_page)) {
        if let Some((src_off, dst_off, count)) =
            kernel_core::filemap::page_overlap(page_index, offset, bytes.len() as u64, PAGE as u64)
        {
            updates.push((frame, dst_off, bytes[src_off..src_off + count].to_vec()));
        }
    }
    for (frame, dst_off, data) in updates {
        // SAFETY: `frame` is a live cached 4 KiB page in the identity map; `data` is an owned
        // copy so no alias with user `bytes` exists, and `dst_off + data.len() <= PAGE`.
        let dst = unsafe { core::slice::from_raw_parts_mut(frame as *mut u8, PAGE) };
        dst[dst_off..dst_off + data.len()].copy_from_slice(&data);
    }
}

/// Zeroes any cached frames of `file` overlapping `[offset, offset + length)` in place so live
/// mappings stay coherent with `fallocate(PUNCH_HOLE)` and partial-page `truncate` (#465).
pub(super) fn sync_file_zero(file: FileId, offset: u64, length: u64) {
    let Some((first_page, last_page)) =
        kernel_core::filemap::page_span(offset, length, PAGE as u64)
    else {
        return;
    };
    let cache = file_cache();
    for (&(_, page_index), &frame) in cache.by_page.range((file, first_page)..=(file, last_page)) {
        let Some((_, dst_off, count)) =
            kernel_core::filemap::page_overlap(page_index, offset, length, PAGE as u64)
        else {
            continue;
        };
        // SAFETY: `frame` is a live cached 4 KiB page in the identity map, and `page_overlap`
        // guarantees `dst_off + count <= PAGE`.
        let dst = unsafe { core::slice::from_raw_parts_mut(frame as *mut u8, PAGE) };
        dst[dst_off..dst_off + count].fill(0);
    }
}

/// Adds a reference to a cached frame, for a fork that maps it in the child too.
pub(super) fn ref_cached(frame: u64) {
    if let Some(page) = file_cache().by_frame.get_mut(&frame) {
        page.references += 1;
    }
}

/// Drops one reference to a cached frame. The last reference removes the page from the cache and
/// returns its frame to the pool. The caller has cleared or replaced the entry that held it.
pub(super) fn unref(frame: u64) {
    let cache = file_cache();
    let Some(page) = cache.by_frame.get_mut(&frame) else {
        super::fail("cached file page without a cache entry")
    };
    page.references -= 1;
    if page.references == 0 {
        let key = (page.file, page.index);
        cache.by_frame.remove(&frame);
        cache.by_page.remove(&key);
        free_frame(frame);
    }
}

fn out_of_memory() -> ! {
    super::fail("out of physical memory")
}
