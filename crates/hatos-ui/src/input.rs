use crate::{
    display::Modifiers,
    ui::{Direction, FocusControl, Message, Mode, State},
};
use iced_core::{
    Event, Point,
    keyboard::{
        self, Key, Location,
        key::{Named, NativeCode, Physical},
    },
    mouse,
};
use wayland_client::{WEnum, protocol::wl_pointer};

pub fn key_text(code: u16, shift: bool) -> Option<String> {
    let row = match code {
        2..=13 => ("1234567890-=", "!@#$%^&*()_+", code - 2),
        16..=27 => ("qwertyuiop[]", "QWERTYUIOP{}", code - 16),
        30..=41 => ("asdfghjkl;'`", "ASDFGHJKL:\"~", code - 30),
        44..=53 => ("zxcvbnm,./", "ZXCVBNM<>?", code - 44),
        43 => return Some(if shift { "|" } else { "\\" }.into()),
        57 => return Some(" ".into()),
        _ => return None,
    };
    (if shift { row.1 } else { row.0 })
        .chars()
        .nth(usize::from(row.2))
        .map(|c| c.to_string())
}

pub fn modifiers(state: &Modifiers) -> keyboard::Modifiers {
    let mut modifiers = keyboard::Modifiers::empty();
    modifiers.set(keyboard::Modifiers::SHIFT, state.shift);
    modifiers.set(keyboard::Modifiers::CTRL, state.control);
    modifiers
}

pub fn reset_modifiers(state: &mut Modifiers) {
    *state = Modifiers::default();
}

pub fn keyboard_event(code: u16, down: bool, state: &Modifiers) -> Option<Event> {
    let named = match code {
        1 => Some(Named::Escape),
        14 => Some(Named::Backspace),
        15 => Some(Named::Tab),
        28 => Some(Named::Enter),
        102 => Some(Named::Home),
        103 => Some(Named::ArrowUp),
        105 => Some(Named::ArrowLeft),
        106 => Some(Named::ArrowRight),
        107 => Some(Named::End),
        108 => Some(Named::ArrowDown),
        111 => Some(Named::Delete),
        _ => None,
    };
    let (key, modified_key, text) = if let Some(named) = named {
        (Key::Named(named), Key::Named(named), None)
    } else {
        let text: iced_core::SmolStr = key_text(code, state.shift)?.into();
        (
            Key::Character(key_text(code, false)?.into()),
            Key::Character(text.clone()),
            Some(text),
        )
    };
    let physical_key = Physical::Unidentified(NativeCode::Unidentified);
    let location = Location::Standard;
    let modifiers = modifiers(state);
    Some(Event::Keyboard(if down {
        keyboard::Event::KeyPressed {
            key,
            modified_key,
            physical_key,
            location,
            modifiers,
            text,
            repeat: false,
        }
    } else {
        keyboard::Event::KeyReleased {
            key,
            modified_key,
            physical_key,
            location,
            modifiers,
        }
    }))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::needless_pass_by_value,
    reason = "Wayland dispatch owns the event, and display coordinates fit in f32"
)]
pub fn pointer_event(event: wl_pointer::Event, position: &mut Point) -> Option<Event> {
    Some(Event::Mouse(match event {
        wl_pointer::Event::Enter {
            surface_x,
            surface_y,
            ..
        }
        | wl_pointer::Event::Motion {
            surface_x,
            surface_y,
            ..
        } => {
            *position = Point::new(surface_x as f32, surface_y as f32);
            mouse::Event::CursorMoved {
                position: *position,
            }
        }
        wl_pointer::Event::Leave { .. } => mouse::Event::CursorLeft,
        wl_pointer::Event::Button {
            button: 0x110,
            state: WEnum::Value(wl_pointer::ButtonState::Pressed),
            ..
        } => mouse::Event::ButtonPressed(mouse::Button::Left),
        wl_pointer::Event::Button {
            button: 0x110,
            state: WEnum::Value(wl_pointer::ButtonState::Released),
            ..
        } => mouse::Event::ButtonReleased(mouse::Button::Left),
        wl_pointer::Event::Axis {
            axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
            value,
            ..
        } => mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Pixels {
                x: 0.0,
                y: -value as f32,
            },
        },
        _ => return None,
    }))
}

