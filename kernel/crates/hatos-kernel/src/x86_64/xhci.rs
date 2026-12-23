//! xHCI host controller bring-up: reset, rings, and a No-Op command.
//!
//! Only controllers whose registers sit below 4 GiB are used, because the
//! kernel's identity map covers that range (uncached above 3 GiB).
use super::pcicfg::{self as pci, Function};
use super::{serial, serial_hex, usb_audio};
use alloc::{alloc::Layout, collections::VecDeque};
use core::ptr::{read_volatile, write_volatile};
use kernel_core::usb_class::{IsoSpeed, PcmFrameLayout, UacRequest, select_uac1_alt};
use kernel_core::xhci_iso::{
    EP_TYPE_ISOCH_OUT, Timing, XhciSpeed, endpoint_dw1, endpoint_dw4, interval_field,
};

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

        take_from_firmware(base);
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

/// Claims the controller from firmware through the USB Legacy Support extended
/// capability and turns its SMIs off, as Linux's `quirk_usb_handoff_xhci` does.
/// Firmware that keeps handling the controller in SMM disturbs transfers.
///
/// # Safety
/// `base` must address an xHCI controller's capability registers.
unsafe fn take_from_firmware(base: usize) {
    // SAFETY: Per the function contract. HCCPARAMS1 bits 16 to 31 give the first
    // extended capability's offset in 32-bit words; each capability's bits 8 to
    // 15 give the next one's.
    unsafe {
        let mut offset = (read_volatile(reg(base, 0x10)) >> 16) as usize * 4;
        for _ in 0..64 {
            if offset == 0 {
                return;
            }
            let capability = reg(base, offset);
            let value = read_volatile(capability);
            if value & 0xff == 1 {
                if value & 1 << 16 != 0 {
                    write_volatile(capability, value | 1 << 24);
                    let mut released = false;
                    for _ in 0..1000 {
                        released = read_volatile(capability) & 1 << 16 == 0;
                        if released {
                            break;
                        }
                        delay_ms(1);
                    }
                    serial(if released {
                        "xhci: firmware released the controller\r\n"
                    } else {
                        "xhci: firmware kept the controller; taking it\r\n"
                    });
                    if !released {
                        write_volatile(capability, read_volatile(capability) & !(1 << 16));
                    }
                }
                // USBLEGCTLSTS: clear the SMI enables, and the RW1C event bits.
                let control = reg(base, offset + 4);
                let legacy = read_volatile(control);
                write_volatile(control, legacy & 0x000e_1fee | 0xe000_0000);
                return;
            }
            offset = if value >> 8 & 0xff == 0 {
                0
            } else {
                offset + (value >> 8 & 0xff) as usize * 4
            };
        }
    }
}

