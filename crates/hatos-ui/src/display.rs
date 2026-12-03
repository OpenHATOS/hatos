//! QEMU framebuffer and US keyboard adapter; replaceable by a Wayland backend.
use std::io;
#[expect(unsafe_code, reason = "Linux virtual console graphics-mode ioctl")]
pub fn graphics_mode() -> io::Result<()> {
    unsafe extern "C" {
        fn ioctl(fd: i32, request: usize, ...) -> i32;
    }
    // SAFETY: KDSETMODE and KDSKBMODE accept integer arguments; fd 0 is the guest console.
    if unsafe { ioctl(0, 0x4b3a, 1i32) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: K_OFF disables the text console keyboard; evdev still receives events.
    if unsafe { ioctl(0, 0x4b45, 4i32) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Each physical modifier and its public aggregate have independent state"
)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    left_shift: bool,
    right_shift: bool,
    left_control: bool,
    right_control: bool,
}

impl Modifiers {
    pub fn update(&mut self, code: u16, down: bool) -> bool {
        match code {
            42 => self.left_shift = down,
            54 => self.right_shift = down,
            29 => self.left_control = down,
            97 => self.right_control = down,
            _ => return false,
        }
        self.shift = self.left_shift || self.right_shift;
        self.control = self.left_control || self.right_control;
        true
    }
}

pub fn key_text(code: u16, shift: bool) -> Option<String> {
    use slint::platform::Key;
    let special = match code {
        14 => Some(Key::Backspace),
        28 => Some(Key::Return),
        15 => Some(Key::Tab),
        103 => Some(Key::UpArrow),
        108 => Some(Key::DownArrow),
        105 => Some(Key::LeftArrow),
        106 => Some(Key::RightArrow),
        _ => None,
    };
    if let Some(key) = special {
        return Some(char::from(key).to_string());
    }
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

#[cfg(test)]
mod tests {
    use super::key_text;
    mod positive {
        use super::key_text;
        #[test]
        fn special_keys_map_to_slint_key_characters() {
            assert_eq!(key_text(14, false).as_deref(), Some("\u{8}"));
            assert_eq!(key_text(15, false).as_deref(), Some("\t"));
            assert_eq!(key_text(28, false).as_deref(), Some("\n"));
            assert_eq!(key_text(103, false).as_deref(), Some("\u{f700}"));
            assert_eq!(key_text(108, false).as_deref(), Some("\u{f701}"));
            assert_eq!(key_text(105, false).as_deref(), Some("\u{f702}"));
            assert_eq!(key_text(106, false).as_deref(), Some("\u{f703}"));
            assert_eq!(key_text(43, false).as_deref(), Some("\\"));
            assert_eq!(key_text(43, true).as_deref(), Some("|"));
        }
        #[test]
        fn modifier_updates_report_consumption() {
            for code in [42, 54] {
                let mut modifiers = super::super::Modifiers::default();
                assert!(modifiers.update(code, true));
                assert!(modifiers.shift);
                assert!(!modifiers.control);
            }
            for code in [29, 97] {
                let mut modifiers = super::super::Modifiers::default();
                assert!(modifiers.update(code, true));
                assert!(modifiers.control);
                assert!(!modifiers.shift);
            }
            let mut modifiers = super::super::Modifiers::default();
            assert!(modifiers.update(42, true));
            assert!(modifiers.update(29, true));
            assert!(!modifiers.update(30, true));
            assert!(modifiers.shift && modifiers.control);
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
    }
    mod robustness {
        use super::key_text;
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
    }
}
