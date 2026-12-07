#![allow(dead_code)] // Later characterization tasks consume the full interface.
pub mod geometry;
mod iced;
use crate::env::Env;
pub use iced::IcedHarness;
use std::{cell::RefCell, fs, os::unix::net::UnixDatagram, path::Path, rc::Rc, time::Duration};

pub struct Snapshot {
    pub mode: String,
    pub title: String,
    pub entries: Vec<(String, Option<String>)>,
    pub selected: usize,
    pub launch_status: String,
    pub details: String,
    pub note: String,
    pub big_value: String,
    pub readings: Vec<(String, String, bool)>,
    pub reading_fractions: Vec<f32>,
    pub terminal_rows: Vec<String>,
    pub terminal_status: String,
    pub cursor: Option<(u16, u16)>,
    pub files_searching: bool,
    pub files_path: String,
    pub files_query: String,
}
pub struct Frame {
    pub pixels: Vec<u16>,
    pub damaged: bool,
}
pub trait UiHarness {
    fn start(role: &str, env: Env) -> Self
    where
        Self: Sized;
    fn key(&mut self, evdev: u16, down: bool);
    fn type_text(&mut self, text: &str);
    fn click(&mut self, x: f32, y: f32);
    fn scroll(&mut self, x: f32, y: f32, dy: f32);
    fn set_active(&mut self, active: bool);
    fn set_gauges(&mut self, fractions: [f32; 4], available: [bool; 4]);
    fn advance(&mut self, by: Duration);
    fn wait_for_progress(&mut self, timeout: Duration);
    fn frame(&mut self) -> Frame;
    fn snapshot(&self) -> Snapshot;
}
pub fn fixture_env(dir: &Path) -> (Env, Rc<RefCell<Vec<u8>>>) {
    let run_dir = dir.join("run");
    let system_run_dir = dir.join("system-run");
    let proc_dir = dir.join("proc");
    let files_root = dir.join("files");
    for path in [
        &run_dir,
        &system_run_dir,
        &proc_dir,
        &files_root,
        &files_root.join("beta"),
    ] {
        fs::create_dir_all(path).unwrap();
    }
    fs::write(proc_dir.join("uptime"), "3661.42 100.00\n").unwrap();
    fs::write(proc_dir.join("version"), "Linux version test\n").unwrap();
    for file in ["alpha.txt", "beta/gamma.rs", "zeta.md"] {
        fs::write(files_root.join(file), "").unwrap();
    }
    let shell = dir.join("fixture-shell");
    fs::write(
        &shell,
        "#!/bin/sh\nunset ENV BASH_ENV\nexport LC_ALL=C\nexport PS1='hatos> '\nexec /bin/sh -i\n",
    )
    .unwrap();
    let serial = Rc::new(RefCell::new(Vec::new()));
    (
        Env {
            run_dir,
            system_run_dir,
            proc_dir,
            files_root,
            shell: "/bin/sh".into(),
            shell_args: vec![shell.to_string_lossy().into_owned()],
            serial: serial.clone(),
            persistent_a11y_dir: None,
            search_control: None,
        },
        serial,
    )
}
#[derive(Default)]
pub struct SearchControl {
    pub requests: Vec<(String, String)>,
    pub pending: std::collections::VecDeque<std::sync::mpsc::Sender<String>>,
}
impl SearchControl {
    pub fn complete(&mut self, result: &str) {
        self.pending
            .pop_front()
            .unwrap()
            .send(result.into())
            .unwrap();
    }
}
pub fn controlled_search(env: &mut Env) -> Rc<RefCell<SearchControl>> {
    let control = Rc::new(RefCell::new(SearchControl::default()));
    env.search_control = Some(control.clone());
    control
}
pub fn unix_listener(dir: &Path) -> UnixDatagram {
    let socket = UnixDatagram::bind(dir.join("run/launch")).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    socket
}
pub fn run_until(
    h: &mut impl UiHarness,
    limit: Duration,
    done: impl Fn(&Snapshot) -> bool,
) -> bool {
    let start = std::time::Instant::now();
    loop {
        if done(&h.snapshot()) {
            return true;
        }
        let Some(remaining) = limit.checked_sub(start.elapsed()) else {
            return false;
        };
        if remaining.is_zero() {
            return false;
        }
        h.advance(Duration::from_millis(16));
        if done(&h.snapshot()) {
            return true;
        }
        h.wait_for_progress(remaining.min(Duration::from_millis(16)));
    }
}
fn wait_for_shell_prompt(harness: &mut impl UiHarness) {
    assert!(
        run_until(harness, Duration::from_secs(3), |snapshot| snapshot
            .terminal_rows
            .iter()
            .any(|row| row.contains("hatos>"))),
        "Console did not reach its fixture prompt: {:?}",
        harness.snapshot().terminal_rows,
    );
}
#[test]
fn iced_harness_renders_a_frame() {
    let dir = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(dir.path());
    let mut harness = IcedHarness::start("launcher", env);
    assert_eq!(harness.frame().pixels.len(), 1024 * 768);
}
#[test]
fn snapshot_reports_role() {
    let dir = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(dir.path());
    let harness = IcedHarness::start("clock", env);
    assert_eq!(harness.snapshot().mode, "clock");
}

