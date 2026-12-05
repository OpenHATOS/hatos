//! Best-effort forwarding of received log records to the local `OpenObserve`.
//!
//! `SQLite` stays the durable store. The forwarder runs on its own thread behind a bounded
//! queue: a slow or absent `OpenObserve` drops records here (counted and reported once per
//! failure streak) and never delays or fails ingestion.

use crate::store::parse;
use base64::Engine;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    thread,
    time::Duration,
};

const QUEUE_BATCHES: usize = 256;
const STREAM: &str = "hatos_logs";

/// Where and as whom to forward.
pub struct Target {
    base: String,
    org: String,
    auth: String,
}

impl Target {
    /// Build from explicit values.
    #[must_use]
    pub fn new(base: &str, org: &str, email: &str, password: &str) -> Self {
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{email}:{password}"));
        Self {
            base: base.trim_end_matches('/').to_owned(),
            org: org.to_owned(),
            auth: format!("Basic {token}"),
        }
    }

    /// Build from the environment. `None` (forwarding off) when `HATOS_LOGD_OPENOBSERVE=off`
    /// or the credentials file is absent or incomplete.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        if std::env::var("HATOS_LOGD_OPENOBSERVE").is_ok_and(|v| v == "off") {
            return None;
        }
        let (email, password) = read_credentials(&credentials_path())?;
        let upstream =
            std::env::var("HATOS_OTEL_UPSTREAM").unwrap_or_else(|_| "127.0.0.1:5080".to_owned());
        let org = std::env::var("HATOS_OTEL_ORG").unwrap_or_else(|_| "default".to_owned());
        Some(Self::new(
            &format!("http://{upstream}"),
            &org,
            &email,
            &password,
        ))
    }
}

fn read_credentials(path: &Path) -> Option<(String, String)> {
    let text = std::fs::read_to_string(path).ok()?;
    let find = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .map(|v| v.trim().trim_matches('"').to_owned())
            .filter(|v| !v.is_empty())
    };
    Some((find("ZO_ROOT_USER_EMAIL")?, find("ZO_ROOT_USER_PASSWORD")?))
}

fn credentials_path() -> PathBuf {
    if let Some(p) = std::env::var_os("HATOS_OTEL_CREDENTIALS") {
        return p.into();
    }
    let config = std::env::var_os("XDG_CONFIG_HOME").map_or_else(
        || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"),
        PathBuf::from,
    );
    config.join("hatos-openobserve").join("credentials.env")
}

/// Handle used by the receive path; cloning shares one queue.
#[derive(Clone)]
pub struct Forwarder {
    queue: SyncSender<(i64, Vec<Vec<u8>>)>,
}

impl Forwarder {
    /// Start the sender thread.
    ///
    /// # Errors
    /// The thread could not be spawned.
    pub fn start(target: Target) -> std::io::Result<Self> {
        let (queue, rx) = sync_channel(QUEUE_BATCHES);
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .proxy(None)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(3)))
            .timeout_global(Some(Duration::from_secs(10)))
            .build()
            .into();
        thread::Builder::new()
            .name("openobserve-forwarder".into())
            .spawn(move || run(&rx, &target, &agent))?;
        Ok(Self { queue })
    }

    /// Queue a committed batch for forwarding; never blocks. A full queue drops the batch.
    pub fn send(&self, received: i64, frames: &[Vec<u8>]) {
        if let Err(TrySendError::Full(_)) = self.queue.try_send((received, frames.to_vec())) {
            eprintln!("hatos-logd: OpenObserve queue full, batch dropped");
        }
    }
}

/// One JSON document per parseable frame. `_timestamp` is the receive time (microseconds)
/// because guest clocks can be wrong; the guest's own stamp is kept as `guest_timestamp`.
#[must_use]
pub fn records(received_secs: i64, frames: &[Vec<u8>]) -> Vec<Value> {
    frames
        .iter()
        .filter_map(|frame| parse(frame).ok())
        .map(|log| {
            json!({
                "_timestamp": received_secs.saturating_mul(1_000_000),
                "guest_timestamp": log.timestamp,
                "host_name": log.host,
                "unit": log.unit,
                "pid": log.pid,
                "kind": log.kind,
                "message": log.message,
                "sequence": log.sequence,
            })
        })
        .collect()
}

