//! USB HID Boot Protocol (Keyboard & Mouse) and generic HID to Linux `evdev`
//! (`struct input_event`) translation and per-device bounded event queues.
//!
//! Pure, host-testable decoding of 8-byte USB Boot Keyboard reports, 3/4-byte USB Boot Mouse
//! reports, and generic non-boot HID reports into 24-byte `AArch64` Linux `input_event` packets
//! routed to isolated evdev queues (`/dev/input/event0` keyboard, `/dev/input/event1` pointer,
//! `/dev/input/event2` gamepad).

extern crate alloc;

use crate::{abi::errno, usb_class::HidReportLayout};
use alloc::collections::VecDeque;

/// Maximum queued `InputEvent`s per evdev stream before dropping the oldest event.
pub const MAX_EVENT_QUEUE: usize = 256;

/// Logical USB HID evdev stream mapped to `/dev/input/event<N>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum HidChannel {
    /// Boot keyboard events (`/dev/input/event0`, also read by initramfs recovery).
    Keyboard = 0,
    /// Boot pointer/mouse events (`/dev/input/event1`).
    Pointer = 1,
    /// Generic non-boot HID / gamepad events (`/dev/input/event2`).
    Generic = 2,
}

impl HidChannel {
    /// Resolve a `/dev/input/event<index>` minor offset to its [`HidChannel`].
    #[must_use]
    pub const fn from_index(index: u8) -> Option<Self> {
        match index {
            0 => Some(Self::Keyboard),
            1 => Some(Self::Pointer),
            2 => Some(Self::Generic),
            _ => None,
        }
    }

    /// Human-readable device name exposed at `/sys/class/input/event<N>/device/name`.
    #[must_use]
    pub const fn device_name(self) -> &'static str {
        match self {
            Self::Keyboard => "HATOS USB Keyboard",
            Self::Pointer => "HATOS USB Pointer",
            Self::Generic => "HATOS USB Gamepad",
        }
    }

    /// Convert to a `0..3` array index.
    #[must_use]
    const fn as_usize(self) -> usize {
        self as usize
    }
}

/// Stateful USB HID report decoder tagged with its target [`HidChannel`].
#[derive(Debug, Clone)]
pub enum HidDecoder {
    /// USB HID Boot Protocol keyboard (`protocol == 1`).
    Keyboard(BootKeyboardState),
    /// USB HID Boot Protocol mouse (`protocol == 2`).
    Mouse(BootMouseState),
    /// Generic non-boot HID / gamepad (`protocol == 0`).
    Generic(HidReportLayout),
}

impl HidDecoder {
    /// Target evdev stream for reports produced by this decoder.
    #[must_use]
    pub const fn channel(&self) -> HidChannel {
        match self {
            Self::Keyboard(_) => HidChannel::Keyboard,
            Self::Mouse(_) => HidChannel::Pointer,
            Self::Generic(_) => HidChannel::Generic,
        }
    }

    /// Decode one raw Interrupt IN report and pass emitted events with their [`HidChannel`].
    pub fn decode_report(
        &mut self,
        report: &[u8],
        ts_ns: u64,
        mut emit: impl FnMut(HidChannel, InputEvent),
    ) {
        match self {
            Self::Keyboard(kbd) if report.len() >= 8 => {
                let mut pkt = [0u8; 8];
                pkt.copy_from_slice(&report[..8]);
                kbd.process_report(pkt, ts_ns, |ev| emit(HidChannel::Keyboard, ev));
            }
            Self::Mouse(mouse) if report.len() >= 3 => {
                mouse.process_report(report, ts_ns, |ev| emit(HidChannel::Pointer, ev));
            }
            Self::Generic(layout) => {
                let mut evs = [InputEvent::default(); 16];
                let cnt = layout.decode_report(report, ts_ns, &mut evs);
                for &ev in &evs[..cnt] {
                    emit(HidChannel::Generic, ev);
                }
            }
            _ => {}
        }
    }

    /// Release any held keys or buttons on device disconnect.
    pub fn release_all(&mut self, ts_ns: u64, mut emit: impl FnMut(HidChannel, InputEvent)) {
        match self {
            Self::Keyboard(kbd) => {
                kbd.release_all(ts_ns, |ev| emit(HidChannel::Keyboard, ev));
            }
            Self::Mouse(mouse) => {
                mouse.release_buttons(ts_ns, |ev| emit(HidChannel::Pointer, ev));
            }
            Self::Generic(layout) => {
                let mut evs = [InputEvent::default(); 16];
                let cnt = layout.release_buttons(ts_ns, &mut evs);
                for &ev in &evs[..cnt] {
                    emit(HidChannel::Generic, ev);
                }
            }
        }
    }
}

