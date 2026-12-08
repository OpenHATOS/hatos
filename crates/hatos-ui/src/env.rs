use hatos_graphics::{
    Rect,
    accessibility::{AccessibilitySettings, FocusTarget, write_focus_file},
};
use std::{
    cell::RefCell,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::PathBuf,
    rc::Rc,
};

struct SerialWriter<F> {
    open: F,
}
impl<F> SerialWriter<F> {
    fn new(open: F) -> Self {
        Self { open }
    }
}
impl<F: FnMut() -> io::Result<Box<dyn Write>>> Write for SerialWriter<F> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Ok(mut serial) = (self.open)() {
            let _ = serial.write_all(bytes);
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone)]
pub struct Env {
    pub run_dir: PathBuf,
    pub system_run_dir: PathBuf,
    pub proc_dir: PathBuf,
    pub files_root: PathBuf,
    pub shell: PathBuf,
    pub shell_args: Vec<String>,
    pub serial: Rc<RefCell<dyn Write>>,
    pub persistent_a11y_dir: Option<PathBuf>,
    #[cfg(test)]
    pub search_control: Option<Rc<RefCell<crate::harness::SearchControl>>>,
}

impl Env {
    pub fn guest() -> Self {
        Self::guest_from(|key| std::env::var_os(key))
    }

    pub fn guest_from<F>(lookup: F) -> Self
    where
        F: FnMut(&str) -> Option<std::ffi::OsString>,
    {
        let uid = hatos_xdg::current_uid();
        let dirs =
            hatos_xdg::BaseDirs::resolve_guest(&hatos_xdg::default_guest_home(), uid, lookup);
        let serial = SerialWriter::new(|| {
            OpenOptions::new()
                .write(true)
                .open("/dev/ttyAMA0")
                .map(|file| Box::new(file) as Box<dyn Write>)
        });
        Self {
            run_dir: dirs.runtime_dir_or_default(uid),
            system_run_dir: "/run/hatos".into(),
            proc_dir: "/proc".into(),
            files_root: "/".into(),
            shell: "/bin/brush".into(),
            shell_args: ["--noprofile", "--norc", "--no-config", "--input-backend=vt"]
                .into_iter()
                .map(String::from)
                .collect(),
            serial: Rc::new(RefCell::new(serial)),
            persistent_a11y_dir: Some("/etc/local/hatos".into()),
            #[cfg(test)]
            search_control: None,
        }
    }
    pub fn launch_socket(&self) -> PathBuf {
        self.run_dir.join("launch")
    }
    pub fn running(&self) -> String {
        fs::read_to_string(self.run_dir.join("running")).unwrap_or_default()
    }
    pub fn storage_unavailable(&self) -> bool {
        fs::read_to_string(self.system_run_dir.join("degraded")).is_ok_and(|text| {
            text.lines()
                .any(|line| line.starts_with("storage.service: "))
        })
    }
    pub fn rejected(&self) -> String {
        fs::read_to_string(self.run_dir.join("rejected")).unwrap_or_default()
    }
    pub fn uptime(&self) -> Option<String> {
        fs::read_to_string(self.proc_dir.join("uptime")).ok()
    }
    pub fn kernel_version(&self) -> String {
        fs::read_to_string(self.proc_dir.join("version")).unwrap_or_default()
    }
    pub fn serial_line(&self, line: &str) {
        let _ = self
            .serial
            .borrow_mut()
            .write_all(format!("{line}\n").as_bytes());
    }
    #[must_use]
    pub fn load_accessibility(&self) -> AccessibilitySettings {
        AccessibilitySettings::load_from_dir(&self.run_dir, self.persistent_a11y_dir.as_deref())
    }
    /// # Errors
    /// Returns an error if saving runtime accessibility settings fails.
    pub fn save_accessibility(&self, settings: AccessibilitySettings) -> io::Result<()> {
        settings.save_to_dir(&self.run_dir, self.persistent_a11y_dir.as_deref())
    }
    pub fn write_focus(&self, rect: Rect) {
        let target = FocusTarget {
            pid: std::process::id(),
            rect,
        };
        let _ = write_focus_file(&self.run_dir, target);
    }
}

