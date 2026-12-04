mod control;
mod forward;
mod journal;
mod process;
mod services;
#[expect(
    unsafe_code,
    reason = "Small Linux libc boundary for PID 1 boot operations"
)]
mod platform {
    use std::{
        ffi::{c_char, c_int, c_ulong, c_void},
        io,
    };
    unsafe extern "C" {
        fn mount(
            source: *const c_char,
            target: *const c_char,
            kind: *const c_char,
            flags: c_ulong,
            data: *const c_void,
        ) -> c_int;
    }
    pub fn mount_virtual_filesystems() -> io::Result<()> {
        for (kind, target) in [
            (c"proc", c"/proc"),
            (c"sysfs", c"/sys"),
            (c"devtmpfs", c"/dev"),
        ] {
            // SAFETY: All strings are static, NUL-terminated; flags and data are empty.
            if unsafe {
                mount(
                    kind.as_ptr(),
                    target.as_ptr(),
                    kind.as_ptr(),
                    0,
                    std::ptr::null(),
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        // Bound the RAM-backed runtime filesystem so usage has a meaningful capacity.
        // SAFETY: All arguments are static C strings; mount reads the size option.
        if unsafe {
            mount(
                c"tmpfs".as_ptr(),
                c"/run".as_ptr(),
                c"tmpfs".as_ptr(),
                0,
                c"size=64m,mode=0755".as_ptr().cast(),
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        std::fs::create_dir_all("/dev/pts")?;
        // SAFETY: The devpts source, mount path, filesystem type, and option are static C strings.
        if unsafe {
            mount(
                c"devpts".as_ptr(),
                c"/dev/pts".as_ptr(),
                c"devpts".as_ptr(),
                0,
                c"mode=0620,ptmxmode=0666".as_ptr().cast(),
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

fn boot_option<'a>(cmdline: &'a str, option: &str) -> Option<&'a str> {
    cmdline
        .split_whitespace()
        .find_map(|argument| argument.strip_prefix(option))
}

fn boot_target(cmdline: &str) -> &str {
    boot_option(cmdline, "hatos.target=").unwrap_or_else(|| {
        if cmdline.split_whitespace().any(|arg| arg == "hatos.gui=1") {
            "graphical.target"
        } else {
            "console.target"
        }
    })
}
fn seed_clock_from(
    cmdline: &str,
    seed: impl FnOnce(i64) -> std::io::Result<()>,
) -> Option<std::io::Error> {
    boot_option(cmdline, "hatos.clock_unix=").and_then(|epoch| {
        epoch
            .parse::<i64>()
            .map_err(std::io::Error::other)
            .and_then(seed)
            .err()
    })
}

fn start_forwarding(
    cmdline: &str,
    manager: &services::Manager,
    start: impl FnOnce(
        std::net::SocketAddr,
        std::sync::Arc<std::sync::Mutex<journal::Journal>>,
    ) -> std::io::Result<std::sync::Arc<std::sync::atomic::AtomicU64>>,
) -> Option<std::sync::Arc<std::sync::atomic::AtomicU64>> {
    boot_option(cmdline, "hatos.journal_forward=").and_then(|address| {
        let result = address
            .parse()
            .map_err(std::io::Error::other)
            .and_then(|endpoint| start(endpoint, std::sync::Arc::clone(&manager.journal)));
        match result {
            Ok(progress) => Some(progress),
            Err(error) => {
                let message = format!("Syslog forwarding disabled: {error}");
                manager.system_event(&message);
                eprintln!("HATOS {message}");
                None
            }
        }
    })
}

fn finish_shutdown(
    manager: &services::Manager,
    progress: Option<&std::sync::atomic::AtomicU64>,
    wait: impl FnOnce(&std::sync::atomic::AtomicU64, u64),
    poweroff: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    let sequence = manager.system_event(if manager.reboot_requested() {
        "System reboot complete"
    } else {
        "System shutdown complete"
    });
    if let Some(progress) = progress {
        wait(progress, sequence);
    }
    eprintln!("HATOS system shutdown complete");
    poweroff()
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    platform::mount_virtual_filesystems()?;
    let directory = std::path::Path::new(hatos_service::RUNTIME);
    let socket = control::bind(directory)?;
    let definitions = hatos_service::load(std::path::Path::new("/etc/hatos/units"))?;
    let cmdline = std::fs::read_to_string("/proc/cmdline")?;
    if let Some(error) = seed_clock_from(&cmdline, process::seed_clock) {
        eprintln!("HATOS clock: {error}");
    }
    let target = boot_target(&cmdline);
    let mut manager = services::Manager::new(definitions, directory);
    manager.activate(target, true)?;
    manager.system_event(&format!("System boot started (target={target})"));
    let forwarding = start_forwarding(&cmdline, &manager, forward::start);
    eprintln!("HATOS system manager PID 1 target={target}");
    loop {
        while let Some((pid, status)) = process::reap()? {
            manager.exited(pid, status);
        }
        control::poll(&socket, &mut manager);
        manager.tick();
        if manager.shutdown_complete() {
            let action = if manager.reboot_requested() {
                process::reboot
            } else {
                process::poweroff
            };
            return finish_shutdown(&manager, forwarding.as_deref(), forward::flush, action)
                .map_err(Into::into);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
fn main() {
    if let Err(error) = run() {
        eprintln!("HATOS PID 1 fatal boot error: {error}; refusing partial startup");
        // PID 1 must never exit, including when configuration or mounts are invalid.
        loop {
            std::thread::park();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_targets_override_legacy_gui_flag() {
        assert_eq!(
            boot_target("hatos.gui=1 hatos.target=multi-user.target"),
            "multi-user.target"
        );
        assert_eq!(boot_target("hatos.gui=1"), "graphical.target");
        assert_eq!(boot_target("hatos.gui=10"), "console.target");
    }
    fn manager(dir: &std::path::Path) -> services::Manager {
        services::Manager::new(std::collections::BTreeMap::new(), dir)
    }
    fn last_message(manager: &services::Manager) -> String {
        manager
            .journal
            .lock()
            .unwrap()
            .page(0, None, 100)
            .entries
            .last()
            .unwrap()
            .message
            .clone()
    }
    mod positive {
        use super::*;
        #[test]
        fn clock_option_seeds_the_parsed_value() {
            let value = std::cell::Cell::new(None);
            assert!(
                seed_clock_from("quiet hatos.clock_unix=1764720000", |v| {
                    value.set(Some(v));
                    Ok(())
                })
                .is_none()
            );
            assert_eq!(value.get(), Some(1_764_720_000));
        }
        #[test]
        fn a_leading_plus_is_accepted_by_i64_parsing() {
            let value = std::cell::Cell::new(None);
            assert!(
                seed_clock_from("hatos.clock_unix=+1577836800", |v| {
                    value.set(Some(v));
                    Ok(())
                })
                .is_none()
            );
            assert_eq!(value.get(), Some(1_577_836_800));
        }
        #[test]
        fn forwarding_starts_with_the_parsed_endpoint() {
            let dir = tempfile::tempdir().unwrap();
            let manager = manager(dir.path());
            let called = std::cell::Cell::new(false);
            let result = start_forwarding(
                "hatos.journal_forward=10.0.2.2:6514",
                &manager,
                |address, journal| {
                    called.set(true);
                    assert_eq!(address, "10.0.2.2:6514".parse().unwrap());
                    assert!(std::sync::Arc::ptr_eq(&journal, &manager.journal));
                    Ok(std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)))
                },
            );
            assert!(called.get());
            assert!(result.is_some());
        }
        #[test]
        fn shutdown_records_completion_waits_for_it_then_powers_off() {
            let dir = tempfile::tempdir().unwrap();
            let manager = manager(dir.path());
            let progress = std::sync::atomic::AtomicU64::new(0);
            let calls = std::cell::RefCell::new(Vec::new());
            finish_shutdown(
                &manager,
                Some(&progress),
                |received, sequence| {
                    assert!(std::ptr::eq(received, std::ptr::from_ref(&progress)));
                    let journal = manager.journal.lock().unwrap();
                    let page = journal.page(0, None, 100);
                    let entry = page.entries.last().unwrap();
                    assert_eq!(
                        (&*entry.unit, entry.pid, &*entry.stream, &*entry.message),
                        ("hatos-init", 1, "manager", "System shutdown complete")
                    );
                    assert_eq!(sequence, entry.sequence);
                    calls.borrow_mut().push("wait");
                },
                || {
                    calls.borrow_mut().push("poweroff");
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(*calls.borrow(), ["wait", "poweroff"]);
        }
        #[test]
        fn reboot_records_reboot_completion_and_invokes_action() {
            let dir = tempfile::tempdir().unwrap();
            let mut manager = manager(dir.path());
            let reply = manager.request(&hatos_service::Request {
                command: "reboot".into(),
                unit: None,
                cursor: 0,
            });
            assert!(reply.ok);
            assert_eq!(reply.message, "System reboot queued");
            assert!(manager.reboot_requested());
            assert!(manager.shutdown_complete());
            let called = std::cell::Cell::new(false);
            finish_shutdown(
                &manager,
                None,
                |_, _| panic!("unexpected wait"),
                || {
                    called.set(true);
                    Ok(())
                },
            )
            .unwrap();
            assert!(called.get());
            assert_eq!(last_message(&manager), "System reboot complete");
        }
        #[test]
        fn boot_target_cases() {
            for (input, expected) in [
                ("", "console.target"),
                ("quiet", "console.target"),
                ("hatos.gui=1", "graphical.target"),
                (
                    "hatos.target=first.target hatos.target=second.target",
                    "first.target",
                ),
            ] {
                assert_eq!(boot_target(input), expected);
            }
        }
    }
    mod negative {
        use super::*;
        #[test]
        fn a_non_numeric_clock_value_is_reported_and_not_applied() {
            let called = std::cell::Cell::new(false);
            let error = seed_clock_from("hatos.clock_unix=abc", |_| {
                called.set(true);
                Ok(())
            })
            .unwrap();
            assert_eq!(error.to_string(), "invalid digit found in string"); // characterize std
            assert!(!called.get());
        }
        #[test]
        fn a_seed_error_is_returned() {
            let value = std::cell::Cell::new(None);
            let error = seed_clock_from("hatos.clock_unix=-1", |v| {
                value.set(Some(v));
                Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "invalid Unix time",
                ))
            })
            .unwrap();
            assert_eq!(value.get(), Some(-1));
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
            assert_eq!(error.to_string(), "invalid Unix time");
        }
        #[test]
        fn a_malformed_forward_address_disables_forwarding_and_is_journaled() {
            let dir = tempfile::tempdir().unwrap();
            let manager = manager(dir.path());
            let called = std::cell::Cell::new(false);
            assert!(
                start_forwarding("hatos.journal_forward=10.0.2.2", &manager, |_, _| {
                    called.set(true);
                    unreachable!()
                })
                .is_none()
            );
            assert!(!called.get());
            assert_eq!(
                last_message(&manager),
                "Syslog forwarding disabled: invalid socket address syntax"
            ); // characterize std
        }
        #[test]
        fn boot_target_does_not_match_lookalikes() {
            for input in ["xhatos.target=y", "hatos.target", "hatos.gui=10"] {
                assert_eq!(boot_target(input), "console.target");
            }
        }
    }
    mod robustness {
        use super::*;

        #[test]
        fn a_failed_forwarder_start_is_journaled() {
            let dir = tempfile::tempdir().unwrap();
            let manager = manager(dir.path());
            assert!(
                start_forwarding("hatos.journal_forward=10.0.2.2:6514", &manager, |_, _| Err(
                    std::io::Error::other("no credentials")
                ))
                .is_none()
            );
            assert_eq!(
                last_message(&manager),
                "Syslog forwarding disabled: no credentials"
            );
        }

        #[test]
        fn a_poweroff_error_is_returned_after_shutdown_is_recorded() {
            let dir = tempfile::tempdir().unwrap();
            let manager = manager(dir.path());
            let error = finish_shutdown(
                &manager,
                None,
                |_, _| panic!("unexpected wait"),
                || {
                    assert_eq!(last_message(&manager), "System shutdown complete");
                    Err(std::io::Error::from_raw_os_error(libc::EPERM))
                },
            )
            .unwrap_err();
            assert_eq!(last_message(&manager), "System shutdown complete");
            assert_eq!(error.raw_os_error(), Some(libc::EPERM));
        }
        #[test]
        fn absent_options_have_no_side_effects() {
            let dir = tempfile::tempdir().unwrap();
            let manager = manager(dir.path());
            let before = manager.journal.lock().unwrap().latest();
            let seed_called = std::cell::Cell::new(false);
            let start_called = std::cell::Cell::new(false);
            assert!(
                seed_clock_from("", |_| {
                    seed_called.set(true);
                    Ok(())
                })
                .is_none()
            );
            assert!(
                start_forwarding("", &manager, |_, _| {
                    start_called.set(true);
                    unreachable!()
                })
                .is_none()
            );
            assert!(!seed_called.get());
            assert!(!start_called.get());
            assert_eq!(manager.journal.lock().unwrap().latest(), before);
        }
        #[test]
        fn shutdown_without_forwarding_does_not_wait() {
            let dir = tempfile::tempdir().unwrap();
            let manager = manager(dir.path());
            let wait_called = std::cell::Cell::new(false);
            let calls = std::cell::Cell::new(0);
            finish_shutdown(
                &manager,
                None,
                |_, _| wait_called.set(true),
                || {
                    calls.set(calls.get() + 1);
                    Ok(())
                },
            )
            .unwrap();
            assert!(!wait_called.get());
            assert_eq!(calls.get(), 1);
        }
        #[test]
        fn empty_or_unknown_target_value_is_passed_through_as_is() {
            let dir = tempfile::tempdir().unwrap();
            let mut manager = services::Manager::new(std::collections::BTreeMap::new(), dir.path());
            assert_eq!(boot_target("hatos.target="), "");
            assert!(manager.activate("", true).is_err());
            assert_eq!(boot_target("hatos.target=unknown.target"), "unknown.target");
            assert!(manager.activate("unknown.target", true).is_err());
        }
    }
}
