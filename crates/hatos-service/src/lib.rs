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
            };
            let parsed: Request =
                serde_json::from_str(&serde_json::to_string(&request).unwrap()).unwrap();
            assert_eq!(
                (parsed.command, parsed.unit),
                (request.command, request.unit)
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
            };
            let parsed: Response =
                serde_json::from_str(&serde_json::to_string(&response).unwrap()).unwrap();
            assert_eq!(parsed.ok, response.ok);
            assert_eq!(parsed.message, response.message);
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
        fn request_with_unknown_field_is_rejected() {
            assert!(
                serde_json::from_str::<Request>(r#"{"command":"status","unit":null,"extra":true}"#)
                    .is_err()
            );
        }
    }
}
