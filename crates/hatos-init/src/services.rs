//! System service state machine; GUI policy lives in packaged unit definitions.
use crate::{
    journal::{CONTROL_PAGE_SIZE, Capture, Journal},
    process,
};
use hatos_service::{Kind, Request, Response, Restart, Status, Unit};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io,
    os::unix::{net::UnixDatagram, process::CommandExt},
    path::Path,
    process::{Command, ExitStatus, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Inactive,
    Starting,
    Active,
    Stopping,
    Failed,
}
impl State {
    const fn name(self) -> &'static str {
        match self {
            Self::Inactive => "inactive",
            Self::Starting => "starting",
            Self::Active => "active",
            Self::Stopping => "stopping",
            Self::Failed => "failed",
        }
    }
}
struct Runtime {
    unit: Unit,
    desired: bool,
    state: State,
    pid: Option<u32>,
    starts: u64,
    attempts: VecDeque<Instant>,
    next: Instant,
    deadline: Instant,
    detail: String,
    notify: Option<UnixDatagram>,
    notify_path: String,
    timed_out: bool,
    output: Vec<Capture>,
}
pub struct Manager {
    units: BTreeMap<String, Runtime>,
    target: String,
    pub journal: Arc<Mutex<Journal>>,
    shutting_down: bool,
    reboot_requested: bool,
}
impl Manager {
    pub fn new(definitions: BTreeMap<String, Unit>, runtime: &Path) -> Self {
        Self {
            units: definitions
                .into_iter()
                .enumerate()
                .map(|(index, (name, unit))| {
                    (
                        name,
                        Runtime {
                            unit,
                            desired: false,
                            state: State::Inactive,
                            pid: None,
                            starts: 0,
                            attempts: VecDeque::new(),
                            next: Instant::now(),
                            deadline: Instant::now(),
                            detail: "not requested".into(),
                            notify: None,
                            notify_path: runtime
                                .join(format!("notify-{index}.sock"))
                                .to_string_lossy()
                                .into_owned(),
                            timed_out: false,
                            output: Vec::new(),
                        },
                    )
                })
                .collect(),
            target: String::new(),
            journal: Arc::new(Mutex::new(Journal::default())),
            shutting_down: false,
            reboot_requested: false,
        }
    }
    pub fn shutdown_complete(&self) -> bool {
        self.shutting_down && self.units.values().all(|runtime| runtime.pid.is_none())
    }
    pub fn reboot_requested(&self) -> bool {
        self.reboot_requested
    }

    pub fn system_event(&self, message: &str) -> u64 {
        let mut journal = self.journal.lock().expect("journal available");
        journal.record("hatos-init", 1, "manager", message.as_bytes(), false);
        journal.latest()
    }

