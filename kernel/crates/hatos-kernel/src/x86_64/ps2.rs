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
/// One source for the PS/2 devices plus one per xHCI port on four controllers.
const SOURCES: usize = 1 + 4 * 16;
const EXTENDED_KEYS: [(u8, u16); 18] = [
    (0x1c, 96),
    (0x1d, 97),
    (0x35, 98),
    (0x37, 99),
    (0x38, 100),
    (0x47, 102),
    (0x48, 103),
    (0x49, 104),
    (0x4b, 105),
    (0x4d, 106),
    (0x4f, 107),
    (0x50, 108),
    (0x51, 109),
    (0x52, 110),
    (0x53, 111),
    (0x5b, 125),
    (0x5c, 126),
    (0x5d, 127),
];
/// Linux key codes for USB HID keyboard usages 4 to 0x65 (HATOS: USB input).
const USB_KEYS: [u8; 98] = [
    30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45,
    21, 44, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 28, 1, 14, 15, 57, 12, 13, 26, 27, 43, 43, 39, 40, 41,
    51, 52, 53, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 87, 88, 99, 70, 0, 110, 102, 104, 111,
    107, 109, 106, 105, 108, 103, 69, 98, 55, 74, 78, 96, 79, 80, 81, 75, 76, 77, 71, 72, 73, 82,
    83, 86, 127,
];
/// Modifier bit to Linux key code in a boot keyboard report's first byte.
const USB_MODIFIERS: [u8; 8] = [29, 42, 56, 125, 97, 54, 100, 126];
const BUTTON_CODES: [u16; 3] = [ev_code::BTN_LEFT, ev_code::BTN_RIGHT, ev_code::BTN_MIDDLE];

struct Keyboard {
    enabled: bool,
    extended: bool,
    usb_seen: bool,
    skip: u8,
    sources: [[bool; 128]; SOURCES],
    active: [bool; SOURCES],
    queue: VecDeque<InputEvent>,
}

