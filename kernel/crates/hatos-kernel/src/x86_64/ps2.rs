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

struct Device(UnsafeCell<Keyboard>);

// SAFETY: Kernel boot and the synchronous syscall dispatcher use one vCPU.
unsafe impl Sync for Device {}

static KEYBOARD: Device = Device(UnsafeCell::new(Keyboard {
    enabled: false,
    extended: false,
    skip: 0,
    down: [false; 128],
    queue: VecDeque::new(),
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

fn response() -> Option<u8> {
    for _ in 0..POLL_LIMIT {
        let status = read_port(STATUS);
        if status & OUTPUT_FULL != 0 {
            let data = read_port(DATA);
            if status & (AUXILIARY | BAD_DATA) == 0 {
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
    let Some(config) = response() else { return };
    // Mask both interrupt outputs, enable the keyboard clock, and translate
    // the keyboard's set 2 stream to set 1.
    let config = (config & !0x13) | 0x40;
    if !send(STATUS, 0x60) || !send(DATA, config) || !send(STATUS, 0xae) {
        return;
    }
    if ![0xf0, 2, 0xf4]
        .into_iter()
        .all(|byte| send(DATA, byte) && response() == Some(0xfa))
    {
        return;
    }
    // SAFETY: Boot has exclusive access before entering userspace.
    unsafe { (*KEYBOARD.0.get()).enabled = true };
    super::serial("HATOS x86 PS/2 keyboard ready\r\n");
}

pub(super) fn enabled() -> bool {
    // SAFETY: Initialisation and access are sequential on the only vCPU.
    unsafe { (*KEYBOARD.0.get()).enabled }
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
        let timestamp = super::clock::gettime(kernel_core::abi::clock_id::CLOCK_MONOTONIC).map_or(
            0,
            |[sec, ns]| {
                u64::try_from(sec)
                    .unwrap_or(0)
                    .saturating_mul(1_000_000_000)
                    .saturating_add(u64::try_from(ns).unwrap_or(0))
            },
        );
        if self.queue.len() + 2 > QUEUE_LIMIT {
            self.queue.pop_front();
            self.queue.pop_front();
        }
        self.queue
            .push_back(InputEvent::new(timestamp, ev_type::EV_KEY, code, value));
        self.queue.push_back(InputEvent::new(
            timestamp,
            ev_type::EV_SYN,
            ev_code::SYN_REPORT,
            0,
        ));
    }
}

fn poll(keyboard: &mut Keyboard) {
    if !keyboard.enabled {
        return;
    }
    for _ in 0..32 {
        let status = read_port(STATUS);
        if status & OUTPUT_FULL == 0 {
            break;
        }
        let byte = read_port(DATA);
        if status & (AUXILIARY | BAD_DATA) == 0 {
            keyboard.consume(byte);
        }
    }
}

pub(super) fn ready() -> bool {
    // SAFETY: The synchronous dispatcher owns the input queue.
    let keyboard = unsafe { &mut *KEYBOARD.0.get() };
    poll(keyboard);
    !keyboard.queue.is_empty()
}

pub(super) fn read(output: &mut [u8]) -> Result<usize, i64> {
    use kernel_core::abi::errno;
    if output.len() < 24 {
        return Err(-errno::EINVAL);
    }
    // SAFETY: The synchronous dispatcher owns the input queue.
    let keyboard = unsafe { &mut *KEYBOARD.0.get() };
    poll(keyboard);
    let mut count = 0;
    for slot in output.as_chunks_mut::<24>().0 {
        let Some(event) = keyboard.queue.pop_front() else {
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