#[cfg(test)]
mod tests {
    use super::Env;
    use std::{cell::RefCell, path::Path, rc::Rc};

    fn test_env(run: impl Into<std::path::PathBuf>, proc: impl Into<std::path::PathBuf>) -> Env {
        let run = run.into();
        Env {
            system_run_dir: run.clone(),
            run_dir: run,
            proc_dir: proc.into(),
            files_root: "/".into(),
            shell: "/bin/brush".into(),
            shell_args: ["--noprofile", "--norc", "--no-config", "--input-backend=vt"]
                .into_iter()
                .map(String::from)
                .collect(),
            serial: Rc::new(RefCell::new(Vec::<u8>::new())),
            persistent_a11y_dir: None,
            search_control: None,
        }
    }
    #[test]
    fn explicit_env_uses_configured_paths() {
        let env = test_env("/run/hatos", "/proc");
        assert_eq!(env.launch_socket(), Path::new("/run/hatos/launch"));
        assert_eq!(env.proc_dir, Path::new("/proc"));
        assert_eq!(env.files_root, Path::new("/"));
        assert_eq!(env.shell, Path::new("/bin/brush"));
    }

    #[test]
    fn missing_files_read_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let env = test_env(dir.path(), dir.path());
        assert_eq!(env.running(), "");
        assert_eq!(env.uptime(), None);
    }

    #[test]
    fn serial_line_appends_newline() {
        let output = Rc::new(RefCell::new(Vec::new()));
        let mut env = test_env("/tmp/run", "/tmp/proc");
        env.serial = output.clone();
        env.serial_line("X");
        assert_eq!(*output.borrow(), b"X\n");
    }
    #[test]
    fn guest_writer_retries_open_for_each_complete_marker() {
        let output = Rc::new(RefCell::new(Vec::<u8>::new()));
        let attempts = Rc::new(std::cell::Cell::new(0));
        let writer = super::SerialWriter::new({
            let output = output.clone();
            let attempts = attempts.clone();
            move || {
                attempts.set(attempts.get() + 1);
                if attempts.get() == 1 {
                    Err(std::io::Error::other("unavailable"))
                } else {
                    Ok(Box::new(SharedWriter(output.clone())) as Box<dyn std::io::Write>)
                }
            }
        });
        let env = Env {
            run_dir: "/tmp/run".into(),
            system_run_dir: "/tmp/system-run".into(),
            proc_dir: "/tmp/proc".into(),
            files_root: "/tmp/files".into(),
            shell: "/bin/sh".into(),
            shell_args: vec!["-i".into()],
            serial: Rc::new(RefCell::new(writer)),
            persistent_a11y_dir: None,
            search_control: None,
        };
        env.serial_line("first");
        env.serial_line("second");
        assert_eq!(attempts.get(), 2);
        assert_eq!(*output.borrow(), b"second\n");
    }
    struct SharedWriter(Rc<RefCell<Vec<u8>>>);
    impl std::io::Write for SharedWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn injected_directories_read_distinct_files() {
        let dir = tempfile::tempdir().unwrap();
        let (env, _) = crate::harness::fixture_env(dir.path());
        std::fs::write(env.run_dir.join("running"), "notes 123\n").unwrap();
        std::fs::write(env.run_dir.join("rejected"), "clock\n").unwrap();
        assert_eq!(env.running(), "notes 123\n");
        assert_eq!(env.rejected(), "clock\n");
        assert_eq!(env.uptime().as_deref(), Some("3661.42 100.00\n"));
        assert_eq!(env.kernel_version(), "Linux version test\n");
    }

    #[test]
    fn guest_env_honors_xdg_runtime_dir_while_keeping_system_run_dir() {
        let env = Env::guest_from(|key| match key {
            "XDG_RUNTIME_DIR" => Some("/run/user/1000".into()),
            _ => None,
        });
        assert_eq!(env.run_dir, Path::new("/run/user/1000"));
        assert_eq!(env.launch_socket(), Path::new("/run/user/1000/launch"));
        assert_eq!(env.system_run_dir, Path::new("/run/hatos"));
    }
}
