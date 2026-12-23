//! Activation, partition ownership and accounting for the SD swap area.

#![expect(
    unsafe_code,
    reason = "The pager transfers exclusively held frames through the kernel direct map"
)]

use crate::{drivers::sdhost, mm, sched, sync::SpinLock};
use alloc::{format, string::String};
use core::{
    fmt::Write,
    sync::atomic::{AtomicUsize, Ordering},
};
use kernel_core::{
    abi::errno,
    block::{BlockDevice, SECTOR_SIZE, read_bytes, write_bytes},
    frame::PAGE_SIZE,
    procfs::MMC_NAMES,
    swap::{Slot, SlotMap, SwapHeader},
};

static RECLAIM_CURSOR: AtomicUsize = AtomicUsize::new(0);
static ACTIVE: SpinLock<Option<Area>> = SpinLock::new(None);

struct Area {
    minor: u8,
    priority: i32,
    device: sdhost::ClaimedPartition,
    slots: SlotMap,
    draining: bool,
}

pub fn activate(minor: u8, flags: u64) -> Result<(), i64> {
    const PREFER: u64 = 0x8000;
    const PRIORITY_MASK: u64 = 0x7fff;
    if flags & !(PREFER | PRIORITY_MASK) != 0 {
        return Err(-errno::EINVAL);
    }
    let priority = if flags & PREFER == 0 {
        -2
    } else {
        i32::try_from(flags & PRIORITY_MASK).map_err(|_| -errno::EINVAL)?
    };
    if ACTIVE.lock().is_some() {
        return Err(-errno::EBUSY);
    }
    let mut device = sdhost::claim_partition(minor)?;
    let mut first_page = [0; PAGE_SIZE];
    if read_bytes(&mut device, 0, &mut first_page)? != PAGE_SIZE {
        return Err(-errno::EINVAL);
    }
    let header = SwapHeader::parse(&first_page).map_err(|_| -errno::EINVAL)?;
    if header.length_bytes() > device.sector_count() * SECTOR_SIZE as u64 {
        return Err(-errno::EINVAL);
    }
    let slots = SlotMap::new(&header)?;
    let mut active = ACTIVE.lock();
    if active.is_some() {
        return Err(-errno::EBUSY);
    }
    *active = Some(Area {
        minor,
        priority,
        device,
        slots,
        draining: false,
    });
    Ok(())
}

pub fn deactivate(minor: u8) -> Result<(), i64> {
    let used = {
        let mut active = ACTIVE.lock();
        let area = active
            .as_mut()
            .filter(|area| area.minor == minor)
            .ok_or(-errno::EINVAL)?;
        if area.draining {
            return Err(-errno::EBUSY);
        }
        area.draining = true;
        area.slots.used()
    };
    let result = if u64::from(used) * PAGE_SIZE as u64 > mm::memory_bytes().1 {
        Err(-errno::ENOMEM)
    } else if used == 0 {
        Ok(())
    } else {
        drain()
    };
    let mut active = ACTIVE.lock();
    let area = active
        .as_mut()
        .expect("a draining area cannot be deactivated concurrently");
    let result = result.and_then(|()| {
        if area.slots.used() != 0 {
            return Err(-errno::ENOMEM);
        }
        area.device.flush()
    });
    if result.is_err() {
        area.draining = false;
        return result;
    }
    let removed = active.take();
    drop(active);
    drop(removed);
    Ok(())
}

fn drain() -> Result<(), i64> {
    // Do not hold the area lock while acquiring a VM or allocating memory.
    for (_, vm) in sched::live_address_spaces() {
        loop {
            let swapped = {
                let space = vm.lock();
                space.first_swapped()
            };
            let Some(va) = swapped else {
                break;
            };
            let pa = mm::try_alloc_zeroed_frame().ok_or(-errno::ENOMEM)?;
            let result = vm.lock().restore_if_swapped(va, pa);
            if result != Ok(true) {
                mm::free_frame(pa);
                result?;
            }
        }
    }
    Ok(())
}

/// Return active capacity and usage in pages.
pub(super) fn counts() -> (u32, u32) {
    ACTIVE
        .lock()
        .as_ref()
        .map_or((0, 0), |area| (area.slots.total(), area.slots.used()))
}