#[test]
fn notes_callback_reports_utf8_byte_count() {
    let dir = tempfile::tempdir().unwrap();
    let (env, serial) = fixture_env(dir.path());
    let mut h = IcedHarness::start("notes", env);
    h.frame();
    h.type_text("héllo");
    assert_eq!(&*serial.borrow(), b"NOTES EDIT: 1 bytes\nNOTES EDIT: 3 bytes\nNOTES EDIT: 4 bytes\nNOTES EDIT: 5 bytes\nNOTES EDIT: 6 bytes\n");
}

#[test]
fn telemetry_callback_writes_complete_second_and_third_markers() {
    use std::fmt::Write as _;
    let dir = tempfile::tempdir().unwrap();
    let (env, serial) = fixture_env(dir.path());
    let mut h = IcedHarness::start("monitor", env);
    h.advance(Duration::from_secs(1));
    let mut expected = String::new();
    for count in 2..=3 {
        h.advance(Duration::from_secs(1));
        let report = h
            .snapshot()
            .readings
            .iter()
            .map(|(title, value, available)| format!("{title}={value} ({available})"))
            .collect::<Vec<_>>()
            .join("; ");
        writeln!(expected, "TELEMETRY UPDATE {count}: {report}").unwrap();
    }
    assert_eq!(&*serial.borrow(), expected.as_bytes());
}

#[test]
fn shell_fixture_runs_and_restarts_interactively() {
    let dir = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(dir.path());
    let mut h = IcedHarness::start("console", env);
    h.frame();
    wait_for_shell_prompt(&mut h);
    h.type_text("echo $((40+2))");
    h.key(28, true);
    assert!(run_until(&mut h, Duration::from_secs(3), |s| s
        .terminal_rows
        .iter()
        .any(|r| r.trim() == "42")));
    h.type_text("exit");
    h.key(28, true);
    assert!(run_until(&mut h, Duration::from_secs(3), |s| s
        .terminal_status
        .contains("Press Enter")));
    h.key(28, true);
    wait_for_shell_prompt(&mut h);
    h.type_text("echo restarted");
    h.key(28, true);
    assert!(run_until(&mut h, Duration::from_secs(3), |s| s
        .terminal_rows
        .iter()
        .any(|r| r.trim() == "restarted")));
}

#[test]
fn inactive_timer_pumping_resumes_on_activation() {
    let dir = tempfile::tempdir().unwrap();
    let (env, serial) = fixture_env(dir.path());
    let mut h = IcedHarness::start("monitor", env);
    h.frame();
    h.set_active(false);
    h.advance(Duration::from_secs(3));
    assert!(serial.borrow().is_empty());
    h.set_active(true);
    h.advance(Duration::from_secs(1));
    assert!(serial.borrow().is_empty());
    h.advance(Duration::from_secs(1));
    assert!(String::from_utf8_lossy(&serial.borrow()).starts_with("TELEMETRY UPDATE 2: "));
}

#[cfg(test)]
mod scenarios;

pub(crate) mod probes;
mod snapshots;

#[test]
fn fixture_shell_uses_system_interpreter() {
    let dir = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(dir.path());
    assert_eq!(env.shell, Path::new("/bin/sh"));
    assert_eq!(
        Path::new(&env.shell_args[0]),
        dir.path().join("fixture-shell")
    );
}
