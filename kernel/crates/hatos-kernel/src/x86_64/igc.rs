//! Intel I225/I226 (igc) Ethernet probe: reads link status and the station
//! address through the MMIO registers. This is a read-only first step; it does
//! not yet set up descriptor rings or move packets.

use core::ptr::{read_volatile, write_volatile};

use super::{
    pcicfg::{self as pci, Function},
    xhci::dma,
};

const VENDOR_INTEL: u16 = 0x8086;
/// I225-V, I225-LM, I225-IT, I226-V, I226-LM.
const DEVICES: [u16; 5] = [0x15f3, 0x15f2, 0x0d9f, 0x125c, 0x125b];
const CLASS_ETHERNET: u32 = 0x0002_0000;

const CTRL: usize = 0x0;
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
    /// Outcome of a DHCP DISCOVER: see [`discover`].
    pub dhcp: [u32; 3],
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
    // An I/O BAR, a BAR above 4 GiB, or a BAR the firmware did not assign.
    if low & 1 != 0 || (low & 6 == 4 && high != 0) || low & !0xf == 0 {
        return Some(Report {
            location,
            base: 0,
            status: 0,
            mac: [0; 2],
            dhcp: [0; 3],
        });
    }
    let base = (low & !0xf) as usize;
    // Memory space (bit 1) and bus mastering (bit 2), here and on every PCI
    // bridge above the device: firmware may leave bus mastering off on the
    // bridge, which blocks the device's DMA.
    let command = pci::read32(bus, device, number, 4);
    pci::write32(bus, device, number, 4, command | 6);
    enable_bridge_dma(bus);
    // SAFETY: `base` is the controller's register BAR below 4 GiB, which the
    // kernel's identity map covers (the lower directories are uncached).
    unsafe {
        let mac = [
            read_volatile((base + RAL0) as *const u32),
            read_volatile((base + RAH0) as *const u32) & 0xffff,
        ];
        Some(Report {
            location,
            base: base as u32,
            status: read_volatile((base + STATUS) as *const u32),
            mac,
            dhcp: discover(base, mac),
        })
    }
}

const RCTL: usize = 0x100;
const TCTL: usize = 0x400;
const RDBAL: usize = 0xc000;
const RDBAH: usize = 0xc004;
const RDLEN: usize = 0xc008;
const SRRCTL: usize = 0xc00c;
const RDH: usize = 0xc010;
const RDT: usize = 0xc018;
const RXDCTL: usize = 0xc028;
const TDBAL: usize = 0xe000;
const TDBAH: usize = 0xe004;
const TDLEN: usize = 0xe008;
const TDH: usize = 0xe010;
const TDT: usize = 0xe018;
const TXDCTL: usize = 0xe028;
const IMC: usize = 0xd8;
const ENABLE: u32 = 1 << 25;
const RING: usize = 8;

fn rd(base: usize, offset: usize) -> u32 {
    // SAFETY: `base` is the register BAR below 4 GiB (see `probe`).
    unsafe { read_volatile((base + offset) as *const u32) }
}

fn wr(base: usize, offset: usize, value: u32) {
    // SAFETY: As `rd`.
    unsafe { write_volatile((base + offset) as *mut u32, value) }
}

