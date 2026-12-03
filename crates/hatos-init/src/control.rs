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
pub fn poll(socket: &UnixDatagram, manager: &mut Manager) {
    let mut buffer = [0; 4097];
    for _ in 0..16 {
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
