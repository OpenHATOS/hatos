mod control;
mod forward;
mod journal;
mod preflight;
mod process;
mod root;
mod services;
mod teardown;
#[expect(
    unsafe_code,
    reason = "Small Linux libc boundary for PID 1 boot operations"
)]
mod platform {
    use std::{
        ffi::CString,
        fs, io,
        os::unix::{ffi::OsStrExt, process::CommandExt},
        path::Path,
        process::Command,
        ptr,
    };

    use hatos_mount::{Entry, LinuxPlatform, Platform};

    use super::root::{self, Step};

    fn result(result: libc::c_long) -> io::Result<()> {
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn root_step(step: Step, device: &Path, spec: &str, target: &str) -> io::Result<()> {
        match step {
            Step::Mount => {
                fs::create_dir_all(root::ROOT)?;
                let mut platform = LinuxPlatform::new();
                platform.check_ext4(device, spec.strip_prefix("LABEL="), true)?;
                platform.mount(
                    device,
                    &Entry {
                        spec: spec.to_owned(),
                        target: root::ROOT.into(),
                        fstype: "ext4".into(),
                        flags: libc::MS_RDONLY | libc::MS_NOATIME,
                        data: String::new(),
                        nofail: false,
                    },
                )
            }
            Step::Preflight => super::preflight::check(Path::new(root::ROOT), target),
            Step::Record => {
                fs::create_dir_all("/run/hatos")?;
                fs::write(
                    root::STAGE_LOG,
                    format!("Root {spec} mounted read-only; preflight passed\n"),
                )
            }
            Step::Move(source, target) => {
                let from = CString::new(Path::new(source).as_os_str().as_bytes())?;
                let to = CString::new(Path::new(target).as_os_str().as_bytes())?;
                // SAFETY: Both C strings outlive mount; MS_MOVE ignores type and data.
                result(
                    unsafe {
                        libc::mount(
                            from.as_ptr(),
                            to.as_ptr(),
                            ptr::null(),
                            libc::MS_MOVE,
                            ptr::null(),
                        )
                    }
                    .into(),
                )
            }
            Step::Chdir(path) => std::env::set_current_dir(path),
            Step::Pivot => {
                // SAFETY: The syscall reads two static, NUL-terminated pathnames.
                result(unsafe { libc::syscall(libc::SYS_pivot_root, c".".as_ptr(), c".".as_ptr()) })
            }
            // SAFETY: Both unmount paths are static, NUL-terminated strings.
            Step::Unmount => result(unsafe { libc::umount2(c"/sysroot".as_ptr(), 0) }.into()),
            Step::Detach => {
                // SAFETY: The static C string names the stacked old root after pivot.
                result(unsafe { libc::umount2(c".".as_ptr(), libc::MNT_DETACH) }.into())
            }
        }
    }

    pub fn release_storage() -> Vec<String> {
        // Only kernel-launched PID 1 may broadcast signals and unmount this namespace.
        if std::process::id() != 1 {
            return vec!["storage teardown requires PID 1".into()];
        }
        super::teardown::release(&mut Shutdown)
    }

    struct Shutdown;
    impl super::teardown::Ops for Shutdown {
        fn signal(&mut self, signal: i32) -> io::Result<()> {
            // SAFETY: release_storage only invokes this under PID 1. Linux kill(-1)
            // excludes PID 1 and the caller. The signal is SIGTERM or SIGKILL.
            match result(unsafe { libc::kill(-1, signal) }.into()) {
                Err(error) if error.raw_os_error() == Some(libc::ESRCH) => Ok(()),
                result => result,
            }
        }

        fn reap_until(&mut self, timeout: std::time::Duration) -> io::Result<bool> {
            super::process::reap_until(timeout)
        }

        fn swaps(&mut self) -> io::Result<Vec<std::path::PathBuf>> {
            Ok(hatos_mount::parse_swaps_bytes(&fs::read("/proc/swaps")?))
        }

        fn swapoff(&mut self, path: &Path) -> io::Result<()> {
            let path = CString::new(path.as_os_str().as_bytes())?;
            // SAFETY: path is a NUL-terminated string that outlives the syscall.
            result(unsafe { libc::syscall(libc::SYS_swapoff, path.as_ptr()) })
        }

        fn mounts(&mut self) -> io::Result<Vec<hatos_mount::MountRecord>> {
            hatos_mount::parse_mountinfo_bytes(&fs::read("/proc/self/mountinfo")?)
        }

        fn fstab(&mut self) -> io::Result<Vec<Entry>> {
            match fs::read_to_string("/etc/fstab") {
                Ok(text) => hatos_mount::parse(&text).map_err(io::Error::other),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
                Err(error) => Err(error),
            }
        }

        fn unmount(&mut self, path: &Path) -> io::Result<()> {
            let path = CString::new(path.as_os_str().as_bytes())?;
            // SAFETY: path is NUL-terminated; flags request a normal, synchronous unmount.
            result(unsafe { libc::umount2(path.as_ptr(), 0) }.into())
        }

        fn readonly_root(&mut self) -> io::Result<()> {
            // SAFETY: The target is a static C string; remount uses no source,
            // filesystem type, or data argument.
            result(
                unsafe {
                    libc::mount(
                        ptr::null(),
                        c"/".as_ptr(),
                        ptr::null(),
                        libc::MS_REMOUNT | libc::MS_RDONLY,
                        ptr::null(),
                    )
                }
                .into(),
            )
        }

        fn sync(&mut self) {
            // SAFETY: sync has no arguments and does not use userspace pointers.
            unsafe { libc::sync() };
        }
    }

    pub fn exec_switched_init() -> io::Error {
        Command::new("/sbin/init").arg(root::SWITCHED_ARG).exec()
    }

    pub fn mount_virtual_filesystems() -> io::Result<()> {
        for (kind, target) in [
            (c"proc", c"/proc"),
            (c"sysfs", c"/sys"),
            (c"devtmpfs", c"/dev"),
        ] {
            // SAFETY: All strings are static, NUL-terminated; flags and data are empty.
            if unsafe {
                libc::mount(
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
            libc::mount(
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
            libc::mount(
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

fn report_storage_teardown(manager: &services::Manager, errors: Vec<String>) {
    let detail = if errors.is_empty() {
        "clean".to_owned()
    } else {
        format!("{} errors", errors.len())
    };
    for error in errors {
        eprintln!("HATOS shutdown: {error}");
    }
    let summary = format!("Storage teardown (userspace): {detail}");
    eprintln!("HATOS storage teardown (userspace): {detail}");
    manager.system_event(&summary);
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

fn rescue_console() -> Option<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/console")
        .ok()
}

fn recovery_console(reason: &str, saved_console: Option<std::fs::File>) -> ! {
    use std::{
        fs::File,
        process::{Command, Stdio},
        time::Duration,
    };

    fn spawn(console: Option<&File>, program: &str) -> std::io::Result<std::process::Child> {
        let mut command = Command::new(program);
        hatos_xdg::BaseDirs::resolve_guest(&hatos_xdg::default_guest_home(), 0, |key| {
            std::env::var_os(key)
        })
        .apply_to_command(&mut command);
        if let Some(file) = console {
            command.stdin(Stdio::from(file.try_clone()?));
            command.stdout(Stdio::from(file.try_clone()?));
            command.stderr(Stdio::from(file.try_clone()?));
        }
        command.spawn()
    }

    let console = saved_console.or_else(rescue_console);
    loop {
        eprintln!("HATOS recovery: {reason}; starting the shell directly");
        match spawn(console.as_ref(), "/bin/hatos-shell") {
            Ok(mut child) => {
                if let Err(error) = child.wait() {
                    eprintln!("HATOS recovery shell: {error}");
                }
            }
            Err(error) => eprintln!("HATOS could not start the recovery shell: {error}"),
        }
        std::thread::sleep(Duration::from_secs(10));
    }
}

fn select_root(spec: &str, target: &str) -> Result<(), root::Recovery> {
    let device = root::root_device(spec).map_err(|error| root::Recovery {
        error: error.to_string(),
        undo_errors: Vec::new(),
    })?;
    let degraded = root::switch_root(|step| platform::root_step(step, &device, spec, target))?;
    for error in degraded {
        eprintln!("HATOS root: {error}; continuing");
    }
    // exec returns only on failure. In that case PID 1 can serve the new
    // root in-process because the kernel has already committed the pivot.
    eprintln!(
        "HATOS root: /sbin/init exec failed: {}; continuing in-process",
        platform::exec_switched_init()
    );
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BootMode {
    Initramfs,
    Switched,
    Recovery,
}

fn choose_boot(
    cmdline: &str,
    switched: bool,
    full_system: bool,
    switch: impl FnOnce(&str, &str) -> Result<(), root::Recovery>,
) -> Result<(BootMode, &str), root::Recovery> {
    let target = boot_target(cmdline);
    if switched {
        return Ok((BootMode::Switched, target));
    }
    if let Some(generation) = boot_option(cmdline, "hatos.generation=") {
        eprintln!("HATOS generation {generation}");
    }
    match root::boot_plan(cmdline, full_system) {
        root::BootPlan::Switch(spec) => match switch(spec, target) {
            Ok(()) => Ok((BootMode::Switched, target)),
            Err(failure) => {
                eprintln!(
                    "HATOS root {spec} unavailable: {}; starting recovery",
                    failure.error
                );
                if failure.undo_errors.is_empty() {
                    Ok((BootMode::Recovery, root::CONSOLE))
                } else {
                    Err(failure)
                }
            }
        },
        root::BootPlan::Recovery => {
            eprintln!("HATOS no hatos.root= on a boot initramfs; starting recovery");
            Ok((BootMode::Recovery, root::CONSOLE))
        }
        root::BootPlan::Start(requested) => Ok((BootMode::Initramfs, requested)),
    }
}

fn activate_boot_target<'a>(
    manager: &mut services::Manager,
    mode: BootMode,
    target: &'a str,
) -> std::io::Result<&'a str> {
    match manager.activate(target, true) {
        Ok(()) => Ok(target),
        Err(error) if mode == BootMode::Switched && target != root::CONSOLE => {
            eprintln!("HATOS cannot activate {target}: {error}; starting console.target");
            manager.activate(root::CONSOLE, true)?;
            Ok(root::CONSOLE)
        }
        Err(error) => Err(error),
    }
}

fn arm_uefi_trial_watchdog(
    cmdline: &str,
    switched: bool,
    watchdog: &std::path::Path,
) -> std::io::Result<()> {
    if cfg!(target_arch = "x86_64")
        && !switched
        && boot_option(cmdline, "hatos.layout=") == Some("uefi-ab")
        && boot_option(cmdline, "hatos.trial=") == Some("1")
    {
        // Close without the magic character so the timer stays armed.
        std::fs::OpenOptions::new().write(true).open(watchdog)?;
        eprintln!("HATOS UEFI trial watchdog armed");
    }
    Ok(())
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let switched = std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == root::SWITCHED_ARG);
    if !switched {
        platform::mount_virtual_filesystems()?;
    }
    let cmdline = std::fs::read_to_string("/proc/cmdline")?;
    if let Err(error) =
        arm_uefi_trial_watchdog(&cmdline, switched, std::path::Path::new("/dev/watchdog"))
    {
        eprintln!("HATOS trial watchdog did not arm: {error}");
        return process::reboot().map_err(Into::into);
    }
    let full_system = std::path::Path::new("/etc/hatos/full-system").is_file();
    let mut saved_console = None;
    let (mode, requested) = choose_boot(&cmdline, switched, full_system, |spec, target| {
        saved_console = rescue_console();
        select_root(spec, target)
    })
    .unwrap_or_else(|failure| recovery_console(&failure.undo_errors.join(", "), saved_console));
    if mode == BootMode::Switched {
        eprintln!("HATOS PID 1 running from switched root");
    }
    let runtime_dir =
        hatos_xdg::BaseDirs::resolve_guest(&hatos_xdg::default_guest_home(), 0, |key| {
            std::env::var_os(key)
        })
        .runtime_dir_or_default(0);
    hatos_xdg::ensure_runtime_dir(&runtime_dir)?;
    let directory = std::path::Path::new(hatos_service::RUNTIME);
    let socket = control::bind(directory)?;
    let definitions = hatos_service::load(std::path::Path::new("/etc/hatos/units"))?;
    if let Some(error) = seed_clock_from(&cmdline, process::seed_clock) {
        eprintln!("HATOS clock: {error}");
    }
    let mut manager = services::Manager::new(definitions, directory);
    manager.publish_degraded_to(std::path::Path::new("/run/hatos/degraded"));
    if mode == BootMode::Switched {
        journal::import_stage1(&manager, std::path::Path::new(root::STAGE_LOG));
    }
    let target = activate_boot_target(&mut manager, mode, requested)?;
    manager.system_event(&format!("System boot started (target={target})"));
    let forwarding = if mode == BootMode::Recovery {
        None
    } else {
        start_forwarding(&cmdline, &manager, forward::start)
    };
    eprintln!("HATOS system manager PID 1 target={target}");
    loop {
        while let Some((pid, status)) = process::reap()? {
            manager.exited(pid, status);
        }
        control::poll(&socket, &mut manager);
        manager.tick();
        if manager.shutdown_complete() {
            if mode == BootMode::Switched {
                report_storage_teardown(&manager, platform::release_storage());
            }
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
        recovery_console(&format!("PID 1 could not start the manager: {error}"), None);
    }
}
#[cfg(test)]
#[test]
fn uefi_trial_requires_a_watchdog_before_switching_root() {
    let dir = tempfile::tempdir().unwrap();
    let watchdog = dir.path().join("watchdog");
    let trial = "hatos.layout=uefi-ab hatos.trial=1";
    for (cmdline, switched) in [
        (trial, true),
        ("hatos.layout=uefi-ab", false),
        ("hatos.layout=ab2 hatos.trial=1", false),
    ] {
        arm_uefi_trial_watchdog(cmdline, switched, &watchdog).unwrap();
    }
    if cfg!(target_arch = "x86_64") {
        assert_eq!(
            arm_uefi_trial_watchdog(trial, false, &watchdog)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotFound
        );
    }
    std::fs::write(&watchdog, "").unwrap();
    arm_uefi_trial_watchdog(trial, false, &watchdog).unwrap();
    assert_eq!(std::fs::read(&watchdog).unwrap(), b"");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn choose_boot_handles_switch_commit_and_both_recovery_paths() {
        let cmdline =
            "hatos.root=LABEL=hatos-root hatos.target=graphical.target hatos.generation=one";
        let ready = choose_boot(cmdline, false, false, |spec, target| {
            assert_eq!(spec, "LABEL=hatos-root");
            assert_eq!(target, "graphical.target");
            Ok(())
        });
        assert!(matches!(
            ready,
            Ok((BootMode::Switched, "graphical.target"))
        ));
        let rollback = choose_boot(cmdline, false, true, |_, _| {
            Err(root::Recovery {
                error: "invalid root".into(),
                undo_errors: Vec::new(),
            })
        });
        assert!(matches!(
            rollback,
            Ok((BootMode::Recovery, "console.target"))
        ));
        let failure = choose_boot(cmdline, false, true, |_, _| {
            Err(root::Recovery {
                error: "move failed".into(),
                undo_errors: vec!["cannot undo move".into()],
            })
        });
        assert_eq!(
            failure.expect_err("direct recovery needed").undo_errors,
            ["cannot undo move"]
        );
    }

    #[test]
    fn choose_boot_preserves_the_full_archive_and_skips_pivot_on_stage_two() {
        let cmdline = "hatos.target=multi-user.target";
        let no_switch = |_: &str, _: &str| panic!("must not mount the SD root");
        assert!(matches!(
            choose_boot(cmdline, false, true, no_switch),
            Ok((BootMode::Initramfs, "multi-user.target"))
        ));
        assert!(matches!(
            choose_boot(cmdline, false, false, no_switch),
            Ok((BootMode::Recovery, "console.target"))
        ));
        assert!(matches!(
            choose_boot("hatos.root=LABEL=hatos-root", true, false, no_switch),
            Ok((BootMode::Switched, "console.target"))
        ));
    }

    #[test]
    fn switched_target_falls_back_to_console_and_records_teardown_before_exit() {
        let units = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/units");
        let mut manager = services::Manager::new(hatos_service::load(&units).unwrap(), &units);
        assert!(activate_boot_target(&mut manager, BootMode::Initramfs, "missing.target").is_err());
        assert_eq!(
            activate_boot_target(&mut manager, BootMode::Switched, "missing.target").unwrap(),
            "console.target"
        );
        report_storage_teardown(&manager, vec!["unmount /data failed".into()]);
        report_storage_teardown(&manager, Vec::new());
        finish_shutdown(&manager, None, |_, _| {}, || Ok(())).unwrap();
        assert_eq!(
            manager
                .journal
                .lock()
                .unwrap()
                .page(0, None, 10)
                .entries
                .into_iter()
                .map(|entry| entry.message)
                .collect::<Vec<_>>(),
            [
                "Storage teardown (userspace): 1 errors",
                "Storage teardown (userspace): clean",
                "System shutdown complete"
            ]
        );
    }

    #[test]
    fn storage_teardown_refuses_outside_pid_one() {
        assert_eq!(
            platform::release_storage(),
            ["storage teardown requires PID 1"]
        );
    }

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