/// Waits about `milliseconds`, by the clock once it runs and by spinning before.
fn delay_ms(milliseconds: i64) {
    let now = || {
        super::clock::gettime(kernel_core::abi::clock_id::CLOCK_MONOTONIC)
            .map(|[seconds, nanoseconds]| seconds * 1000 + nanoseconds / 1_000_000)
    };
    if let Ok(start) = now() {
        while now().is_ok_and(|time| time - start < milliseconds) {
            core::hint::spin_loop();
        }
    } else {
        for _ in 0..milliseconds * 300_000 {
            core::hint::spin_loop();
        }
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

/// Allocates zeroed device memory below 4 GiB, in whole
/// pages. xHCI contexts and ring segments must not cross a page boundary (xHCI
/// 1.1 section 6), and with a smaller alignment the mini PC's controller
/// stopped polling interrupt endpoints on most boots.
pub(super) fn dma(size: usize, align: usize) -> Option<usize> {
    let layout = Layout::from_size_align(size.next_multiple_of(4096), align.max(4096)).ok()?;
    super::heap::dma_alloc(layout).map(|pointer| pointer.as_ptr() as usize)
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
            produce: 1,
            dequeue: 0,
            cycle: 1,
            last_parameter: 0,
            deferred: VecDeque::new(),
        };
        let Some((status, _)) = ring.submit(0, TRB_TYPE_NOOP) else {
            write_volatile(
                command_register,
                read_volatile(command_register) & !USBCMD_RUN,
            );
            return [3, read_volatile(reg(operational, 4)), 0, 0];
        };
        if status >> 24 != 1 {
            return [4, read_volatile(reg(operational, 4)), status, 0];
        }
        // HATOS: the controller keeps running so `poll_hid` can take reports and
        // enumerate devices that connect later.
        let ports = ((read_volatile(reg(base, 4)) >> 24) as usize).min(MAX_PORTS);
        let mut controller = Controller {
            base,
            operational,
            dcbaa,
            ports,
            ring,
            devices: [None; MAX_PORTS],
            memory: [None; MAX_PORTS],
            quarantined: [false; MAX_PORTS],
            due: [0; MAX_PORTS],
            audio: [None; MAX_PORTS],
            scanned: 0,
        };
        let mut first = true;
        for port in 0..ports {
            let portsc = reg(operational, 0x400 + port * 16);
            let value = read_volatile(portsc);
            // Clear the change bits so a later connect raises a new one.
            write_volatile(portsc, value & PORT_PRESERVE | PORT_POWER | PORT_CHANGES);
            if value & PORT_CONNECTED != 0 {
                let result = controller.enumerate(port);
                if core::mem::replace(&mut first, false) {
                    *device = result;
                }
            }
        }
        let usbsts = read_volatile(reg(operational, 4));
        let slots = &mut *CONTROLLERS.0.get();
        if let Some(free) = slots.iter_mut().find(|slot| slot.is_none()) {
            *free = Some(controller);
        } else {
            write_volatile(
                command_register,
                read_volatile(command_register) & !USBCMD_RUN,
            );
        }
        [0, usbsts, status, 0]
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
    /// Producer cycle state of the command ring.
    produce: u32,
    dequeue: usize,
    /// Consumer cycle state of the event ring.
    cycle: u32,
    /// First two words of the most recent event TRB (a transfer event's TRB address).
    last_parameter: u64,
    /// HID completions consumed by a synchronous wait, for the next drain.
    deferred: VecDeque<(u64, u32, u32)>,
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
    /// The rings and doorbell array must belong to a running controller.
    unsafe fn submit(&mut self, parameter: u64, control: u32) -> Option<(u32, u32)> {
        // SAFETY: Per the function contract the ring memory is valid.
        unsafe {
            let slot = self.commands + self.enqueue * 16;
            write_volatile(slot as *mut u64, parameter);
            write_volatile((slot + 8) as *mut u32, 0);
            write_volatile((slot + 12) as *mut u32, control | self.produce);
            self.enqueue += 1;
            if self.enqueue == RING_TRBS - 1 {
                // Hand the Link TRB over; it toggles the cycle state.
                let link = self.commands + self.enqueue * 16;
                write_volatile((link + 12) as *mut u32, TRB_TYPE_LINK | 2 | self.produce);
                self.enqueue = 0;
                self.produce ^= 1;
            }
            write_volatile(self.doorbells as *mut u32, 0);
            loop {
                let (status, event_control) = self.next_event()?;
                // The event names the command TRB it completes. A completion
                // for an earlier command that timed out must not answer this one.
                if event_control >> 10 & 0x3f == TRB_TYPE_COMMAND_COMPLETION
                    && self.last_parameter == slot as u64
                {
                    return Some((status, event_control));
                }
                if event_control >> 10 & 0x3f == TRB_TYPE_TRANSFER_EVENT {
                    self.deferred
                        .push_back((self.last_parameter, status, event_control));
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

/// Resets and addresses the device on `port`, then reads its device descriptor.
/// Returns `[stage, vendor << 16 | product, class]`, where stage 0 is success,
/// and the device's boot-protocol HID state if it has any.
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
    port: usize,
    memory: &Memory,
) -> ([u32; 3], Option<HidDevice>, Option<AudioEndpoint>) {
    let mut hid_device = None;
    let mut audio_device = None;
    // SAFETY: Per the function contract. Context layouts follow xHCI 1.1 section 6.
    let result = unsafe {
        describe(
            base,
            operational,
            ring,
            dcbaa,
            slot,
            port,
            memory,
            &mut hid_device,
            &mut audio_device,
        )
    };
    (result, hid_device, audio_device)
}

#[allow(clippy::too_many_arguments)]
unsafe fn describe(
    base: usize,
    operational: usize,
    ring: &mut CommandRing,
    dcbaa: usize,
    slot: u32,
    port: usize,
    memory: &Memory,
    hid_device: &mut Option<HidDevice>,
    audio_device: &mut Option<AudioEndpoint>,
) -> [u32; 3] {
    // SAFETY: Per the function contract. Context layouts follow xHCI 1.1 section 6.
    unsafe {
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
        // Reset recovery time (USB 2.0 section 7.1.7.5).
        delay_ms(20);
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
        let (input, output, transfers, buffer) =
            (memory.input, memory.output, memory.transfers, memory.buffer);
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
        // SET_ADDRESS recovery time (USB 2.0 section 9.2.6.3).
        delay_ms(5);
        let code = control_in(ring, slot, transfers, &mut next_trb, buffer, 18);
        if code != 1 && code != 13 {
            return [16, code, origin];
        }
        let vendor = read_volatile((buffer + 8) as *const u16);
        let product = read_volatile((buffer + 10) as *const u16);
        let endpoint0 = Endpoint0 {
            slot,
            speed,
            context,
            input,
            output,
            transfers,
            buffer,
            rings: memory.rings,
            buffers: memory.buffers,
        };
        // HATOS: set up boot-protocol HID interfaces and poll their reports. A device
        // without them may be a UAC1 playback device; configure that instead.
        *hid_device = hid(ring, &endpoint0, &mut next_trb);
        if hid_device.is_none() {
            *audio_device = audio_attach(base, ring, &endpoint0, &mut next_trb, memory);
        }
        [
            0,
            u32::from(vendor) << 16 | u32::from(product),
            u32::from(read_volatile((buffer + 4) as *const u8)) | origin,
        ]
    }
}

const ADDRESS_BSR: u32 = 1 << 9;

/// The xHCI speed rules for a PORTSC speed field value (1 full, 2 low, 3 high, 4 super).
fn port_speed(value: u32) -> Option<XhciSpeed> {
    match value {
        1 => Some(XhciSpeed::Full),
        2 => Some(XhciSpeed::Low),
        3 => Some(XhciSpeed::High),
        4 => Some(XhciSpeed::Super),
        _ => None,
    }
}

/// Configures a UAC1 playback interface for 48 kHz stereo S16LE on a full-speed
/// device, and returns its isochronous OUT endpoint. The alternate setting comes from
/// `select_uac1_alt`. The order follows xHCI 4.6.6 and USB 2.0 section 9.4.10: the
/// Configure Endpoint command, then SET_CONFIGURATION, then SET_INTERFACE. The 48 kHz
/// request is sent last and ignored if the device rejects it (a fixed-rate device).
///
/// # Safety
/// As [`hid`]: the device must be addressed and endpoint 0 must have room for the
/// control transfers. `memory` must hold the endpoint ring and buffers.
unsafe fn audio_attach(
    base: usize,
    ring: &mut CommandRing,
    device: &Endpoint0,
    next_trb: &mut usize,
    memory: &Memory,
) -> Option<AudioEndpoint> {
    // Only full-speed playback is supported (`usb_audio` schedules in 1 ms frames).
    if device.speed != 1 {
        return None;
    }
    // SAFETY: Per the function contract. Context layouts follow xHCI 1.1 section 6.
    unsafe {
        let (config, total) = read_configuration(ring, device, next_trb)?;
        let layout = PcmFrameLayout::new(2, 2).ok()?;
        let selection = select_uac1_alt(
            &config[..total],
            IsoSpeed::Full,
            UacRequest {
                rate: 48_000,
                layout,
            },
        )
        .ok()?;
        let stream = selection.stream;
        let field =
            interval_field(XhciSpeed::Full, Timing::Isochronous, selection.b_interval).ok()?;
        // OUT endpoints use the even device context index: twice the endpoint number.
        let dci = u32::from(stream.ep_out) * 2;
        let ring_memory = memory.audio_ring;
        let context = device.input + (dci as usize + 1) * device.context;
        for word in 0..device.context / 4 {
            write_volatile((context + word * 4) as *mut u32, 0);
        }
        write_volatile(context as *mut u32, u32::from(field) << 16);
        write_volatile(
            (context + 4) as *mut u32,
            endpoint_dw1(EP_TYPE_ISOCH_OUT, 0, stream.mps),
        );
        write_volatile((context + 8) as *mut u64, ring_memory as u64 | 1);
        write_volatile(
            (context + 16) as *mut u32,
            endpoint_dw4(stream.mps, stream.mps),
        );
        // Slot context: current values, with the highest endpoint index raised to `dci`.
        for word in 0..device.context / 4 {
            let current = read_volatile((device.output + word * 4) as *const u32);
            write_volatile(
                (device.input + device.context + word * 4) as *mut u32,
                current,
            );
        }
        let slot_word = (device.input + device.context) as *mut u32;
        let entries = (read_volatile(slot_word) >> 27).max(dci);
        write_volatile(
            slot_word,
            read_volatile(slot_word) & 0x07ff_ffff | entries << 27,
        );
        write_volatile(device.input as *mut u32, 0);
        write_volatile((device.input + 4) as *mut u32, 1 | 1 << dci);
        match ring.submit(
            device.input as u64,
            TRB_TYPE_CONFIGURE_ENDPOINT | device.slot << 24,
        ) {
            Some((code, _)) if code >> 24 == 1 => {}
            _ => {
                serial("xhci: audio configure-endpoint refused\r\n");
                return None;
            }
        }
        let value = config.get(5).copied().unwrap_or(1);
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
            serial("xhci: audio set-configuration failed\r\n");
            return None;
        }
        // SET_INTERFACE(alternate setting) on the playback interface.
        if control(
            ring,
            device,
            next_trb,
            0x01 | 0x0b << 8 | u32::from(stream.alt) << 16,
            u32::from(stream.iface),
            0,
            false,
        ) & !12
            != 1
        {
            serial("xhci: audio set-interface failed\r\n");
            return None;
        }
        // UAC1 SET_CUR of SAMPLING_FREQ_CONTROL on the endpoint: 48 000 Hz as 3 bytes.
        let rate = 48_000u32.to_le_bytes();
        for (offset, byte) in rate[..3].iter().enumerate() {
            write_volatile((device.buffer + offset) as *mut u8, *byte);
        }
        let code = control(
            ring,
            device,
            next_trb,
            0x22 | 0x01 << 8 | 0x0100 << 16,
            u32::from(stream.ep_out) | 3 << 16,
            3,
            false,
        );
        if code & !12 != 1 {
            serial("xhci: audio sampling-rate request not accepted code=");
            serial_hex(u64::from(code));
            serial("\r\n");
        }
        let mfindex = base + (read_volatile(reg(base, 0x18)) & !0x1f) as usize;
        Some(AudioEndpoint {
            dci,
            ring: ring_memory,
            buffers: memory.audio_buffers,
            mfindex,
            max_packet: stream.mps,
            b_interval: selection.b_interval,
        })
    }
}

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
            // Only endpoint 0 of this slot; another device's report is kept
            // for the next drain instead of losing its requeue step.
            if control >> 10 & 0x3f == TRB_TYPE_TRANSFER_EVENT
                && control >> 24 == slot
                && control >> 16 & 0x1f == 1
            {
                return status >> 24;
            }
            if control >> 10 & 0x3f == TRB_TYPE_TRANSFER_EVENT {
                ring.deferred
                    .push_back((ring.last_parameter, status, control));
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
    /// Two interrupt transfer rings and their report buffers.
    rings: usize,
    buffers: usize,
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
            if control >> 10 & 0x3f == TRB_TYPE_TRANSFER_EVENT
                && control >> 24 == device.slot
                && control >> 16 & 0x1f == 1
            {
                return status >> 24;
            }
            if control >> 10 & 0x3f == TRB_TYPE_TRANSFER_EVENT {
                ring.deferred
                    .push_back((ring.last_parameter, status, control));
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

/// Reads the device's configuration descriptor (at most 250 bytes) and returns it
/// with its length. The first read takes the 9-byte header to learn wTotalLength.
///
/// # Safety
/// As [`control`]: the slot must be addressed and `device` must describe its
/// endpoint 0 ring, with room for six more TRBs.
unsafe fn read_configuration(
    ring: &mut CommandRing,
    device: &Endpoint0,
    next_trb: &mut usize,
) -> Option<([u8; 250], usize)> {
    // SAFETY: Per the function contract. The data lands in the endpoint 0 scratch buffer.
    unsafe {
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
            return None;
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
            return None;
        }
        let mut config = [0u8; 250];
        for (index, byte) in config.iter_mut().enumerate().take(total) {
            *byte = read_volatile((device.buffer + index) as *const u8);
        }
        Some((config, total))
    }
}

/// Configures the device's boot-protocol HID interfaces and queues their report
/// buffers. Returns the running state, or `None` if the device has no such
/// interface or a step failed.
///
/// # Safety
/// The device must be addressed with endpoint 0's ring at `device.transfers`.
unsafe fn hid(
    ring: &mut CommandRing,
    device: &Endpoint0,
    next_trb: &mut usize,
) -> Option<HidDevice> {
    // SAFETY: Per the function contract; offsets follow xHCI 1.1 section 6.
    unsafe {
        let (config, total) = read_configuration(ring, device, next_trb)?;
        let mut found = [HidEndpoint::default(); 2];
        let (value, count) = parse_hid(&config[..total], &mut found);
        if count == 0 {
            return None;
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

        // Configure Endpoint: one interrupt IN endpoint context per interface.
        let (rings, buffers) = (device.rings, device.buffers);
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
        let speed = port_speed(device.speed)?;
        let mut highest = 1;
        let mut add = 1u32;
        for (endpoint, queue) in found[..count].iter().zip(queues.iter_mut()) {
            // Device context index: endpoint number times two, plus one for IN.
            queue.dci = u32::from(endpoint.address & 15) * 2 + 1;
            queue.max_packet = usize::from(endpoint.max_packet & 0x7ff).min(64);
            add |= 1 << queue.dci;
            highest = highest.max(queue.dci);
            // The Interval field depends on the port speed: full and low speed
            // interrupt endpoints count frames (issue #537 covers isochronous ones).
            let interval = interval_field(speed, Timing::Interrupt, endpoint.interval.max(1))
                .map_or(0, u32::from);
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
                return None;
            }
            None => {
                serial("hid configure-endpoint timeout\r\n");
                return None;
            }
        }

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
            return None;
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

        // SET_IDLE(0) for each interface, as Linux's usbhid sends; a device that
        // does not implement it may stall, which is ignored.
        for endpoint in &found[..count] {
            let _ = control(
                ring,
                device,
                next_trb,
                0x21 | 0x0a << 8,
                u32::from(endpoint.interface),
                0,
                false,
            );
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
        let mut protocols = [0u8; 2];
        for (slot, endpoint) in protocols.iter_mut().zip(&found[..count]) {
            *slot = endpoint.protocol;
        }
        Some(HidDevice {
            slot: device.slot,
            queues,
            count,
            protocols,
        })
    }
}

const TRB_TYPE_CONFIGURE_ENDPOINT: u32 = 12 << 10;
const TRB_TYPE_DISABLE_SLOT: u32 = 10 << 10;
/// PORTSC change bits (connect, enable, warm reset, over-current, reset, link
/// state, config error): write 1 to clear.
const PORT_CHANGES: u32 = 0x00fe_0000;
const PORT_CONNECT_CHANGE: u32 = 1 << 17;
const MAX_PORTS: usize = 16;
/// Time a new connection must stay up before it is reset (USB 2.0 section 7.1.7.3).
const DEBOUNCE_MS: i64 = 200;
const SCAN_INTERVAL_MS: i64 = 50;
/// Bring-up diagnostics on the console.
const DIAGNOSE: bool = false;

/// Device contexts, endpoint 0 ring and HID rings of one root port, allocated
/// once and reused each time a device connects there.
#[derive(Clone, Copy)]
struct Memory {
    input: usize,
    output: usize,
    transfers: usize,
    buffer: usize,
    rings: usize,
    buffers: usize,
    /// Isochronous OUT transfer ring of a UAC1 playback device (`usb_audio`).
    audio_ring: usize,
    /// Packet buffers of that ring.
    audio_buffers: usize,
}

impl Memory {
    const SIZES: [usize; 8] = [
        34 * 64,
        32 * 64,
        CONTROL_TRBS * 16,
        256,
        2 * RING_TRBS * 16,
        2 * RING_TRBS * 64,
        (usb_audio::RING_USABLE + 1) * 16,
        usb_audio::RING_USABLE * usb_audio::PACKET_STRIDE,
    ];

    fn new() -> Option<Self> {
        Some(Self {
            input: dma(Self::SIZES[0], 64)?,
            output: dma(Self::SIZES[1], 64)?,
            transfers: dma(Self::SIZES[2], 64)?,
            buffer: dma(Self::SIZES[3], 64)?,
            rings: dma(Self::SIZES[4], 64)?,
            buffers: dma(Self::SIZES[5], 64)?,
            audio_ring: dma(Self::SIZES[6], 64)?,
            audio_buffers: dma(Self::SIZES[7], 64)?,
        })
    }

    fn clear(&self) {
        let parts = [
            self.input,
            self.output,
            self.transfers,
            self.buffer,
            self.rings,
            self.buffers,
            self.audio_ring,
            self.audio_buffers,
        ];
        for (start, size) in parts.into_iter().zip(Self::SIZES) {
            // SAFETY: `new` allocated `size` bytes at `start`, and the slot that
            // used them has been disabled.
            unsafe { core::ptr::write_bytes(start as *mut u8, 0, size) };
        }
    }
}

/// A running boot-protocol HID device.
#[derive(Clone, Copy)]
struct HidDevice {
    slot: u32,
    queues: [InterruptRing; 2],
    count: usize,
    /// Boot protocol of each queue: 1 keyboard, 2 mouse.
    protocols: [u8; 2],
}

/// A UAC1 playback endpoint that [`audio_attach`] configured.
#[derive(Clone, Copy)]
struct AudioEndpoint {
    dci: u32,
    ring: usize,
    buffers: usize,
    mfindex: usize,
    max_packet: u16,
    b_interval: u8,
}

/// The slot and endpoint of an attached playback device, for event routing.
#[derive(Clone, Copy)]
struct AudioRoute {
    slot: u32,
    dci: u32,
}

/// A running controller: its rings and the HID device on each root port.
/// HATOS addition for the mini PC.
struct Controller {
    base: usize,
    operational: usize,
    dcbaa: usize,
    ports: usize,
    ring: CommandRing,
    devices: [Option<HidDevice>; MAX_PORTS],
    /// Playback device on each root port, if its audio endpoint is attached.
    audio: [Option<AudioRoute>; MAX_PORTS],
    memory: [Option<Memory>; MAX_PORTS],
    /// Ports whose slot memory must not be reused until a controller reset.
    quarantined: [bool; MAX_PORTS],
    /// Monotonic millisecond time at which a newly connected port is enumerated
    /// (0: nothing pending).
    due: [i64; MAX_PORTS],
    /// When the ports were last scanned for changes.
    scanned: i64,
}

impl Controller {
    /// Enables a slot for the device on `port` and sets it up. A device without
    /// a boot-protocol HID interface gets its slot disabled again.
    ///
    /// # Safety
    /// The controller must be running.
    unsafe fn enumerate(&mut self, port: usize) -> [u32; 3] {
        if port < MAX_PORTS && self.quarantined[port] {
            return [13, 0, 0];
        }
        // SAFETY: Per the function contract.
        unsafe {
            let Some((status, control)) = self.ring.submit(0, TRB_TYPE_ENABLE_SLOT) else {
                return [3, 0, 0];
            };
            if status >> 24 != 1 {
                return [4, status >> 24, 0];
            }
            let slot = control >> 24;
            let memory = match self.memory[port] {
                Some(memory) => {
                    memory.clear();
                    memory
                }
                None => {
                    let Some(memory) = Memory::new() else {
                        return [12, 0, 0];
                    };
                    self.memory[port] = Some(memory);
                    memory
                }
            };
            let (result, hid_device, audio_device) = describe_device(
                self.base,
                self.operational,
                &mut self.ring,
                self.dcbaa,
                slot,
                port,
                &memory,
            );
            self.devices[port] = hid_device;
            if let Some(endpoint) = audio_device {
                let attached = usb_audio::attach(usb_audio::Endpoint {
                    slot,
                    dci: endpoint.dci,
                    ring: endpoint.ring,
                    buffers: endpoint.buffers,
                    doorbell: self.ring.doorbells + slot as usize * 4,
                    mfindex: endpoint.mfindex,
                    max_packet: endpoint.max_packet,
                    b_interval: endpoint.b_interval,
                });
                if attached {
                    self.audio[port] = Some(AudioRoute {
                        slot,
                        dci: endpoint.dci,
                    });
                }
            }
            if hid_device.is_none() && self.audio[port].is_none() {
                self.release(slot, port);
            }
            result
        }
    }

    /// Disables `slot` and removes its device context.
    ///
    /// # Safety
    /// The controller must be running.
    unsafe fn release(&mut self, slot: u32, port: usize) {
        // SAFETY: Per the function contract; `slot` indexes the 256-entry DCBAA.
        let completion = unsafe { self.ring.submit(0, TRB_TYPE_DISABLE_SLOT | slot << 24) };
        let disabled = completion.is_some_and(|(status, _)| status >> 24 == 1);
        if disabled {
            // SAFETY: The controller confirmed it stopped using the slot.
            unsafe { write_volatile((self.dcbaa + slot as usize * 8) as *mut u64, 0) };
        } else if port < MAX_PORTS {
            // Without a matching completion the controller may still use the
            // slot's context and rings; keep them until a controller reset.
            self.quarantined[port] = true;
        }
    }

    /// Handles connects and disconnects on the root ports.
    ///
    /// # Safety
    /// The controller must be running.
    unsafe fn scan_ports(&mut self, now: i64, controller_index: usize) {
        if now - self.scanned < SCAN_INTERVAL_MS {
            return;
        }
        self.scanned = now;
        // Bring-up diagnostic: controller, port and endpoint state every 5 s.
        static DUMPED: core::sync::atomic::AtomicI64 = core::sync::atomic::AtomicI64::new(0);
        if DIAGNOSE && now / 5000 != DUMPED.swap(now / 5000, core::sync::atomic::Ordering::Relaxed)
        {
            // SAFETY: Per the function contract.
            unsafe { self.dump() };
        }
        for port in 0..self.ports {
            // SAFETY: Per the function contract; the port index is in range.
            unsafe {
                let portsc = reg(self.operational, 0x400 + port * 16);
                let value = read_volatile(portsc);
                if value & PORT_CONNECT_CHANGE != 0 {
                    write_volatile(portsc, value & PORT_PRESERVE | PORT_POWER | PORT_CHANGES);
                    if let Some(device) = self.devices[port].take() {
                        serial("xhci: HID device removed\r\n");
                        let source = (controller_index * 16 + port) as u8;
                        (*PENDING_HID.0.get()).purge_source(source);
                        super::ps2::remove_usb(source);
                        self.release(device.slot, port);
                    }
                    if let Some(route) = self.audio[port].take() {
                        usb_audio::detach(route.slot);
                        self.release(route.slot, port);
                    }
                    self.due[port] = if value & PORT_CONNECTED != 0 {
                        now + DEBOUNCE_MS
                    } else {
                        0
                    };
                } else if self.due[port] != 0 && now >= self.due[port] {
                    self.due[port] = 0;
                    if value & PORT_CONNECTED != 0 {
                        let result = self.enumerate(port);
                        serial("xhci: port ");
                        serial_hex(port as u64);
                        serial(" connected dev=");
                        for word in result {
                            serial_hex(u64::from(word));
                            serial(" ");
                        }
                        serial("\r\n");
                    }
                }
            }
        }
    }

    /// Prints USBSTS, each connected port's PORTSC and each HID endpoint's state
    /// (1 running, 2 halted, 3 stopped, 4 error) and dequeue pointer.
    ///
    /// # Safety
    /// The controller must be running.
    unsafe fn dump(&self) {
        // SAFETY: Per the function contract.
        unsafe {
            serial("xhci: sts=");
            serial_hex(u64::from(read_volatile(reg(self.operational, 4))));
            for port in 0..self.ports {
                let value = read_volatile(reg(self.operational, 0x400 + port * 16));
                if value & PORT_CONNECTED == 0 {
                    continue;
                }
                serial(" p");
                serial_hex(port as u64);
                serial("=");
                serial_hex(u64::from(value));
                let (Some(device), Some(memory)) = (&self.devices[port], &self.memory[port]) else {
                    continue;
                };
                let size = if read_volatile(reg(self.base, 0x10)) & 4 != 0 {
                    64
                } else {
                    32
                };
                for queue in &device.queues[..device.count] {
                    let context = memory.output + queue.dci as usize * size;
                    serial(" ep");
                    serial_hex(u64::from(read_volatile(context as *const u32) & 7));
                    serial(":");
                    serial_hex(read_volatile((context + 8) as *const u64));
                }
            }
            serial("\r\n");
        }
    }

    /// Drains completed HID reports without waiting.
    ///
    /// # Safety
    /// The controller must be running.
    /// Delivers one event to the HID queues and requeues the request.
    ///
    /// # Safety
    /// The controller must be running.
    unsafe fn deliver(
        &mut self,
        parameter: u64,
        status: u32,
        control: u32,
        sink: &mut dyn FnMut(u8, u8, &[u8]),
    ) {
        if control >> 10 & 0x3f != TRB_TYPE_TRANSFER_EVENT {
            return;
        }
        let (slot, dci) = (control >> 24, control >> 16 & 0x1f);
        if self
            .audio
            .iter()
            .flatten()
            .any(|route| route.slot == slot && route.dci == dci)
        {
            usb_audio::complete(slot, dci, parameter, (status >> 24) as u8);
            return;
        }
        let Some((port, device)) =
            self.devices
                .iter_mut()
                .enumerate()
                .find_map(|(port, device)| {
                    device
                        .as_mut()
                        .filter(|device| device.slot == slot)
                        .map(|device| (port, device))
                })
        else {
            return;
        };
        let count = device.count;
        let Some(index) = device.queues[..count]
            .iter()
            .position(|queue| queue.dci == dci)
        else {
            return;
        };
        let protocol = device.protocols[index];
        let queue = &mut device.queues[index];
        // Completion code 1 is success and 13 a short packet.
        if matches!(status >> 24, 1 | 13) {
            let length = queue
                .max_packet
                .saturating_sub((status & 0xff_ffff) as usize)
                .min(8);
            let entry = (parameter as usize).wrapping_sub(queue.base) / 16;
            let buffer = queue.buffers + entry.min(RING_TRBS - 2) * 64;
            let mut report = [0u8; 8];
            for (offset, byte) in report[..length].iter_mut().enumerate() {
                // SAFETY: The buffer belongs to this running transfer ring.
                *byte = unsafe { read_volatile((buffer + offset) as *const u8) };
            }
            sink(port as u8, protocol, &report[..length]);
        } else {
            // A failed transfer (the device went away, or the endpoint
            // halted) is not queued again; a reconnect starts over.
            serial("xhci: transfer failed code=");
            serial_hex(u64::from(status >> 24));
            serial(" dci=");
            serial_hex(u64::from(dci));
            serial("\r\n");
            return;
        }
        // SAFETY: The request ring belongs to this running controller.
        unsafe { queue.queue() };
        // SAFETY: The doorbell array belongs to this running controller.
        unsafe {
            write_volatile((self.ring.doorbells + slot as usize * 4) as *mut u32, dci);
        }
    }

    /// Drains completions consumed by earlier synchronous waits and completed
    /// HID reports without waiting.
    ///
    /// # Safety
    /// The controller must be running.
    unsafe fn drain(&mut self, sink: &mut dyn FnMut(u8, u8, &[u8])) {
        while let Some((parameter, status, control)) = self.ring.deferred.pop_front() {
            // SAFETY: Per the function contract.
            unsafe { self.deliver(parameter, status, control, sink) };
        }
        for _ in 0..16 {
            // SAFETY: The rings belong to this running controller.
            unsafe {
                let ring = &mut self.ring;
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
                self.deliver(parameter, status, control, sink);
            }
        }
    }

    /// Submits one command TRB on this controller's command ring and returns
    /// its xHCI completion code (`None` on command timeout) (#550).
    ///
    /// # Safety
    /// The controller must be running.
    unsafe fn submit_command(&mut self, trb: kernel_core::xhci_iso::CommandTrb) -> Option<u8> {
        // SAFETY: Per the function contract.
        let (status, _) = unsafe { self.ring.submit(trb.parameter, trb.control)? };
        Some((status >> 24) as u8)
    }

    /// Drops deferred Transfer Events for `(slot, dci)` that arrived while an
    /// endpoint reset was in flight so stale errors cannot re-trigger recovery (#550).
    fn drop_deferred_for_endpoint(&mut self, slot: u32, dci: u32) {
        self.ring
            .deferred
            .retain(|&(_, _, control)| !(control >> 24 == slot && (control >> 16 & 0x1f) == dci));
    }
}

struct Controllers(core::cell::UnsafeCell<[Option<Controller>; 4]>);

// SAFETY: Boot and the synchronous syscall dispatcher use one vCPU.
unsafe impl Sync for Controllers {}

static CONTROLLERS: Controllers =
    Controllers(core::cell::UnsafeCell::new([None, None, None, None]));

struct PendingHid(core::cell::UnsafeCell<kernel_core::xhci_iso::HidReportQueue>);

// SAFETY: Boot and the synchronous syscall dispatcher use one vCPU.
unsafe impl Sync for PendingHid {}

static PENDING_HID: PendingHid = PendingHid(core::cell::UnsafeCell::new(
    kernel_core::xhci_iso::HidReportQueue::new(),
));

/// Whether any controller is running, so a USB keyboard or mouse can supply
/// input now or after it connects.
pub(super) fn live() -> bool {
    // SAFETY: One vCPU; probing finished before userspace runs.
    unsafe { (*CONTROLLERS.0.get()).iter().any(Option::is_some) }
}

/// Drains the event rings and root-port hotplug state of every running xHCI
/// controller (#552). Audio transfer completions dispatch directly to
/// `usb_audio::complete`; completed HID reports are buffered in `PENDING_HID`
/// until the input path polls them via [`poll_hid`].
pub(super) fn pump_events() {
    let now = super::clock::gettime(kernel_core::abi::clock_id::CLOCK_MONOTONIC)
        .map_or(0, |[seconds, nanoseconds]| {
            seconds * 1000 + nanoseconds / 1_000_000
        });
    // SAFETY: One vCPU owns the controllers, their rings, and the pending HID queue.
    for (controller_index, controller) in
        unsafe { (*CONTROLLERS.0.get()).iter_mut().flatten() }.enumerate()
    {
        let base = (controller_index * 16) as u8;
        // SAFETY: Stored controllers are running.
        unsafe {
            controller.drain(&mut |port, protocol, report| {
                (*PENDING_HID.0.get()).push(kernel_core::xhci_iso::HidReport::new(
                    base.saturating_add(port),
                    protocol,
                    report,
                ));
            });
            if let Some(route) = controller
                .audio
                .iter()
                .flatten()
                .copied()
                .find(|route| usb_audio::needs_recovery(route.slot, route.dci))
                && usb_audio::recover_with(route.slot, route.dci, |trb| {
                    controller.submit_command(trb)
                })
            {
                controller.drop_deferred_for_endpoint(route.slot, route.dci);
            }
            controller.scan_ports(now, controller_index);
        }
    }
}

/// Pumps xHCI events and delivers each completed HID report's boot protocol
/// (1 keyboard, 2 mouse) and bytes to `sink`.
pub(super) fn poll_hid(sink: &mut dyn FnMut(u8, u8, &[u8])) {
    pump_events();
    // SAFETY: One vCPU owns the pending HID queue.
    while let Some(report) = unsafe { (*PENDING_HID.0.get()).pop() } {
        sink(report.source, report.protocol, report.as_bytes());
    }
}