/// Bounded ring queue for one evdev stream; drops the oldest event on overflow.
#[derive(Debug, Default)]
pub struct EventQueue {
    events: VecDeque<InputEvent>,
}

impl EventQueue {
    /// Create an empty event queue.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            events: VecDeque::new(),
        }
    }

    /// Append one event, dropping the oldest queued event if full.
    pub fn push(&mut self, ev: InputEvent) {
        if self.events.len() >= MAX_EVENT_QUEUE {
            let _ = self.events.pop_front();
        }
        self.events.push_back(ev);
    }

    /// Remove and return the oldest queued event.
    pub fn pop_front(&mut self) -> Option<InputEvent> {
        self.events.pop_front()
    }

    /// Drop all queued events.
    pub fn clear(&mut self) {
        self.events.clear();
    }

    /// Return `true` when no events are buffered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Return the number of buffered events.
    #[must_use]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Nonblocking read of whole 24-byte `InputEvent` structs.
    ///
    /// # Errors
    /// Returns `-EINVAL` if `dst` is smaller than 24 bytes, or `-EAGAIN` when empty.
    pub fn read_bytes(&mut self, dst: &mut [u8]) -> Result<usize, i64> {
        if dst.len() < 24 {
            return Err(-errno::EINVAL);
        }
        let max_events = dst.len() / 24;
        let mut written = 0usize;
        for _ in 0..max_events {
            let Some(ev) = self.events.pop_front() else {
                break;
            };
            dst[written..written + 24].copy_from_slice(&ev.to_bytes());
            written += 24;
        }
        if written == 0 {
            Err(-errno::EAGAIN)
        } else {
            Ok(written)
        }
    }
}

/// Isolated per-class USB HID event queues (`event0` keyboard, `event1` pointer, `event2` generic).
///
/// Keeping generic HID/gamepad reports on their own queue ensures a busy gamepad cannot
/// displace buffered boot keyboard events during initramfs recovery or normal evdev use.
#[derive(Debug)]
pub struct HidEventQueues {
    queues: [EventQueue; 3],
}

impl Default for HidEventQueues {
    fn default() -> Self {
        Self::new()
    }
}

impl HidEventQueues {
    /// Create empty queues for keyboard, pointer, and generic HID streams.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            queues: [EventQueue::new(), EventQueue::new(), EventQueue::new()],
        }
    }

    /// Push one event to `channel`.
    pub fn push(&mut self, channel: HidChannel, ev: InputEvent) {
        self.queues[channel.as_usize()].push(ev);
    }

    /// Pop the next boot keyboard event (used by the initramfs recovery console).
    pub fn pop_keyboard(&mut self) -> Option<InputEvent> {
        self.queues[HidChannel::Keyboard.as_usize()].pop_front()
    }

    /// Discard pending boot keyboard events (used when entering or handing off recovery).
    pub fn discard_keyboard(&mut self) {
        self.queues[HidChannel::Keyboard.as_usize()].clear();
    }

    /// Return `true` if `/dev/input/event<index>` has queued events.
    #[must_use]
    pub fn has_events(&self, index: u8) -> bool {
        HidChannel::from_index(index).is_some_and(|ch| !self.queues[ch.as_usize()].is_empty())
    }

    /// Return the current depth of `channel`'s queue.
    #[must_use]
    pub fn len(&self, channel: HidChannel) -> usize {
        self.queues[channel.as_usize()].len()
    }

    /// Nonblocking evdev read from `/dev/input/event<index>`.
    ///
    /// # Errors
    /// Returns `-EINVAL` if `dst.len() < 24`, `-EBADF` if `index` is out of range,
    /// or `-EAGAIN` when no events are queued on that device.
    pub fn try_read(&mut self, index: u8, dst: &mut [u8]) -> Result<usize, i64> {
        if dst.len() < 24 {
            return Err(-errno::EINVAL);
        }
        let ch = HidChannel::from_index(index).ok_or(-errno::EBADF)?;
        self.queues[ch.as_usize()].read_bytes(dst)
    }
}

/// Linux `evdev` event types (`EV_*`).
pub mod ev_type {
    pub const EV_SYN: u16 = 0;
    pub const EV_KEY: u16 = 1;
    pub const EV_REL: u16 = 2;
    pub const EV_ABS: u16 = 3;
}

