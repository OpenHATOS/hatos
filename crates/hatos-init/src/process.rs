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

// A snapshot of descendants is best effort: /proc ancestry can change between
// enumeration and signalling. Start times prevent signalling a reused PID.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Descendant {
    pid: u32,
    parent: u32,
    start: u64,
}

fn parse_stat(text: &str) -> Option<Descendant> {
    let (pid, tail) = text.split_once(' ')?;
    let tail = tail.rsplit_once(')')?.1;
    let fields: Vec<_> = tail.split_whitespace().collect();
    Some(Descendant {
        pid: pid.parse().ok()?,
        parent: fields.get(1)?.parse().ok()?,
        start: fields.get(19)?.parse().ok()?,
    })
}

fn descendants(root: u32, table: &[Descendant]) -> Vec<Descendant> {
    let mut found = Vec::new();
    let mut parents = vec![root];
    while let Some(parent) = parents.pop() {
        for entry in table
            .iter()
            .filter(|entry| entry.parent == parent && entry.pid != root)
        {
            if !found.iter().any(|old: &Descendant| old.pid == entry.pid) {
                found.push(*entry);
                parents.push(entry.pid);
            }
        }
    }
    found
}

pub fn service_descendants(root: u32) -> io::Result<Vec<Descendant>> {
    let mut table = Vec::new();
    for entry in std::fs::read_dir("/proc")?.flatten() {
        if entry.file_name().to_string_lossy().parse::<u32>().is_ok()
            && let Ok(stat) = std::fs::read_to_string(entry.path().join("stat"))
            && let Some(process) = parse_stat(&stat)
        {
            table.push(process);
        }
    }
    Ok(descendants(root, &table))
}

#[expect(unsafe_code, reason = "Signal identified service descendants")]
pub fn signal_descendants(processes: &[Descendant], force: bool) {
    for process in processes {
        let Ok(pid) = i32::try_from(process.pid) else {
            continue;
        };
        if pid <= 1 {
            continue;
        }
        // SAFETY: pidfd_open takes a positive PID and zero flags.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
        let Ok(fd) = libc::c_int::try_from(fd) else {
            continue;
        };
        if fd < 0 {
            continue;
        }
        let path = format!("/proc/{}/stat", process.pid);
        let matches = std::fs::read_to_string(path)
            .ok()
            .and_then(|s| parse_stat(&s))
            .is_some_and(|current| current.start == process.start);
        if matches {
            // SAFETY: fd is the owned pidfd returned above, signal is valid,
            // and null siginfo with zero flags selects ordinary delivery.
            unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    fd,
                    if force { libc::SIGKILL } else { libc::SIGTERM },
                    std::ptr::null::<libc::siginfo_t>(),
                    0u32,
                );
            }
        }
        // SAFETY: fd was returned by pidfd_open and is closed once.
        unsafe {
            libc::close(fd);
        }
    }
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
    fn descendants_follow_ancestry_and_parse_command_spaces() {
        let parse = |s| parse_stat(s).unwrap();
        let row =
            |pid, ppid| format!("{pid} (a ) name) S {ppid} 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 99");
        let table = [
            parse(&row(2, 1)),
            parse(&row(8, 2)),
            parse(&row(9, 8)),
            parse(&row(10, 1)),
        ];
        assert_eq!(
            descendants(2, &table)
                .iter()
                .map(|p| p.pid)
                .collect::<Vec<_>>(),
            vec![8, 9]
        );
        assert_eq!(table[0].start, 99);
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
