//! Small HATOS service model. Inspired by systemd, without configuration compatibility.
use serde::{Deserialize, Serialize};
use std::{ffi::OsStr, io, os::unix::net::UnixDatagram};
mod unit;
pub use unit::{Kind, Restart, Service, Unit, load, validate};
/// Private runtime directory shared by PID 1 and local administration clients.
pub const RUNTIME: &str = "/run/hatos-init";
/// Notify PID 1 after the calling daemon has initialized its listening interfaces.
/// Outside a managed service this is a no-op.
/// # Errors
/// Returns an error if an explicitly configured notification socket cannot be reached.
pub fn ready() -> io::Result<()> {
    ready_to(std::env::var_os("HATOS_NOTIFY_SOCKET").as_deref())
}
fn ready_to(path: Option<&OsStr>) -> io::Result<()> {
    if let Some(path) = path {
        UnixDatagram::unbound()?.send_to(b"READY=1", path)?;
    }
    Ok(())
}
/// Local management operation. State changes are queued; clients inspect status for completion.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub command: String,
    pub unit: Option<String>,
    #[serde(default)]
    pub cursor: u64,
}
/// Snapshot returned by PID 1.
#[derive(Debug, Serialize, Deserialize)]
pub struct Status {
    pub name: String,
    pub description: String,
    pub state: String,
    pub desired: bool,
    pub pid: Option<u32>,
    pub starts: u64,
    pub detail: String,
}
/// Response to one control datagram.
#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    pub message: String,
    pub units: Vec<Status>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub journal: Option<JournalPage>,
}

/// One entry in the current boot's service journal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalEntry {
    pub sequence: u64,
    pub unix_ms: u64,
    pub unit: String,
    pub pid: u32,
    pub stream: String,
    pub message: String,
    pub truncated: bool,
}

/// Bounded page of journal entries and its position in the boot's history.
#[derive(Debug, Serialize, Deserialize)]
pub struct JournalPage {
    pub entries: Vec<JournalEntry>,
    pub cursor: u64,
    pub latest: u64,
    pub skipped: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    mod positive {
        use super::*;
        #[test]
        fn ready_sends_ready_to_the_notify_socket() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("notify");
            let socket = UnixDatagram::bind(&path).unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(1)))
                .unwrap();
            ready_to(Some(path.as_os_str())).unwrap();
            let mut buf = [0; 32];
            let n = socket.recv(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"READY=1");
        }
        #[test]
        fn request_and_response_roundtrip_json() {
            let request = Request {
                command: "status".into(),
                unit: Some("a.service".into()),
                cursor: 9,
            };
            let parsed: Request =
                serde_json::from_str(&serde_json::to_string(&request).unwrap()).unwrap();
            assert_eq!(
                (parsed.command, parsed.unit, parsed.cursor),
                (request.command, request.unit, request.cursor)
            );
            let response = Response {
                ok: true,
                message: "ok".into(),
                units: vec![Status {
                    name: "a".into(),
                    description: "test".into(),
                    state: "running".into(),
                    desired: true,
                    pid: Some(42),
                    starts: 3,
                    detail: "ready".into(),
                }],
                journal: Some(JournalPage {
                    entries: vec![JournalEntry {
                        sequence: 7,
                        unix_ms: 1_500,
                        unit: "a.service".into(),
                        pid: 42,
                        stream: "stdout".into(),
                        message: "hello".into(),
                        truncated: true,
                    }],
                    cursor: 7,
                    latest: 8,
                    skipped: true,
                }),
            };
            let parsed: Response =
                serde_json::from_str(&serde_json::to_string(&response).unwrap()).unwrap();
            assert_eq!(parsed.ok, response.ok);
            assert_eq!(parsed.message, response.message);
            let page = parsed
                .journal
                .expect("journal page survives the round trip");
            assert_eq!((page.cursor, page.latest, page.skipped), (7, 8, true));
            let entry = &page.entries[0];
            assert_eq!(
                (
                    entry.sequence,
                    entry.unix_ms,
                    entry.unit.as_str(),
                    entry.pid,
                    entry.stream.as_str(),
                    entry.message.as_str(),
                    entry.truncated
                ),
                (7, 1_500, "a.service", 42, "stdout", "hello", true)
            );
            assert_eq!(parsed.units.len(), response.units.len());
            for (actual, expected) in parsed.units.iter().zip(&response.units) {
                assert_eq!(actual.name, expected.name);
                assert_eq!(actual.description, expected.description);
                assert_eq!(actual.state, expected.state);
                assert_eq!(actual.desired, expected.desired);
                assert_eq!(actual.pid, expected.pid);
                assert_eq!(actual.starts, expected.starts);
                assert_eq!(actual.detail, expected.detail);
            }
        }
    }
    mod negative {
        use super::*;
        #[test]
        fn ready_to_unreachable_socket_is_an_error() {
            let dir = tempfile::tempdir().unwrap();
            assert!(ready_to(Some(dir.path().join("missing").as_os_str())).is_err());
            assert!(ready_to(None).is_ok());
        }
        #[test]
        fn request_without_cursor_defaults_to_zero_and_empty_journal_is_omitted() {
            let request: Request =
                serde_json::from_str(r#"{"command":"status","unit":null}"#).unwrap();
            assert_eq!(request.cursor, 0);
            let json = serde_json::to_string(&Response {
                ok: true,
                message: String::new(),
                units: Vec::new(),
                journal: None,
            })
            .unwrap();
            assert!(!json.contains("journal"), "{json}");
        }
        #[test]
        fn request_with_unknown_field_is_rejected() {
            assert!(
                serde_json::from_str::<Request>(r#"{"command":"status","unit":null,"extra":true}"#)
                    .is_err()
            );
        }
    }
}