/// Linux `evdev` key, button, relative, and absolute event codes.
pub mod ev_code {
    pub const SYN_REPORT: u16 = 0;
    pub const ABS_X: u16 = 0;
    pub const ABS_Y: u16 = 1;
    pub const REL_WHEEL: u16 = 8;
    pub const BTN_LEFT: u16 = 0x110;
    pub const BTN_RIGHT: u16 = 0x111;
    pub const BTN_MIDDLE: u16 = 0x112;
}

/// Linux `AArch64` `struct input_event` (24 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InputEvent {
    pub tv_sec: i64,
    pub tv_usec: i64,
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

impl InputEvent {
    /// Construct an `InputEvent` from a monotonic kernel timestamp in nanoseconds.
    #[must_use]
    pub const fn new(ts_ns: u64, kind: u16, code: u16, value: i32) -> Self {
        let secs = (ts_ns / 1_000_000_000).cast_signed();
        let usecs = ((ts_ns % 1_000_000_000) / 1_000).cast_signed();
        Self {
            tv_sec: secs,
            tv_usec: usecs,
            kind,
            code,
            value,
        }
    }

    /// Serialize to 24 little-endian bytes matching the Linux `evdev` read format.
    #[must_use]
    pub fn to_bytes(self) -> [u8; 24] {
        let mut out = [0u8; 24];
        out[0..8].copy_from_slice(&self.tv_sec.to_le_bytes());
        out[8..16].copy_from_slice(&self.tv_usec.to_le_bytes());
        out[16..18].copy_from_slice(&self.kind.to_le_bytes());
        out[18..20].copy_from_slice(&self.code.to_le_bytes());
        out[20..24].copy_from_slice(&self.value.to_le_bytes());
        out
    }
}

/// Modifier bit positions (`report[0]` bits 0..7) mapped to Linux `KEY_*` codes.
const MODIFIER_CODES: [u16; 8] = [
    29,  // bit 0: Left Ctrl
    42,  // bit 1: Left Shift
    56,  // bit 2: Left Alt
    125, // bit 3: Left Meta / Super / GUI
    97,  // bit 4: Right Ctrl
    54,  // bit 5: Right Shift
    100, // bit 6: Right Alt
    126, // bit 7: Right Meta / Super / GUI
];

/// Map a USB HID Usage Page 0x07 (Keyboard/Keypad) usage ID to a Linux `evdev` `KEY_*` code.
#[must_use]
pub const fn hid_usage_to_evdev(usage: u8) -> Option<u16> {
    let code = match usage {
        0x04 => 30,        // A
        0x05 => 48,        // B
        0x06 => 46,        // C
        0x07 => 32,        // D
        0x08 => 18,        // E
        0x09 => 33,        // F
        0x0a => 34,        // G
        0x0b => 35,        // H
        0x0c => 23,        // I
        0x0d => 36,        // J
        0x0e => 37,        // K
        0x0f => 38,        // L
        0x10 => 50,        // M
        0x11 => 49,        // N
        0x12 => 24,        // O
        0x13 => 25,        // P
        0x14 => 16,        // Q
        0x15 => 19,        // R
        0x16 => 31,        // S
        0x17 => 20,        // T
        0x18 => 22,        // U
        0x19 => 47,        // V
        0x1a => 17,        // W
        0x1b => 45,        // X
        0x1c => 21,        // Y
        0x1d => 44,        // Z
        0x1e => 2,         // 1
        0x1f => 3,         // 2
        0x20 => 4,         // 3
        0x21 => 5,         // 4
        0x22 => 6,         // 5
        0x23 => 7,         // 6
        0x24 => 8,         // 7
        0x25 => 9,         // 8
        0x26 => 10,        // 9
        0x27 => 11,        // 0
        0x28 => 28,        // Enter
        0x29 => 1,         // Esc
        0x2a => 14,        // Backspace
        0x2b => 15,        // Tab
        0x2c => 57,        // Space
        0x2d => 12,        // Minus
        0x2e => 13,        // Equal
        0x2f => 26,        // LeftBrace
        0x30 => 27,        // RightBrace
        0x31 | 0x32 => 43, // Backslash / Non-US Hash
        0x33 => 39,        // Semicolon
        0x34 => 40,        // Apostrophe
        0x35 => 41,        // Grave
        0x36 => 51,        // Comma
        0x37 => 52,        // Dot
        0x38 => 53,        // Slash
        0x39 => 58,        // CapsLock
        0x3a => 59,        // F1
        0x3b => 60,        // F2
        0x3c => 61,        // F3
        0x3d => 62,        // F4
        0x3e => 63,        // F5
        0x3f => 64,        // F6
        0x40 => 65,        // F7
        0x41 => 66,        // F8
        0x42 => 67,        // F9
        0x43 => 68,        // F10
        0x44 => 87,        // F11
        0x45 => 88,        // F12
        0x49 => 110,       // Insert
        0x4a => 102,       // Home
        0x4b => 104,       // PageUp
        0x4c => 111,       // Delete
        0x4d => 107,       // End
        0x4e => 109,       // PageDown
        0x4f => 106,       // Right
        0x50 => 105,       // Left
        0x51 => 108,       // Down
        0x52 => 103,       // Up
        _ => return None,
    };
    Some(code)
}

