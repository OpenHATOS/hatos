//! Linux process boundary used by the system manager.
use std::{io, os::unix::process::ExitStatusExt, process::ExitStatus};
enum Reap {
    Child(u32, ExitStatus),
    Pending,
    Empty,
}

#[expect(
    unsafe_code,
    reason = "PID 1 reaps adopted children with a nonblocking waitpid"
)]
fn reap_one() -> io::Result<Reap> {
    let mut status = 0;
    // SAFETY: status points to writable storage; WNOHANG makes this nonblocking.
    let pid = unsafe { libc::waitpid(-1, &raw mut status, libc::WNOHANG) };
    if pid > 0 {
        return Ok(Reap::Child(
            u32::try_from(pid).map_err(io::Error::other)?,
            ExitStatus::from_raw(status),
        ));
    }
    if pid == 0 {
        return Ok(Reap::Pending);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ECHILD) => Ok(Reap::Empty),
        Some(libc::EINTR) => Ok(Reap::Pending),
        _ => Err(error),
    }
}

pub fn reap() -> io::Result<Option<(u32, ExitStatus)>> {
    match reap_one()? {
        Reap::Child(pid, status) => Ok(Some((pid, status))),
        Reap::Pending | Reap::Empty => Ok(None),
    }
}

pub fn reap_until(timeout: std::time::Duration) -> io::Result<bool> {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + timeout;
    loop {
        let outcome = reap_one()?;
        if matches!(outcome, Reap::Empty) {
            return Ok(true);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(false);
        }
        if matches!(outcome, Reap::Pending) {
            std::thread::sleep(remaining.min(Duration::from_millis(20)));
        }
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

#[expect(unsafe_code, reason = "Seed a QEMU guest without a real-time clock")]
pub fn seed_clock(seconds: i64) -> io::Result<()> {
    // SAFETY: time points to an initialized timespec for the realtime clock.
    unsafe {
        seed_clock_with(seconds, |time| {
            if libc::clock_settime(libc::CLOCK_REALTIME, &raw const *time) == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        })
    }
}

fn seed_clock_with(
    seconds: i64,
    set: impl FnOnce(&libc::timespec) -> io::Result<()>,
) -> io::Result<()> {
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
    set(&time)
}

#[expect(unsafe_code, reason = "PID 1 invokes the kernel poweroff operation")]
pub fn poweroff() -> io::Result<()> {
    // SAFETY: sync takes no arguments; reboot takes a valid Linux command.
    unsafe {
        poweroff_with(
            || libc::sync(),
            || {
                libc::reboot(libc::RB_POWER_OFF);
                io::Error::last_os_error()
            },
        )
    }
}

#[expect(unsafe_code, reason = "PID 1 invokes the kernel reboot operation")]
pub fn reboot() -> io::Result<()> {
    // SAFETY: sync takes no arguments; reboot takes a valid Linux command.
    unsafe {
        poweroff_with(
            || libc::sync(),
            || {
                libc::reboot(libc::RB_AUTOBOOT);
                io::Error::last_os_error()
            },
        )
    }
}

fn poweroff_with(sync: impl FnOnce(), reboot: impl FnOnce() -> io::Error) -> io::Result<()> {
    sync();
    Err(reboot())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_reap_distinguishes_pending_children_and_an_empty_table() {
        use std::{process::Command, time::Duration};

        let mut child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let pending = reap_until(Duration::ZERO);
        child.kill().unwrap();
        let empty = reap_until(Duration::from_secs(2));
        let extra_wait = child.wait();
        assert!(!pending.unwrap());
        assert!(empty.unwrap());
        assert_eq!(extra_wait.unwrap_err().raw_os_error(), Some(libc::ECHILD));
    }

    mod positive {
        use super::*;
        #[test]
        fn seed_clock_sets_whole_seconds() {
            let called = std::cell::Cell::new(0);
            assert!(
                seed_clock_with(1_577_836_800, |time| {
                    called.set(called.get() + 1);
                    assert_eq!(time.tv_sec, 1_577_836_800);
                    assert_eq!(time.tv_nsec, 0);
                    Ok(())
                })
                .is_ok()
            );
            assert_eq!(called.get(), 1);
        }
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
        fn seed_clock_refuses_times_before_2020() {
            for seconds in [1_577_836_799, -1, 0, i64::MIN] {
                let called = std::cell::Cell::new(false);
                let error = seed_clock_with(seconds, |_| {
                    called.set(true);
                    Ok(())
                })
                .unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
                assert_eq!(error.to_string(), "invalid Unix time");
                assert!(!called.get());
            }
        }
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
    mod robustness {
        use super::*;

        #[test]
        fn poweroff_syncs_before_reboot_and_returns_the_reboot_error() {
            let calls = std::cell::RefCell::new(Vec::new());
            let error = poweroff_with(
                || calls.borrow_mut().push("sync"),
                || {
                    calls.borrow_mut().push("reboot");
                    io::Error::from_raw_os_error(libc::EPERM)
                },
            )
            .unwrap_err();
            assert_eq!(*calls.borrow(), ["sync", "reboot"]);
            assert_eq!(error.raw_os_error(), Some(libc::EPERM));
        }
        #[test]
        fn a_failing_clock_syscall_is_returned() {
            let error = seed_clock_with(1_577_836_800, |_| {
                Err(io::Error::from_raw_os_error(libc::EPERM))
            })
            .unwrap_err();
            assert_eq!(error.raw_os_error(), Some(libc::EPERM));
        }
    }
}
