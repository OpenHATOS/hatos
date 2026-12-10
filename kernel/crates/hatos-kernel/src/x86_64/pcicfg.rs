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