/// Format the snapshot that the fstab mounter and shutdown service read.
pub fn proc_swaps() -> String {
    let mut text = String::from("Filename\tType\tSize\tUsed\tPriority\n");
    if let Some((minor, total, used, priority)) = ACTIVE.lock().as_ref().map(|area| {
        (
            area.minor,
            area.slots.total(),
            area.slots.used(),
            area.priority,
        )
    }) {
        let kib_per_page = PAGE_SIZE as u64 / 1024;
        let _ = writeln!(
            text,
            "/dev/{}\tpartition\t{}\t{}\t{priority}",
            MMC_NAMES[usize::from(minor)],
            u64::from(total) * kib_per_page,
            u64::from(used) * kib_per_page
        );
    }
    text
}

pub fn meminfo() -> String {
    let (total, used) = counts();
    let kib_per_page = PAGE_SIZE as u64 / 1024;
    format!(
        "SwapTotal:      {:>8} kB\nSwapFree:       {:>8} kB\n",
        u64::from(total) * kib_per_page,
        u64::from(total - used) * kib_per_page
    )
}

/// Reserve a slot, write a quiesced frame, and keep its reference on success.
pub(super) fn write_page(pa: u64) -> Result<Slot, i64> {
    let mut active = ACTIVE.lock();
    let area = active.as_mut().ok_or(-errno::ENODEV)?;
    if area.draining {
        return Err(-errno::EBUSY);
    }
    let slot = area.slots.allocate().ok_or(-errno::ENOSPC)?;
    // SAFETY: The VM owns the frame exclusively and has invalidated the user
    // leaf on every CPU. It will not release the frame until this call returns.
    let page = unsafe { core::slice::from_raw_parts(mm::phys_to_virt(pa) as *const u8, PAGE_SIZE) };
    if let Err(error) = write_bytes(
        &mut area.device,
        u64::from(slot.index()) * PAGE_SIZE as u64,
        page,
    ) {
        area.slots.release(slot);
        return Err(error);
    }
    Ok(slot)
}

/// Read a slot into a freshly allocated frame.
pub(super) fn read_page(slot: Slot, pa: u64) -> Result<(), i64> {
    let mut active = ACTIVE.lock();
    let area = active.as_mut().ok_or(-errno::ENODEV)?;
    if !area.slots.pin(slot) {
        return Err(-errno::EIO);
    }
    // SAFETY: The allocated frame is not mapped in any user address space yet.
    let page =
        unsafe { core::slice::from_raw_parts_mut(mm::phys_to_virt(pa) as *mut u8, PAGE_SIZE) };
    let result = read_bytes(
        &mut area.device,
        u64::from(slot.index()) * PAGE_SIZE as u64,
        page,
    );
    area.slots.unpin(slot);
    if result? != PAGE_SIZE {
        return Err(-errno::EIO);
    }
    Ok(())
}

pub(super) fn retain(slot: Slot) -> bool {
    ACTIVE
        .lock()
        .as_mut()
        .is_some_and(|area| area.slots.retain(slot))
}

pub(super) fn release(slot: Slot) {
    if let Some(area) = ACTIVE.lock().as_mut() {
        area.slots.release(slot);
    }
}

/// Reclaim one page from an eligible address space.
///
/// Uses a fast non-blocking `try_lock()` pass across live address spaces first, then falls back
/// to blocking `lock()` when an address space was contended so concurrent swap I/O or `mremap`
/// on another CPU cannot trigger spurious OOM kills while swappable pages remain.
///
/// Must only be called when no `VmSpace` lock, `SCHEDULER` lock, or `ACTIVE` lock is held.
pub(super) fn reclaim() -> bool {
    if ACTIVE.lock().as_ref().is_none_or(|area| area.draining) {
        return false;
    }
    let spaces = sched::live_address_spaces();
    if spaces.is_empty() {
        return false;
    }
    let split = RECLAIM_CURSOR.fetch_add(1, Ordering::Relaxed) % spaces.len();
    let mut saw_busy = false;
    for (pid, vm) in spaces[split..].iter().chain(&spaces[..split]) {
        if *pid <= 1 {
            continue;
        }
        match vm.try_lock() {
            Some(mut guard) => {
                if guard.reclaim_page() {
                    return true;
                }
            }
            None => {
                saw_busy = true;
            }
        }
    }
    if !saw_busy {
        return false;
    }
    spaces[split..]
        .iter()
        .chain(&spaces[..split])
        .any(|(pid, vm)| *pid > 1 && vm.lock().reclaim_page())
}
