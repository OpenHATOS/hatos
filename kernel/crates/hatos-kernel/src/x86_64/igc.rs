//! Intel I225/I226 (igc) Ethernet probe: reads link status and the station
//! address through the MMIO registers. This is a read-only first step; it does
//! not yet set up descriptor rings or move packets.

use core::ptr::read_volatile;

use super::pci::{self, Function};

const VENDOR_INTEL: u16 = 0x8086;
/// I225-V, I225-LM, I225-IT, I226-V, I226-LM.
const DEVICES: [u16; 5] = [0x15f3, 0x15f2, 0x0d9f, 0x125c, 0x125b];
const CLASS_ETHERNET: u32 = 0x0002_0000;

const STATUS: usize = 0x8;
const RAL0: usize = 0x5400;
const RAH0: usize = 0x5404;

/// What the probe read.
pub struct Report {
    pub location: u32,
    /// BAR0 as a physical address, or 0 when it lies above the identity map.
    pub base: u32,
    /// Device status register (bit 1 is link up; bits 6 to 7 are the speed).
    pub status: u32,
    /// Station address, first four and last two bytes.
    pub mac: [u32; 2],
}

/// Reads the link status and station address of an igc function.
pub fn probe(function: Function) -> Option<Report> {
    if function.vendor != VENDOR_INTEL
        || !DEVICES.contains(&function.id)
        || function.class & 0xffff_0000 != CLASS_ETHERNET
    {
        return None;
    }
    let (bus, device, number) = (function.bus, function.device, function.function);
    let location = u32::from(bus) << 8 | u32::from(device) << 3 | u32::from(number);
    let low = pci::read32(bus, device, number, 0x10);
    let high = pci::read32(bus, device, number, 0x14);
    if low & 1 != 0 || (low & 6 == 4 && high != 0) {
        return Some(Report {
            location,
            base: 0,
            status: 0,
            mac: [0; 2],
        });
    }
    let base = (low & !0xf) as usize;
    // Memory space (bit 1) and bus mastering (bit 2).
    let command = pci::read32(bus, device, number, 4);
    pci::write32(bus, device, number, 4, command | 6);
    // SAFETY: `base` is the controller's register BAR below 4 GiB, which the
    // kernel's identity map covers (the lower directories are uncached).
    unsafe {
        Some(Report {
            location,
            base: base as u32,
            status: read_volatile((base + STATUS) as *const u32),
            mac: [
                read_volatile((base + RAL0) as *const u32),
                read_volatile((base + RAH0) as *const u32) & 0xffff,
            ],
        })
    }
}
