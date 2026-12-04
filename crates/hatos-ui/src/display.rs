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
    crate::input::key_text(code, shift)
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
    }
}