pub fn keyboard_message(mode: Mode, event: &Event) -> Option<Message> {
    if mode != Mode::Launcher {
        return None;
    }
    let Event::Keyboard(keyboard::Event::KeyPressed { key, .. }) = event else {
        return None;
    };
    Some(match key.as_ref() {
        Key::Named(Named::ArrowUp) => Message::Navigate(Direction::Up),
        Key::Named(Named::ArrowDown) => Message::Navigate(Direction::Down),
        Key::Named(Named::ArrowLeft) => Message::Navigate(Direction::Left),
        Key::Named(Named::ArrowRight) => Message::Navigate(Direction::Right),
        Key::Named(Named::Enter) | Key::Character(" ") => Message::Activate,
        _ => return None,
    })
}

pub fn keyboard_message_for_state(state: &State, event: &Event) -> Option<Message> {
    let Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) = event else {
        return None;
    };
    if matches!(key.as_ref(), Key::Named(Named::Tab)) {
        return Some(if modifiers.shift() {
            Message::FocusPrev
        } else {
            Message::FocusNext
        });
    }
    if state.mode == Mode::Launcher {
        if state.focus_target == FocusControl::LauncherGrid
            && let Some(msg) = keyboard_message(state.mode, event)
        {
            return Some(msg);
        }
        if matches!(key.as_ref(), Key::Named(Named::Enter) | Key::Character(" ")) {
            return Some(Message::ActivateFocused);
        }
        return None;
    }
    if state.focus_target == FocusControl::HomeButton
        && matches!(key.as_ref(), Key::Named(Named::Enter) | Key::Character(" "))
    {
        return Some(Message::ActivateFocused);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows_and_enter_map_to_named_keys() {
        for (code, named) in [
            (103, Named::ArrowUp),
            (108, Named::ArrowDown),
            (105, Named::ArrowLeft),
            (106, Named::ArrowRight),
            (28, Named::Enter),
            (14, Named::Backspace),
            (1, Named::Escape),
            (15, Named::Tab),
            (102, Named::Home),
            (107, Named::End),
            (111, Named::Delete),
        ] {
            let modifiers = Modifiers::default();
            assert!(
                matches!(keyboard_event(code, true, &modifiers), Some(Event::Keyboard(keyboard::Event::KeyPressed { key: Key::Named(actual), text: None, .. })) if actual == named)
            );
            assert!(
                matches!(keyboard_event(code, false, &modifiers), Some(Event::Keyboard(keyboard::Event::KeyReleased { key: Key::Named(actual), .. })) if actual == named)
            );
            assert_eq!(key_text(code, false), None);
        }
    }

    #[test]
    fn shift_produces_uppercase_text_and_modifier() {
        let mut state = Modifiers::default();
        state.update(42, true);
        state.update(29, true);
        assert!(
            matches!(keyboard_event(30, true, &state), Some(Event::Keyboard(keyboard::Event::KeyPressed { text: Some(text), modifiers, .. }))
            if text == "A" && modifiers.shift() && modifiers.control())
        );
    }

    #[test]
    fn pointer_motion_button_and_scroll() {
        let mut p = Point::ORIGIN;
        assert_eq!(
            pointer_event(
                wl_pointer::Event::Motion {
                    time: 0,
                    surface_x: 8.0,
                    surface_y: 9.0
                },
                &mut p
            ),
            Some(Event::Mouse(mouse::Event::CursorMoved {
                position: Point::new(8.0, 9.0)
            }))
        );
        assert_eq!(p, Point::new(8.0, 9.0));
        for (state, expected) in [
            (
                wl_pointer::ButtonState::Pressed,
                mouse::Event::ButtonPressed(mouse::Button::Left),
            ),
            (
                wl_pointer::ButtonState::Released,
                mouse::Event::ButtonReleased(mouse::Button::Left),
            ),
        ] {
            assert_eq!(
                pointer_event(
                    wl_pointer::Event::Button {
                        serial: 0,
                        time: 0,
                        button: 0x110,
                        state: WEnum::Value(state)
                    },
                    &mut p
                ),
                Some(Event::Mouse(expected))
            );
        }
        assert_eq!(
            pointer_event(
                wl_pointer::Event::Axis {
                    time: 0,
                    axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
                    value: 10.0
                },
                &mut p
            ),
            Some(Event::Mouse(mouse::Event::WheelScrolled {
                delta: mouse::ScrollDelta::Pixels { x: 0.0, y: -10.0 }
            }))
        );
    }

    #[test]
    fn keyboard_message_only_navigates_in_launcher() {
        for mode in [
            Mode::Console,
            Mode::Monitor,
            Mode::Notes,
            Mode::Clock,
            Mode::Files,
            Mode::About,
        ] {
            for code in [103, 108, 105, 106, 28, 57] {
                assert!(
                    keyboard_message(
                        mode,
                        &keyboard_event(code, true, &Modifiers::default()).unwrap()
                    )
                    .is_none()
                );
            }
        }
        let modifiers = Modifiers::default();
        assert!(matches!(
            keyboard_message(
                Mode::Launcher,
                &keyboard_event(108, true, &modifiers).unwrap()
            ),
            Some(Message::Navigate(Direction::Down))
        ));
        for code in [28, 57] {
            assert!(matches!(
                keyboard_message(
                    Mode::Launcher,
                    &keyboard_event(code, true, &modifiers).unwrap()
                ),
                Some(Message::Activate)
            ));
            assert!(
                keyboard_message(
                    Mode::Launcher,
                    &keyboard_event(code, false, &modifiers).unwrap()
                )
                .is_none()
            );
        }
    }
    #[test]
    fn key_table_is_complete() {
        for code in (2..=13).chain(16..=27).chain(30..=41).chain(44..=53) {
            let normal = key_text(code, false).unwrap();
            let shifted = key_text(code, true).unwrap();
            assert_eq!(normal.chars().count(), 1);
            assert_eq!(shifted.chars().count(), 1);
            assert!(normal.chars().all(|c| !c.is_control()));
            assert!(shifted.chars().all(|c| !c.is_control()));
            if normal.chars().all(|c| c.is_ascii_alphabetic()) {
                assert_ne!(normal, shifted);
            }
        }
    }
    #[test]
    fn key_text_never_panics_for_any_code() {
        for code in 0..=u16::MAX {
            for shift in [false, true] {
                if let Some(text) = key_text(code, shift) {
                    assert!(!text.contains('\0'));
                }
            }
        }
    }
    #[test]
    fn us_keyboard_maps_letters_symbols_and_ignores_unknown_keys() {
        assert_eq!(key_text(30, false).as_deref(), Some("a"));
        assert_eq!(key_text(30, true).as_deref(), Some("A"));
        assert_eq!(key_text(2, true).as_deref(), Some("!"));
        assert_eq!(key_text(57, false).as_deref(), Some(" "));
        assert_eq!(key_text(0, false), None);
    }
    #[test]
    fn keyboard_leave_resets_modifiers() {
        let mut state = Modifiers::default();
        for code in [29, 42, 54, 97] {
            state.update(code, true);
        }
        reset_modifiers(&mut state);
        assert_eq!(modifiers(&state), keyboard::Modifiers::empty());
        state.update(42, true);
        state.update(42, false);
        assert_eq!(modifiers(&state), keyboard::Modifiers::empty());
    }

    #[test]
    fn focused_text_input_captures_arrows() {
        use crate::{
            render::Surface,
            ui::{State, view},
        };
        use iced_core::{Size, clipboard, event::Status, widget::operation::focusable};
        use iced_runtime::{UserInterface, user_interface::Cache};

        let mut surface = Surface::new();
        let state = State::new(Mode::Files);
        let mut ui = UserInterface::build(
            view::view(&state),
            Size::new(1024.0, 768.0),
            Cache::default(),
            surface.renderer(),
        );
        ui.operate(
            surface.renderer(),
            &mut focusable::focus(view::FILES_PATH.into()),
        );
        let mut messages = Vec::new();
        let events = [103, 108, 105, 106]
            .map(|code| keyboard_event(code, true, &Modifiers::default()).unwrap());
        let (_, statuses) = ui.update(
            &events,
            mouse::Cursor::Unavailable,
            surface.renderer(),
            &mut clipboard::Null,
            &mut messages,
        );
        assert_eq!(statuses, vec![Status::Captured; 4]);
        assert_eq!(messages.len(), 0);
        for event in &events {
            assert!(keyboard_message(Mode::Files, event).is_none());
        }
    }
}
