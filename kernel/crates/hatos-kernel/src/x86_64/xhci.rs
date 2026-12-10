//! xHCI host controller bring-up: reset, rings, and a No-Op command.
//!
//! Only controllers whose registers sit below 4 GiB are used, because the
//! kernel's identity map covers that range (uncached above 3 GiB).
use super::pcicfg::{self as pci, Function};
use super::{serial, serial_hex};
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
/// Transfer ring for endpoint 0: room for the full enumeration and HID setup.
const CONTROL_TRBS: usize = 64;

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
            last_parameter: 0,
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
        // Stop again so later code starts from a halted controller, unless HID
        // devices are being polled through it.
        if (*LIVE.0.get()).is_none() {
            write_volatile(
                command_register,
                read_volatile(command_register) & !USBCMD_RUN,
            );
        }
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
#[derive(Clone, Copy)]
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
    /// First two words of the most recent event TRB (a transfer event's TRB address).
    last_parameter: u64,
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
            self.last_parameter = read_volatile(trb as *const u64);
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
            dma(CONTROL_TRBS * 16, 64),
            dma(256, 64),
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
        // HATOS: set up boot-protocol HID interfaces and poll their reports.
        hid(
            ring,
            &Endpoint0 {
                slot,
                speed,
                context,
                input,
                output,
                transfers,
                buffer,
            },
            &mut next_trb,
        );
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

/// The addressed device's slot, contexts and endpoint 0 transfer ring.
struct Endpoint0 {
    slot: u32,
    speed: u32,
    /// Size of one context entry (32 or 64 bytes).
    context: usize,
    input: usize,
    output: usize,
    transfers: usize,
    /// Scratch buffer of at least 256 bytes.
    buffer: usize,
}

/// A boot-protocol HID interface's interrupt IN endpoint.
#[derive(Clone, Copy, Default)]
struct HidEndpoint {
    interface: u8,
    protocol: u8,
    address: u8,
    max_packet: u16,
    interval: u8,
}

/// Finds up to two boot keyboard or mouse interrupt IN endpoints in a
/// configuration descriptor. Returns the configuration value and the count.
fn parse_hid(config: &[u8], found: &mut [HidEndpoint; 2]) -> (u8, usize) {
    let value = config.get(5).copied().unwrap_or(1);
    let mut count = 0;
    let (mut interface, mut boot_protocol) = (0, 0);
    let mut at = 0;
    while at + 2 <= config.len() {
        let (length, kind) = (usize::from(config[at]), config[at + 1]);
        if length < 2 || at + length > config.len() {
            break;
        }
        match kind {
            4 if length >= 9 => {
                interface = config[at + 2];
                // Class 3 (HID), subclass 1 (boot), protocol 1 keyboard or 2 mouse.
                boot_protocol = if config[at + 5] == 3 && config[at + 6] == 1 {
                    config[at + 7]
                } else {
                    0
                };
            }
            5 if length >= 7 && boot_protocol != 0 && count < 2 => {
                let address = config[at + 2];
                if address & 0x80 != 0 && config[at + 3] & 3 == 3 {
                    found[count] = HidEndpoint {
                        interface,
                        protocol: boot_protocol,
                        address,
                        max_packet: u16::from_le_bytes([config[at + 4], config[at + 5]]),
                        interval: config[at + 6],
                    };
                    count += 1;
                }
            }
            _ => {}
        }
        at += length;
    }
    (value, count)
}

