use crate::{SocketPath, logs::JournalSource};
use hatos_service::{JournalPage, Request, Response};
use std::{
    error::Error,
    io,
    os::unix::{fs::FileTypeExt, net::UnixDatagram},
    path::Path,
    time::Duration,
};
/// How long to wait for the service manager to answer a request.
pub const TIMEOUT: Duration = Duration::from_secs(3);
pub struct Control {
    socket: UnixDatagram,
    _cleanup: SocketPath,
}
impl Control {
    #[cfg(test)]
    pub fn connect(runtime: &Path) -> Result<Self, Box<dyn Error>> {
        Self::connect_with(runtime, TIMEOUT)
    }
    /// Binds this process's client socket under `runtime`, removing only a stale socket left at that path.
    pub fn connect_with(runtime: &Path, timeout: Duration) -> Result<Self, Box<dyn Error>> {
        let path = runtime.join(format!("client-{}.sock", std::process::id()));
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_socket() => match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            },
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("unexpected entry at {}", path.display()),
                )
                .into());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let socket = UnixDatagram::bind(&path)?;
        let cleanup = SocketPath(path);
        socket.set_read_timeout(Some(timeout))?;
        socket.connect(runtime.join("control.sock"))?;
        Ok(Self {
            socket,
            _cleanup: cleanup,
        })
    }
    pub fn query(&self, request: &Request) -> Result<Response, Box<dyn Error>> {
        self.socket.send(&serde_json::to_vec(request)?)?;
        let mut buffer = vec![0; 65_536];
        let size = self.socket.recv(&mut buffer)?;
        let response: Response = serde_json::from_slice(&buffer[..size])?;
        if !response.ok {
            return Err(io::Error::other(response.message).into());
        }
        Ok(response)
    }
}
impl JournalSource for Control {
    fn page(&mut self, cursor: u64, unit: Option<&str>) -> Result<JournalPage, Box<dyn Error>> {
        self.query(&Request {
            command: "logs".into(),
            unit: unit.map(str::to_owned),
            cursor,
        })?
        .journal
        .ok_or_else(|| "missing journal page".into())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::logs::{self, Clock, Filter, LogOptions};
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        thread,
    };
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    struct ClockStub;
    impl Clock for ClockStub {
        fn now_ms(&mut self) -> u64 {
            0
        }
        fn sleep(&mut self) {}
    }
    #[test]
    fn datagram_error_and_cleanup() {
        let dir = std::env::temp_dir().join(format!(
            "hctl-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        let server = UnixDatagram::bind(dir.join("control.sock")).unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let thread = thread::spawn(move || {
            let mut buf = [0; 4096];
            let (n, addr) = server.recv_from(&mut buf).unwrap();
            let request: Request = serde_json::from_slice(&buf[..n]).unwrap();
            assert_eq!(request.unit.as_deref(), Some("missing"));
            assert_eq!(request.command, "logs");
            assert_eq!(request.cursor, 0);
            let response = Response {
                ok: false,
                message: "unknown unit".into(),
                units: vec![],
                journal: None,
            };
            server
                .send_to(
                    &serde_json::to_vec(&response).unwrap(),
                    addr.as_pathname().unwrap(),
                )
                .unwrap();
        });
        let mut control = Control::connect(&dir).unwrap();
        let result = logs::run(
            &mut control,
            &mut ClockStub,
            &LogOptions {
                unit: Some("missing".into()),
                lines: Some(0),
                ..LogOptions::default()
            },
            &Filter::new(&LogOptions::default(), 0).unwrap(),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        let mut diagnostic = Vec::new();
        crate::report_error(result.unwrap_err().as_ref(), &mut diagnostic).unwrap();
        assert_eq!(diagnostic, b"hatosctl: unknown unit\n");
        drop(control);
        thread.join().unwrap();
        assert!(
            !dir.join(format!("client-{}.sock", std::process::id()))
                .exists()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn synthetic_unit_page() {
        let dir = std::env::temp_dir().join(format!(
            "hctl-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        let server = UnixDatagram::bind(dir.join("control.sock")).unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let thread = thread::spawn(move || {
            let mut buf = [0; 4096];
            let (n, addr) = server.recv_from(&mut buf).unwrap();
            let request: Request = serde_json::from_slice(&buf[..n]).unwrap();
            assert_eq!(
                (
                    request.command.as_str(),
                    request.unit.as_deref(),
                    request.cursor
                ),
                ("logs", Some("hatos-init"), 0)
            );
            let response = Response {
                ok: true,
                message: String::new(),
                units: vec![],
                journal: Some(JournalPage {
                    entries: vec![],
                    cursor: 0,
                    latest: 0,
                    skipped: false,
                }),
            };
            server
                .send_to(
                    &serde_json::to_vec(&response).unwrap(),
                    addr.as_pathname().unwrap(),
                )
                .unwrap();
        });
        let mut control = Control::connect(&dir).unwrap();
        assert_eq!(control.page(0, Some("hatos-init")).unwrap().cursor, 0);
        drop(control);
        thread.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
