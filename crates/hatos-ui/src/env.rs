use std::{
    cell::RefCell,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::PathBuf,
    rc::Rc,
};

#[derive(Clone)]
pub struct Env {
    pub run_dir: PathBuf,
    pub proc_dir: PathBuf,
    pub files_root: PathBuf,
    pub shell: PathBuf,
    pub serial: Rc<RefCell<dyn Write>>,
}

impl Env {
    pub fn guest() -> Self {
        let serial: Box<dyn Write> = OpenOptions::new()
            .write(true)
            .open("/dev/ttyAMA0")
            .map_or_else(
                |_| Box::new(io::sink()) as Box<dyn Write>,
                |file| Box::new(file),
            );
        Self {
            run_dir: "/run/hatos".into(),
            proc_dir: "/proc".into(),
            files_root: "/".into(),
            shell: "/bin/brush".into(),
            serial: Rc::new(RefCell::new(serial)),
        }
    }
    pub fn launch_socket(&self) -> PathBuf {
        self.run_dir.join("launch")
    }
    pub fn running(&self) -> String {
        fs::read_to_string(self.run_dir.join("running")).unwrap_or_default()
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
        let _ = writeln!(self.serial.borrow_mut(), "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::Env;
    use std::{cell::RefCell, path::Path, rc::Rc};

    #[test]
    fn guest_env_uses_current_paths() {
        let env = Env::guest();
        assert_eq!(env.launch_socket(), Path::new("/run/hatos/launch"));
        assert_eq!(env.proc_dir, Path::new("/proc"));
        assert_eq!(env.files_root, Path::new("/"));
        assert_eq!(env.shell, Path::new("/bin/brush"));
    }

    #[test]
    fn missing_files_read_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = Env::guest();
        env.run_dir = dir.path().into();
        env.proc_dir = dir.path().into();
        assert_eq!(env.running(), "");
        assert_eq!(env.uptime(), None);
    }

    #[test]
    fn serial_line_appends_newline() {
        let output = Rc::new(RefCell::new(Vec::new()));
        let mut env = Env::guest();
        env.serial = output.clone();
        env.serial_line("X");
        assert_eq!(*output.borrow(), b"X\n");
    }
}
