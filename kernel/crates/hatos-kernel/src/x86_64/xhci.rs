//! xHCI host controller bring-up: reset, rings, and a No-Op command.
//!
//! Only controllers whose registers sit below 4 GiB are used, because the
//! kernel's identity map covers that range (uncached above 3 GiB).
use super::pcicfg::{self as pci, Function};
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
    /// First device: stage (0 on success), vendor and product IDs, device class.
    pub device: [u32; 3],
}

fn reg(base: usize, offset: usize) -> *mut u32 {
    (base + offset) as *mut u32
}

fn wait(done: impl FnMut() -> bool) -> bool {
    wait_for(5_000_000, done)
}

fn wait_for(attempts: u32, mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..attempts {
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
        let mut first_device = [0; 3];
        let detail = if reset_ok {
            start_and_noop(base, operational, &mut first_device)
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
            device: first_device,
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
pub(super) fn dma(size: usize, align: usize) -> Option<usize> {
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
unsafe fn start_and_noop(base: usize, operational: usize, device: &mut [u32; 3]) -> [u32; 4] {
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
            erdp: interrupter + 0x18,
            enqueue: 0,
            dequeue: 0,
            cycle: 1,
        };
        let noop = ring.submit(0, TRB_TYPE_NOOP);
        let slot = noop.and_then(|_| ring.submit(0, TRB_TYPE_ENABLE_SLOT));
        let (done, status, control) = match (noop, slot) {
            (Some(_), Some(event)) => (true, event.0, event.1),
            (Some(event), None) | (None, Some(event)) => (false, event.0, event.1),
            (None, None) => (false, 0, 0),
        };
        if done && status >> 24 == 1 {
            let slot_id = control >> 24;
            *device = describe_device(base, operational, &mut ring, dcbaa, slot_id);
        }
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
    /// Address of the interrupter's event ring dequeue pointer register.
    erdp: usize,
    enqueue: usize,
    dequeue: usize,
    /// Consumer cycle state of the event ring.
    cycle: u32,
}

impl CommandRing {
    /// Waits for the next event and returns its (status, control) words.
    ///
    /// # Safety
    /// The event ring must belong to a running controller.
    unsafe fn next_event(&mut self) -> Option<(u32, u32)> {
        // SAFETY: Per the function contract the ring memory and register are valid.
        unsafe {
            let trb = self.events + self.dequeue * 16;
            if !wait_for(60_000_000, || {
                read_volatile((trb + 12) as *const u32) & TRB_CYCLE == self.cycle
            }) {
                return None;
            }
            let event = (
                read_volatile((trb + 8) as *const u32),
                read_volatile((trb + 12) as *const u32),
            );
            self.dequeue += 1;
            if self.dequeue == RING_TRBS {
                self.dequeue = 0;
                self.cycle ^= 1;
            }
            // Bit 3 clears the event handler busy flag.
            let next = (self.events + self.dequeue * 16) as u64 | 8;
            write_volatile(self.erdp as *mut u64, next);
            Some(event)
        }
    }

    /// Queues one command TRB, rings doorbell 0, and returns the (status,
    /// control) words of its Command Completion event. Other events are skipped.
    ///
    /// # Safety
    /// The rings and doorbell array must belong to a running controller, and
    /// fewer than `RING_TRBS - 1` commands may be submitted in total.
    unsafe fn submit(&mut self, parameter: u64, control: u32) -> Option<(u32, u32)> {
        // SAFETY: Per the function contract the ring memory is valid.
        unsafe {
            let slot = self.commands + self.enqueue * 16;
            write_volatile(slot as *mut u64, parameter);
            write_volatile((slot + 12) as *mut u32, control | TRB_CYCLE);
            self.enqueue += 1;
            write_volatile(self.doorbells as *mut u32, 0);
            loop {
                let (status, event_control) = self.next_event()?;
                if event_control >> 10 & 0x3f == TRB_TYPE_COMMAND_COMPLETION {
                    return Some((status, event_control));
                }
            }
        }
    }
}

const TRB_TYPE_ADDRESS_DEVICE: u32 = 11 << 10;
const TRB_TYPE_SETUP: u32 = 2 << 10;
const TRB_TYPE_DATA: u32 = 3 << 10;
const TRB_TYPE_STATUS: u32 = 4 << 10;
const TRB_TYPE_TRANSFER_EVENT: u32 = 32;
const PORT_ENABLED: u32 = 1 << 1;
const PORT_RESET: u32 = 1 << 4;
const PORT_RESET_CHANGE: u32 = 1 << 21;

/// Resets and addresses the first connected port's device, then reads its
/// device descriptor. Returns `[stage, vendor << 16 | product, class]`, where
/// stage 0 is success.
///
/// # Safety
/// The controller must be running with `ring` and `dcbaa` registered, and the
/// slot must have been enabled.
unsafe fn describe_device(
    base: usize,
    operational: usize,
    ring: &mut CommandRing,
    dcbaa: usize,
    slot: u32,
) -> [u32; 3] {
    // SAFETY: Per the function contract. Context layouts follow xHCI 1.1 section 6.
    unsafe {
        let ports = read_volatile(reg(base, 4)) >> 24;
        let Some(port) = (0..ports as usize)
            .find(|port| read_volatile(reg(operational, 0x400 + port * 16)) & PORT_CONNECTED != 0)
        else {
            return [10, 0, 0];
        };
        let portsc = reg(operational, 0x400 + port * 16);
        // Always reset: firmware may already have addressed the device (boot
        // keyboards), and a reset returns it to the default address.
        {
            write_volatile(
                portsc,
                read_volatile(portsc) & PORT_PRESERVE | PORT_POWER | PORT_RESET,
            );
            if !wait(|| read_volatile(portsc) & PORT_RESET_CHANGE != 0) {
                return [11, 0, 0];
            }
            write_volatile(
                portsc,
                read_volatile(portsc) & PORT_PRESERVE | PORT_POWER | PORT_RESET_CHANGE,
            );
        }
        let status = read_volatile(portsc);
        if status & PORT_ENABLED == 0 {
            return [11, status, 0];
        }
        let speed = status >> 10 & 0xf;
        let origin = (port as u32) << 8 | speed << 16 | (status & 0xffff) << 0 & 0;
        let context = if read_volatile(reg(base, 0x10)) & 4 != 0 {
            64
        } else {
            32
        };
        // Full speed devices may use 8, 16, 32 or 64 bytes. Like Linux, start with 64
        // and correct it from the first 8 descriptor bytes.
        let max_packet: u32 = match speed {
            1 | 3 => 64,
            4 => 512,
            _ => 8,
        };
        let (Some(input), Some(output), Some(transfers), Some(buffer)) = (
            dma(34 * 64, 64),
            dma(32 * 64, 64),
            dma(RING_TRBS * 16, 64),
            dma(64, 64),
        ) else {
            return [12, 0, 0];
        };
        // Input control context: add the slot and endpoint 0 contexts.
        write_volatile((input + 4) as *mut u32, 3);
        write_volatile((input + context) as *mut u32, speed << 20 | 1 << 27);
        write_volatile((input + context + 4) as *mut u32, (port as u32 + 1) << 16);
        let endpoint = input + 2 * context;
        write_volatile(
            (endpoint + 4) as *mut u32,
            3 << 1 | 4 << 3 | max_packet << 16,
        );
        write_volatile((endpoint + 8) as *mut u64, transfers as u64 | 1);
        write_volatile((endpoint + 16) as *mut u32, 8);
        write_volatile((dcbaa + slot as usize * 8) as *mut u64, output as u64);

        // Block SET_ADDRESS first (BSR), so the device is read at address 0.
        let address = ring.submit(
            input as u64,
            TRB_TYPE_ADDRESS_DEVICE | ADDRESS_BSR | slot << 24,
        );
        let Some((code, _)) = address else {
            // Report PORTSC, USBSTS and CRCR (low word) to show what is stuck.
            let crcr = read_volatile(reg(operational, 0x18));
            return [
                13,
                read_volatile(portsc),
                read_volatile(reg(operational, 4)) << 16 | (crcr & 0xffff),
            ];
        };
        if code >> 24 != 1 {
            return [13, code >> 24, origin];
        }
        let mut next_trb = 0;
        let code = control_in(ring, slot, transfers, &mut next_trb, buffer, 8);
        if code != 1 && code != 13 {
            // Endpoint 0 state (output context dword 0 of the EP0 context, bits 0
            // to 2) and slot state (slot dword 3, bits 27 to 31), plus the TRB the
            // controller stopped at.
            let ep_state = read_volatile((output + context) as *const u32) & 7;
            let slot_state = read_volatile((output + 12) as *const u32) >> 27;
            let ep_dequeue = read_volatile((output + context + 8) as *const u64);
            return [
                14,
                code | ep_state << 8 | slot_state << 16,
                (ep_dequeue.wrapping_sub(transfers as u64) & 0xffff) as u32,
            ];
        }
        let reported = u32::from(read_volatile((buffer + 7) as *const u8));
        let packet = if speed <= 2 && reported != 0 {
            reported
        } else {
            max_packet
        };
        // Now send SET_ADDRESS. Point endpoint 0 at the next free TRB, because the
        // controller restarts the ring from the context's dequeue pointer.
        write_volatile((input + 4) as *mut u32, 3);
        write_volatile((endpoint + 4) as *mut u32, 3 << 1 | 4 << 3 | packet << 16);
        write_volatile(
            (endpoint + 8) as *mut u64,
            (transfers + next_trb * 16) as u64 | 1,
        );
        match ring.submit(input as u64, TRB_TYPE_ADDRESS_DEVICE | slot << 24) {
            Some((code, _)) if code >> 24 == 1 => {}
            _ => return [15, 0, origin],
        }
        let code = control_in(ring, slot, transfers, &mut next_trb, buffer, 18);
        if code != 1 && code != 13 {
            return [16, code, origin];
        }
        let vendor = read_volatile((buffer + 8) as *const u16);
        let product = read_volatile((buffer + 10) as *const u16);
        [
            0,
            u32::from(vendor) << 16 | u32::from(product),
            u32::from(read_volatile((buffer + 4) as *const u8)) | origin,
        ]
    }
}

const ADDRESS_BSR: u32 = 1 << 9;

/// Reads the device descriptor's first `length` bytes through endpoint 0 and
/// returns the transfer completion code (1 or 13 mean success, 0 means timeout).
/// `next_trb` is the next free TRB slot in the (link-less) transfer ring.
///
/// # Safety
/// The slot must be addressed and `transfers` must be its endpoint 0 ring, with
/// room for three more TRBs.
unsafe fn control_in(
    ring: &mut CommandRing,
    slot: u32,
    transfers: usize,
    next_trb: &mut usize,
    buffer: usize,
    length: u32,
) -> u32 {
    // SAFETY: Per the function contract. GET_DESCRIPTOR(device): setup, data
    // (IN), status (OUT), with the interrupt-on-completion flag on the status.
    unsafe {
        let setup = transfers + *next_trb * 16;
        write_volatile(setup as *mut u32, 0x80 | 6 << 8 | 0x0100 << 16);
        write_volatile((setup + 4) as *mut u32, length << 16);
        write_volatile((setup + 8) as *mut u32, 8);
        write_volatile(
            (setup + 12) as *mut u32,
            TRB_TYPE_SETUP | 1 << 6 | 3 << 16 | TRB_CYCLE,
        );
        write_volatile((setup + 16) as *mut u64, buffer as u64);
        write_volatile((setup + 24) as *mut u32, length);
        write_volatile(
            (setup + 28) as *mut u32,
            TRB_TYPE_DATA | 1 << 16 | TRB_CYCLE,
        );
        write_volatile((setup + 40) as *mut u32, 0);
        write_volatile(
            (setup + 44) as *mut u32,
            TRB_TYPE_STATUS | 1 << 5 | TRB_CYCLE,
        );
        *next_trb += 3;
        write_volatile((ring.doorbells + slot as usize * 4) as *mut u32, 1);
        loop {
            let Some((status, control)) = ring.next_event() else {
                return 0;
            };
            if control >> 10 & 0x3f == TRB_TYPE_TRANSFER_EVENT {
                return status >> 24;
            }
        }
    }
}
