//! Linux process boundary used by the system manager.
use std::{io, os::unix::process::ExitStatusExt, process::ExitStatus};
#[expect(
    unsafe_code,
    reason = "PID 1 reaps adopted children and signals service process groups"
)]
pub fn reap() -> io::Result<Option<(u32, ExitStatus)>> {
    let mut status = 0;
    // SAFETY: status points to writable storage; WNOHANG makes this nonblocking.
    let pid = unsafe { libc::waitpid(-1, &raw mut status, libc::WNOHANG) };
    if pid > 0 {
        return Ok(Some((
            u32::try_from(pid).map_err(io::Error::other)?,
            ExitStatus::from_raw(status),
        )));
    }
    if pid == 0 {
        return Ok(None);
    }
    let error = io::Error::last_os_error();
    if matches!(error.raw_os_error(), Some(libc::ECHILD | libc::EINTR)) {
        Ok(None)
    } else {
        Err(error)
    }
}
#[expect(unsafe_code, reason = "Signal a dedicated service process group")]
pub fn signal_group(pid: u32, force: bool) -> io::Result<()> {
    let group = i32::try_from(pid).map_err(io::Error::other)?;
    if group <= 1 {
        return Err(io::Error::other("refusing to signal init process group"));
    }
    // SAFETY: negative group identifies only the dedicated service group created at spawn.
    if unsafe { libc::kill(-group, if force { libc::SIGKILL } else { libc::SIGTERM }) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(error)
    }
}

#[expect(unsafe_code, reason = "Seed a QEMU guest without a real-time clock")]
pub fn seed_clock(seconds: i64) -> io::Result<()> {
    if seconds < 1_577_836_800 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Unix time",
        ));
    }
    let time = libc::timespec {
        tv_sec: seconds,
        tv_nsec: 0,
    };
    // SAFETY: time points to an initialized timespec for the realtime clock.
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &raw const time) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[expect(unsafe_code, reason = "PID 1 invokes the kernel poweroff operation")]
pub fn poweroff() -> io::Result<()> {
    // SAFETY: sync takes no arguments; reboot takes a valid Linux command.
    unsafe {
        libc::sync();
        libc::reboot(libc::RB_POWER_OFF);
    }
    Err(io::Error::last_os_error())
}

#[expect(unsafe_code, reason = "PID 1 invokes the kernel reboot operation")]
pub fn reboot() -> io::Result<()> {
    // SAFETY: sync takes no arguments; reboot takes a valid Linux command.
    unsafe {
        libc::sync();
        libc::reboot(libc::RB_AUTOBOOT);
    }
    Err(io::Error::last_os_error())
}
