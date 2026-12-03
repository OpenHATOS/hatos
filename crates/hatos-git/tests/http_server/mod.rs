//! Loopback smart HTTP fixture backed by the host Git CGI implementation.
#[path = "../test_env/mod.rs"]
pub(super) mod test_env;
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use test_env::IsolatedCommand;
pub struct Server {
    pub url: String,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}
impl Server {
    pub fn new(root: PathBuf) -> Self {
        Self::start(root, None)
    }
    #[allow(dead_code)]
    pub fn paused(
        root: PathBuf,
    ) -> (
        Self,
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        (
            Self::start(root, Some((ready_tx, resume_rx))),
            ready_rx,
            resume_tx,
        )
    }
    fn start(
        root: PathBuf,
        mut gate: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/r.git", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let worker = thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        if let Some((ready, resume)) = gate.take() {
                            let _ = ready.send(());
                            let _ = resume.recv_timeout(Duration::from_secs(10));
                        }
                        stream
                            .set_read_timeout(Some(Duration::from_secs(10)))
                            .unwrap();
                        stream
                            .set_write_timeout(Some(Duration::from_secs(10)))
                            .unwrap();
                        let mut data = Vec::new();
                        let mut buf = [0u8; 4096];
                        let end = loop {
                            match stream.read(&mut buf) {
                                Ok(0) | Err(_) => break None,
                                Ok(n) => {
                                    data.extend_from_slice(&buf[..n]);
                                    if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n")
                                    {
                                        break Some(i + 4);
                                    }
                                }
                            }
                        };
                        let Some(end) = end else {
                            continue;
                        };
                        let header = String::from_utf8_lossy(&data[..end]);
                        let mut lines = header.lines();
                        let parts: Vec<_> = lines.next().unwrap_or("").split_whitespace().collect();
                        if parts.len() < 2 {
                            continue;
                        }
                        let (path, query) = parts[1].split_once('?').unwrap_or((parts[1], ""));
                        let mut length = 0usize;
                        let mut content_type = String::new();
                        let mut protocol = String::new();
                        for line in lines {
                            if let Some((key, value)) = line.split_once(':') {
                                match key.to_ascii_lowercase().as_str() {
                                    "content-length" => length = value.trim().parse().unwrap_or(0),
                                    "content-type" => value.trim().clone_into(&mut content_type),
                                    "git-protocol" => value.trim().clone_into(&mut protocol),
                                    _ => (),
                                }
                            }
                        }
                        let method = parts[0].to_owned();
                        let path = path.to_owned();
                        let query = query.to_owned();
                        drop(header);
                        while data.len() - end < length {
                            match stream.read(&mut buf) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => data.extend_from_slice(&buf[..n]),
                            }
                        }
                        let mut child = Command::new("timeout")
                            .args(["20s", "git"])
                            .arg("http-backend")
                            .isolated_env()
                            .env("PATH", "/usr/bin:/bin")
                            .env("GIT_PROJECT_ROOT", &root)
                            .env("GIT_HTTP_EXPORT_ALL", "1")
                            .env("REQUEST_METHOD", method)
                            .env("PATH_INFO", path)
                            .env("QUERY_STRING", query)
                            .env("CONTENT_TYPE", content_type)
                            .env("CONTENT_LENGTH", length.to_string())
                            .env("HTTP_GIT_PROTOCOL", protocol)
                            .stdin(Stdio::piped())
                            .stdout(Stdio::piped())
                            .spawn()
                            .unwrap();
                        child.stdin.take().unwrap().write_all(&data[end..]).unwrap();
                        let output = child.wait_with_output().unwrap();
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n");
                        let _ = stream.write_all(&output.stdout);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url,
            stop,
            worker: Some(worker),
        }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.worker.take().unwrap().join().unwrap();
    }
}
