//! PCI configuration discovery on the x86 QEMU machine.
#![expect(unsafe_code, reason = "x86 PCI configuration address and data ports")]

use core::arch::asm;

const CONFIG_ADDRESS: u16 = 0xcf8;
const CONFIG_DATA: u16 = 0xcfc;
const VIRTIO_GPU: u32 = 0x1050_1af4;
const VIRTIO_SOUND: u32 = 0x1059_1af4;
const VIRTIO_BLOCK: u32 = 0x1042_1af4;
const VIRTIO_NET: u32 = 0x1041_1af4;

#[derive(Clone, Copy)]
pub(super) struct Region {
    pub(super) base: u64,
    pub(super) length: u32,
}

pub(super) struct VirtioTransport {
    pub(super) common: Region,
    pub(super) notify: Region,
    pub(super) device: Region,
    pub(super) notify_multiplier: u32,
}

pub(super) struct Function {
    device: u8,
    function: u8,
}

pub(super) struct Identity {
    pub(super) device: u8,
    pub(super) function: u8,
    pub(super) ids: [u16; 4],
    pub(super) revision: u8,
}

impl Function {
    pub(super) fn identity(&self) -> Identity {
        let [v0, v1, d0, d1] = self.read(0).to_le_bytes();
        let [s0, s1, t0, t1] = self.read(0x2c).to_le_bytes();
        Identity {
            device: self.device,
            function: self.function,
            ids: [[v0, v1], [d0, d1], [s0, s1], [t0, t1]].map(u16::from_le_bytes),
            revision: self.read(8).to_le_bytes()[0],
        }
    }

    fn read(&self, offset: u8) -> u32 {
        let address = 0x8000_0000
            | (u32::from(self.device) << 11)
            | (u32::from(self.function) << 8)
            | u32::from(offset & !3);
        let value: u32;
        // SAFETY: Configuration mechanism 1 uses these QEMU PCI ports.
        // Boot code is single-threaded, with interrupts disabled.
        unsafe {
            asm!("out dx, eax", in("dx") CONFIG_ADDRESS, in("eax") address, options(nomem, nostack, preserves_flags));
            asm!("in eax, dx", in("dx") CONFIG_DATA, out("eax") value, options(nomem, nostack, preserves_flags));
        }
        value
    }

    pub(super) fn enable_memory(&self) {
        self.enable_command_bits(2);
    }

    pub(super) fn enable_memory_dma(&self) {
        self.enable_command_bits(6);
    }

    fn enable_command_bits(&self, bits: u16) {
        let selector =
            0x8000_0004 | (u32::from(self.device) << 11) | (u32::from(self.function) << 8);
        let [a, b, ..] = self.read(4).to_le_bytes();
        let command = u16::from_le_bytes([a, b]) | bits;
        // SAFETY: This is the selected VirtIO PCI function. A word write preserves
        // the adjacent PCI status register and its write-one-to-clear bits.
        unsafe {
            asm!("out dx, eax", in("dx") CONFIG_ADDRESS, in("eax") selector, options(nomem, nostack, preserves_flags));
            asm!("out dx, ax", in("dx") CONFIG_DATA, in("ax") command, options(nomem, nostack, preserves_flags));
        }
    }

    fn memory_bar(&self, bar: u8) -> Option<u64> {
        if bar >= 6 {
            return None;
        }
        let register = 0x10 + 4 * bar;
        let low = self.read(register);
        let high = match low & 7 {
            0 => 0,
            4 if bar < 5 => self.read(register + 4),
            _ => return None,
        };
        let base = (u64::from(high) << 32) | u64::from(low & !0xf);
        (base != 0).then_some(base)
    }

    fn capability_region(&self, offset: u8) -> Option<Region> {
        let bar = self.read(offset + 4).to_le_bytes()[0];
        let displacement = u64::from(self.read(offset + 8));
        let length = self.read(offset + 12);
        let base = self.memory_bar(bar)?.checked_add(displacement)?;
        base.checked_add(u64::from(length))?;
        (length != 0).then_some(Region { base, length })
    }

    fn virtio_transport(&self, device_config_length: u32) -> Option<VirtioTransport> {
        const CAPABILITY_LIST: u32 = 1 << 20;
        const VENDOR_CAPABILITY: u8 = 9;
        if self.read(4) & CAPABILITY_LIST == 0 {
            return None;
        }
        let mut offset = self.read(0x34).to_le_bytes()[0] & !3;
        let (mut common, mut notify, mut device) = (None, None, None);
        for _ in 0..48 {
            if !(0x40..=0xfc).contains(&offset) {
                break;
            }
            let [id, next, len, kind] = self.read(offset).to_le_bytes();
            if id == VENDOR_CAPABILITY && len >= 16 && offset <= 0xf0 {
                match kind {
                    1 => common = self.capability_region(offset),
                    2 if len >= 20 && offset <= 0xec => {
                        notify = self
                            .capability_region(offset)
                            .map(|region| (region, self.read(offset + 16)));
                    }
                    4 => device = self.capability_region(offset),
                    _ => {}
                }
            }
            offset = next & !3;
        }
        let common = common.filter(|region| region.length >= 56)?;
        let device = device.filter(|region| region.length >= device_config_length)?;
        let (notify, notify_multiplier) = notify.filter(|(region, _)| region.length >= 2)?;
        Some(VirtioTransport {
            common,
            notify,
            device,
            notify_multiplier,
        })
    }
}

pub(super) fn find_virtio_gpu() -> Option<(Function, VirtioTransport)> {
    find_virtio(VIRTIO_GPU, 16, "GPU")
}

// QEMU's sound config includes jacks, streams, and channel maps. Controls
// are optional and are not needed for a PCM playback probe.
pub(super) fn find_virtio_sound() -> Option<(Function, VirtioTransport)> {
    find_virtio(VIRTIO_SOUND, 12, "sound")
}

pub(super) fn find_virtio_block() -> Option<(Function, VirtioTransport)> {
    find_virtio(VIRTIO_BLOCK, 8, "block")
}

pub(super) fn find_virtio_net() -> Option<(Function, VirtioTransport)> {
    find_virtio(VIRTIO_NET, 6, "net")
}

fn find_virtio(
    pci_id: u32,
    device_config_length: u32,
    name: &str,
) -> Option<(Function, VirtioTransport)> {
    for device in 0..32 {
        let first = Function {
            device,
            function: 0,
        };
        if first.read(0) == u32::MAX {
            continue;
        }
        let functions = if first.read(0x0c) & 0x0080_0000 == 0 {
            1
        } else {
            8
        };
        for function in 0..functions {
            let slot = Function { device, function };
            if slot.read(0) != pci_id {
                continue;
            }
            let Some(transport) = slot.virtio_transport(device_config_length) else {
                continue;
            };
            super::serial("HATOS x86 PCI: VirtIO ");
            super::serial(name);
            super::serial(" transport bus=00 device=");
            super::serial_hex(u64::from(device));
            super::serial(" function=");
            super::serial_hex(u64::from(function));
            super::serial(" common=");
            super::serial_hex(transport.common.base);
            super::serial(" notify=");
            super::serial_hex(transport.notify.base);
            super::serial(" multiplier=");
            super::serial_hex(u64::from(transport.notify_multiplier));
            super::serial(" device config=");
            super::serial_hex(transport.device.base);
            super::serial("\r\n");
            return Some((slot, transport));
        }
    }
    None
}
