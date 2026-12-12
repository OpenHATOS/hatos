//! PCI configuration-space access through the legacy 0xCF8/0xCFC ports.
use core::arch::asm;

const ADDRESS: u16 = 0xcf8;
const DATA: u16 = 0xcfc;

/// One PCI function found by [`scan`].
#[derive(Clone, Copy)]
pub struct Function {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor: u16,
    pub id: u16,
    /// Class code, subclass and programming interface packed as `0xCCSSPP`.
    pub class: u32,
}

fn config_address(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    0x8000_0000
        | u32::from(bus) << 16
        | u32::from(device & 31) << 11
        | u32::from(function & 7) << 8
        | u32::from(offset & 0xfc)
}

/// Reads a 32-bit configuration register.
pub fn read32(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    let value: u32;
    // SAFETY: Ports 0xCF8 and 0xCFC are the standard PCI configuration mechanism
    // 1 registers. Reading a missing function returns all ones.
    unsafe {
        asm!("out dx, eax", in("dx") ADDRESS,
            in("eax") config_address(bus, device, function, offset),
            options(nomem, nostack, preserves_flags));
        asm!("in eax, dx", in("dx") DATA, out("eax") value,
            options(nomem, nostack, preserves_flags));
    }
    value
}

/// Writes a 32-bit configuration register.
pub fn write32(bus: u8, device: u8, function: u8, offset: u8, value: u32) {
    // SAFETY: Standard PCI configuration mechanism 1 ports.
    unsafe {
        asm!("out dx, eax", in("dx") ADDRESS,
            in("eax") config_address(bus, device, function, offset),
            options(nomem, nostack, preserves_flags));
        asm!("out dx, eax", in("dx") DATA, in("eax") value,
            options(nomem, nostack, preserves_flags));
    }
}

/// Enable an identity-mapped memory BAR and bus mastering on the device
/// and its upstream root bridge. Keep write-one-to-clear status bits zero.
pub(super) fn enable_bar0(slot: Function) -> Option<usize> {
    let read = |offset| read32(slot.bus, slot.device, slot.function, offset);
    let low = read(0x10);
    let base = low & !0xf;
    if !matches!(low & 7, 0 | 4) || (low & 4 != 0 && read(0x14) != 0) || base == 0 {
        return None;
    }
    write32(
        slot.bus,
        slot.device,
        slot.function,
        4,
        (read(4) & 0xffff) | 6,
    );
    if slot.bus != 0 {
        for device in 0..32 {
            for function in 0..8 {
                if read32(0, device, function, 0x0c) >> 16 & 0x7f != 1 {
                    continue;
                }
                let buses = read32(0, device, function, 0x18);
                let range = (buses >> 8 & 0xff)..=(buses >> 16 & 0xff);
                if range.contains(&u32::from(slot.bus)) {
                    let command = read32(0, device, function, 4) & 0xffff;
                    write32(0, device, function, 4, command | 6);
                }
            }
        }
    }
    Some(base as usize)
}

/// Calls `visit` for every PCI function on every bus.
pub fn scan(mut visit: impl FnMut(Function)) {
    for bus in 0..=255u8 {
        for device in 0..32u8 {
            if read32(bus, device, 0, 0) & 0xffff == 0xffff {
                continue;
            }
            let multifunction = read32(bus, device, 0, 0x0c) >> 16 & 0x80 != 0;
            for function in 0..if multifunction { 8 } else { 1 } {
                let ids = read32(bus, device, function, 0);
                if ids & 0xffff == 0xffff {
                    continue;
                }
                visit(Function {
                    bus,
                    device,
                    function,
                    vendor: ids as u16,
                    id: (ids >> 16) as u16,
                    class: read32(bus, device, function, 8) >> 8,
                });
            }
        }
    }
}
