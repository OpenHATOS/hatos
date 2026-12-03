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
    let sequence = manager.system_event("System shutdown complete");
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
            return finish_shutdown(
                &manager,
                forwarding.as_deref(),
                forward::flush,
                process::poweroff,
            )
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
    mod positive {
        use super::*;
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
        fn boot_target_does_not_match_lookalikes() {
            for input in ["xhatos.target=y", "hatos.target", "hatos.gui=10"] {
                assert_eq!(boot_target(input), "console.target");
            }
        }
    }
    mod robustness {
        use super::*;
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