/// Stateful decoder for 8-byte USB HID Boot Keyboard reports.
#[derive(Debug, Clone, Default)]
pub struct BootKeyboardState {
    prev_mods: u8,
    prev_keys: [u8; 6],
}

impl BootKeyboardState {
    /// Create a fresh keyboard state with all keys released.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            prev_mods: 0,
            prev_keys: [0; 6],
        }
    }

    /// Release any held keys (e.g. on USB disconnect) so keys never stick.
    pub fn release_all(&mut self, ts_ns: u64, emit: impl FnMut(InputEvent)) {
        self.process_report([0; 8], ts_ns, emit);
    }

    /// Decode an 8-byte boot keyboard report and invoke `emit` for each `EV_KEY` and `EV_SYN`.
    pub fn process_report(
        &mut self,
        report: [u8; 8],
        ts_ns: u64,
        mut emit: impl FnMut(InputEvent),
    ) {
        // Ignore phantom rollover error reports (all six key slots = 0x01).
        if report[2..8] == [1; 6] {
            return;
        }
        let mut emitted = false;
        let mods = report[0];
        let diff_mods = self.prev_mods ^ mods;
        for (bit, &code) in MODIFIER_CODES.iter().enumerate() {
            let mask = 1u8 << bit;
            if (diff_mods & mask) != 0 {
                let pressed = i32::from((mods & mask) != 0);
                emit(InputEvent::new(ts_ns, ev_type::EV_KEY, code, pressed));
                emitted = true;
            }
        }
        let keys = &report[2..8];
        // Releases first, then presses (prevents spurious chords on fast typing).
        for &old_k in &self.prev_keys {
            if old_k >= 4
                && !keys.contains(&old_k)
                && let Some(code) = hid_usage_to_evdev(old_k)
            {
                emit(InputEvent::new(ts_ns, ev_type::EV_KEY, code, 0));
                emitted = true;
            }
        }
        for &new_k in keys {
            if new_k >= 4
                && !self.prev_keys.contains(&new_k)
                && let Some(code) = hid_usage_to_evdev(new_k)
            {
                emit(InputEvent::new(ts_ns, ev_type::EV_KEY, code, 1));
                emitted = true;
            }
        }
        self.prev_mods = mods;
        self.prev_keys.copy_from_slice(keys);
        if emitted {
            emit(InputEvent::new(
                ts_ns,
                ev_type::EV_SYN,
                ev_code::SYN_REPORT,
                0,
            ));
        }
    }
}

/// Stateful decoder for 3- or 4-byte USB HID Boot Mouse reports, maintaining a clamped
/// screen cursor in `0..width` × `0..height` emitted as `EV_ABS` (`0..=32767`) for
/// unmodified `hatos-compositor` compatibility.
#[derive(Debug, Clone)]
pub struct BootMouseState {
    width: i32,
    height: i32,
    x: i32,
    y: i32,
    prev_buttons: u8,
}

impl BootMouseState {
    /// Create a mouse state centered on a `width × height` display.
    #[must_use]
    pub const fn new(width: i32, height: i32) -> Self {
        Self {
            width,
            height,
            x: width / 2,
            y: height / 2,
            prev_buttons: 0,
        }
    }

    /// Release any held mouse buttons (e.g. on USB disconnect).
    pub fn release_buttons(&mut self, ts_ns: u64, emit: impl FnMut(InputEvent)) {
        self.process_report(&[0, 0, 0], ts_ns, emit);
    }

