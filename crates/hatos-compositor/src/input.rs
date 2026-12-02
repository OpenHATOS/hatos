//! QEMU USB tablet/keyboard input and compositor-owned Super shortcut.
use super::{HEIGHT, State, WIDTH};
use std::time::Duration;
use wayland_server::protocol::{wl_keyboard, wl_pointer};

#[expect(
    clippy::cast_precision_loss,
    reason = "QEMU tablet coordinates and cursor positions are clamped to the 1024x768 display"
)]
pub(super) fn dispatch(state: &mut State, event: [u8; 24], elapsed: Duration) {
    let kind = u16::from_ne_bytes([event[16], event[17]]);
    let code = u16::from_ne_bytes([event[18], event[19]]);
    let value = i32::from_ne_bytes(event[20..24].try_into().unwrap_or_default());
    let time = u32::try_from(elapsed.as_millis()).unwrap_or(u32::MAX);
    state.serial = state.serial.wrapping_add(1);
    if kind == 3 && code <= 1 {
        let coordinate = f64::from(value.clamp(0, 32767)) / 32767.0;
        if code == 0 {
            state.pointer.0 = coordinate * (WIDTH - 1) as f64;
        } else {
            state.pointer.1 = coordinate * (HEIGHT - 1) as f64;
        }
        if let Some(window) = state.active.as_ref().and_then(|id| state.windows.get(id)) {
            for pointer in &window.pointers {
                pointer.motion(time, state.pointer.0, state.pointer.1);
                pointer.frame();
            }
        }
        state.redraw_pointer();
    } else if kind == 2 && code == 8 {
        if let Some(window) = state.active.as_ref().and_then(|id| state.windows.get(id)) {
            for pointer in &window.pointers {
                pointer.axis(
                    time,
                    wl_pointer::Axis::VerticalScroll,
                    -f64::from(value) * 48.0,
                );
                pointer.frame();
            }
        }
    } else if kind == 1 && code == 0x110 {
        if let Some(window) = state.active.as_ref().and_then(|id| state.windows.get(id)) {
            for pointer in &window.pointers {
                pointer.button(
                    state.serial,
                    time,
                    u32::from(code),
                    if value == 0 {
                        wl_pointer::ButtonState::Released
                    } else {
                        wl_pointer::ButtonState::Pressed
                    },
                );
                pointer.frame();
            }
        }
    } else if kind == 1 && code < 256 {
        if value == 0 {
            state.held.remove(&code);
        } else {
            state.held.insert(code);
        }
        // Both Super keys are compositor shortcuts; apps never receive either edge.
        if code == 125 || code == 126 {
            if value == 1 {
                state.pending_app = Some("launcher".into());
                if state.focus_app("launcher") {
                    state.pending_app = None;
                }
            }
            return;
        }
        if state.suppressed.contains(&code) {
            if value == 0 {
                state.suppressed.remove(&code);
            }
            return;
        }
        if let Some(window) = state.active.as_ref().and_then(|id| state.windows.get(id)) {
            for keyboard in &window.keyboards {
                keyboard.key(
                    state.serial,
                    time,
                    u32::from(code),
                    if value == 0 {
                        wl_keyboard::KeyState::Released
                    } else {
                        wl_keyboard::KeyState::Pressed
                    },
                );
            }
        }
    }
}
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Pointer coordinates originate from clamped display coordinates"
)]
pub(super) fn draw_cursor(bytes: &mut [u8], position: (f64, f64)) {
    let x = position.0 as usize;
    let y = position.1 as usize;
    for row in 0..18 {
        for col in 0..=(row / 2) {
            if x + col >= WIDTH || y + row >= HEIGHT {
                continue;
            }
            let at = ((y + row) * WIDTH + x + col) * 2;
            let color: u16 = if col == 0 || col == row / 2 || row == 17 {
                0
            } else {
                0xffff
            };
            if let Some(pixel) = bytes.get_mut(at..at + 2) {
                pixel.copy_from_slice(&color.to_le_bytes());
            }
        }
    }
}
