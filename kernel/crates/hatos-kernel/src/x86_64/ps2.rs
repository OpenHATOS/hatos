//! Polled i8042 input for the QEMU PC guest.
#![expect(
    unsafe_code,
    reason = "Exclusive i8042 I/O and queue access on the boot CPU"
)]

use alloc::collections::VecDeque;
use core::{arch::asm, cell::UnsafeCell};
use kernel_core::hid::{InputEvent, ev_code, ev_type};

const DATA: u16 = 0x60;
const STATUS: u16 = 0x64;
const OUTPUT_FULL: u8 = 1;
const INPUT_FULL: u8 = 2;
const AUXILIARY: u8 = 0x20;
const BAD_DATA: u8 = 0xc0;
const POLL_LIMIT: usize = 100_000;
const QUEUE_LIMIT: usize = 256;

struct Keyboard {
    enabled: bool,
    extended: bool,
    skip: u8,
    down: [bool; 128],
    queue: VecDeque<InputEvent>,
}

struct Pointer {
    enabled: bool,
    packet: [u8; 3],
    length: usize,
    buttons: u8,
    queue: VecDeque<InputEvent>,
}

struct Controller {
    keyboard: Keyboard,
    pointer: Pointer,
}

#[derive(Clone, Copy)]
pub(super) enum Input {
    Keyboard,
    Pointer,
}

struct Device(UnsafeCell<Controller>);

// SAFETY: Kernel boot and the synchronous syscall dispatcher use one vCPU.
unsafe impl Sync for Device {}

static DEVICE: Device = Device(UnsafeCell::new(Controller {
    keyboard: Keyboard {
        enabled: false,
        extended: false,
        skip: 0,
        down: [false; 128],
        queue: VecDeque::new(),
    },
    pointer: Pointer {
        enabled: false,
        packet: [0; 3],
        length: 0,
        buttons: 0,
        queue: VecDeque::new(),
    },
}));

fn read_port(port: u16) -> u8 {
    let byte: u8;
    // SAFETY: The caller uses the i8042 data or status register.
    unsafe {
        asm!("in al, dx", in("dx") port, out("al") byte, options(nomem, nostack, preserves_flags));
    }
    byte
}

