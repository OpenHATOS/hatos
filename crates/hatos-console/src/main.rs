//! Restore the virtual terminal before replacing this session entry point with the shell.
use std::{
    fs::OpenOptions,
    io,
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::Command,
};

// Translated keyboard input from Linux's <linux/kd.h>.
const K_XLATE: libc::c_int = 0x01;

#[expect(unsafe_code, reason = "Linux virtual-terminal mode ioctl boundary")]
fn text_mode() -> io::Result<()> {
    let tty = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty1")?;
    // SAFETY: tty owns a valid VT descriptor; KDSETMODE takes KD_TEXT as an integer.
    if unsafe { libc::ioctl(tty.as_raw_fd(), 0x4b3a, 0_i32) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: KDSKBMODE takes K_XLATE as an integer; this restores console keyboard handling.
    if unsafe { libc::ioctl(tty.as_raw_fd(), 0x4b45, K_XLATE) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
fn main() -> std::process::ExitCode {
    if let Err(error) = text_mode() {
        eprintln!("text console: {error}");
        return std::process::ExitCode::FAILURE;
    }
    let error = Command::new("/bin/hatos-shell").exec();
    eprintln!("text shell: {error}");
    std::process::ExitCode::FAILURE
}
