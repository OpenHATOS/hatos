//! xHCI host controller bring-up: reset, and report connected ports.
//!
//! Only controllers whose registers sit below 4 GiB are used, because the
//! kernel's identity map covers that range (uncached above 3 GiB).
use super::pci::{self, Function};
use core::ptr::{read_volatile, write_volatile};

const CLASS_XHCI: u32 = 0x0c_0330;
const USBCMD_RUN: u32 = 1;
const USBCMD_RESET: u32 = 1 << 1;
const USBSTS_HALTED: u32 = 1;
const USBSTS_NOT_READY: u32 = 1 << 11;
const PORT_CONNECTED: u32 = 1;
const PORT_POWER: u32 = 1 << 9;
/// PORTSC bits that are safe to write back: everything except the RW1C change
/// bits and the port-enable bit.
const PORT_PRESERVE: u32 = 0x0e00_c3e0;

/// What [`probe`] learned about one controller.
pub struct Report {
    pub location: u32,
    pub version: u16,
    pub ports: u32,
    pub connected: u32,
    pub reset_ok: bool,
}

fn reg(base: usize, offset: usize) -> *mut u32 {
    (base + offset) as *mut u32
}

fn wait(mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..5_000_000 {
        if done() {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

/// Resets one xHCI controller and counts ports with a device attached.
pub fn probe(function: Function) -> Option<Report> {
    if function.class != CLASS_XHCI {
        return None;
    }
    let (bus, device, number) = (function.bus, function.device, function.function);
    let low = pci::read32(bus, device, number, 0x10);
    let high = pci::read32(bus, device, number, 0x14);
    // A memory BAR is 32-bit (type 0) or 64-bit (type 2).
    if low & 1 != 0 || (low & 6 == 4 && high != 0) {
        return None;
    }
    let base = (low & !0xf) as usize;
    if base == 0 {
        return None;
    }
    // Memory space (bit 1) and bus mastering (bit 2).
    let command = pci::read32(bus, device, number, 4);
    pci::write32(bus, device, number, 4, command | 6);

    // SAFETY: `base` is the controller's MMIO BAR below 4 GiB, which the kernel's
    // identity map covers. Capability registers: CAPLENGTH at 0, HCIVERSION at 2,
    // HCSPARAMS1 at 4 (ports in bits 24 to 31).
    unsafe {
        let capability = read_volatile(reg(base, 0));
        let operational = base + (capability & 0xff) as usize;
        let version = (capability >> 16) as u16;
        let ports = read_volatile(reg(base, 4)) >> 24;

        let command_register = reg(operational, 0);
        let status = reg(operational, 4);
        write_volatile(
            command_register,
            read_volatile(command_register) & !USBCMD_RUN,
        );
        let halted = wait(|| read_volatile(status) & USBSTS_HALTED != 0);
        write_volatile(command_register, USBCMD_RESET);
        let reset_ok = halted
            && wait(|| read_volatile(command_register) & USBCMD_RESET == 0)
            && wait(|| read_volatile(status) & USBSTS_NOT_READY == 0);

        // A reset can leave ports unpowered, so power them and let devices settle.
        for port in 0..ports as usize {
            let portsc = reg(operational, 0x400 + port * 16);
            write_volatile(portsc, read_volatile(portsc) & PORT_PRESERVE | PORT_POWER);
        }
        for _ in 0..30_000_000 {
            core::hint::spin_loop();
        }
        let mut connected = 0;
        for port in 0..ports as usize {
            // PORTSC registers start at operational + 0x400, 16 bytes each.
            if read_volatile(reg(operational, 0x400 + port * 16)) & PORT_CONNECTED != 0 {
                connected += 1;
            }
        }
        Some(Report {
            location: u32::from(bus) << 16 | u32::from(device) << 8 | u32::from(number),
            version,
            ports,
            connected,
            reset_ok,
        })
    }
}
