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

#[cfg(test)]
mod tests {
    mod positive {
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