struct Pointer {
    enabled: bool,
    usb_seen: bool,
    packet: [u8; 3],
    length: usize,
    buttons: [u8; SOURCES],
    active: [bool; SOURCES],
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
        usb_seen: false,
        skip: 0,
        sources: [[false; 128]; SOURCES],
        active: [false; SOURCES],
        queue: VecDeque::new(),
    },
    pointer: Pointer {
        enabled: false,
        usb_seen: false,
        packet: [0; 3],
        length: 0,
        buttons: [0; SOURCES],
        active: [false; SOURCES],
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

const fn standard_key(scan: u8) -> bool {
    matches!(scan, 1..=0x53 | 0x56..=0x58)
}

fn set_bit(output: &mut [u8], bit: u16) {
    if let Some(byte) = output.get_mut(usize::from(bit / 8)) {
        *byte |= 1_u8 << (bit % 8);
    }
}

impl Input {
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Keyboard => "HATOS PS/2 Keyboard",
            Self::Pointer => "HATOS PS/2 Mouse",
        }
    }

    pub(super) const fn physical_path(self) -> &'static str {
        match self {
            Self::Keyboard => "isa0060/serio0/input0",
            Self::Pointer => "isa0060/serio1/input0",
        }
    }

    pub(super) const fn id(self) -> [u16; 4] {
        match self {
            Self::Keyboard => [0x11, 1, 1, 1],
            Self::Pointer => [0x11, 2, 1, 1],
        }
    }

    pub(super) const fn minor(self) -> u32 {
        match self {
            Self::Keyboard => 64,
            Self::Pointer => 65,
        }
    }

    pub(super) fn capabilities(self, kind: u16, output: &mut [u8]) {
        output.fill(0);
        match (self, kind) {
            (_, 0) => {
                set_bit(output, ev_type::EV_SYN);
                set_bit(output, ev_type::EV_KEY);
                if matches!(self, Self::Pointer) {
                    set_bit(output, ev_type::EV_REL);
                }
            }
            (Self::Keyboard, ev_type::EV_KEY) => {
                for scan in (1..=0x58).filter(|&scan| standard_key(scan)) {
                    set_bit(output, u16::from(scan));
                }
                for (_, code) in EXTENDED_KEYS {
                    set_bit(output, code);
                }
            }
            (Self::Pointer, ev_type::EV_KEY) => {
                for code in BUTTON_CODES {
                    set_bit(output, code);
                }
            }
            (Self::Pointer, ev_type::EV_REL) => {
                set_bit(output, 0);
                set_bit(output, 1);
            }
            _ => {}
        }
    }

    pub(super) fn properties(self, output: &mut [u8]) {
        output.fill(0);
        if matches!(self, Self::Pointer) {
            set_bit(output, 0);
        }
    }

    pub(super) fn pressed(self, output: &mut [u8]) {
        output.fill(0);
        // SAFETY: The only CPU owns the controller and serializes polling.
        let controller = unsafe { &mut *DEVICE.0.get() };
        poll(controller);
        match self {
            Self::Keyboard => {
                for (index, down) in controller.keyboard.aggregate().iter().enumerate() {
                    if *down {
                        set_bit(output, u16::try_from(index).unwrap());
                    }
                }
            }
            Self::Pointer => {
                let buttons = controller.pointer.aggregate_buttons();
                for (index, code) in BUTTON_CODES.into_iter().enumerate() {
                    if buttons & (1 << index) != 0 {
                        set_bit(output, code);
                    }
                }
            }
        }
    }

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
            let Some((_, code)) = EXTENDED_KEYS.iter().find(|&&(key, _)| key == scan) else {
                return;
            };
            *code
        } else if standard_key(scan) {
            u16::from(scan)
        } else {
            return;
        };
        let pressed = byte & 0x80 == 0;
        let was_down = self.sources[0][usize::from(code)];
        let timestamp = timestamp();
        let mut down = self.sources[0];
        down[usize::from(code)] = pressed;
        self.apply(0, down, timestamp);
        if pressed && was_down {
            // Auto-repeat keeps the key down but still emits a value-2 event.
            enqueue(
                &mut self.queue,
                &[InputEvent::new(timestamp, ev_type::EV_KEY, code, 2)],
                timestamp,
            );
        }
    }

    /// Pressed keys aggregated over every keyboard source.
    fn aggregate(&self) -> [bool; 128] {
        let mut all = [false; 128];
        for (index, down) in self.sources.iter().enumerate() {
            if self.active[index] {
                for (code, pressed) in down.iter().enumerate() {
                    all[code] |= *pressed;
                }
            }
        }
        all
    }

    /// Replaces one source's pressed state and emits transitions of the
    /// aggregate, so one source cannot release a key another still holds.
    fn apply(&mut self, source: usize, down: [bool; 128], timestamp: u64) {
        if source >= SOURCES {
            return;
        }
        let old = self.aggregate();
        self.active[source] = true;
        self.sources[source] = down;
        let now = self.aggregate();
        for code in 1..128u16 {
            if old[usize::from(code)] != now[usize::from(code)] {
                enqueue(
                    &mut self.queue,
                    &[InputEvent::new(
                        timestamp,
                        ev_type::EV_KEY,
                        code,
                        i32::from(now[usize::from(code)]),
                    )],
                    timestamp,
                );
            }
        }
    }

    /// Forgets a disconnected source and releases keys it alone held.
    fn release_source(&mut self, source: usize, timestamp: u64) {
        if source >= SOURCES {
            return;
        }
        let mut empty = [false; 128];
        if !self.active[source] {
            return;
        }
        self.apply(source, empty, timestamp);
        self.active[source] = false;
        self.sources[source] = empty;
        empty.fill(false);
    }
}

impl Keyboard {
    /// Applies an 8-byte USB boot keyboard report: modifiers, reserved byte,
    /// then up to six pressed usages.
    fn usb_report(&mut self, source: usize, report: &[u8]) {
        if report.len() < 8 {
            return;
        }
        if !core::mem::replace(&mut self.usb_seen, true) {
            super::serial("HATOS x86 USB keyboard: first report\r\n");
        }
        let mut now = [false; 128];
        for (bit, &code) in USB_MODIFIERS.iter().enumerate() {
            now[usize::from(code)] = report[0] & (1 << bit) != 0;
        }
        for &usage in &report[2..8] {
            if let Some(&code) = usage
                .checked_sub(4)
                .and_then(|index| USB_KEYS.get(usize::from(index)))
                .filter(|&&code| code != 0 && key_supported(code))
            {
                now[usize::from(code)] = true;
            }
        }
        self.apply(source, now, timestamp());
    }
}

