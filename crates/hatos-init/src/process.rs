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
pub fn signal_group(pid: u32, force: bool) -> io::Result<()> {
    signal_group_with(pid, force, kill_group)
}
fn signal_group_with(
    pid: u32,
    force: bool,
    kill: impl FnOnce(i32, bool) -> io::Result<()>,
) -> io::Result<()> {
    let group = i32::try_from(pid).map_err(io::Error::other)?;
    if group <= 1 {
        return Err(io::Error::other("refusing to signal init process group"));
    }
    match kill(group, force) {
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) => Ok(()),
        result => result,
    }
}
#[expect(unsafe_code, reason = "Signal a dedicated service process group")]
fn kill_group(group: i32, force: bool) -> io::Result<()> {
    // SAFETY: negative group identifies only the dedicated service group created at spawn.
    if unsafe { libc::kill(-group, if force { libc::SIGKILL } else { libc::SIGTERM }) } == 0 {
        return Ok(());
    }
    Err(io::Error::last_os_error())
}

#[cfg(test)]
mod tests {
    use super::*;
    mod positive {
        use super::*;
        #[test]
        fn signal_group_of_a_dead_group_is_ok() {
            assert!(
                signal_group_with(42, false, |group, force| {
                    assert_eq!(group, 42);
                    assert!(!force);
                    Err(io::Error::from_raw_os_error(libc::ESRCH))
                })
                .is_ok()
            );
        }
        #[test]
        fn reap_returns_none_when_there_are_no_children() {
            assert!(reap().unwrap().is_none());
        }
    }
    mod negative {
        use super::*;
        #[test]
        fn signal_group_refuses_pid_0_1_and_values_above_i32_max() {
            for pid in [0, 1, 2_147_483_648, u32::MAX] {
                let called = std::cell::Cell::new(false);
                let result = signal_group_with(pid, false, |_, _| {
                    called.set(true);
                    Ok(())
                });
                assert!(result.is_err());
                assert!(!called.get());
            }
        }
    }
}