fn spin(mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..200_000_000u32 {
        if done() {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

/// Builds a broadcast DHCP DISCOVER frame in `frame` and returns its length.
fn put(frame: &mut [u8; 400], at: &mut usize, bytes: &[u8]) {
    frame[*at..*at + bytes.len()].copy_from_slice(bytes);
    *at += bytes.len();
}

fn discover_frame(frame: &mut [u8; 400], mac: [u8; 6]) -> usize {
    let mut at = 0;
    // Ethernet: broadcast, our address, IPv4.
    put(frame, &mut at, &[0xff; 6]);
    put(frame, &mut at, &mac);
    put(frame, &mut at, &[0x08, 0x00]);
    let ip_start = at;
    // IPv4 header (checksum below), UDP 68 to 67 (checksum 0).
    put(
        frame,
        &mut at,
        &[
            0x45, 0, 0, 0, 0, 1, 0, 0, 64, 17, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255,
        ],
    );
    put(frame, &mut at, &[0, 68, 0, 67, 0, 0, 0, 0]);
    let udp_start = at;
    // BOOTP: request, Ethernet, 6 byte hardware address, xid, broadcast flag.
    put(
        frame,
        &mut at,
        &[1, 1, 6, 0, 0x48, 0x41, 0x54, 0x4f, 0, 0, 0x80, 0],
    );
    put(frame, &mut at, &[0; 16]);
    put(frame, &mut at, &mac);
    put(frame, &mut at, &[0; 10 + 64 + 128]);
    // Magic cookie, DHCPDISCOVER, end.
    put(frame, &mut at, &[99, 130, 83, 99, 53, 1, 1, 255]);
    let end = at;
    let udp_len = (end - udp_start + 8) as u16;
    frame[ip_start + 2..ip_start + 4].copy_from_slice(&((end - ip_start) as u16).to_be_bytes());
    frame[udp_start - 4..udp_start - 2].copy_from_slice(&udp_len.to_be_bytes());
    let mut sum = 0u32;
    for pair in frame[ip_start..ip_start + 20].chunks(2) {
        sum += u32::from(pair[0]) << 8 | u32::from(pair[1]);
    }
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    frame[ip_start + 10..ip_start + 12].copy_from_slice(&(!(sum as u16)).to_be_bytes());
    end.max(60)
}

/// Sets up one receive and one transmit ring, sends a DHCPDISCOVER and waits for
/// the reply. Returns `[stage, frame length, offered address]`: stage 0 means an
/// offer arrived, 1 no memory, 2 no link, 3 transmit not completed, 4 no reply,
/// 5 the device reset did not finish, 6 the old queues did not stop.
fn discover(base: usize, mac: [u32; 2]) -> [u32; 3] {
    let mac_bytes = [
        mac[0] as u8,
        (mac[0] >> 8) as u8,
        (mac[0] >> 16) as u8,
        (mac[0] >> 24) as u8,
        mac[1] as u8,
        (mac[1] >> 8) as u8,
    ];
    let (Some(rx), Some(tx), Some(rx_buffers), Some(tx_buffer)) = (
        dma(RING * 16, 128),
        dma(RING * 16, 128),
        dma(RING * 2048, 4096),
        dma(2048, 4096),
    ) else {
        return [1, 0, 0];
    };
    // Full device reset (iPXE left the controller configured), then set link up
    // and let the PHY autonegotiate.
    wr(base, IMC, !0);
    wr(base, RCTL, 0);
    wr(base, TCTL, 0);
    wr(base, CTRL, rd(base, CTRL) | 1 << 26);
    if !spin(|| rd(base, CTRL) & 1 << 26 == 0) {
        // The reset did not finish: leave the rings alone.
        return [5, rd(base, CTRL), 0];
    }
    wr(base, IMC, !0);
    wr(base, CTRL, (rd(base, CTRL) | 1 << 6) & !(1 << 11 | 1 << 12));
    if !spin(|| rd(base, STATUS) & 2 != 0) {
        return [2, rd(base, STATUS), 0];
    }
    // SAFETY: Descriptor memory was just allocated below 4 GiB.
    unsafe {
        wr(base, IMC, !0);
        wr(base, RCTL, 0);
        wr(base, TCTL, 0);
        // iPXE left its own queues running: stop them before reprogramming.
        wr(base, RXDCTL, 0);
        wr(base, TXDCTL, 0);
        if !spin(|| rd(base, RXDCTL) & ENABLE == 0 && rd(base, TXDCTL) & ENABLE == 0) {
            // The old queues still run: do not give the device new rings.
            return [6, rd(base, RXDCTL), rd(base, TXDCTL)];
        }
        // Receive ring: advanced descriptors, 2 KiB buffers, whole ring given to
        // the device.
        wr(base, RDBAL, rx as u32);
        wr(base, RDBAH, 0);
        wr(base, RDLEN, (RING * 16) as u32);
        wr(base, SRRCTL, 2 | 1 << 25);
        wr(base, RDH, 0);
        wr(base, RDT, 0);
        wr(base, RXDCTL, ENABLE | 8 | 8 << 8 | 1 << 16);
        if !spin(|| rd(base, RXDCTL) & ENABLE != 0) {
            return [2, 0xa, 0];
        }
        for index in 0..RING {
            write_volatile(
                (rx + index * 16) as *mut u64,
                (rx_buffers + index * 2048) as u64,
            );
        }
        wr(base, RDT, (RING - 1) as u32);
        // Accept broadcast, strip the CRC.
        wr(base, RCTL, 1 << 1 | 1 << 15 | 1 << 26);
        // Transmit ring.
        wr(base, TDBAL, tx as u32);
        wr(base, TDBAH, 0);
        wr(base, TDLEN, (RING * 16) as u32);
        wr(base, TDH, 0);
        wr(base, TDT, 0);
        wr(base, TXDCTL, ENABLE | 8 | 1 << 8 | 1 << 16);
        if !spin(|| rd(base, TXDCTL) & ENABLE != 0) {
            return [2, 0xb, 0];
        }
        wr(base, TCTL, 1 << 1 | 1 << 3 | 0x0f << 4 | 0x3f << 12);
        let mut frame = [0u8; 400];
        let length = discover_frame(&mut frame, mac_bytes);
        core::ptr::copy_nonoverlapping(frame.as_ptr(), tx_buffer as *mut u8, length);
        // Advanced data descriptor: end of packet, insert FCS, extended, report
        // status; PAYLEN in the upper status word.
        write_volatile(tx as *mut u64, tx_buffer as u64);
        write_volatile(
            (tx + 8) as *mut u32,
            length as u32 | 3 << 20 | 1 << 24 | 1 << 25 | 1 << 27 | 1 << 29,
        );
        write_volatile((tx + 12) as *mut u32, (length as u32) << 14);
        wr(base, TDT, 1);
        if !spin(|| read_volatile((tx + 12) as *const u32) & 1 != 0) {
            return [
                3 | rd(base, TDH) << 8 | rd(base, TDT) << 16,
                rd(base, TXDCTL),
                rd(base, TCTL),
            ];
        }
        // Wait for any frame whose BOOTP reply carries an offered address.
        let mut head = 0usize;
        let found = spin(|| {
            let status = read_volatile((rx + head * 16 + 8) as *const u32);
            if status & 1 == 0 {
                return false;
            }
            let at = rx_buffers + head * 2048;
            let udp = read_volatile((at + 36) as *const u16);
            let reply = read_volatile((at + 42) as *const u8);
            if udp == 0x4400 && reply == 2 {
                return true;
            }
            // Not ours (ARP, other traffic): hand the descriptor back.
            write_volatile((rx + head * 16) as *mut u64, at as u64);
            write_volatile((rx + head * 16 + 8) as *mut u64, 0);
            head = (head + 1) % RING;
            false
        });
        if !found {
            return [4, 0, 0];
        }
        let at = rx_buffers + head * 2048;
        let length = read_volatile((rx + head * 16 + 12) as *const u16);
        // yiaddr sits 16 bytes into BOOTP, which starts at frame offset 42.
        // The field is not 4-byte aligned in the frame, so read it bytewise.
        let yiaddr = (at + 42 + 16) as *const u8;
        let offered = u32::from_be_bytes([
            read_volatile(yiaddr),
            read_volatile(yiaddr.add(1)),
            read_volatile(yiaddr.add(2)),
            read_volatile(yiaddr.add(3)),
        ]);
        [0, u32::from(length), offered]
    }
}

/// Sets bus mastering on the bridges of bus 0 whose secondary to subordinate bus
/// range covers `bus`.
fn enable_bridge_dma(bus: u8) {
    for device in 0..32u8 {
        for function in 0..8u8 {
            if pci::read32(0, device, function, 0) & 0xffff == 0xffff {
                continue;
            }
            // Header type 1 is a PCI-to-PCI bridge.
            if pci::read32(0, device, function, 0x0c) >> 16 & 0x7f != 1 {
                continue;
            }
            let buses = pci::read32(0, device, function, 0x18);
            if buses >> 8 & 0xff <= u32::from(bus) && u32::from(bus) <= buses >> 16 & 0xff {
                let command = pci::read32(0, device, function, 4);
                pci::write32(0, device, function, 4, command | 4);
            }
        }
    }
}