/// Whether the keyboard's capability bitmap advertises this key code.
fn key_supported(code: u8) -> bool {
    standard_key(code)
        || EXTENDED_KEYS
            .iter()
            .any(|&(_, extended)| extended == u16::from(code))
}

impl Pointer {
    /// Applies a USB boot mouse report: buttons, then signed X and Y deltas.
    fn usb_report(&mut self, source: usize, report: &[u8]) {
        if report.len() < 3 {
            return;
        }
        if !core::mem::replace(&mut self.usb_seen, true) {
            super::serial("HATOS x86 USB pointer: first report\r\n");
        }
        let timestamp = timestamp();
        let mut events = [InputEvent::default(); 5];
        let mut count = 0;
        for (axis, value) in [
            (0, i32::from(report[1] as i8)),
            (1, i32::from(report[2] as i8)),
        ] {
            if value != 0 {
                events[count] = InputEvent::new(timestamp, ev_type::EV_REL, axis, value);
                count += 1;
            }
        }
        if count != 0 {
            enqueue(&mut self.queue, &events[..count], timestamp);
        }
        self.apply_buttons(source, report[0] & 7, timestamp);
    }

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
        if count != 0 {
            enqueue(&mut self.queue, &events[..count], timestamp);
        }
        self.apply_buttons(0, status & 7, timestamp);
    }

    fn aggregate_buttons(&self) -> u8 {
        let mut buttons = 0;
        for (index, value) in self.buttons.iter().enumerate() {
            if self.active[index] {
                buttons |= *value;
            }
        }
        buttons
    }

    fn apply_buttons(&mut self, source: usize, buttons: u8, timestamp: u64) {
        if source >= SOURCES {
            return;
        }
        let old = self.aggregate_buttons();
        self.active[source] = true;
        self.buttons[source] = buttons;
        let now = self.aggregate_buttons();
        let mut events = [InputEvent::default(); 3];
        let mut count = 0;
        for (bit, code) in BUTTON_CODES.into_iter().enumerate() {
            let mask = 1 << bit;
            if (old ^ now) & mask != 0 {
                events[count] =
                    InputEvent::new(timestamp, ev_type::EV_KEY, code, i32::from(now & mask != 0));
                count += 1;
            }
        }
        if count != 0 {
            enqueue(&mut self.queue, &events[..count], timestamp);
        }
    }

    fn release_buttons(&mut self, source: usize, timestamp: u64) {
        if source >= SOURCES || !self.active[source] {
            return;
        }
        self.apply_buttons(source, 0, timestamp);
        self.active[source] = false;
        self.buttons[source] = 0;
    }
}

/// Marks the keyboard and pointer present when a USB HID device provides them
/// (HATOS: the mini PC has no i8042 controller).
#[cfg(feature = "x86-hardware")]
pub(super) fn attach_usb() {
    if !super::xhci::live() {
        return;
    }
    // SAFETY: Boot has exclusive access before entering userspace.
    let controller = unsafe { &mut *DEVICE.0.get() };
    if !controller.keyboard.enabled {
        controller.keyboard.enabled = true;
        super::serial("HATOS x86 USB keyboard ready\r\n");
    }
    if !controller.pointer.enabled {
        controller.pointer.enabled = true;
        super::serial("HATOS x86 USB pointer ready\r\n");
    }
}

fn poll(controller: &mut Controller) {
    #[cfg(feature = "x86-hardware")]
    super::xhci::poll_hid(&mut |source, protocol, report| match protocol {
        1 => controller
            .keyboard
            .usb_report(usize::from(source) + 1, report),
        2 => controller
            .pointer
            .usb_report(usize::from(source) + 1, report),
        _ => {}
    });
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

/// Releases keys and buttons held by the removed xHCI device.
pub(super) fn remove_usb(source: u8) {
    let index = usize::from(source) + 1;
    let timestamp = timestamp();
    // SAFETY: The synchronous dispatcher owns the input queues.
    let controller = unsafe { &mut *DEVICE.0.get() };
    controller.keyboard.release_source(index, timestamp);
    controller.pointer.release_buttons(index, timestamp);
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
