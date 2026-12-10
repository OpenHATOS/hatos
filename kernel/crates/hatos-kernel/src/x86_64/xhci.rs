//! xHCI host controller bring-up: reset, rings, and a No-Op command.
//!
//! Only controllers whose registers sit below 4 GiB are used, because the
//! kernel's identity map covers that range (uncached above 3 GiB).
use super::pci::{self, Function};
use alloc::alloc::{Layout, alloc_zeroed};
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
    /// The controller completed a No-Op command through its rings.
    pub noop_ok: bool,
    /// Failing stage, `USBSTS`, event status and event control (all zero on success).
    pub detail: [u32; 4],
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
        let detail = if reset_ok {
            start_and_noop(base, operational)
        } else {
            [9, 0, 0, 0]
        };
        let noop_ok = detail[0] == 0;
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
            noop_ok,
            detail,
        })
    }
}

const TRB_TYPE_LINK: u32 = 6 << 10;
const TRB_TYPE_NOOP: u32 = 23 << 10;
const TRB_TYPE_ENABLE_SLOT: u32 = 9 << 10;
const TRB_TYPE_COMMAND_COMPLETION: u32 = 33;
const TRB_CYCLE: u32 = 1;
const RING_TRBS: usize = 16;

/// Allocates zeroed, aligned memory below 4 GiB (the heap lies below 3 GiB).
fn dma(size: usize, align: usize) -> Option<usize> {
    let layout = Layout::from_size_align(size, align).ok()?;
    // SAFETY: The layout has a non-zero size.
    let pointer = unsafe { alloc_zeroed(layout) } as usize;
    (pointer != 0 && pointer < 1 << 32).then_some(pointer)
}

/// Programs the device context array, command ring and one event ring, starts
/// the controller, and waits for a No-Op command to complete.
///
/// # Safety
/// `base` and `operational` must address a reset xHCI controller's registers.
unsafe fn start_and_noop(base: usize, operational: usize) -> [u32; 4] {
    // SAFETY: Per the function contract. Register offsets follow xHCI 1.1:
    // HCSPARAMS2 at 8, DBOFF at 0x14, RTSOFF at 0x18; CRCR at 0x18, DCBAAP at
    // 0x30, CONFIG at 0x38; interrupter 0 at runtime + 0x20.
    unsafe {
        let hcsparams2 = read_volatile(reg(base, 8));
        let doorbells = base + (read_volatile(reg(base, 0x14)) & !3) as usize;
        let runtime = base + (read_volatile(reg(base, 0x18)) & !0x1f) as usize;
        let scratchpads = (hcsparams2 >> 27 & 0x1f) | (hcsparams2 >> 21 & 0x1f) << 5;

        let (Some(dcbaa), Some(commands), Some(events), Some(segment)) = (
            dma(2048, 64),
            dma(RING_TRBS * 16, 64),
            dma(RING_TRBS * 16, 64),
            dma(16, 64),
        ) else {
            return [1, 0, 0, 0];
        };
        if scratchpads != 0 {
            let (Some(array), Some(_)) = (dma(scratchpads as usize * 8, 64), Some(())) else {
                return [1, 0, 0, 0];
            };
            for index in 0..scratchpads as usize {
                let Some(page) = dma(4096, 4096) else {
                    return [1, 0, 0, 0];
                };
                write_volatile((array + index * 8) as *mut u64, page as u64);
            }
            write_volatile(dcbaa as *mut u64, array as u64);
        }
        // Link TRB at the end of the command ring points back to its start.
        let link = commands + (RING_TRBS - 1) * 16;
        write_volatile(link as *mut u64, commands as u64);
        write_volatile((link + 12) as *mut u32, TRB_TYPE_LINK | TRB_CYCLE | 2);
        // Event ring segment table: one entry.
        write_volatile(segment as *mut u64, events as u64);
        write_volatile((segment + 8) as *mut u32, RING_TRBS as u32);

        write_volatile(reg(operational, 0x38), 8);
        write_volatile(reg(operational, 0x30).cast::<u64>(), dcbaa as u64);
        write_volatile(reg(operational, 0x18).cast::<u64>(), commands as u64 | 1);
        let interrupter = runtime + 0x20;
        write_volatile(reg(interrupter, 8), 1);
        write_volatile(reg(interrupter, 0x18).cast::<u64>(), events as u64);
        write_volatile(reg(interrupter, 0x10).cast::<u64>(), segment as u64);

        let command_register = reg(operational, 0);
        write_volatile(
            command_register,
            read_volatile(command_register) | USBCMD_RUN,
        );
        if !wait(|| read_volatile(reg(operational, 4)) & USBSTS_HALTED == 0) {
            return [2, read_volatile(reg(operational, 4)), 0, 0];
        }
        let mut ring = CommandRing {
            commands,
            events,
            doorbells,
            enqueue: 0,
            dequeue: 0,
        };
        let noop = ring.submit(TRB_TYPE_NOOP);
        let slot = noop.and_then(|_| ring.submit(TRB_TYPE_ENABLE_SLOT));
        let (done, status, control) = match (noop, slot) {
            (Some(_), Some(event)) => (true, event.0, event.1),
            (Some(event), None) | (None, Some(event)) => (false, event.0, event.1),
            (None, None) => (false, 0, 0),
        };
        let usbsts = read_volatile(reg(operational, 4));
        // Stop again so later code starts from a halted controller.
        write_volatile(
            command_register,
            read_volatile(command_register) & !USBCMD_RUN,
        );
        let stage = if !done {
            3
        } else if status >> 24 != 1 {
            4
        } else {
            0
        };
        // On success report the slot ID the controller assigned (control bits 24 to 31).
        [
            stage,
            usbsts,
            status,
            if done { control >> 24 } else { control },
        ]
    }
}

/// Single-segment command ring and event ring state for polled command use.
struct CommandRing {
    commands: usize,
    events: usize,
    doorbells: usize,
    enqueue: usize,
    dequeue: usize,
}

impl CommandRing {
    /// Queues one command TRB, rings doorbell 0, and returns the (status,
    /// control) words of its Command Completion event. Other events are skipped.
    ///
    /// # Safety
    /// The rings and doorbell array must belong to a running controller, and
    /// fewer than `RING_TRBS - 1` commands may be submitted in total.
    unsafe fn submit(&mut self, kind: u32) -> Option<(u32, u32)> {
        // SAFETY: Per the function contract the ring memory is valid.
        unsafe {
            let slot = self.commands + self.enqueue * 16;
            write_volatile((slot + 12) as *mut u32, kind | TRB_CYCLE);
            self.enqueue += 1;
            write_volatile(self.doorbells as *mut u32, 0);
            while self.dequeue < RING_TRBS - 1 {
                let trb = self.events + self.dequeue * 16;
                if !wait(|| read_volatile((trb + 12) as *const u32) & TRB_CYCLE != 0) {
                    return None;
                }
                self.dequeue += 1;
                let control = read_volatile((trb + 12) as *const u32);
                if control >> 10 & 0x3f == TRB_TYPE_COMMAND_COMPLETION {
                    return Some((read_volatile((trb + 8) as *const u32), control));
                }
            }
            None
        }
    }
}
