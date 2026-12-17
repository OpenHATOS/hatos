//! Polled Intel advanced RX/TX descriptors (I225/I226 and QEMU's 82576).

use core::{
    ptr::{read_volatile, write_volatile},
    sync::atomic::{AtomicUsize, Ordering, fence},
};

use super::{
    ethernet::NetDevice,
    pcicfg::{self as pci, Function},
    xhci::dma,
};

const VENDOR_INTEL: u16 = 0x8086;
/// I225-V, I225-LM, I225-IT, I226-V, I226-LM and the emulated 82576.
const DEVICES: [u16; 6] = [0x15f3, 0x15f2, 0x0d9f, 0x125c, 0x125b, 0x10c9];
const CLASS_ETHERNET: u32 = 0x0002_0000;

const CTRL: usize = 0x0;
const STATUS: usize = 0x8;
const MDIC: usize = 0x20;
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
    // An I/O BAR, a BAR above 4 GiB, or a BAR the firmware did not assign.
    if low & 1 != 0 || (low & 6 == 4 && high != 0) || low & !0xf == 0 {
        return Some(Report {
            location,
            base: 0,
            status: 0,
            mac: [0; 2],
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
const RING: usize = 32;
const BUFFER: usize = 2048;
/// Advanced data descriptor command: EOP, insert FCS, report status, DEXT,
/// DTYP data.
const TX_COMMAND: u32 = 0x2b30_0000;

/// Register BAR, TX descriptor ring and TX buffers of the opened controller,
/// for [`panic_send`]; 0 until [`Report::open`] succeeds.
static PANIC_BASE: AtomicUsize = AtomicUsize::new(0);
static PANIC_RING: AtomicUsize = AtomicUsize::new(0);
static PANIC_BUFFERS: AtomicUsize = AtomicUsize::new(0);

fn rd(base: usize, offset: usize) -> u32 {
    // SAFETY: `base` is the register BAR below 4 GiB (see `probe`).
    unsafe { read_volatile((base + offset) as *const u32) }
}

fn wr(base: usize, offset: usize, value: u32) {
    // SAFETY: As `rd`.
    unsafe { write_volatile((base + offset) as *mut u32, value) }
}

fn spin(mut done: impl FnMut() -> bool) -> bool {
    let Ok(start) = super::clock::time_ns(1) else {
        return false;
    };
    while !done() {
        if !super::clock::time_ns(1).is_ok_and(|now| now - start < 5_000_000_000) {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

pub(super) struct Rx {
    base: usize,
    ring: usize,
    buffers: usize,
    head: usize,
    held: bool,
}

impl Rx {
    pub(super) fn link_up(&self) -> bool {
        rd(self.base, STATUS) & 2 != 0
    }

    fn release(&mut self) {
        let desc = self.ring + self.head * 16;
        let buffer = self.buffers + self.head * BUFFER;
        // SAFETY: DD transferred the slot to the CPU. No frame borrow remains.
        unsafe {
            write_volatile(desc as *mut u64, buffer as u64);
            write_volatile((desc + 8) as *mut u64, 0);
        }
        fence(Ordering::Release);
        wr(self.base, RDT, self.head as u32);
        self.head = (self.head + 1) % RING;
        self.held = false;
    }

    pub(super) fn receive(&mut self) -> Option<&[u8]> {
        if self.held {
            self.release();
        }
        for _ in 0..RING {
            let desc = self.ring + self.head * 16;
            // SAFETY: Descriptor and buffer pools are permanent identity-mapped
            // DMA. DD precedes our reads; the next mutable borrow recycles it.
            unsafe {
                let status = read_volatile((desc + 8) as *const u32);
                if status & 1 == 0 {
                    return None;
                }
                fence(Ordering::Acquire);
                let len = usize::from(read_volatile((desc + 12) as *const u16));
                // Require EOP and no physical frame errors. Checksum offload
                // is disabled; smoltcp checks the protocol headers itself.
                if status & 0x9700_0002 == 2 && (14..=1514).contains(&len) {
                    self.held = true;
                    let buffer = self.buffers + self.head * BUFFER;
                    return Some(core::slice::from_raw_parts(buffer as *const u8, len));
                }
            }
            self.release();
        }
        None
    }
}

pub(super) struct Tx {
    base: usize,
    ring: usize,
    buffers: usize,
    tail: usize,
}

impl Tx {
    pub(super) fn ready(&self) -> bool {
        // Leave one slot empty so wrapping TDT never looks like an empty ring.
        // DD on the following slot also implies completion of this older slot.
        let next = (self.tail + 1) % RING;
        // SAFETY: All unused TX descriptors start with DD set.
        let done = unsafe { read_volatile((self.ring + next * 16 + 12) as *const u32) };
        fence(Ordering::Acquire);
        done & 1 != 0
    }

    pub(super) fn send<R>(&mut self, len: usize, fill: impl FnOnce(&mut [u8]) -> R) -> R {
        let desc = self.ring + self.tail * 16;
        let buffer = self.buffers + self.tail * BUFFER;
        // SAFETY: ready() reserved this slot. TX memory is zero-initialized,
        // never modified by the NIC, and not reused until completion.
        unsafe {
            let bytes = core::slice::from_raw_parts_mut(buffer as *mut u8, BUFFER);
            let result = fill(&mut bytes[..len]);
            write_volatile(desc as *mut u64, buffer as u64);
            // Advanced data, EOP, insert FCS, report status, extended.
            write_volatile((desc + 8) as *mut u32, len as u32 | TX_COMMAND);
            write_volatile((desc + 12) as *mut u32, (len as u32) << 14);
            fence(Ordering::Release);
            self.tail = (self.tail + 1) % RING;
            wr(self.base, TDT, self.tail as u32);
            result
        }
    }
}

/// Send one Ethernet frame from the panic path: no lock, no allocation.
///
/// Reads the tail from the TDT register (the hardware's view, not the
/// driver's `Tx`, which the panicking CPU may have been changing), waits while
/// `more` allows for the slot after it to be free (the ring keeps one slot
/// empty), writes the frame into the tail slot's preallocated buffer, moves
/// TDT and polls that slot's DD bit while `more` allows. A descriptor the
/// normal path had written but not yet published is overwritten. Call only
/// when no other CPU can be in the normal send path (the panic path checks
/// that every other CPU parked).
pub(super) fn panic_send(frame: &[u8], mut more: impl FnMut() -> bool) -> bool {
    let base = PANIC_BASE.load(Ordering::Acquire);
    let ring = PANIC_RING.load(Ordering::Relaxed);
    let buffers = PANIC_BUFFERS.load(Ordering::Relaxed);
    let Ok(len) = u32::try_from(frame.len()) else {
        return false;
    };
    if base == 0 || frame.is_empty() || frame.len() > BUFFER {
        return false;
    }
    let tail = rd(base, TDT) as usize;
    if tail >= RING {
        return false;
    }
    let next = (tail + 1) % RING;
    let Ok(next_tdt) = u32::try_from(next) else {
        return false;
    };
    let done = |slot: usize| {
        // SAFETY: The TX ring is permanent identity-mapped DMA memory.
        let status = unsafe { read_volatile((ring + slot * 16 + 12) as *const u32) };
        fence(Ordering::Acquire);
        status & 1 != 0
    };
    while !done(next) {
        if !more() {
            return false;
        }
        core::hint::spin_loop();
    }
    let desc = ring + tail * 16;
    let buffer = buffers + tail * BUFFER;
    // SAFETY: Slot `tail` is not yet given to the NIC (TDT points at it) and
    // the panic path calls this only after every other CPU parked, so this
    // CPU alone writes the slot and its buffer before moving TDT past it. The
    // copy goes through raw pointers: no Rust reference to the DMA buffer,
    // which the normal path also uses through its own slice, is formed here.
    // The buffer is `BUFFER` bytes and `frame.len() <= BUFFER` (checked above).
    unsafe {
        core::ptr::copy_nonoverlapping(frame.as_ptr(), buffer as *mut u8, frame.len());
        write_volatile(desc as *mut u64, buffer as u64);
        write_volatile((desc + 8) as *mut u32, len | TX_COMMAND);
        write_volatile((desc + 12) as *mut u32, len << 14);
    }
    fence(Ordering::Release);
    wr(base, TDT, next_tdt);
    while !done(tail) {
        if !more() {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

impl Report {
    pub(super) fn open(&self) -> Option<([u8; 6], NetDevice)> {
        let base = self.base as usize;
        let [a, b, c, d] = self.mac[0].to_le_bytes();
        let [e, f, ..] = self.mac[1].to_le_bytes();
        let mac = [a, b, c, d, e, f];
        if base == 0 || mac == [0; 6] || a & 1 != 0 {
            return None;
        }
        // Full device reset (iPXE left the controller configured), then set link up
        // and let the PHY autonegotiate.
        wr(base, IMC, !0);
        wr(base, RCTL, 0);
        wr(base, TCTL, 0);
        wr(base, CTRL, rd(base, CTRL) | 1 << 26);
        if !spin(|| rd(base, CTRL) & 1 << 26 == 0) {
            return None;
        }
        wr(base, IMC, !0);
        wr(base, CTRL, (rd(base, CTRL) | 1 << 6) & !(1 << 11 | 1 << 12));
        if rd(base, STATUS) & 2 == 0 {
            // Reset can leave the PHY idle (notably on the 82576). Write
            // BMCR on PHY 1 to enable and restart speed negotiation.
            wr(base, MDIC, (1 << 26) | (1 << 21) | 0x1200);
            // Queues do not require carrier. DHCP starts when the link comes up.
        }
        wr(base, RAL0, self.mac[0]);
        wr(base, RAH0, self.mac[1] | (1 << 31));
        let rx = dma(RING * 16, 128)?;
        let tx = dma(RING * 16, 128)?;
        let rx_buffers = dma(RING * BUFFER, 4096)?;
        let tx_buffers = dma(RING * BUFFER, 4096)?;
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
                return None;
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
                return None;
            }
            for index in 0..RING {
                write_volatile(
                    (rx + index * 16) as *mut u64,
                    (rx_buffers + index * BUFFER) as u64,
                );
                write_volatile((tx + index * 16 + 12) as *mut u32, 1);
            }
            fence(Ordering::Release);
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
                return None;
            }
            wr(base, TCTL, 1 << 1 | 1 << 3 | 0x0f << 4 | 0x3f << 12);
        }
        PANIC_RING.store(tx, Ordering::Relaxed);
        PANIC_BUFFERS.store(tx_buffers, Ordering::Relaxed);
        PANIC_BASE.store(base, Ordering::Release);
        Some((
            mac,
            NetDevice::Intel(
                Rx {
                    base,
                    ring: rx,
                    buffers: rx_buffers,
                    head: 0,
                    held: false,
                },
                Tx {
                    base,
                    ring: tx,
                    buffers: tx_buffers,
                    tail: 0,
                },
            ),
        ))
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
