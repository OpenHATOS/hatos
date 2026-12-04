//! Bounded nonblocking local control endpoint; no client can hold PID 1 in a read.
use crate::services::Manager;
use hatos_service::{Request, Response};
use std::{io, os::unix::net::UnixDatagram, path::Path};
pub fn bind(directory: &Path) -> io::Result<UnixDatagram> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(directory)?;
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
    let socket = UnixDatagram::bind(directory.join("control.sock"))?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}
const POLL_LIMIT: usize = 16;
pub fn poll(socket: &UnixDatagram, manager: &mut Manager) {
    poll_with_limit(socket, manager, POLL_LIMIT);
}
fn poll_with_limit(socket: &UnixDatagram, manager: &mut Manager, limit: usize) {
    let mut buffer = [0; 4097];
    for _ in 0..limit {
        let (size, peer) = match socket.recv_from(&mut buffer) {
            Ok(message) => message,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => {
                eprintln!("control: {error}");
                break;
            }
        };
        let Some(path) = peer.as_pathname() else {
            continue;
        };
        let response = if size > 4096 {
            Err("request exceeds 4096 bytes".into())
        } else {
            serde_json::from_slice::<Request>(&buffer[..size]).map_err(|error| error.to_string())
        };
        let response = match response {
            Ok(request) => manager.request(&request),
            Err(message) => Response {
                ok: false,
                message,
                units: vec![],
                journal: None,
            },
        };
        if let Ok(bytes) = serde_json::to_vec(&response) {
            let _ = socket.send_to(&bytes, path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, os::unix::fs::PermissionsExt, path::Path};

    fn manager(path: &Path) -> Manager {
        let unit = hatos_service::Unit {
            description: "fixture".into(),
            requires: vec![],
            after: vec![],
            conflicts: vec![],
            service: None,
        };
        Manager::new(BTreeMap::from([("sshd.service".into(), unit)]), path)
    }
    fn receive(client: &UnixDatagram) -> Response {
        let mut buffer = [0; 8192];
        let size = client.recv(&mut buffer).unwrap();
        serde_json::from_slice(&buffer[..size]).unwrap()
    }
    fn client(path: &Path) -> UnixDatagram {
        let client = UnixDatagram::bind(path.join("client.sock")).unwrap();
        client.set_nonblocking(true).unwrap();
        client
    }
    fn status(manager: &mut Manager) -> Vec<u8> {
        serde_json::to_vec(&manager.request(&Request {
            command: "status".into(),
            unit: None,
            cursor: 0,
        }))
        .unwrap()
    }
    mod positive {
        use super::*;
        #[test]
        fn bind_creates_a_private_nonblocking_socket() {
            let dir = tempfile::tempdir().unwrap();
            let runtime = dir.path().join("runtime");
            let socket = bind(&runtime).unwrap();
            assert_eq!(
                std::fs::metadata(&runtime).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert!(runtime.join("control.sock").exists());
            assert_eq!(
                socket.recv_from(&mut [0; 1]).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        }
        #[test]
        fn status_and_start_roundtrip_over_a_real_socket() {
            let dir = tempfile::tempdir().unwrap();
            let socket = bind(dir.path()).unwrap();
            let client = client(dir.path());
            let mut manager = manager(dir.path());
            client
                .send_to(br#"{"command":"status"}"#, dir.path().join("control.sock"))
                .unwrap();
            poll(&socket, &mut manager);
            let response = receive(&client);
            assert!(response.ok);
            assert_eq!(response.units.len(), 1);
            assert_eq!(response.units[0].name, "sshd.service");
            assert!(!response.units[0].desired);
            client
                .send_to(
                    br#"{"command":"start","unit":"sshd.service"}"#,
                    dir.path().join("control.sock"),
                )
                .unwrap();
            poll(&socket, &mut manager);
            let response = receive(&client);
            assert!(response.ok && response.message.contains("queued"));
        }
    }
    mod negative {
        use super::*;
        #[test]
        fn malformed_requests_get_error_responses_not_silence() {
            for request in [
                &b"{"[..],
                &b""[..],
                &b"\xff"[..],
                &br#"{"command":"status","extra":1}"#[..],
            ] {
                let dir = tempfile::tempdir().unwrap();
                let socket = bind(dir.path()).unwrap();
                let client = client(dir.path());
                let mut manager = manager(dir.path());
                client
                    .send_to(request, dir.path().join("control.sock"))
                    .unwrap();
                poll(&socket, &mut manager);
                let response = receive(&client);
                assert!(!response.ok && !response.message.is_empty());
            }
        }
        #[test]
        fn oversized_datagrams_are_rejected() {
            for size in [4097, 6000] {
                let dir = tempfile::tempdir().unwrap();
                let socket = bind(dir.path()).unwrap();
                let client = client(dir.path());
                let mut manager = manager(dir.path());
                let mut request = br#"{"command":"status"}"#.to_vec();
                request.resize(size, b' ');
                client
                    .send_to(&request, dir.path().join("control.sock"))
                    .unwrap();
                poll(&socket, &mut manager);
                let response = receive(&client);
                assert!(!response.ok);
                assert_eq!(response.message, "request exceeds 4096 bytes");
            }
            let dir = tempfile::tempdir().unwrap();
            let socket = bind(dir.path()).unwrap();
            let client = client(dir.path());
            let mut manager = manager(dir.path());
            let mut request = br#"{"command":"status"}"#.to_vec();
            request.resize(4096, b' ');
            client
                .send_to(&request, dir.path().join("control.sock"))
                .unwrap();
            poll(&socket, &mut manager);
            assert!(receive(&client).ok);
        }
        #[test]
        fn unbound_sender_gets_no_reply_and_changes_nothing() {
            let dir = tempfile::tempdir().unwrap();
            let socket = bind(dir.path()).unwrap();
            let client = UnixDatagram::unbound().unwrap();
            client.set_nonblocking(true).unwrap();
            let mut manager = manager(dir.path());
            let before = status(&mut manager);
            client
                .send_to(
                    br#"{"command":"start","unit":"sshd.service"}"#,
                    dir.path().join("control.sock"),
                )
                .unwrap();
            poll(&socket, &mut manager);
            poll(&socket, &mut manager);
            assert_eq!(
                client.recv(&mut [0; 1]).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            assert_eq!(status(&mut manager), before);
        }
        #[test]
        fn second_bind_in_the_same_directory_fails() {
            let dir = tempfile::tempdir().unwrap();
            let socket = bind(dir.path()).unwrap();
            drop(socket);
            assert_eq!(
                bind(dir.path()).unwrap_err().kind(),
                io::ErrorKind::AddrInUse
            );
        }
    }
    mod robustness {
        use super::*;
        #[test]
        fn poll_limit_is_sixteen() {
            assert_eq!(POLL_LIMIT, 16);
        }
        #[test]
        fn poll_with_small_limit_handles_only_three_requests() {
            let dir = tempfile::tempdir().unwrap();
            let socket = bind(dir.path()).unwrap();
            let client = client(dir.path());
            let mut manager = manager(dir.path());
            for _ in 0..4 {
                client
                    .send_to(br#"{"command":"status"}"#, dir.path().join("control.sock"))
                    .unwrap();
            }
            for expected in [3, 1] {
                poll_with_limit(&socket, &mut manager, 3);
                for _ in 0..expected {
                    assert!(receive(&client).ok);
                }
                assert_eq!(
                    client.recv(&mut [0; 1]).unwrap_err().kind(),
                    io::ErrorKind::WouldBlock
                );
            }
        }
        #[test]
        fn real_poll_handles_sixteen_when_backlog_fits() {
            let dir = tempfile::tempdir().unwrap();
            let socket = bind(dir.path()).unwrap();
            let client = client(dir.path());
            let mut manager = manager(dir.path());
            for _ in 0..17 {
                match client.send_to(br#"{"command":"status"}"#, dir.path().join("control.sock")) {
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => return,
                    Err(error) => panic!("unexpected send error: {error}"),
                }
            }
            for expected in [16, 1] {
                poll(&socket, &mut manager);
                for _ in 0..expected {
                    assert!(receive(&client).ok);
                }
                assert_eq!(
                    client.recv(&mut [0; 1]).unwrap_err().kind(),
                    io::ErrorKind::WouldBlock
                );
            }
        }
        #[test]
        fn closed_client_is_ignored_and_later_requests_are_handled() {
            let dir = tempfile::tempdir().unwrap();
            let socket = bind(dir.path()).unwrap();
            let mut manager = manager(dir.path());
            let gone = UnixDatagram::bind(dir.path().join("gone.sock")).unwrap();
            gone.send_to(br#"{"command":"status"}"#, dir.path().join("control.sock"))
                .unwrap();
            drop(gone);
            let client = client(dir.path());
            client
                .send_to(br#"{"command":"status"}"#, dir.path().join("control.sock"))
                .unwrap();
            poll(&socket, &mut manager);
            assert!(receive(&client).ok);
        }
    }
}