    /// Decode a 3- or 4-byte boot mouse report (`[buttons, dx, dy, (wheel)]`).
    pub fn process_report(&mut self, report: &[u8], ts_ns: u64, mut emit: impl FnMut(InputEvent)) {
        if report.len() < 3 {
            return;
        }
        let mut emitted = false;
        let buttons = report[0] & 0x07;
        let dx = i32::from(report[1].cast_signed());
        let dy = i32::from(report[2].cast_signed());
        let wheel = report.get(3).map_or(0i32, |&b| i32::from(b.cast_signed()));

        let max_x = (self.width - 1).max(1);
        let max_y = (self.height - 1).max(1);
        if dx != 0 {
            self.x = (self.x + dx).clamp(0, max_x);
            let abs_x = (self.x * 32_767) / max_x;
            emit(InputEvent::new(
                ts_ns,
                ev_type::EV_ABS,
                ev_code::ABS_X,
                abs_x,
            ));
            emitted = true;
        }
        if dy != 0 {
            self.y = (self.y + dy).clamp(0, max_y);
            let abs_y = (self.y * 32_767) / max_y;
            emit(InputEvent::new(
                ts_ns,
                ev_type::EV_ABS,
                ev_code::ABS_Y,
                abs_y,
            ));
            emitted = true;
        }
        if wheel != 0 {
            emit(InputEvent::new(
                ts_ns,
                ev_type::EV_REL,
                ev_code::REL_WHEEL,
                wheel,
            ));
            emitted = true;
        }

        let diff_btn = self.prev_buttons ^ buttons;
        let btn_codes = [ev_code::BTN_LEFT, ev_code::BTN_RIGHT, ev_code::BTN_MIDDLE];
        for (bit, &code) in btn_codes.iter().enumerate() {
            let mask = 1u8 << bit;
            if (diff_btn & mask) != 0 {
                let pressed = i32::from((buttons & mask) != 0);
                emit(InputEvent::new(ts_ns, ev_type::EV_KEY, code, pressed));
                emitted = true;
            }
        }
        self.prev_buttons = buttons;

        if emitted {
            emit(InputEvent::new(
                ts_ns,
                ev_type::EV_SYN,
                ev_code::SYN_REPORT,
                0,
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::size_of;
    use std::vec::Vec;

    #[test]
    fn input_event_is_24_bytes() {
        assert_eq!(size_of::<InputEvent>(), 24);
        let ev = InputEvent::new(1_500_000_000, ev_type::EV_KEY, 28, 1);
        let bytes = ev.to_bytes();
        assert_eq!(i64::from_le_bytes(bytes[0..8].try_into().unwrap()), 1);
        assert_eq!(
            i64::from_le_bytes(bytes[8..16].try_into().unwrap()),
            500_000
        );
        assert_eq!(u16::from_le_bytes(bytes[16..18].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(bytes[18..20].try_into().unwrap()), 28);
        assert_eq!(i32::from_le_bytes(bytes[20..24].try_into().unwrap()), 1);
    }

    #[test]
    fn keyboard_decodes_modifiers_keys_and_super() {
        let mut kbd = BootKeyboardState::new();
        let mut out = Vec::new();
        // Press Left GUI (Super) -> Linux keycode 125
        kbd.process_report([0x08, 0, 0, 0, 0, 0, 0, 0], 1_000, |e| out.push(e));
        assert_eq!(out.len(), 2);
        assert_eq!((out[0].kind, out[0].code, out[0].value), (1, 125, 1));
        assert_eq!(out[1].kind, ev_type::EV_SYN);

        out.clear();
        // Release Super, press Enter (0x28 -> 28) and 'a' (0x04 -> 30)
        kbd.process_report([0x00, 0, 0x28, 0x04, 0, 0, 0, 0], 2_000, |e| out.push(e));
        assert_eq!(out.len(), 4);
        assert_eq!((out[0].code, out[0].value), (125, 0));
        assert_eq!((out[1].code, out[1].value), (28, 1));
        assert_eq!((out[2].code, out[2].value), (30, 1));
        assert_eq!(out[3].kind, ev_type::EV_SYN);

        out.clear();
        // Phantom rollover error must be ignored without releasing held keys.
        kbd.process_report([0x00, 0, 1, 1, 1, 1, 1, 1], 3_000, |e| out.push(e));
        assert_eq!(out, []);

        kbd.release_all(4_000, |e| out.push(e));
        assert_eq!(out.len(), 3);
        assert_eq!((out[0].code, out[0].value), (28, 0));
        assert_eq!((out[1].code, out[1].value), (30, 0));
    }

    #[test]
    fn mouse_accumulates_relative_deltas_into_clamped_abs_and_clicks() {
        let mut mouse = BootMouseState::new(1024, 768);
        let mut out = Vec::new();
        // Move (-100, -50) with Left button down
        mouse.process_report(
            &[0x01, (-100i8).cast_unsigned(), (-50i8).cast_unsigned()],
            10,
            |e| out.push(e),
        );
        assert_eq!(out.len(), 4);
        assert_eq!(out[0].kind, ev_type::EV_ABS);
        assert_eq!(out[0].code, ev_code::ABS_X);
        assert_eq!(out[0].value, (412 * 32_767) / 1023);
        assert_eq!(out[1].code, ev_code::ABS_Y);
        assert_eq!(out[1].value, (334 * 32_767) / 767);
        assert_eq!((out[2].kind, out[2].code, out[2].value), (1, 0x110, 1));
        assert_eq!(out[3].kind, ev_type::EV_SYN);

        out.clear();
        mouse.release_buttons(20, |e| out.push(e));
        assert_eq!(out.len(), 2);
        assert_eq!((out[0].kind, out[0].code, out[0].value), (1, 0x110, 0));
    }

    fn decode_evdev_records(bytes: &[u8]) -> Vec<InputEvent> {
        let (chunks, rem) = bytes.as_chunks::<24>();
        assert_eq!(rem, []);
        chunks
            .iter()
            .map(|chunk| InputEvent {
                tv_sec: i64::from_le_bytes(chunk[0..8].try_into().unwrap()),
                tv_usec: i64::from_le_bytes(chunk[8..16].try_into().unwrap()),
                kind: u16::from_le_bytes(chunk[16..18].try_into().unwrap()),
                code: u16::from_le_bytes(chunk[18..20].try_into().unwrap()),
                value: i32::from_le_bytes(chunk[20..24].try_into().unwrap()),
            })
            .collect()
    }

    fn type_ascii_usage(
        kbd: &mut HidDecoder,
        queues: &mut HidEventQueues,
        usage: u8,
        ts_ns: &mut u64,
    ) {
        kbd.decode_report(&[0, 0, usage, 0, 0, 0, 0, 0], *ts_ns, |ch, ev| {
            queues.push(ch, ev);
        });
        *ts_ns += 1_000_000;
        kbd.decode_report(&[0; 8], *ts_ns, |ch, ev| {
            queues.push(ch, ev);
        });
        *ts_ns += 1_000_000;
    }

    #[test]
    fn sustained_gamepad_traffic_never_displaces_buffered_recovery_keyboard_input() {
        use crate::text_console::Console;

        let mut queues = HidEventQueues::new();
        let mut kbd = HidDecoder::Keyboard(BootKeyboardState::new());
        let mut mouse = HidDecoder::Mouse(BootMouseState::new(1024, 768));
        let mut gamepad = HidDecoder::Generic(HidReportLayout::default_gamepad());
        let mut console = Console::new();
        let mut ts_ns = 1_000_000_000u64;

        // First recovery command ("help\n") interleaved with heavy gamepad chatter (> 300 events).
        let help_usages: [u8; 5] = [0x0b, 0x08, 0x0f, 0x13, 0x28]; // h e l p Enter
        let mut pad_tick = 0u8;
        for usage in help_usages {
            type_ascii_usage(&mut kbd, &mut queues, usage, &mut ts_ns);
            for _ in 0..20 {
                pad_tick = pad_tick.wrapping_add(1);
                let report = [pad_tick, pad_tick.wrapping_mul(3), pad_tick & 0x0f];
                gamepad.decode_report(&report, ts_ns, |ch, ev| queues.push(ch, ev));
                ts_ns += 500_000;
            }
        }
        // Also interleave mouse movement while the recovery reader is still delayed.
        mouse.decode_report(&[0x01, 10, 5], ts_ns, |ch, ev| queues.push(ch, ev));
        ts_ns += 500_000;

        // Queue a second recovery command ("ok\n") BEFORE the reader drains the first line,
        // and flood the generic gamepad queue well past MAX_EVENT_QUEUE (256) again.
        let second_usages: [u8; 3] = [0x12, 0x0e, 0x28]; // o k Enter
        for usage in second_usages {
            type_ascii_usage(&mut kbd, &mut queues, usage, &mut ts_ns);
            for _ in 0..40 {
                pad_tick = pad_tick.wrapping_add(1);
                let report = [pad_tick, pad_tick ^ 0x55, (pad_tick & 0x03) << 2];
                gamepad.decode_report(&report, ts_ns, |ch, ev| queues.push(ch, ev));
                ts_ns += 500_000;
            }
        }

        // Generic queue must be saturated at MAX_EVENT_QUEUE while keyboard queue kept every event
        // (8 keys * 4 events each: key down + SYN + key up + SYN = 32 events).
        assert_eq!(queues.len(HidChannel::Generic), MAX_EVENT_QUEUE);
        assert_eq!(queues.len(HidChannel::Keyboard), 32);
        assert!(queues.len(HidChannel::Pointer) >= 3);

        // Delayed recovery console reader drains the first line, pauses while more gamepad
        // traffic arrives, then drains the second line.
        while !console.readable() {
            let ev = queues.pop_keyboard().expect("first line keys preserved");
            console.key(ev);
        }
        let mut line1 = [0u8; 32];
        let n1 = console.read(&mut line1);
        assert_eq!(&line1[..n1], b"help\n");

        // Another burst of gamepad reports while reader processes line 1.
        for _ in 0..100 {
            pad_tick = pad_tick.wrapping_add(1);
            let report = [pad_tick, 255 - pad_tick, pad_tick & 0x07];
            gamepad.decode_report(&report, ts_ns, |ch, ev| queues.push(ch, ev));
            ts_ns += 500_000;
        }
        while !console.readable() {
            let ev = queues.pop_keyboard().expect("second line keys preserved");
            console.key(ev);
        }
        let mut line2 = [0u8; 32];
        let n2 = console.read(&mut line2);
        assert_eq!(&line2[..n2], b"ok\n");
        // Drain the trailing SYN + Enter key-release + SYN events that arrived after Enter press.
        while let Some(ev) = queues.pop_keyboard() {
            console.key(ev);
        }
        assert!(!console.readable());
        assert!(!queues.has_events(0));

        // Pointer and gamepad streams remain readable on their own evdev indices.
        let mut ptr_buf = [0u8; 24 * 8];
        let ptr_bytes = queues.try_read(1, &mut ptr_buf).unwrap();
        let ptr_events = decode_evdev_records(&ptr_buf[..ptr_bytes]);
        assert!(
            ptr_events
                .iter()
                .any(|e| e.kind == ev_type::EV_ABS && e.code == ev_code::ABS_X)
        );
        assert!(
            ptr_events
                .iter()
                .any(|e| e.kind == ev_type::EV_KEY && e.code == ev_code::BTN_LEFT)
        );

        let mut pad_buf = [0u8; 24 * MAX_EVENT_QUEUE];
        let pad_bytes = queues.try_read(2, &mut pad_buf).unwrap();
        assert_eq!(pad_bytes, 24 * MAX_EVENT_QUEUE);
        let pad_events = decode_evdev_records(&pad_buf[..pad_bytes]);
        assert!(
            pad_events
                .iter()
                .any(|e| e.kind == ev_type::EV_ABS && e.code == ev_code::ABS_X)
        );
        assert!(
            pad_events
                .iter()
                .any(|e| e.kind == ev_type::EV_KEY && e.code >= 0x130)
        );
    }

    #[test]
    fn root_handoff_and_post_handoff_evdev_preserve_all_three_streams() {
        let mut queues = HidEventQueues::default();
        let mut kbd = HidDecoder::Keyboard(BootKeyboardState::new());
        let mut mouse = HidDecoder::Mouse(BootMouseState::new(1024, 768));
        let mut gamepad = HidDecoder::Generic(HidReportLayout::default_gamepad());
        let mut ts_ns = 10_000_000u64;

        // Short boot reports are safely ignored.
        kbd.decode_report(&[0; 4], ts_ns, |ch, ev| queues.push(ch, ev));
        mouse.decode_report(&[0; 2], ts_ns, |ch, ev| queues.push(ch, ev));
        assert!(!queues.has_events(0));
        assert!(!queues.has_events(1));

        // Pre-handoff keyboard event is cleared by discard_keyboard().
        type_ascii_usage(&mut kbd, &mut queues, 0x04, &mut ts_ns);
        assert!(queues.has_events(0));
        queues.discard_keyboard();
        assert!(!queues.has_events(0));
        let mut buf = [0u8; 24 * 16];
        assert_eq!(queues.try_read(0, &mut buf), Err(-errno::EAGAIN));

        // Post-handoff: interleaved keyboard, mouse, and sustained gamepad traffic.
        kbd.decode_report(&[0, 0, 0x28, 0, 0, 0, 0, 0], ts_ns, |ch, ev| {
            queues.push(ch, ev);
        });
        mouse.decode_report(&[0x02, 5, (-5i8).cast_unsigned()], ts_ns, |ch, ev| {
            queues.push(ch, ev);
        });
        for i in 0..120u8 {
            gamepad.decode_report(&[i, i.wrapping_add(1), 0x01], ts_ns, |ch, ev| {
                queues.push(ch, ev);
            });
            ts_ns += 1_000;
        }

        // Keyboard /dev/input/event0 delivers Enter press cleanly, and disconnect releases it.
        let kbd_n = queues.try_read(0, &mut buf).unwrap();
        let kbd_evs = decode_evdev_records(&buf[..kbd_n]);
        assert_eq!(kbd_evs.len(), 2);
        assert_eq!(
            (kbd_evs[0].kind, kbd_evs[0].code, kbd_evs[0].value),
            (1, 28, 1)
        );
        kbd.release_all(ts_ns, |ch, ev| queues.push(ch, ev));
        let kbd_rel_n = queues.try_read(0, &mut buf).unwrap();
        let kbd_rel_evs = decode_evdev_records(&buf[..kbd_rel_n]);
        assert_eq!(
            (
                kbd_rel_evs[0].kind,
                kbd_rel_evs[0].code,
                kbd_rel_evs[0].value
            ),
            (1, 28, 0)
        );

        // Pointer /dev/input/event1 delivers right-click + motion and disconnect releases button.
        let ptr_n = queues.try_read(1, &mut buf).unwrap();
        let ptr_evs = decode_evdev_records(&buf[..ptr_n]);
        assert!(
            ptr_evs
                .iter()
                .any(|e| e.kind == ev_type::EV_KEY && e.code == ev_code::BTN_RIGHT)
        );
        mouse.release_all(ts_ns, |ch, ev| queues.push(ch, ev));
        let ptr_rel_n = queues.try_read(1, &mut buf).unwrap();
        let ptr_rel_evs = decode_evdev_records(&buf[..ptr_rel_n]);
        assert_eq!(
            (
                ptr_rel_evs[0].kind,
                ptr_rel_evs[0].code,
                ptr_rel_evs[0].value
            ),
            (1, ev_code::BTN_RIGHT, 0)
        );

        // Gamepad disconnect releases held buttons on /dev/input/event2; second release is a no-op.
        let mut drain = [0u8; 24 * MAX_EVENT_QUEUE];
        assert!(queues.try_read(2, &mut drain).unwrap() > 0);
        assert_eq!(queues.try_read(2, &mut drain), Err(-errno::EAGAIN));
        gamepad.release_all(ts_ns, |ch, ev| queues.push(ch, ev));
        let rel_n = queues.try_read(2, &mut buf).unwrap();
        let rel_evs = decode_evdev_records(&buf[..rel_n]);
        assert_eq!(rel_evs.len(), 2);
        assert_eq!(
            (rel_evs[0].kind, rel_evs[0].code, rel_evs[0].value),
            (1, 0x130, 0)
        );
        assert_eq!(rel_evs[1].kind, ev_type::EV_SYN);
        gamepad.release_all(ts_ns, |ch, ev| queues.push(ch, ev));
        assert_eq!(queues.try_read(2, &mut buf), Err(-errno::EAGAIN));

        // Channel metadata and error handling.
        assert_eq!(kbd.channel(), HidChannel::Keyboard);
        assert_eq!(mouse.channel(), HidChannel::Pointer);
        assert_eq!(gamepad.channel(), HidChannel::Generic);
        assert_eq!(
            HidChannel::from_index(0).map(HidChannel::device_name),
            Some("HATOS USB Keyboard")
        );
        assert_eq!(
            HidChannel::from_index(1).map(HidChannel::device_name),
            Some("HATOS USB Pointer")
        );
        assert_eq!(
            HidChannel::from_index(2).map(HidChannel::device_name),
            Some("HATOS USB Gamepad")
        );
        assert_eq!(HidChannel::from_index(3), None);
        assert_eq!(queues.try_read(0, &mut [0u8; 23]), Err(-errno::EINVAL));
        assert_eq!(queues.try_read(3, &mut buf), Err(-errno::EBADF));
    }
}