/// Runs one control transfer on endpoint 0 and returns its completion code
/// (1 or 13 mean success, 0 means timeout). `request` is bmRequestType,
/// bRequest and wValue; `index_length` is wIndex and wLength. A data stage
/// moves `length` bytes to or from `buffer`.
///
/// # Safety
/// As [`control_in`]; the ring needs room for up to three more TRBs.
unsafe fn control(
    ring: &mut CommandRing,
    device: &Endpoint0,
    next_trb: &mut usize,
    request: u32,
    index_length: u32,
    length: u32,
    input: bool,
) -> u32 {
    // SAFETY: Per the function contract.
    unsafe {
        let setup = device.transfers + *next_trb * 16;
        let transfer_type = match (length, input) {
            (0, _) => 0,
            (_, true) => 3,
            (_, false) => 2,
        };
        write_volatile(setup as *mut u32, request);
        write_volatile((setup + 4) as *mut u32, index_length);
        write_volatile((setup + 8) as *mut u32, 8);
        write_volatile(
            (setup + 12) as *mut u32,
            TRB_TYPE_SETUP | 1 << 6 | transfer_type << 16 | TRB_CYCLE,
        );
        let mut next = setup + 16;
        if length > 0 {
            write_volatile(next as *mut u64, device.buffer as u64);
            write_volatile((next + 8) as *mut u32, length);
            write_volatile(
                (next + 12) as *mut u32,
                TRB_TYPE_DATA | u32::from(input) << 16 | TRB_CYCLE,
            );
            next += 16;
        }
        // The status stage runs the other way from the data stage; without a data
        // stage it is IN.
        let status_in = length == 0 || !input;
        write_volatile((next + 8) as *mut u32, 0);
        write_volatile(
            (next + 12) as *mut u32,
            TRB_TYPE_STATUS | 1 << 5 | u32::from(status_in) << 16 | TRB_CYCLE,
        );
        *next_trb += (next - setup) / 16 + 1;
        write_volatile((ring.doorbells + device.slot as usize * 4) as *mut u32, 1);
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

/// One interrupt IN endpoint's transfer ring: 15 Normal TRBs and a Link TRB.
#[derive(Clone, Copy)]
struct InterruptRing {
    base: usize,
    buffers: usize,
    dci: u32,
    max_packet: usize,
    enqueue: usize,
    cycle: u32,
}

impl InterruptRing {
    /// Queues one Normal TRB for the next report and returns nothing; the caller
    /// rings the doorbell.
    ///
    /// # Safety
    /// The ring and buffer memory must be valid.
    unsafe fn queue(&mut self) {
        // SAFETY: Per the function contract.
        unsafe {
            let trb = self.base + self.enqueue * 16;
            write_volatile(trb as *mut u64, (self.buffers + self.enqueue * 64) as u64);
            write_volatile((trb + 8) as *mut u32, self.max_packet as u32);
            // Normal TRB, interrupt on completion, interrupt on short packet.
            write_volatile(
                (trb + 12) as *mut u32,
                1 << 10 | 1 << 5 | 1 << 2 | self.cycle,
            );
            self.enqueue += 1;
            if self.enqueue == RING_TRBS - 1 {
                // Link TRB back to the start, toggling the cycle bit.
                let link = self.base + self.enqueue * 16;
                write_volatile(link as *mut u64, self.base as u64);
                write_volatile((link + 12) as *mut u32, TRB_TYPE_LINK | 2 | self.cycle);
                self.enqueue = 0;
                self.cycle ^= 1;
            }
        }
    }
}


/// Configures the device's boot-protocol HID interfaces, then prints the
/// reports they send for a bounded time.
///
/// # Safety
/// The device must be addressed with endpoint 0's ring at `device.transfers`.
unsafe fn hid(ring: &mut CommandRing, device: &Endpoint0, next_trb: &mut usize) {
    // SAFETY: Per the function contract; offsets follow xHCI 1.1 section 6.
    unsafe {
        // Read the 9-byte configuration header, then the whole descriptor.
        let got = control(
            ring,
            device,
            next_trb,
            0x80 | 6 << 8 | 0x0200 << 16,
            9 << 16,
            9,
            true,
        );
        if got != 1 && got != 13 {
            return;
        }
        let total = usize::from(read_volatile((device.buffer + 2) as *const u16)).min(250);
        let got = control(
            ring,
            device,
            next_trb,
            0x80 | 6 << 8 | 0x0200 << 16,
            (total as u32) << 16,
            total as u32,
            true,
        );
        if got != 1 && got != 13 {
            return;
        }
        let mut config = [0u8; 250];
        for (index, byte) in config.iter_mut().enumerate().take(total) {
            *byte = read_volatile((device.buffer + index) as *const u8);
        }
        let mut found = [HidEndpoint::default(); 2];
        let (value, count) = parse_hid(&config[..total], &mut found);
        if count == 0 {
            return;
        }
        serial("hid endpoints=");
        serial_hex(count as u64);
        for endpoint in &found[..count] {
            serial(" proto=");
            serial_hex(u64::from(endpoint.protocol));
            serial(" ep=");
            serial_hex(u64::from(endpoint.address));
        }
        serial("\r\n");

        // SET_CONFIGURATION.
        if control(
            ring,
            device,
            next_trb,
            u32::from(value) << 16 | 9 << 8,
            0,
            0,
            false,
        ) & !12
            != 1
        {
            serial("hid set-configuration failed\r\n");
            return;
        }

        // Configure Endpoint: one interrupt IN endpoint context per interface.
        let (Some(rings), Some(buffers)) =
            (dma(2 * RING_TRBS * 16, 64), dma(2 * RING_TRBS * 64, 64))
        else {
            return;
        };
        let mut queues = [
            InterruptRing {
                base: rings,
                buffers,
                dci: 0,
                max_packet: 0,
                enqueue: 0,
                cycle: 1,
            },
            InterruptRing {
                base: rings + RING_TRBS * 16,
                buffers: buffers + RING_TRBS * 64,
                dci: 0,
                max_packet: 0,
                enqueue: 0,
                cycle: 1,
            },
        ];
        let mut highest = 1;
        let mut add = 1u32;
        for (endpoint, queue) in found[..count].iter().zip(queues.iter_mut()) {
            // Device context index: endpoint number times two, plus one for IN.
            queue.dci = u32::from(endpoint.address & 15) * 2 + 1;
            queue.max_packet = usize::from(endpoint.max_packet & 0x7ff).min(64);
            add |= 1 << queue.dci;
            highest = highest.max(queue.dci);
            // Interval is an exponent of 125 microseconds: milliseconds for full
            // and low speed need converting, high speed already counts them.
            let interval = if device.speed == 3 {
                u32::from(endpoint.interval.max(1)) - 1
            } else {
                let eighths = u32::from(endpoint.interval.max(1)) * 8;
                (32 - eighths.leading_zeros())
                    .saturating_sub(1)
                    .clamp(3, 10)
            };
            let context = device.input + (queue.dci as usize + 1) * device.context;
            for word in 0..8 {
                write_volatile((context + word * 4) as *mut u32, 0);
            }
            write_volatile(context as *mut u32, interval << 16);
            write_volatile(
                (context + 4) as *mut u32,
                3 << 1 | 7 << 3 | (queue.max_packet as u32) << 16,
            );
            write_volatile((context + 8) as *mut u64, queue.base as u64 | 1);
            write_volatile(
                (context + 16) as *mut u32,
                queue.max_packet as u32 | (queue.max_packet as u32) << 16,
            );
        }
        // Slot context: current values with the new highest endpoint index.
        for word in 0..device.context / 4 {
            let current = read_volatile((device.output + word * 4) as *const u32);
            write_volatile(
                (device.input + device.context + word * 4) as *mut u32,
                current,
            );
        }
        let slot_word = (device.input + device.context) as *mut u32;
        write_volatile(
            slot_word,
            read_volatile(slot_word) & 0x07ff_ffff | highest << 27,
        );
        write_volatile(device.input as *mut u32, 0);
        write_volatile((device.input + 4) as *mut u32, add);
        match ring.submit(
            device.input as u64,
            TRB_TYPE_CONFIGURE_ENDPOINT | device.slot << 24,
        ) {
            Some((code, _)) if code >> 24 == 1 => {}
            Some((code, _)) => {
                serial("hid configure-endpoint code=");
                serial_hex(u64::from(code >> 24));
                serial("\r\n");
                return;
            }
            None => {
                serial("hid configure-endpoint timeout\r\n");
                return;
            }
        }

        // SET_PROTOCOL(boot) for each interface: class request, interface recipient.
        for endpoint in &found[..count] {
            let result = control(
                ring,
                device,
                next_trb,
                0x21 | 0x0b << 8,
                u32::from(endpoint.interface),
                0,
                false,
            );
            if result & !12 != 1 {
                serial("hid set-protocol failed\r\n");
            }
        }

        // Queue every report buffer and start polling.
        for queue in &mut queues[..count] {
            for _ in 0..RING_TRBS - 2 {
                queue.queue();
            }
            write_volatile(
                (ring.doorbells + device.slot as usize * 4) as *mut u32,
                queue.dci,
            );
        }
        serial("hid ready\r\n");
        // HATOS: keep the controller running. `poll_hid` drains the reports from
        // the kernel's input path instead of this boot probe waiting for them.
        let mut protocols = [0u8; 2];
        for (slot, endpoint) in protocols.iter_mut().zip(&found[..count]) {
            *slot = endpoint.protocol;
        }
        *LIVE.0.get() = Some(LiveHid {
            ring: *ring,
            slot: device.slot,
            queues,
            count,
            protocols,
        });
    }
}

const TRB_TYPE_CONFIGURE_ENDPOINT: u32 = 12 << 10;

/// Running HID state of the one controller whose device reported boot-protocol
/// keyboard or mouse interfaces. HATOS addition for the mini PC.
struct LiveHid {
    ring: CommandRing,
    slot: u32,
    queues: [InterruptRing; 2],
    count: usize,
    /// Boot protocol of each queue: 1 keyboard, 2 mouse.
    protocols: [u8; 2],
}

struct Live(core::cell::UnsafeCell<Option<LiveHid>>);

// SAFETY: Boot and the synchronous syscall dispatcher use one vCPU.
unsafe impl Sync for Live {}

static LIVE: Live = Live(core::cell::UnsafeCell::new(None));

/// Whether a running HID device provides boot-protocol `protocol` reports
/// (1 keyboard, 2 mouse).
pub(super) fn hid_has(protocol: u8) -> bool {
    // SAFETY: One vCPU; probing finished before userspace runs.
    unsafe { (*LIVE.0.get()).as_ref() }
        .is_some_and(|live| live.protocols[..live.count].contains(&protocol))
}

/// Drains completed HID reports without waiting, passing each report's boot
/// protocol and bytes to `sink`, and queues the buffer again.
pub(super) fn poll_hid(sink: &mut dyn FnMut(u8, &[u8])) {
    // SAFETY: One vCPU owns the live state and the controller's rings.
    let Some(live) = (unsafe { (*LIVE.0.get()).as_mut() }) else {
        return;
    };
    for _ in 0..16 {
        // SAFETY: The rings belong to the running controller probed above.
        unsafe {
            let ring = &mut live.ring;
            let trb = ring.events + ring.dequeue * 16;
            if read_volatile((trb + 12) as *const u32) & TRB_CYCLE != ring.cycle {
                return;
            }
            let parameter = read_volatile(trb as *const u64);
            let status = read_volatile((trb + 8) as *const u32);
            let control = read_volatile((trb + 12) as *const u32);
            ring.dequeue += 1;
            if ring.dequeue == RING_TRBS {
                ring.dequeue = 0;
                ring.cycle ^= 1;
            }
            write_volatile(
                ring.erdp as *mut u64,
                (ring.events + ring.dequeue * 16) as u64 | 8,
            );
            if control >> 10 & 0x3f != TRB_TYPE_TRANSFER_EVENT {
                continue;
            }
            let dci = control >> 16 & 0x1f;
            let count = live.count;
            let Some(index) = live.queues[..count].iter().position(|queue| queue.dci == dci)
            else {
                continue;
            };
            let queue = &mut live.queues[index];
            // Completion code 1 is success and 13 a short packet.
            if matches!(status >> 24, 1 | 13) {
                let length = queue
                    .max_packet
                    .saturating_sub((status & 0xff_ffff) as usize)
                    .min(8);
                let slot = (parameter as usize).wrapping_sub(queue.base) / 16;
                let buffer = queue.buffers + slot.min(RING_TRBS - 2) * 64;
                let mut report = [0u8; 8];
                for (offset, byte) in report[..length].iter_mut().enumerate() {
                    *byte = read_volatile((buffer + offset) as *const u8);
                }
                sink(live.protocols[index], &report[..length]);
            }
            queue.queue();
            write_volatile((ring.doorbells + live.slot as usize * 4) as *mut u32, queue.dci);
        }
    }
}
