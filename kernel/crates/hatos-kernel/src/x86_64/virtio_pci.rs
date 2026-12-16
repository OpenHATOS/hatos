//! Modern `VirtIO` PCI register mapping and polling queues.
#![expect(unsafe_code, reason = "supervisor page tables and device MMIO")]

use core::{
    mem::size_of,
    ptr::{read_volatile, write_volatile},
};

use super::pci::{Region, VirtioTransport};

const PAGE_SIZE: u64 = 4096;

#[repr(C, align(4096))]
pub(super) struct Aperture([u64; 1024]);

pub(super) struct Registers {
    common: u64,
    notify: u64,
    notify_length: u32,
    notify_multiplier: u32,
    pub(super) device: u64,
}

#[derive(Clone, Copy)]
pub(super) struct QueueAddresses {
    pub(super) descriptors: u64,
    pub(super) available: u64,
    pub(super) used: u64,
}

impl Aperture {
    pub(super) const fn new() -> Self {
        Self([0; 1024])
    }

    /// The caller owns the boot tables and reserves an unused PDPT entry for this aperture.
    pub(super) unsafe fn map(
        aperture: *mut Self,
        root: *mut u64,
        slot: usize,
        transport: &VirtioTransport,
    ) -> Option<Registers> {
        let tables = aperture.cast::<u64>();
        if tables.addr().checked_add(size_of::<Self>())? > super::vm::IDENTITY_END || slot >= 512 {
            return None;
        }
        // SAFETY: The aligned aperture holds a directory and a page table.
        let pages = unsafe { tables.add(512) };
        let base = (slot as u64) << 30;
        let map_region = |region: Region, page: usize| {
            let offset = region.base % PAGE_SIZE;
            if offset + u64::from(region.length) > PAGE_SIZE || !offset.is_multiple_of(4) {
                return None;
            }
            let physical = region.base - offset;
            if physical >= 1 << 52 {
                return None;
            }
            // SAFETY: Each region uses a distinct entry of the private supervisor page table.
            unsafe { pages.add(page).write(physical | (1 << 63) | 0x1b) };
            Some(base + page as u64 * PAGE_SIZE + offset)
        };
        let mapped = Registers {
            common: map_region(transport.common, 0)?,
            notify: map_region(transport.notify, 1)?,
            notify_length: transport.notify.length,
            notify_multiplier: transport.notify_multiplier,
            device: map_region(transport.device, 2)?,
        };
        // SAFETY: The reserved PDPT slot links the two aligned supervisor tables.
        unsafe {
            tables.write(pages as u64 | 3);
            root.add(512 + slot).write(tables as u64 | 3);
        }
        Some(mapped)
    }
}

impl Registers {
    pub(super) fn reset(&self) {
        // SAFETY: The status byte is covered by the common PCI capability.
        unsafe { write_volatile((self.common + 20) as *mut u8, 0) };
    }

    pub(super) fn configure(
        &self,
        queue_size: u16,
        addresses: &QueueAddresses,
        wanted_features: u32,
    ) -> Option<(u64, u32)> {
        let ([notify], accepted) =
            self.configure_queues([(queue_size, *addresses)], wanted_features)?;
        Some((notify, accepted))
    }

    /// Configures `N` queues after one feature negotiation.
    ///
    /// The caller supplies each queue's size and ring addresses. One reset and
    /// one `FEATURES_OK` cover every queue, which the network device needs for
    /// its separate receive and transmit queues.
    pub(super) fn configure_queues<const N: usize>(
        &self,
        queues: [(u16, QueueAddresses); N],
        wanted_features: u32,
    ) -> Option<([u64; N], u32)> {
        let base = self.common;
        let status = (base + 20) as *mut u8;
        let get16 = |offset| {
            // SAFETY: The common capability covers the aligned register.
            unsafe { read_volatile((base + offset) as *const u16) }
        };
        let put16 = |offset, value| {
            // SAFETY: The common capability covers the aligned writable register.
            unsafe { write_volatile((base + offset) as *mut u16, value) };
        };
        let put32 = |offset, value| {
            // SAFETY: The common capability covers the aligned writable register.
            unsafe { write_volatile((base + offset) as *mut u32, value) };
        };
        let dma_address = |offset, ptr: u64| {
            let [low, high] = [ptr & u64::from(u32::MAX), ptr >> 32];
            put32(offset, u32::try_from(low).unwrap_or(0));
            put32(offset + 4, u32::try_from(high).unwrap_or(0));
        };
        // SAFETY: Registers are mapped PCI MMIO. The caller owns the static queue
        // memory and retains it for as long as the device can reach the addresses.
        unsafe {
            write_volatile(status, 0);
            if !wait(|| read_volatile(status) == 0) {
                return None;
            }
            write_volatile(status, 3);
            put32(0, 1);
            if read_volatile((base + 4) as *const u32) & 1 == 0 {
                return None;
            }
            put32(0, 0);
            let accepted = read_volatile((base + 4) as *const u32) & wanted_features;
            put32(8, 0);
            put32(12, accepted);
            // VIRTIO_F_VERSION_1 in the second feature word.
            put32(8, 1);
            put32(12, 1);
            write_volatile(status, 11);
            if read_volatile(status) & 8 == 0 {
                return None;
            }
            let mut doorbells = [0; N];
            for (index, (queue, addresses)) in queues.into_iter().enumerate() {
                put16(22, u16::try_from(index).ok()?);
                if get16(24) < queue {
                    return None;
                }
                let offset = u32::from(get16(30)).checked_mul(self.notify_multiplier)?;
                if !offset.is_multiple_of(2) || offset.checked_add(2)? > self.notify_length {
                    return None;
                }
                put16(24, queue);
                dma_address(32, addresses.descriptors);
                dma_address(40, addresses.available);
                dma_address(48, addresses.used);
                put16(28, 1);
                doorbells[index] = self.notify + u64::from(offset);
            }
            write_volatile(status, 15);
            Some((doorbells, accepted))
        }
    }

    pub(super) fn read_mac(&self) -> Option<[u8; 6]> {
        let generation = (self.common + 21) as *const u8;
        for _ in 0..16 {
            // SAFETY: The device capability covers the MAC and the generation byte.
            let (before, mac, after) = unsafe {
                (
                    read_volatile(generation),
                    core::array::from_fn(|i| read_volatile((self.device as *const u8).add(i))),
                    read_volatile(generation),
                )
            };
            if before == after {
                return (mac != [0; 6]).then_some(mac);
            }
        }
        None
    }

    pub(super) fn read_capacity(&self) -> Option<u64> {
        let generation = (self.common + 21) as *const u8;
        for _ in 0..16 {
            // SAFETY: The device capability covers two aligned 32-bit capacity words.
            let (before, low, high, after) = unsafe {
                (
                    read_volatile(generation),
                    read_volatile(self.device as *const u32),
                    read_volatile((self.device + 4) as *const u32),
                    read_volatile(generation),
                )
            };
            if before == after {
                let capacity = u64::from(low) | (u64::from(high) << 32);
                return (capacity > 0).then_some(capacity);
            }
        }
        None
    }
}

pub(super) fn wait(mut ready: impl FnMut() -> bool) -> bool {
    let Ok(start) = super::clock::gettime(1) else {
        return false;
    };
    for _ in 0..32_000_000 {
        if ready() {
            return true;
        }
        if super::clock::gettime(1).is_ok_and(|now| now[0] > start[0] + 1) {
            break;
        }
        core::hint::spin_loop();
    }
    false
}