fn post(target: &Target, agent: &ureq::Agent, body: &[Value]) -> Result<(), String> {
    let response = agent
        .post(&format!(
            "{}/api/{}/{STREAM}/_json",
            target.base, target.org
        ))
        .header("Authorization", &target.auth)
        .header("Content-Type", "application/json")
        .send(serde_json::to_string(body).map_err(|_| "encode".to_owned())?)
        .map_err(|_| "unreachable".to_owned())?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(format!("HTTP {status}"))
    }
}

fn run(rx: &Receiver<(i64, Vec<Vec<u8>>)>, target: &Target, agent: &ureq::Agent) {
    let mut failing = false;
    while let Ok((received, frames)) = rx.recv() {
        let body = records(received, &frames);
        if body.is_empty() {
            continue;
        }
        match post(target, agent, &body) {
            Ok(()) => {
                if failing {
                    eprintln!("hatos-logd: OpenObserve forwarding recovered");
                    failing = false;
                }
            }
            Err(reason) if !failing => {
                eprintln!(
                    "hatos-logd: OpenObserve forwarding failed ({reason}); dropping until it recovers"
                );
                failing = true;
            }
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::mpsc,
    };

    /// A frame as the store receives it: the RFC 5424 body without the octet-count prefix.
    fn frame(sequence: u32, message: &str) -> Vec<u8> {
        format!(
            "<14>1 2023-11-14T22:13:20.000Z hatos-00112233445566778899aabbccddeeff sshd.service 42 stdout [meta sequenceId=\"{sequence}\"] {message}"
        )
        .into_bytes()
    }

    /// A one-shot upstream: answers `status`, sends the request text back on the channel.
    fn upstream(status: u16) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut data = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = socket.read(&mut buf).unwrap();
                data.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&data).into_owned();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length: ")
                                .map(str::to_owned)
                        })
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if body.len() >= length {
                        break;
                    }
                }
            }
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                    )
                    .as_bytes(),
                )
                .unwrap();
            tx.send(String::from_utf8_lossy(&data).into_owned())
                .unwrap();
        });
        (base, rx)
    }

    #[test]
    fn records_carry_receive_time_and_fields() {
        let docs = records(1_700_000_100, &[frame(7, "hello world")]);
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0]["_timestamp"], 1_700_000_100_000_000_i64);
        assert_eq!(docs[0]["guest_timestamp"], "2023-11-14T22:13:20.000Z");
        assert_eq!(docs[0]["unit"], "sshd.service");
        assert_eq!(docs[0]["message"], "hello world");
        assert_eq!(docs[0]["sequence"], 7);
        assert_eq!(
            docs[0]["host_name"],
            "hatos-00112233445566778899aabbccddeeff"
        );
    }

    #[test]
    fn unparseable_frames_are_skipped() {
        assert_eq!(records(1, &[b"garbage".to_vec()]).len(), 0);
    }

    #[test]
    fn a_batch_is_posted_with_basic_auth_to_the_logs_stream() {
        let (base, seen) = upstream(200);
        let forwarder = Forwarder::start(Target::new(&base, "default", "a@b", "pw")).unwrap();
        forwarder.send(1_700_000_100, &[frame(1, "one"), frame(2, "two")]);
        let request = seen.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            request.starts_with("POST /api/default/hatos_logs/_json HTTP/1.1"),
            "{request}"
        );
        let token = base64::engine::general_purpose::STANDARD.encode("a@b:pw");
        assert!(
            request.contains(&format!("authorization: Basic {token}")),
            "{request}"
        );
        assert!(request.contains("\"message\":\"one\"") && request.contains("\"message\":\"two\""));
    }

    #[test]
    fn an_unreachable_upstream_never_blocks_or_panics() {
        let forwarder =
            Forwarder::start(Target::new("http://127.0.0.1:1", "default", "a", "b")).unwrap();
        let started = std::time::Instant::now();
        for sequence in 1..=1000 {
            forwarder.send(1, &[frame(sequence, "x")]);
        }
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn credentials_parse_and_missing_file_disables() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("c.env");
        std::fs::write(
            &file,
            "ZO_ROOT_USER_EMAIL=\"e@x\"\nZO_ROOT_USER_PASSWORD=pw\n",
        )
        .unwrap();
        assert_eq!(read_credentials(&file), Some(("e@x".into(), "pw".into())));
        assert_eq!(read_credentials(&dir.path().join("none")), None);
        std::fs::write(&file, "ZO_ROOT_USER_EMAIL=e\n").unwrap();
        assert_eq!(read_credentials(&file), None);
    }
}