    fn closure(&self, name: &str, result: &mut BTreeSet<String>) -> io::Result<()> {
        let runtime = self
            .units
            .get(name)
            .ok_or_else(|| io::Error::other(format!("unknown unit: {name}")))?;
        if result.insert(name.into()) {
            for dependency in &runtime.unit.requires {
                self.closure(dependency, result)?;
            }
        }
        Ok(())
    }
    pub fn activate(&mut self, name: &str, isolate: bool) -> io::Result<()> {
        if isolate && !name.ends_with(".target") {
            return Err(io::Error::other("isolate requires a target"));
        }
        let mut requested = BTreeSet::new();
        self.closure(name, &mut requested)?;
        let mut conflicts = BTreeSet::new();
        for unit in &requested {
            for conflict in &self.units[unit].unit.conflicts {
                if requested.contains(conflict) {
                    return Err(io::Error::other("requested units conflict"));
                }
                conflicts.insert(conflict.clone());
            }
            for (other, runtime) in &self.units {
                if runtime.unit.conflicts.contains(unit) {
                    if requested.contains(other) {
                        return Err(io::Error::other("requested units conflict"));
                    }
                    conflicts.insert(other.clone());
                }
            }
        }
        for conflict in conflicts {
            self.request_stop(&conflict);
        }

        for (unit_name, runtime) in &mut self.units {
            if requested.contains(unit_name) {
                runtime.desired = true;
                if runtime.state == State::Failed || runtime.state == State::Inactive {
                    runtime.state = State::Inactive;
                    runtime.attempts.clear();
                    runtime.next = Instant::now();
                    runtime.detail = "queued".into();
                }
            } else if isolate {
                runtime.desired = false;
            }
        }
        if isolate {
            self.target = name.into();
        }
        Ok(())
    }
    fn required_active(&self, name: &str) -> bool {
        self.units[name]
            .unit
            .requires
            .iter()
            .all(|dep| self.units[dep].state == State::Active && self.units[dep].desired)
    }
    fn ordered(&self, name: &str) -> bool {
        self.units[name].unit.after.iter().all(|dep| {
            let runtime = &self.units[dep];
            !runtime.desired || matches!(runtime.state, State::Active | State::Failed)
        })
    }
    fn request_stop(&mut self, name: &str) {
        // Stop required dependents too; a later explicit start reactivates their closure.
        let mut stopped = BTreeSet::from([name.to_string()]);
        loop {
            let before = stopped.len();
            for (name, runtime) in &self.units {
                if runtime
                    .unit
                    .requires
                    .iter()
                    .any(|dep| stopped.contains(dep))
                {
                    stopped.insert(name.clone());
                }
            }
            if stopped.len() == before {
                break;
            }
        }
        for name in stopped {
            self.units.get_mut(&name).expect("validated unit").desired = false;
        }
    }
    pub fn request(&mut self, request: &Request) -> Response {
        let result = match (request.command.as_str(), request.unit.as_deref()) {
            ("status", unit) => return self.status(unit),
            ("logs", unit) => {
                if unit.is_some_and(|name| name != "hatos-init" && !self.units.contains_key(name)) {
                    Err(io::Error::other("unknown unit"))
                } else {
                    return Response {
                        ok: true,
                        message: String::new(),
                        units: vec![],
                        journal: Some(self.journal.lock().expect("journal available").page(
                            request.cursor,
                            unit,
                            CONTROL_PAGE_SIZE,
                        )),
                    };
                }
            }
            ("poweroff" | "reboot", None) => {
                let is_reboot = request.command == "reboot";
                if !self.shutting_down {
                    self.system_event(if is_reboot {
                        "System reboot requested"
                    } else {
                        "System shutdown requested"
                    });
                    self.shutting_down = true;
                    self.reboot_requested = is_reboot;
                    for runtime in self.units.values_mut() {
                        runtime.desired = false;
                    }
                }
                return Response {
                    ok: true,
                    message: if is_reboot {
                        "System reboot queued".into()
                    } else {
                        "System shutdown queued".into()
                    },
                    units: vec![],
                    journal: None,
                };
            }
            _ if self.shutting_down => Err(io::Error::other("system is shutting down")),
            ("start", Some(name)) => self.activate(name, false),
            ("isolate", Some(name)) => self.activate(name, true),
            ("stop", Some(name)) if self.units.contains_key(name) => {
                self.request_stop(name);
                Ok(())
            }
            ("restart", Some(name)) if self.units.contains_key(name) => {
                let runtime = self.units.get_mut(name).expect("checked unit");
                runtime.attempts.clear();
                runtime.next = Instant::now();
                stop(runtime);
                self.activate(name, false)
            }
            _ => Err(io::Error::other("unknown command or unit")),
        };
        match result {
            Ok(()) => Response {
                ok: true,
                message: "operation queued; use status to observe completion".into(),
                units: vec![],
                journal: None,
            },
            Err(error) => Response {
                ok: false,
                message: error.to_string(),
                units: vec![],
                journal: None,
            },
        }
    }
    fn status(&self, name: Option<&str>) -> Response {
        if name.is_some_and(|name| !self.units.contains_key(name)) {
            return Response {
                ok: false,
                message: "unknown unit".into(),
                units: vec![],
                journal: None,
            };
        }
        Response {
            ok: true,
            message: format!("HATOS PID 1 target={}", self.target),
            journal: None,
            units: self
                .units
                .iter()
                .filter(|(key, _)| name.is_none_or(|name| name == key.as_str()))
                .map(|(name, runtime)| Status {
                    name: name.clone(),
                    description: runtime.unit.description.clone(),
                    state: runtime.state.name().into(),
                    desired: runtime.desired,
                    pid: runtime.pid,
                    starts: runtime.starts,
                    detail: runtime.detail.clone(),
                })
                .collect(),
        }
    }
    pub fn tick(&mut self) {
        let names: Vec<_> = self.units.keys().cloned().collect();
        // Reconcile requested activation and requirement availability before starting units.
        for name in names.iter().rev() {
            let available = self.required_active(name);
            let runtime = self.units.get_mut(name).expect("known unit");
            if !runtime.desired || !available {
                if matches!(runtime.state, State::Starting | State::Active) {
                    stop(runtime);
                }
                if runtime.desired && runtime.state == State::Inactive {
                    runtime.detail = "waiting for required units".into();
                }
            }
            if let Some(pid) = runtime.pid {
                let mut journal = self.journal.lock().expect("journal available");
                runtime
                    .output
                    .retain_mut(|output| output.drain(&mut journal, name, pid, false));
            }
            advance(runtime);
        }
        for name in names {
            let eligible = self.required_active(&name)
                && self.ordered(&name)
                && !self
                    .units
                    .values()
                    .any(|runtime| !runtime.desired && runtime.pid.is_some());
            let runtime = self.units.get_mut(&name).expect("known unit");
            if !runtime.desired || runtime.state != State::Inactive || Instant::now() < runtime.next
            {
                continue;
            }
            if !eligible {
                runtime.detail = "waiting for dependencies".into();
                continue;
            }
            if runtime.unit.service.is_none() {
                runtime.state = State::Active;
                runtime.detail = "target reached".into();
            } else {
                match start(&name, runtime) {
                    Ok(()) => {
                        if let Some(pid) = runtime.pid {
                            self.journal.lock().expect("journal available").record(
                                &name,
                                pid,
                                "manager",
                                b"process started",
                                false,
                            );
                        }
                    }
                    Err(error) => {
                        failed(runtime, &error.to_string(), false);
                        self.journal.lock().expect("journal available").record(
                            &name,
                            1,
                            "manager",
                            runtime.detail.as_bytes(),
                            false,
                        );
                    }
                }
            }
        }
    }
    pub fn exited(&mut self, pid: u32, status: ExitStatus) {
        for (name, runtime) in &mut self.units {
            if runtime.pid != Some(pid) {
                continue;
            }
            let mut journal = self.journal.lock().expect("journal available");
            for mut output in runtime.output.drain(..) {
                output.drain(&mut journal, name, pid, true);
            }
            journal.record(
                name,
                pid,
                "manager",
                format!("process exited: {status}").as_bytes(),
                false,
            );
            drop(journal);
            eprintln!("UNIT EXIT {name} pid={pid}: {status}");
            if let Err(error) = process::signal_group(pid, true) {
                eprintln!("{name} cleanup: {error}");
            }
            runtime.pid = None;
            runtime.notify = None;
            if runtime.state == State::Stopping && !runtime.timed_out {
                runtime.state = State::Inactive;
                runtime.detail = "stopped".into();
            } else if status.success()
                && runtime
                    .unit
                    .service
                    .as_ref()
                    .is_some_and(|service| service.kind == Kind::Oneshot)
                && !runtime.timed_out
            {
                runtime.state = State::Active;
                runtime.detail = "completed successfully".into();
            } else {
                failed(runtime, &format!("{status}"), status.success());
            }
            break;
        }
    }
}
fn stop(runtime: &mut Runtime) {
    if runtime.state == State::Stopping {
        return;
    }
    if let Some(pid) = runtime.pid {
        if let Err(error) = process::signal_group(pid, false) {
            eprintln!("stop: {error}");
        }
        runtime.state = State::Stopping;
        runtime.deadline = Instant::now() + Duration::from_secs(2);
        runtime.detail = "stopping process group".into();
    } else {
        runtime.state = State::Inactive;
        runtime.detail = "stopped".into();
    }
}
fn advance(runtime: &mut Runtime) {
    if runtime.state == State::Starting {
        if let Some(socket) = &runtime.notify {
            let mut bytes = [0; 64];
            if let Ok(count) = socket.recv(&mut bytes)
                && &bytes[..count] == b"READY=1"
            {
                runtime.state = State::Active;
                runtime.detail = "ready notification received".into();
            }
        }
        if runtime.state == State::Starting && Instant::now() >= runtime.deadline {
            stop(runtime);
            runtime.timed_out = true;
            runtime.detail = "startup timeout".into();
        }
    }
    if runtime.state == State::Stopping
        && Instant::now() >= runtime.deadline
        && let Some(pid) = runtime.pid
        && let Err(error) = process::signal_group(pid, true)
    {
        eprintln!("kill: {error}");
    }
}
fn start(name: &str, runtime: &mut Runtime) -> io::Result<()> {
    let now = Instant::now();
    while runtime
        .attempts
        .front()
        .is_some_and(|time| now.duration_since(*time) >= Duration::from_secs(60))
    {
        runtime.attempts.pop_front();
    }
    if runtime.attempts.len() >= 5 {
        runtime.state = State::Failed;
        runtime.detail = "start limit: 5 attempts per 60 seconds; explicit start resets it".into();
        return Ok(());
    }
    runtime.attempts.push_back(now);
    let service = runtime.unit.service.as_ref().expect("service unit");
    let mut command = Command::new(&service.exec[0]);
    command
        .args(&service.exec[1..])
        .current_dir("/")
        .env("PATH", "/bin")
        .process_group(0);
    command.stdin(if service.console {
        Stdio::inherit()
    } else {
        Stdio::null()
    });
    command.env_remove("HATOS_NOTIFY_SOCKET");
    if service.kind == Kind::Notify {
        match std::fs::remove_file(&runtime.notify_path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let socket = UnixDatagram::bind(&runtime.notify_path)?;
        socket.set_nonblocking(true)?;
        runtime.notify = Some(socket);
        command.env("HATOS_NOTIFY_SOCKET", &runtime.notify_path);
    }
    let mut output = Vec::new();
    if !service.console {
        let (stdout, writer) = Capture::pair("stdout")?;
        command.stdout(writer);
        let (stderr, writer) = Capture::pair("stderr")?;
        command.stderr(writer);
        output.extend([stdout, stderr]);
    }
    let child = command.spawn()?;
    runtime.output = output;
    runtime.pid = Some(child.id());
    runtime.starts += 1;
    runtime.timed_out = false;
    runtime.deadline = now + Duration::from_millis(service.timeout_start_ms);
    runtime.state = if service.kind == Kind::Simple {
        State::Active
    } else {
        State::Starting
    };
    runtime.detail = if service.kind == Kind::Simple {
        "process started"
    } else {
        "waiting for readiness"
    }
    .into();
    eprintln!(
        "HATOS init PID 1 starting {} pid={} unit={name}",
        service.exec[0],
        child.id()
    );
    Ok(())
}
fn failed(runtime: &mut Runtime, detail: &str, success: bool) {
    let service = runtime.unit.service.as_ref().expect("service process");
    let success = success && !runtime.timed_out;
    let restart =
        service.restart == Restart::Always || (service.restart == Restart::OnFailure && !success);
    runtime.state = if restart || success {
        State::Inactive
    } else {
        State::Failed
    };
    if success && !restart {
        runtime.desired = false;
    }
    runtime.next = Instant::now() + Duration::from_millis(service.restart_ms);
    runtime.detail = format!(
        "{}{}",
        if restart {
            "restart scheduled: "
        } else {
            "exited: "
        },
        detail
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    fn manager() -> io::Result<Manager> {
        let definitions =
            hatos_service::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/units"))?;
        Ok(Manager::new(definitions, Path::new("/unused-hatos-test")))
    }
    #[test]
    fn graphical_and_headless_targets_have_separate_sessions() -> io::Result<()> {
        let mut manager = manager()?;
        manager.activate("graphical.target", true)?;
        assert!(manager.units["sshd.service"].desired);
        assert!(manager.units["compositor.service"].desired);
        assert!(!manager.units["console.service"].desired);
        assert!(!manager.required_active("sshd.service"));
        manager
            .units
            .get_mut("network.service")
            .expect("fixture")
            .state = State::Active;
        assert!(manager.required_active("sshd.service"));
        manager.activate("multi-user.target", true)?;
        assert!(!manager.units["compositor.service"].desired);
        assert!(manager.units["sshd.service"].desired);
        Ok(())
    }
    #[test]
    fn stopping_requirement_disables_dependents_but_not_unrelated_gui() -> io::Result<()> {
        let mut manager = manager()?;
        manager.activate("graphical.target", true)?;
        manager.request_stop("network.service");
        assert!(!manager.units["sshd.service"].desired);
        assert!(!manager.units["graphical.target"].desired);
        assert!(manager.units["compositor.service"].desired);
        assert!(manager.activate("missing.target", true).is_err());
        assert!(manager.units["compositor.service"].desired);
        Ok(())
    }
    #[test]
    fn conflicts_disable_previous_session() -> io::Result<()> {
        let mut manager = manager()?;
        manager.activate("graphical.target", true)?;
        manager.activate("console.service", false)?;
        assert!(!manager.units["compositor.service"].desired);
        assert!(manager.units["console.service"].desired);
        assert!(manager.units["sshd.service"].desired);
        Ok(())
    }
    #[test]
    fn startup_readiness_requires_notification() -> io::Result<()> {
        let mut manager = manager()?;
        let runtime = manager.units.get_mut("sshd.service").expect("fixture");
        let (sender, receiver) = UnixDatagram::pair()?;
        receiver.set_nonblocking(true)?;
        runtime.notify = Some(receiver);
        runtime.state = State::Starting;
        runtime.deadline = Instant::now() + Duration::from_secs(30);
        sender.send(b"invalid")?;
        advance(runtime);
        assert_eq!(runtime.state, State::Starting);
        sender.send(b"READY=1")?;
        advance(runtime);
        assert_eq!(runtime.state, State::Active);
        Ok(())
    }
    #[test]
    fn restart_policy_rate_limit_and_manual_reset() -> io::Result<()> {
        let mut manager = manager()?;
        let runtime = manager.units.get_mut("network.service").expect("fixture");
        runtime.desired = true;
        failed(runtime, "failure", false);
        assert_eq!(runtime.state, State::Inactive);
        assert!(runtime.next > Instant::now());
        runtime.attempts = VecDeque::from([Instant::now(); 5]);
        start("network.service", runtime)?;
        assert_eq!(runtime.state, State::Failed);
        assert!(runtime.detail.contains("start limit"));
        manager.activate("network.service", false)?;
        let runtime = manager.units.get_mut("network.service").expect("fixture");
        assert!(runtime.attempts.is_empty());
        failed(runtime, "exit status: 0", true);
        assert!(!runtime.desired);
        assert_eq!(runtime.state, State::Inactive);
        Ok(())
    }
}

#[cfg(test)]
mod process_tests {
    use super::*;
    struct Fixture {
        manager: Manager,
        directory: std::path::PathBuf,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            for runtime in self.manager.units.values() {
                if let Some(pid) = runtime.pid {
                    let _ = process::signal_group(pid, true);
                }
            }
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }
    fn drive_until(manager: &mut Manager, expected: State) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            while let Some((pid, status)) = process::reap()? {
                manager.exited(pid, status);
            }
            manager.tick();
            if manager.units["test.service"].state == expected {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other(format!("state never became {expected:?}")));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    #[test]
    fn real_process_failure_limit_timeout_and_explicit_stop() -> io::Result<()> {
        // Host-only process fixtures; these utilities are never packaged in the guest.
        let unit = Unit {
            description: "test fixture".into(),
            requires: vec![],
            after: vec![],
            conflicts: vec![],
            service: Some(hatos_service::Service {
                exec: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf 'output\\n'; printf 'error' >&2; exit 1".into(),
                ],
                kind: Kind::Simple,
                restart: Restart::Always,
                restart_ms: 1,
                timeout_start_ms: 30_000,
                console: false,
            }),
        };
        let directory =
            std::env::temp_dir().join(format!("hatos-init-process-test-{}", std::process::id()));
        std::fs::create_dir(&directory)?;
        let mut fixture = Fixture {
            manager: Manager::new(BTreeMap::from([("test.service".into(), unit)]), &directory),
            directory,
        };
        let manager = &mut fixture.manager;
        manager.activate("test.service", false)?;
        drive_until(manager, State::Failed)?;
        assert_eq!(manager.units["test.service"].starts, 5);
        let page = manager.journal.lock().expect("journal available").page(
            0,
            Some("test.service"),
            CONTROL_PAGE_SIZE,
        );
        let pid = page.entries[0].pid;
        for (stream, message) in [("stdout", "output"), ("stderr", "error")] {
            assert!(page.entries.iter().any(|entry| {
                entry.pid == pid && entry.stream == stream && entry.message == message
            }));
        }
        assert!(manager.units["test.service"].detail.contains("start limit"));
        let runtime = manager.units.get_mut("test.service").expect("fixture");
        let service = runtime.unit.service.as_mut().expect("fixture");
        service.exec = vec!["/bin/sleep".into(), "30".into()];
        service.kind = Kind::Notify;
        service.timeout_start_ms = 10;
        service.restart = Restart::No;
        manager.activate("test.service", false)?;
        drive_until(manager, State::Failed)?;
        assert!(manager.units["test.service"].timed_out);
        assert!(manager.units["test.service"].pid.is_none());
        let runtime = manager.units.get_mut("test.service").expect("fixture");
        runtime.unit.service.as_mut().expect("fixture").kind = Kind::Simple;
        runtime.unit.service.as_mut().expect("fixture").restart = Restart::Always;
        manager.activate("test.service", false)?;
        drive_until(manager, State::Active)?;
        let starts = manager.units["test.service"].starts;
        manager.request_stop("test.service");
        drive_until(manager, State::Inactive)?;
        std::thread::sleep(Duration::from_millis(10));
        manager.tick();
        assert_eq!(manager.units["test.service"].starts, starts);
        assert!(manager.units["test.service"].pid.is_none());
        Ok(())
    }
}
