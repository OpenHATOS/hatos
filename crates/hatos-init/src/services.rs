//! Small service supervisor; one-shot network configuration and persistent SSH/UI.
use std::{
    io,
    os::unix::process::ExitStatusExt,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};
struct Service {
    program: &'static str,
    foreground: bool,
    once: bool,
    child: Option<Child>,
    completed: bool,
    retry: Instant,
}
impl Service {
    fn new(program: &'static str, foreground: bool, once: bool) -> Self {
        Self {
            program,
            foreground,
            once,
            child: None,
            completed: false,
            retry: Instant::now(),
        }
    }
    fn start(&mut self) {
        if self.completed || self.child.is_some() || Instant::now() < self.retry {
            return;
        }
        let mut command = Command::new(self.program);
        command.stdin(if self.foreground {
            Stdio::inherit()
        } else {
            Stdio::null()
        });
        match command.spawn() {
            Ok(child) => {
                eprintln!(
                    "HATOS init PID 1 starting {} pid={}",
                    self.program,
                    child.id()
                );
                self.child = Some(child);
            }
            Err(error) => {
                eprintln!("{}: {error}", self.program);
                self.retry = Instant::now() + Duration::from_secs(1);
            }
        }
    }
    fn exited(&mut self, pid: u32, status: ExitStatus) {
        if self.child.as_ref().is_none_or(|child| child.id() != pid) {
            return;
        }
        self.child = None;
        self.completed = self.once && status.success();
        self.retry = Instant::now() + Duration::from_secs(1);
        eprintln!("{} exited: {status}", self.program);
    }
}
#[expect(
    unsafe_code,
    reason = "PID 1 must reap tracked service children and adopted orphans"
)]
fn reap() -> io::Result<Option<(u32, ExitStatus)>> {
    let mut status = 0;
    // SAFETY: status is valid writable storage; WNOHANG never blocks this supervisor.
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
pub fn run(gui: bool) -> ! {
    let mut services = [
        Service::new(
            if gui {
                "/bin/hatos-compositor"
            } else {
                "/bin/hatos-shell"
            },
            true,
            false,
        ),
        Service::new("/bin/hatos-net", false, true),
        Service::new("/bin/hatos-sshd", false, false),
    ];
    loop {
        for service in &mut services {
            service.start();
        }
        loop {
            match reap() {
                Ok(Some((pid, status))) => {
                    for service in &mut services {
                        service.exited(pid, status);
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    eprintln!("reaping children: {error}");
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
