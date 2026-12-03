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
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
}

impl Modifiers {
    pub fn update(&mut self, code: u16, down: bool) -> bool {
        match code {
            42 | 54 => self.shift = down,
            29 | 97 => self.control = down,
            _ => return false,
        }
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
