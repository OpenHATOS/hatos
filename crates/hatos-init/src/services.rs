//! System service state machine; GUI policy lives in packaged unit definitions.
use crate::{
    journal::{self, CONTROL_PAGE_SIZE, Capture, Journal},
    process,
};
use hatos_service::{Kind, Request, Response, Restart, Status, Unit};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs, io,
    os::unix::{net::UnixDatagram, process::CommandExt},
    path::{Path, PathBuf},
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
    degraded: BTreeMap<String, String>,
    degraded_file: Option<PathBuf>,
    degraded_dirty: bool,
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
            degraded: BTreeMap::new(),
            degraded_file: None,
            degraded_dirty: false,
        }
    }
    pub fn publish_degraded_to(&mut self, path: &Path) {
        self.degraded_file = Some(path.to_owned());
        self.degraded_dirty = true;
    }

    fn update_degraded(&mut self) {
        let Some(path) = &self.degraded_file else {
            return;
        };
        let mut events = Vec::new();
        self.degraded.retain(|name, _| {
            let unit = &self.units[name];
            if unit.state == State::Active {
                events.push(format!("{name} recovered"));
                self.degraded_dirty = true;
                return false;
            }
            self.degraded_dirty |= !unit.desired;
            unit.desired
        });
        for (name, unit) in &self.units {
            if unit.desired && unit.state == State::Failed && !self.degraded.contains_key(name) {
                self.degraded
                    .insert(name.clone(), unit.detail.replace(['\r', '\n'], " "));
                self.degraded_dirty = true;
                events.push(format!("{name} failed; {} continues degraded", self.target));
            }
        }
        for event in events {
            self.system_event(&event);
            eprintln!("HATOS {event}");
        }
        if self.degraded_dirty {
            match write_degraded(path, &self.degraded) {
                Ok(()) => self.degraded_dirty = false,
                Err(error) => eprintln!("HATOS degraded status: {error}"),
            }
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
        // Start this boot's disk log as soon as `storage.service` has mounted the data volume.
        {
            let mut journal = self.journal.lock().expect("journal available");
            if !journal.persisting() && journal::data_mounted() {
                let boot_ms = u64::try_from(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis(),
                )
                .unwrap_or(u64::MAX);
                journal.attach(Path::new(journal::BOOT_LOG_DIR), boot_ms);
            }
        }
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
        self.update_degraded();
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
            // Unbuffered stderr can issue a syscall per format argument.
            // Keep the entire event together across timer preemption.
            let event = format!("UNIT EXIT {name} pid={pid}: {status}\n");
            eprint!("{event}");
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
fn write_degraded(path: &Path, failed: &BTreeMap<String, String>) -> io::Result<()> {
    use std::fmt::Write as _;
    if failed.is_empty() {
        return match fs::remove_file(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut contents = String::new();
    for (unit, detail) in failed {
        writeln!(contents, "{unit}: {detail}").expect("write to String");
    }
    let staging = path.with_extension("tmp");
    fs::write(&staging, contents)?;
    fs::rename(staging, path)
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
    hatos_xdg::BaseDirs::resolve_guest(&hatos_xdg::default_guest_home(), 0, |key| {
        std::env::var_os(key)
    })
    .apply_to_command(&mut command);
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
    let event = format!(
        "HATOS init PID 1 starting {} pid={} unit={name}\n",
        service.exec[0],
        child.id()
    );
    eprint!("{event}");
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
    use proptest::prelude::*;
    use std::os::unix::process::ExitStatusExt;

    fn request(manager: &mut Manager, command: &str, unit: Option<&str>) -> Response {
        manager.request(&Request {
            command: command.into(),
            unit: unit.map(str::to_string),
            cursor: 0,
        })
    }
    fn unit(requires: &[&str], conflicts: &[&str]) -> Unit {
        Unit {
            description: "fixture".into(),
            requires: requires.iter().map(ToString::to_string).collect(),
            after: vec![],
            conflicts: conflicts.iter().map(ToString::to_string).collect(),
            service: None,
        }
    }
    fn service(kind: Kind, restart: Restart, exec: &[&str]) -> Unit {
        let mut unit = unit(&[], &[]);
        unit.service = Some(hatos_service::Service {
            exec: exec.iter().map(ToString::to_string).collect(),
            kind,
            restart,
            restart_ms: 0,
            timeout_start_ms: 30_000,
            console: false,
        });
        unit
    }
    fn synthetic(units: &[(&str, Unit)]) -> Manager {
        Manager::new(
            units
                .iter()
                .map(|(name, unit)| ((*name).into(), unit.clone()))
                .collect(),
            Path::new("."),
        )
    }
    fn shutdown_fixture() -> Manager {
        synthetic(&[
            ("t.target", unit(&["a.service"], &[])),
            (
                "a.service",
                service(Kind::Simple, Restart::No, &["/bin/true"]),
            ),
        ])
    }
    #[test]
    fn clock_timeout_releases_session_ordering() {
        let mut manager = manager().unwrap();
        manager.activate("console.target", true).unwrap();
        manager.units.get_mut("storage.service").unwrap().state = State::Active;
        assert!(!manager.ordered("console.service"));
        let clock = manager.units.get_mut("clock.service").unwrap();
        clock.timed_out = true;
        failed(clock, "startup timeout", false);
        assert_eq!(clock.state, State::Failed);
        assert!(manager.ordered("console.service"));
    }

    #[test]
    fn lost_storage_settles_ordering_and_keeps_the_graphical_session() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hatos/degraded");
        let mut manager = manager().unwrap();
        manager.publish_degraded_to(&file);
        manager.activate("graphical.target", true).unwrap();
        manager.units.get_mut("network.service").unwrap().state = State::Active;
        assert!(!manager.ordered("compositor.service"));
        assert!(!manager.ordered("sshd.service"));

        let storage = manager.units.get_mut("storage.service").unwrap();
        storage.detail = "test storage failure\nnext line".into();
        storage.state = State::Failed;
        assert!(manager.ordered("clock.service"));
        assert!(!manager.ordered("compositor.service"));
        manager.units.get_mut("clock.service").unwrap().state = State::Active;
        manager.update_degraded();
        manager.update_degraded();
        assert!(manager.ordered("compositor.service"));
        assert!(manager.ordered("sshd.service"));
        assert!(manager.required_active("compositor.service"));
        assert!(manager.units["compositor.service"].desired);
        assert!(!manager.required_active("multi-user.target"));
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "storage.service: test storage failure next line\n"
        );

        assert!(request(&mut manager, "restart", Some("storage.service")).ok);
        manager.update_degraded();
        assert!(
            file.exists(),
            "the failure must stay visible until the retry succeeds"
        );
        manager.units.get_mut("storage.service").unwrap().state = State::Active;
        manager.update_degraded();
        assert!(!file.exists());
        let journal = manager.journal.lock().unwrap().page(0, None, 20);
        let messages: Vec<_> = journal
            .entries
            .iter()
            .map(|entry| entry.message.as_str())
            .collect();
        assert_eq!(
            messages,
            [
                "storage.service failed; graphical.target continues degraded",
                "storage.service recovered",
            ]
        );
    }

    mod positive {
        use super::*;
        #[test]
        fn poweroff_queues_shutdown_once() {
            let mut m = shutdown_fixture();
            m.activate("t.target", true).unwrap();
            assert!(m.units.values().all(|unit| unit.desired));
            let first = request(&mut m, "poweroff", None);
            assert!(first.ok);
            assert_eq!(first.message, "System shutdown queued");
            assert!(m.units.values().all(|unit| !unit.desired));
            let second = request(&mut m, "poweroff", None);
            assert!(second.ok);
            assert_eq!(second.message, "System shutdown queued");
            let page = m.journal.lock().unwrap().page(0, None, 8);
            assert_eq!(page.entries.len(), 1);
            assert_eq!(page.entries[0].message, "System shutdown requested");
        }
        #[test]
        fn system_events_get_increasing_sequences() {
            let m = shutdown_fixture();
            assert_eq!(m.system_event("first"), 1);
            assert_eq!(m.system_event("second"), 2);
            let page = m.journal.lock().unwrap().page(0, None, 8);
            assert_eq!(page.entries.len(), 2);
            for entry in &page.entries {
                assert_eq!(entry.unit, "hatos-init");
                assert_eq!(entry.pid, 1);
                assert_eq!(entry.stream, "manager");
            }
            assert_eq!(page.entries[0].sequence, 1);
            assert_eq!(page.entries[1].sequence, 2);
        }
        #[test]
        fn logs_accept_the_manager_pseudo_unit_and_page_by_eight() {
            let mut m = shutdown_fixture();
            for _ in 0..10 {
                m.system_event("event");
            }
            let response = request(&mut m, "logs", Some("hatos-init"));
            assert!(response.ok);
            let page = response.journal.unwrap();
            assert_eq!(
                page.entries.iter().map(|e| e.sequence).collect::<Vec<_>>(),
                vec![1, 2, 3, 4, 5, 6, 7, 8]
            );
            assert_eq!(page.cursor, 8);
        }
        #[test]
        fn status_and_logs_still_answer_during_shutdown() {
            let mut m = shutdown_fixture();
            m.activate("t.target", true).unwrap();
            assert!(request(&mut m, "poweroff", None).ok);
            let status = request(&mut m, "status", None);
            assert!(status.ok);
            assert_eq!(status.message, "HATOS PID 1 target=t.target");
            assert_eq!(status.units.len(), 2);
            assert_eq!(status.units[0].name, "a.service");
            assert_eq!(status.units[1].name, "t.target");
            assert!(status.units.iter().all(|unit| !unit.desired));
            let logs = request(&mut m, "logs", Some("hatos-init"));
            assert!(logs.ok);
            assert_eq!(logs.message, "");
            let page = logs.journal.unwrap();
            assert_eq!(page.entries.len(), 1);
            assert_eq!(page.entries[0].message, "System shutdown requested");
        }
        #[test]
        fn isolate_with_a_valid_target_succeeds_before_shutdown() {
            let mut m = shutdown_fixture();
            let response = request(&mut m, "isolate", Some("t.target"));
            assert!(response.ok);
            assert_eq!(
                response.message,
                "operation queued; use status to observe completion"
            );
        }
        #[test]
        fn status_lists_all_units_and_filters_by_name() {
            let mut m = manager().unwrap();
            m.activate("graphical.target", true).unwrap();
            let all = request(&mut m, "status", None);
            assert!(all.ok);
            assert_eq!(all.units.len(), 10);
            assert!(
                all.units
                    .iter()
                    .any(|unit| unit.name == "otel-collector.service" && unit.desired)
            );
            assert!(all.message.contains("target=graphical.target"));
            let one = request(&mut m, "status", Some("sshd.service"));
            assert!(one.ok);
            assert_eq!(one.units.len(), 1);
            assert_eq!(one.units[0].name, "sshd.service");
        }
        #[test]
        fn start_stop_restart_isolate_return_ok_and_queue() {
            let mut m = manager().unwrap();
            for (command, name, desired) in [
                ("start", "sshd.service", true),
                ("stop", "sshd.service", false),
                ("restart", "sshd.service", true),
                ("isolate", "multi-user.target", true),
            ] {
                let response = request(&mut m, command, Some(name));
                assert!(response.ok);
                assert!(response.message.contains("queued"));
                assert_eq!(m.units[name].desired, desired);
            }
        }
        #[test]
        fn oneshot_exit_zero_becomes_active_and_unblocks_requirers() {
            let mut m = synthetic(&[
                (
                    "a.service",
                    service(Kind::Oneshot, Restart::No, &["/bin/true"]),
                ),
                ("b.target", unit(&["a.service"], &[])),
            ]);
            m.activate("b.target", false).unwrap();
            let r = m.units.get_mut("a.service").unwrap();
            r.pid = Some(u32::MAX);
            r.state = State::Starting;
            m.exited(u32::MAX, ExitStatus::from_raw(0));
            assert_eq!(m.units["a.service"].state, State::Active);
            assert_eq!(m.units["a.service"].detail, "completed successfully");
            m.tick();
            assert_eq!(m.units["b.target"].state, State::Active);
        }
        #[test]
        fn target_activates_only_after_all_requirements_are_active() {
            let mut b = unit(&[], &[]);
            b.after = vec!["a.target".into()];
            let mut m = synthetic(&[
                ("a.target", unit(&[], &[])),
                ("b.target", b),
                ("c.target", unit(&["a.target", "b.target"], &[])),
            ]);
            m.activate("c.target", false).unwrap();
            m.units.get_mut("a.target").unwrap().next = Instant::now() + Duration::from_secs(30);
            m.tick();
            assert_eq!(m.units["a.target"].state, State::Inactive);
            assert_eq!(m.units["b.target"].state, State::Inactive);
            assert_eq!(m.units["c.target"].state, State::Inactive);
            m.units.get_mut("a.target").unwrap().state = State::Active;
            m.units.get_mut("b.target").unwrap().next = Instant::now() + Duration::from_secs(30);
            m.tick();
            assert_eq!(m.units["b.target"].state, State::Inactive);
            assert_eq!(m.units["c.target"].state, State::Inactive);
            m.units.get_mut("b.target").unwrap().next = Instant::now();
            m.tick();
            assert_eq!(m.units["b.target"].state, State::Active);
            assert_eq!(m.units["c.target"].state, State::Active);
        }
    }
    mod negative {
        use super::*;
        #[test]
        fn requests_after_shutdown_are_refused() {
            let mut m = shutdown_fixture();
            assert!(request(&mut m, "poweroff", None).ok);
            for (command, unit) in [
                ("start", "a.service"),
                ("stop", "a.service"),
                ("restart", "a.service"),
                ("isolate", "t.target"),
            ] {
                let response = request(&mut m, command, Some(unit));
                assert!(!response.ok, "{command}");
                assert_eq!(response.message, "system is shutting down", "{command}");
            }
        }
        #[test]
        fn poweroff_with_a_unit_argument_is_unknown() {
            let mut m = shutdown_fixture();
            let response = request(&mut m, "poweroff", Some("a.service"));
            assert!(!response.ok);
            assert_eq!(response.message, "unknown command or unit");
        }
        #[test]
        fn logs_for_an_unknown_unit_are_refused() {
            let mut m = shutdown_fixture();
            let response = request(&mut m, "logs", Some("missing.service"));
            assert!(!response.ok);
            assert_eq!(response.message, "unknown unit");
        }
        #[test]
        fn unknown_commands_units_and_missing_arguments() {
            let mut m = manager().unwrap();
            for (command, name) in [
                ("frobnicate", None),
                ("start", None),
                ("stop", Some("nope")),
                ("restart", Some("nope")),
                ("status", Some("nope")),
                ("isolate", Some("console.service")),
            ] {
                let response = request(&mut m, command, name);
                assert!(!response.ok);
                assert_ne!(response.message, "");
                if command == "isolate" {
                    assert!(response.message.contains("isolate requires a target"));
                }
            }
        }
        #[test]
        fn conflicting_units_are_rejected_in_both_directions() {
            for (a_conflicts, b_conflicts) in
                [(&["b.target"][..], &[][..]), (&[][..], &["a.target"][..])]
            {
                let mut m = synthetic(&[
                    ("a.target", unit(&[], a_conflicts)),
                    ("b.target", unit(&[], b_conflicts)),
                    ("all.target", unit(&["a.target", "b.target"], &[])),
                ]);
                assert!(m.activate("all.target", false).is_err());
                assert!(m.units.values().all(|r| !r.desired));
            }
        }
        #[test]
        fn missing_executable_hits_the_start_limit_without_ever_starting() {
            let mut m = synthetic(&[(
                "a.service",
                service(Kind::Simple, Restart::Always, &["/nonexistent/x"]),
            )]);
            m.activate("a.service", false).unwrap();
            for _ in 0..6 {
                m.tick();
            }
            let r = &m.units["a.service"];
            assert_eq!(r.state, State::Failed);
            assert!(r.detail.contains("start limit"));
            assert_eq!(r.starts, 0);
        }
        #[test]
        fn notify_service_that_exits_before_ready_is_failed() {
            let mut m = synthetic(&[(
                "a.service",
                service(Kind::Notify, Restart::No, &["/bin/false"]),
            )]);
            let r = m.units.get_mut("a.service").unwrap();
            r.desired = true;
            r.state = State::Starting;
            r.pid = Some(u32::MAX);
            m.exited(u32::MAX, ExitStatus::from_raw(1 << 8));
            assert_eq!(m.units["a.service"].state, State::Failed);
            assert!(m.units["a.service"].pid.is_none());
        }
        #[test]
        fn notify_successful_exit_before_ready_is_not_active() {
            let mut m = synthetic(&[(
                "a.service",
                service(Kind::Notify, Restart::No, &["/bin/true"]),
            )]);
            let r = m.units.get_mut("a.service").unwrap();
            r.desired = true;
            r.state = State::Starting;
            r.pid = Some(u32::MAX);
            m.exited(u32::MAX, ExitStatus::from_raw(0));
            assert_eq!(m.units["a.service"].state, State::Inactive);
            assert!(!m.units["a.service"].desired);
            assert!(m.units["a.service"].pid.is_none());
        }
        #[test]
        fn oneshot_nonzero_exit_with_on_failure_schedules_restart() {
            let mut m = synthetic(&[(
                "a.service",
                service(Kind::Oneshot, Restart::OnFailure, &["/bin/false"]),
            )]);
            let r = m.units.get_mut("a.service").unwrap();
            r.desired = true;
            r.state = State::Starting;
            r.pid = Some(u32::MAX);
            m.exited(u32::MAX, ExitStatus::from_raw(1 << 8));
            let r = &m.units["a.service"];
            assert_eq!(r.state, State::Inactive);
            assert!(r.desired);
            assert!(r.detail.contains("restart scheduled"));
        }
        #[test]
        fn ready_must_be_exactly_ready_equals_one() {
            for bytes in [
                &b"READY=1\n"[..],
                &b"READY=1 "[..],
                &b"ready=1"[..],
                &b""[..],
            ] {
                let mut m = manager().unwrap();
                let r = m.units.get_mut("sshd.service").unwrap();
                let (tx, rx) = UnixDatagram::pair().unwrap();
                rx.set_nonblocking(true).unwrap();
                r.notify = Some(rx);
                r.state = State::Starting;
                r.deadline = Instant::now() + Duration::from_secs(30);
                tx.send(bytes).unwrap();
                advance(r);
                assert_eq!(r.state, State::Starting);
            }
        }
    }
    mod robustness {
        use super::*;
        #[test]
        fn shutdown_completes_only_after_every_process_exits() {
            let mut m = synthetic(&[
                (
                    "a.service",
                    service(Kind::Simple, Restart::No, &["/bin/true"]),
                ),
                (
                    "b.service",
                    service(Kind::Simple, Restart::No, &["/bin/true"]),
                ),
            ]);
            // Both values are outside i32, so group signalling rejects them before the syscall.
            let first = u32::MAX;
            let second = u32::MAX - 1;
            m.units.get_mut("a.service").unwrap().pid = Some(first);
            m.units.get_mut("b.service").unwrap().pid = Some(second);
            assert!(request(&mut m, "poweroff", None).ok);
            assert!(!m.shutdown_complete());
            m.exited(first, ExitStatus::from_raw(0));
            assert!(!m.shutdown_complete());
            m.exited(second, ExitStatus::from_raw(0));
            assert!(m.shutdown_complete());
        }
        #[test]
        fn exit_of_an_unknown_pid_is_ignored() {
            let mut m = manager().unwrap();
            m.activate("graphical.target", true).unwrap();
            let before = serde_json::to_string(&request(&mut m, "status", None)).unwrap();
            m.exited(u32::MAX, ExitStatus::from_raw(0));
            assert_eq!(
                before,
                serde_json::to_string(&request(&mut m, "status", None)).unwrap()
            );
        }
        struct Fixture {
            directory: std::path::PathBuf,
            pid: Option<u32>,
        }
        impl Drop for Fixture {
            fn drop(&mut self) {
                if let Some(pid) = self.pid {
                    let _ = process::signal_group(pid, true);
                    let _ = process::reap();
                }
                let _ = std::fs::remove_dir_all(&self.directory);
            }
        }
        fn alive(pid: u32) -> bool {
            match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                Ok(stat) => {
                    let state = stat
                        .rsplit_once(')')
                        .expect("proc stat command")
                        .1
                        .trim_start()
                        .chars()
                        .next()
                        .expect("proc stat state");
                    state != 'Z'
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                Err(error) => panic!("cannot inspect process {pid}: {error}"),
            }
        }
        #[test]
        fn sigterm_ignoring_service_is_killed_at_the_deadline_with_its_children() {
            let directory =
                std::env::temp_dir().join(format!("hatos-init-deadline-{}", std::process::id()));
            std::fs::create_dir(&directory).unwrap();
            let mut fixture = Fixture {
                directory,
                pid: None,
            };
            let handshake = fixture.directory.join("ready");
            let path = handshake.to_str().unwrap();
            let mut m = synthetic(&[(
                "a.service",
                service(
                    Kind::Simple,
                    Restart::No,
                    &[
                        "/bin/sh",
                        "-c",
                        "trap \"\" TERM; sleep 30 & printf '%s %s\\n' \"$$\" \"$!\" > \"$1\"; wait",
                        "fixture",
                        path,
                    ],
                ),
            )]);
            m.activate("a.service", false).unwrap();
            m.tick();
            let pid = m.units["a.service"].pid.unwrap();
            fixture.pid = Some(pid);
            let limit = Instant::now() + Duration::from_secs(3);
            let pids = loop {
                if let Ok(contents) = std::fs::read_to_string(&handshake) {
                    let pids: Vec<u32> = contents
                        .split_whitespace()
                        .filter_map(|p| p.parse().ok())
                        .collect();
                    if pids.len() == 2 {
                        break pids;
                    }
                }
                assert!(Instant::now() < limit, "fixture did not signal readiness");
                std::thread::sleep(Duration::from_millis(5));
            };
            assert_eq!(pids[0], pid);
            assert!(
                pids.iter().all(|&p| alive(p)),
                "fixture processes must be alive before stop"
            );
            m.request_stop("a.service");
            m.tick();
            assert_eq!(m.units["a.service"].state, State::Stopping);
            let term_check_until = Instant::now() + Duration::from_millis(50);
            while Instant::now() < term_check_until {
                assert!(
                    pids.iter().all(|&p| alive(p)),
                    "processes must survive TERM"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            let r = m.units.get_mut("a.service").unwrap();
            r.deadline = Instant::now();
            advance(r);
            let limit = Instant::now() + Duration::from_secs(3);
            loop {
                if pids.iter().all(|&p| !alive(p)) {
                    break;
                }
                assert!(
                    Instant::now() < limit,
                    "fixture processes did not terminate"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            fixture.pid = None;
            while let Some((p, status)) = process::reap().unwrap() {
                m.exited(p, status);
            }
            assert_eq!(m.units["a.service"].state, State::Inactive);
        }
        proptest! {
            #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]
            #[test]
            fn state_invariants_hold_for_random_operation_sequences(ops in prop::collection::vec((0u8..4, 0usize..6), 0..=20)) {
                let names = ["a.target", "b.target", "c.target", "d.target", "e.target", "f.target"];
                let expected: [&[&str]; 6] = [
                    &["a.target"],
                    &["a.target", "b.target"],
                    &["a.target", "b.target", "c.target"],
                    &["d.target"],
                    &["d.target", "e.target"],
                    &["f.target"],
                ];
                let mut m = synthetic(&[(names[0], unit(&[], &[])), (names[1], unit(&[names[0]], &[])), (names[2], unit(&[names[1]], &[])), (names[3], unit(&[], &[names[1]])), (names[4], unit(&[names[3]], &[])), (names[5], unit(&[], &[]))]);
                for (op, index) in ops {
                    let name = names[index]; let cmd = ["start", "stop", "restart", "isolate"][usize::from(op)];
                    let result = request(&mut m, cmd, Some(name));
                    if cmd == "stop" {
                        for (other, dependencies) in names.iter().zip(expected) { if dependencies.contains(&name) { prop_assert!(!m.units[*other].desired); } }
                    }
                    if cmd == "start" && result.ok { for dep in expected[index] { prop_assert!(m.units[*dep].desired); } }
                    if result.ok && cmd != "stop" { for r in m.units.values() { for conflict in &r.unit.conflicts { prop_assert!(!(r.desired && m.units[conflict].desired)); } } }
                }
            }
        }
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

    #[test]
    fn spawned_services_receive_xdg_environment() -> io::Result<()> {
        let unit = Unit {
            description: "xdg env check".into(),
            requires: vec![],
            after: vec![],
            conflicts: vec![],
            service: Some(hatos_service::Service {
                exec: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf '%s|%s|%s|%s|%s|%s|%s\\n' \"$XDG_RUNTIME_DIR\" \"$XDG_CONFIG_HOME\" \"$XDG_DATA_HOME\" \"$XDG_STATE_HOME\" \"$XDG_CACHE_HOME\" \"$XDG_CONFIG_DIRS\" \"$XDG_DATA_DIRS\"".into(),
                ],
                kind: Kind::Oneshot,
                restart: Restart::No,
                restart_ms: 1,
                timeout_start_ms: 5_000,
                console: false,
            }),
        };
        let dir = tempfile::tempdir()?;
        let mut manager = Manager::new(BTreeMap::from([("test.service".into(), unit)]), dir.path());
        manager.activate("test.service", false)?;
        drive_until(&mut manager, State::Active)?;
        let page = manager.journal.lock().expect("journal available").page(
            0,
            Some("test.service"),
            CONTROL_PAGE_SIZE,
        );
        let expected_dirs =
            hatos_xdg::BaseDirs::resolve_guest(&hatos_xdg::default_guest_home(), 0, |key| {
                std::env::var_os(key)
            });
        let expected = format!(
            "{}|{}|{}|{}|{}|{}|{}",
            expected_dirs.runtime_dir_or_default(0).display(),
            expected_dirs.config_home.display(),
            expected_dirs.data_home.display(),
            expected_dirs.state_home.display(),
            expected_dirs.cache_home.display(),
            expected_dirs
                .config_dirs
                .iter()
                .map(|p| p.to_string_lossy())
                .collect::<Vec<_>>()
                .join(":"),
            expected_dirs
                .data_dirs
                .iter()
                .map(|p| p.to_string_lossy())
                .collect::<Vec<_>>()
                .join(":"),
        );
        assert!(
            page.entries
                .iter()
                .any(|entry| entry.stream == "stdout" && entry.message == expected),
            "expected {expected} in {:?}",
            page.entries
        );
        Ok(())
    }
}
