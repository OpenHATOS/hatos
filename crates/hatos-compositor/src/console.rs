//! QEMU framebuffer and US keyboard adapter; replaceable by a Wayland backend.
use std::{fs::OpenOptions, io, os::fd::AsRawFd};
#[expect(unsafe_code, reason = "Linux virtual console graphics-mode ioctl")]
pub fn graphics_mode() -> io::Result<()> {
    unsafe extern "C" {
        fn ioctl(fd: i32, request: usize, ...) -> i32;
    }
    let tty = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty1")?;
    let fd = tty.as_raw_fd();
    // SAFETY: KDSETMODE and KDSKBMODE accept integer arguments; fd refers to the opened guest tty1.
    if unsafe { ioctl(fd, 0x4b3a, 1i32) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: K_OFF disables the text console keyboard; evdev still receives events.
    if unsafe { ioctl(fd, 0x4b45, 4i32) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
