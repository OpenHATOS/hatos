//! Linux-only boundary for the installer initramfs.
use anyhow::{Context, Result, ensure};
use std::{ffi::CStr, fs, io};

pub const VARIABLES: &str = "/sys/firmware/efi/efivars";

#[expect(unsafe_code, reason = "Linux VT graphics mode ioctl")]
pub fn graphics_mode(terminal: &fs::File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: KDSETMODE takes an integer, KD_GRAPHICS. Keyboard translation
    // stays enabled because the installer reads input from this same VT.
    if unsafe { libc::ioctl(terminal.as_raw_fd(), 0x4b3a, 1_i32) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub fn mount_virtual_filesystems() -> Result<()> {
    ensure!(
        std::process::id() == 1,
        "only the live installer may run as PID 1"
    );
    for (kind, path) in [
        (c"devtmpfs", c"/dev"),
        (c"proc", c"/proc"),
        (c"sysfs", c"/sys"),
        (c"efivarfs", c"/sys/firmware/efi/efivars"),
    ] {
        fs::create_dir_all(path.to_str()?)?;
        mount(kind, path).with_context(|| format!("mounting {kind:?}"))?;
    }
    Ok(())
}

#[expect(
    unsafe_code,
    reason = "mount kernel filesystems for the installer initramfs"
)]
fn mount(kind: &CStr, path: &CStr) -> io::Result<()> {
    // SAFETY: The C strings remain valid for the call; no mount data is passed.
    if unsafe {
        libc::mount(
            kind.as_ptr(),
            path.as_ptr(),
            kind.as_ptr(),
            0,
            std::ptr::null(),
        )
    } == 0
    {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[expect(unsafe_code, reason = "Linux PID 1 shutdown")]
pub fn power_off() -> io::Error {
    // SAFETY: Neither syscall takes pointers. Disk and firmware writes are complete.
    unsafe {
        libc::sync();
        libc::reboot(libc::RB_POWER_OFF);
    }
    io::Error::last_os_error()
}