fn send(port: u16, value: u8) -> bool {
    for _ in 0..POLL_LIMIT {
        if read_port(STATUS) & INPUT_FULL == 0 {
            // SAFETY: The controller can accept a new command or data byte.
            unsafe { super::outb(port, value) };
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

fn response(auxiliary: bool) -> Option<u8> {
    for _ in 0..POLL_LIMIT {
        let status = read_port(STATUS);
        if status & OUTPUT_FULL != 0 {
            let data = read_port(DATA);
            if status & BAD_DATA == 0 && (status & AUXILIARY != 0) == auxiliary {
                return Some(data);
            }
        }
        core::hint::spin_loop();
    }
    None
}

pub(super) fn init() {
    if !send(STATUS, 0xad) {
        return;
    }
    for _ in 0..32 {
        if read_port(STATUS) & OUTPUT_FULL == 0 {
            break;
        }
        let _ = read_port(DATA);
    }
    if !send(STATUS, 0x20) {
        return;
    }
    let Some(config) = response(false) else {
        return;
    };
    // Mask both interrupt outputs, enable the keyboard clock, and translate
    // the keyboard's set 2 stream to set 1.
    let config = (config & !0x13) | 0x40;
    if !send(STATUS, 0x60) || !send(DATA, config) || !send(STATUS, 0xae) {
        return;
    }
    if ![0xf0, 2, 0xf4]
        .into_iter()
        .all(|byte| send(DATA, byte) && response(false) == Some(0xfa))
    {
        return;
    }
    // SAFETY: Boot has exclusive access before entering userspace.
    unsafe { (*DEVICE.0.get()).keyboard.enabled = true };
    super::serial("HATOS x86 PS/2 keyboard ready\r\n");
    if send(STATUS, 0xa8)
        && [0xf6, 0xf4].into_iter().all(|command| {
            send(STATUS, 0xd4) && send(DATA, command) && response(true) == Some(0xfa)
        })
    {
        // SAFETY: Boot has exclusive access before entering userspace.
        unsafe { (*DEVICE.0.get()).pointer.enabled = true };
        super::serial("HATOS x86 PS/2 pointer ready\r\n");
    }
}

impl Input {
    pub(super) fn enabled(self) -> bool {
        // SAFETY: Initialisation and access are sequential on one vCPU.
        let controller = unsafe { &*DEVICE.0.get() };
        match self {
            Self::Keyboard => controller.keyboard.enabled,
            Self::Pointer => controller.pointer.enabled,
        }
    }

    fn queue(self, controller: &mut Controller) -> &mut VecDeque<InputEvent> {
        match self {
            Self::Keyboard => &mut controller.keyboard.queue,
            Self::Pointer => &mut controller.pointer.queue,
        }
    }
}

fn timestamp() -> u64 {
    super::clock::gettime(kernel_core::abi::clock_id::CLOCK_MONOTONIC).map_or(0, |[sec, ns]| {
        u64::try_from(sec)
            .unwrap_or(0)
            .saturating_mul(1_000_000_000)
            .saturating_add(u64::try_from(ns).unwrap_or(0))
    })
}

fn enqueue(queue: &mut VecDeque<InputEvent>, events: &[InputEvent], timestamp: u64) {
    while queue.len() + events.len() + 1 > QUEUE_LIMIT {
        while let Some(event) = queue.pop_front() {
            if event.kind == ev_type::EV_SYN {
                break;
            }
        }
    }
    queue.extend(events);
    queue.push_back(InputEvent::new(
        timestamp,
        ev_type::EV_SYN,
        ev_code::SYN_REPORT,
        0,
    ));
}

impl Keyboard {
    fn consume(&mut self, byte: u8) {
        if self.skip != 0 {
            self.skip -= 1;
            return;
        }
        match byte {
            0xe0 => {
                self.extended = true;
                return;
            }
            0xe1 => {
                self.extended = false;
                self.skip = 5;
                return;
            }
            _ => {}
        }
        let scan = byte & 0x7f;
        let code = if core::mem::take(&mut self.extended) {
            match scan {
                0x1c => 96,  // keypad enter
                0x1d => 97,  // right control
                0x35 => 98,  // keypad slash
                0x37 => 99,  // print screen
                0x38 => 100, // right alt
                0x47 => 102, // home
                0x48 => 103, // up
                0x49 => 104, // page up
                0x4b => 105, // left
                0x4d => 106, // right
                0x4f => 107, // end
                0x50 => 108, // down
                0x51 => 109, // page down
                0x52 => 110, // insert
                0x53 => 111, // delete
                0x5b => 125, // left meta
                0x5c => 126, // right meta
                0x5d => 127, // menu
                _ => return,
            }
        } else if matches!(scan, 1..=0x53 | 0x56..=0x58) {
            u16::from(scan)
        } else {
            return;
        };
        let pressed = byte & 0x80 == 0;
        let was_down = core::mem::replace(&mut self.down[usize::from(code)], pressed);
        let value = if pressed && was_down {
            2
        } else {
            i32::from(pressed)
        };
        let timestamp = timestamp();
        enqueue(
            &mut self.queue,
            &[InputEvent::new(timestamp, ev_type::EV_KEY, code, value)],
            timestamp,
        );
    }
}

impl Pointer {
    fn consume(&mut self, byte: u8) {
        if self.length == 0 && byte & 8 == 0 {
            return;
        }
        self.packet[self.length] = byte;
        self.length += 1;
        if self.length == self.packet.len() {
            self.length = 0;
            self.report();
        }
    }

    fn report(&mut self) {
        let [status, x, y] = self.packet;
        let delta = |byte, negative| i32::from(byte) - if negative { 256 } else { 0 };
        let timestamp = timestamp();
        let mut events = [InputEvent::default(); 5];
        let mut count = 0;
        for (axis, value) in [
            (
                0,
                if status & 0x40 == 0 {
                    delta(x, status & 0x10 != 0)
                } else {
                    0
                },
            ),
            (
                1,
                if status & 0x80 == 0 {
                    -delta(y, status & 0x20 != 0)
                } else {
                    0
                },
            ),
        ] {
            if value != 0 {
                events[count] = InputEvent::new(timestamp, ev_type::EV_REL, axis, value);
                count += 1;
            }
        }
        let buttons = status & 7;
        for (bit, code) in [ev_code::BTN_LEFT, ev_code::BTN_RIGHT, ev_code::BTN_MIDDLE]
            .into_iter()
            .enumerate()
        {
            let mask = 1 << bit;
            if (self.buttons ^ buttons) & mask != 0 {
                events[count] = InputEvent::new(
                    timestamp,
                    ev_type::EV_KEY,
                    code,
                    i32::from(buttons & mask != 0),
                );
                count += 1;
            }
        }
        self.buttons = buttons;
        if count != 0 {
            enqueue(&mut self.queue, &events[..count], timestamp);
        }
    }
}

fn poll(controller: &mut Controller) {
    for _ in 0..32 {
        let status = read_port(STATUS);
        if status & OUTPUT_FULL == 0 {
            break;
        }
        let byte = read_port(DATA);
        if status & BAD_DATA != 0 {
            continue;
        }
        if status & AUXILIARY != 0 {
            if controller.pointer.enabled {
                controller.pointer.consume(byte);
            }
        } else if controller.keyboard.enabled {
            controller.keyboard.consume(byte);
        }
    }
}

pub(super) fn ready(input: Input) -> bool {
    // SAFETY: The synchronous dispatcher owns the input queues.
    let controller = unsafe { &mut *DEVICE.0.get() };
    poll(controller);
    !input.queue(controller).is_empty()
}

pub(super) fn read(input: Input, output: &mut [u8]) -> Result<usize, i64> {
    use kernel_core::abi::errno;
    if output.len() < 24 {
        return Err(-errno::EINVAL);
    }
    // SAFETY: The synchronous dispatcher owns the input queue.
    let controller = unsafe { &mut *DEVICE.0.get() };
    poll(controller);
    let queue = input.queue(controller);
    let mut count = 0;
    for slot in output.as_chunks_mut::<24>().0 {
        let Some(event) = queue.pop_front() else {
            break;
        };
        slot.copy_from_slice(&event.to_bytes());
        count += slot.len();
    }
    if count == 0 {
        Err(-errno::EAGAIN)
    } else {
        Ok(count)
    }
}
