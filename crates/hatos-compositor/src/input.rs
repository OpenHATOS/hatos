//! QEMU keyboard and pointer input, including compositor-owned Super shortcuts.
use super::latency::{event_time_ns, sanitize_event_ns};
use super::{HEIGHT, State, WIDTH};
use hatos_graphics::Rect;
use std::time::Duration;
use wayland_server::protocol::{wl_keyboard, wl_pointer};

#[expect(
    clippy::cast_precision_loss,
    reason = "QEMU tablet coordinates and cursor positions are clamped to the 1024x768 display"
)]
pub fn dispatch(state: &mut State, event: [u8; 24], elapsed: Duration) {
    let kind = u16::from_ne_bytes([event[16], event[17]]);
    let code = u16::from_ne_bytes([event[18], event[19]]);
    let value = i32::from_ne_bytes(event[20..24].try_into().unwrap_or_default());
    let time = u32::try_from(elapsed.as_millis()).unwrap_or(u32::MAX);
    state.serial = state.serial.wrapping_add(1);
    if matches!(kind, 2 | 3) && code <= 1 {
        let (position, max) = if code == 0 {
            (&mut state.pointer.0, (WIDTH - 1) as f64)
        } else {
            (&mut state.pointer.1, (HEIGHT - 1) as f64)
        };
        *position = if kind == 3 {
            f64::from(value.clamp(0, 32767)) * max / 32767.0
        } else {
            (*position + f64::from(value)).clamp(0.0, max)
        };
        if state.magnifier.pan_for_pointer(state.pointer) {
            state.damage.push(Rect::FULL);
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
        dispatch_key(state, event, code, value, time);
    }
}

fn dispatch_key(state: &mut State, event: [u8; 24], code: u16, value: i32, time: u32) {
    let read_ns = hatos_otel::monotonic_ns();
    let event_ns = sanitize_event_ns(event_time_ns(&event).unwrap_or(0), read_ns);
    if value == 0 {
        state.held.remove(&code);
    } else {
        state.held.insert(code);
    }
    // Both Super keys are compositor shortcuts; apps never receive either edge.
    if code == 125 || code == 126 {
        if value == 1 {
            state.latency.super_pressed(event_ns, read_ns);
            state.pending_app = Some("launcher".into());
            if state.focus_app("launcher") {
                state.pending_app = None;
            }
        }
        return;
    }
    if value == 1 && handle_zoom_shortcut(state, code) {
        state.suppressed.insert(code);
        state.damage.push(Rect::FULL);
        return;
    }
    if state.suppressed.contains(&code) {
        if value == 0 {
            state.suppressed.remove(&code);
        }
        return;
    }
    if value != 0
        && !hatos_otel::is_modifier_key(code)
        && let Some(id) = state.active.clone()
        && state
            .windows
            .get(&id)
            .is_some_and(|w| !w.keyboards.is_empty())
    {
        state
            .latency
            .key_delivered(state.serial, event_ns, read_ns, id);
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

fn handle_zoom_shortcut(state: &mut State, code: u16) -> bool {
    let ctrl_held = state.held.contains(&29) || state.held.contains(&97);
    let alt_held = state.held.contains(&56) || state.held.contains(&100);
    if !ctrl_held || !alt_held {
        return false;
    }
    match code {
        13 | 78 => {
            let _ = state.magnifier.zoom_in(state.pointer);
            true
        }
        12 | 74 => {
            let _ = state.magnifier.zoom_out(state.pointer);
            true
        }
        11 | 82 => {
            let _ = state.magnifier.reset();
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn event(kind: u16, code: u16, value: i32) -> [u8; 24] {
        let mut event = [0; 24];
        event[16..18].copy_from_slice(&kind.to_ne_bytes());
        event[18..20].copy_from_slice(&code.to_ne_bytes());
        event[20..24].copy_from_slice(&value.to_ne_bytes());
        event
    }

    mod positive {
        use super::*;
        #[test]
        fn absolute_axes_map_to_display_corners() {
            let mut state = State {
                pointer: (500.0, 500.0),
                ..State::default()
            };
            dispatch(&mut state, event(3, 0, 0), Duration::ZERO);
            assert_eq!(state.pointer.0, 0.0);
            dispatch(&mut state, event(3, 0, 32767), Duration::ZERO);
            assert_eq!(state.pointer.0, 1023.0);
            dispatch(&mut state, event(3, 1, 32767), Duration::ZERO);
            assert_eq!(state.pointer.1, 767.0);
        }

        #[test]
        fn relative_and_absolute_motion_share_the_pointer_position() {
            let mut state = State {
                pointer: (20.0, 30.0),
                ..State::default()
            };
            dispatch(&mut state, event(2, 0, -30), Duration::ZERO);
            dispatch(&mut state, event(2, 1, 17), Duration::ZERO);
            assert_eq!(state.pointer, (0.0, 47.0));
            dispatch(&mut state, event(3, 0, 32767), Duration::ZERO);
            assert_eq!(state.pointer, (1023.0, 47.0));
            dispatch(&mut state, event(2, 1, 1000), Duration::ZERO);
            assert_eq!(state.pointer, (1023.0, 767.0));
        }

        #[test]
        fn ctrl_alt_zoom_shortcuts_adjust_magnifier_and_suppress_release() {
            let mut state = State {
                pointer: (512.0, 384.0),
                ..State::default()
            };
            dispatch(&mut state, event(1, 29, 1), Duration::ZERO); // Ctrl
            dispatch(&mut state, event(1, 56, 1), Duration::ZERO); // Alt
            dispatch(&mut state, event(1, 13, 1), Duration::ZERO); // '='
            assert_eq!(state.magnifier.zoom(), 1.5);
            assert!(state.suppressed.contains(&13));
            assert!(state.damage.contains(&Rect::FULL));
            dispatch(&mut state, event(1, 13, 0), Duration::ZERO);
            assert!(!state.suppressed.contains(&13));

            dispatch(&mut state, event(1, 12, 1), Duration::ZERO); // '-'
            assert_eq!(state.magnifier.zoom(), 1.0);
            dispatch(&mut state, event(1, 13, 1), Duration::ZERO); // '=' again
            assert_eq!(state.magnifier.zoom(), 1.5);
            dispatch(&mut state, event(1, 11, 1), Duration::ZERO); // '0' reset
            assert_eq!(state.magnifier.zoom(), 1.0);
        }
    }
    mod negative {
        use super::*;
        #[test]
        fn out_of_range_and_unknown_events_are_ignored() {
            let mut state = State::default();
            dispatch(&mut state, event(3, 0, -1), Duration::ZERO);
            assert_eq!(state.pointer.0, 0.0);
            dispatch(&mut state, event(3, 1, 32768), Duration::ZERO);
            assert_eq!(state.pointer.1, 767.0);
            let snapshot = (
                state.pointer,
                state.held.clone(),
                state.suppressed.clone(),
                state.active.clone(),
                state.pending_app.clone(),
                state.cursor_dirty,
            );
            let serial = state.serial;
            dispatch(&mut state, event(1, 256, 1), Duration::ZERO);
            assert_eq!(
                (
                    state.pointer,
                    state.held.clone(),
                    state.suppressed.clone(),
                    state.active.clone(),
                    state.pending_app.clone(),
                    state.cursor_dirty
                ),
                snapshot
            );
            assert_eq!(state.serial, serial.wrapping_add(1));
            dispatch(&mut state, event(42, 0, 1), Duration::ZERO);
            assert_eq!(
                (
                    state.pointer,
                    state.held.clone(),
                    state.suppressed.clone(),
                    state.active.clone(),
                    state.pending_app.clone(),
                    state.cursor_dirty
                ),
                snapshot
            );
            assert_eq!(state.serial, serial.wrapping_add(2));
            dispatch(&mut state, event(1, 0x111, 1), Duration::ZERO);
            assert_eq!(
                (
                    state.pointer,
                    state.held.clone(),
                    state.suppressed.clone(),
                    state.active.clone(),
                    state.pending_app.clone(),
                    state.cursor_dirty
                ),
                snapshot
            );
            assert_eq!(state.serial, serial.wrapping_add(3));
        }
    }
    mod robustness {
        use super::*;
        proptest! {
            #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]
            #[test]
            fn any_24_byte_event_keeps_the_pointer_in_bounds_and_never_panics(bytes in prop_oneof![any::<[u8; 24]>(), (0u16..=1, prop_oneof![Just(-1i32), Just(0), Just(32767), Just(32768)]).prop_map(|(code, value)| event(3, code, value))]) {
                let mut state = State { serial: u32::MAX, ..State::default() };
                dispatch(&mut state, bytes, Duration::ZERO);
                prop_assert!((0.0..=1023.0).contains(&state.pointer.0));
                prop_assert!((0.0..=767.0).contains(&state.pointer.1));
                prop_assert_eq!(state.serial, 0);
            }
        }
    }
}
