use hatos_service::{RUNTIME, Request, Response};
use std::{
    io,
    os::unix::{fs::FileTypeExt, net::UnixDatagram},
    path::{Path, PathBuf},
    time::Duration,
};
struct SocketPath(PathBuf);
impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
fn parse(args: &[String]) -> Result<Request, String> {
    let command = args.first().map_or("status", String::as_str);
    if !["status", "start", "stop", "restart", "isolate"].contains(&command)
        || args.len() > 2
        || (command != "status" && args.len() != 2)
    {
        return Err(
            "usage: hatosctl status [UNIT] | start/stop/restart UNIT | isolate TARGET".into(),
        );
    }
    Ok(Request {
        command: command.into(),
        unit: args.get(1).cloned(),
    })
}
fn render(response: &Response) -> String {
    let mut output = response.message.clone();
    for status in &response.units {
        use std::fmt::Write;
        write!(
            output,
            "\n{} {} pid={} starts={} desired={} — {}",
            status.name,
            status.state,
            status.pid.map_or_else(|| "-".into(), |p| p.to_string()),
            status.starts,
            status.desired,
            status.detail
        )
        .unwrap();
    }
    output
}
fn run_with(
    runtime: &Path,
    args: &[String],
    timeout: Duration,
) -> Result<String, Box<dyn std::error::Error>> {
    let request = parse(args)?;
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
    let _cleanup = SocketPath(path);
    socket.set_read_timeout(Some(timeout))?;
    socket.connect(runtime.join("control.sock"))?;
    socket.send(&serde_json::to_vec(&request)?)?;
    let mut buffer = vec![0; 65_536];
    let size = socket.recv(&mut buffer)?;
    let response: Response = serde_json::from_slice(&buffer[..size])?;
    if !response.ok {
        return Err(io::Error::other(response.message).into());
    }
    Ok(render(&response))
}
fn run() -> Result<String, Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    run_with(Path::new(RUNTIME), &args, Duration::from_secs(3))
}
fn main() -> std::process::ExitCode {
    match run() {
        Ok(output) => {
            println!("{output}");
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("hatosctl: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hatos_service::Status;
    use std::thread;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| (*s).into()).collect()
    }
    fn response() -> Response {
        Response {
            ok: true,
            message: "ok".into(),
            units: vec![Status {
                name: "sshd.service".into(),
                description: "SSH".into(),
                state: "active".into(),
                pid: Some(12),
                starts: 1,
                desired: true,
                detail: "ready notification received".into(),
            }],
        }
    }
    fn client_path(runtime: &Path) -> PathBuf {
        runtime.join(format!("client-{}.sock", std::process::id()))
    }
    fn server(runtime: &Path, reply: Option<&'static [u8]>) -> thread::JoinHandle<Request> {
        let socket = UnixDatagram::bind(runtime.join("control.sock")).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        thread::spawn(move || {
            let mut buf = [0; 4096];
            let (len, peer) = socket.recv_from(&mut buf).unwrap();
            let request = serde_json::from_slice(&buf[..len]).unwrap();
            if let Some(bytes) = reply {
                socket.send_to(bytes, peer.as_pathname().unwrap()).unwrap();
            }
            request
        })
    }
    const OK: &[u8] = br#"{"ok":true,"message":"ok","units":[{"name":"sshd.service","description":"SSH","state":"active","pid":12,"starts":1,"desired":true,"detail":"ready notification received"}]}"#;
    const EXPECTED: &str =
        "ok\nsshd.service active pid=12 starts=1 desired=true — ready notification received";
    mod positive {
        use super::*;
        #[test]
        fn parse_accepts_every_documented_form() {
            for (input, command, unit) in [
                (&[][..], "status", None),
                (&["status"][..], "status", None),
                (
                    &["status", "sshd.service"][..],
                    "status",
                    Some("sshd.service"),
                ),
                (&["start", "a"][..], "start", Some("a")),
                (&["stop", "a"][..], "stop", Some("a")),
                (&["restart", "a"][..], "restart", Some("a")),
                (
                    &["isolate", "graphical.target"][..],
                    "isolate",
                    Some("graphical.target"),
                ),
            ] {
                let request = parse(&args(input)).unwrap();
                assert_eq!(
                    (request.command.as_str(), request.unit.as_deref()),
                    (command, unit)
                );
            }
        }
        #[test]
        fn render_matches_the_documented_line_format() {
            let mut reply = response();
            assert_eq!(render(&reply), EXPECTED);
            reply.units[0].pid = None;
            assert_eq!(
                render(&reply),
                "ok\nsshd.service active pid=- starts=1 desired=true — ready notification received"
            );
        }
        #[test]
        fn run_with_talks_to_a_fake_pid1() {
            let dir = tempfile::tempdir().unwrap();
            let worker = server(dir.path(), Some(OK));
            assert_eq!(
                run_with(
                    dir.path(),
                    &args(&["status", "sshd.service"]),
                    Duration::from_secs(1)
                )
                .unwrap(),
                EXPECTED
            );
            let request = worker.join().unwrap();
            assert_eq!(
                (request.command.as_str(), request.unit.as_deref()),
                ("status", Some("sshd.service"))
            );
            assert!(!client_path(dir.path()).exists());
        }
    }
    mod negative {
        use super::*;
        #[test]
        fn parse_rejects_usage_errors() {
            for input in [
                &["a", "b", "c"][..],
                &["start"][..],
                &["status", "a", "b"][..],
                &["unknown"][..],
                &[""][..],
            ] {
                assert!(parse(&args(input)).unwrap_err().starts_with("usage:"));
            }
        }
        #[test]
        fn run_with_surfaces_server_refusal() {
            let dir = tempfile::tempdir().unwrap();
            let worker = server(
                dir.path(),
                Some(br#"{"ok":false,"message":"access denied","units":[]}"#),
            );
            assert_eq!(
                run_with(dir.path(), &[], Duration::from_secs(1))
                    .unwrap_err()
                    .to_string(),
                "access denied"
            );
            worker.join().unwrap();
        }
        #[test]
        fn missing_server_returns_io_error() {
            let dir = tempfile::tempdir().unwrap();
            assert!(
                run_with(dir.path(), &[], Duration::from_secs(1))
                    .unwrap_err()
                    .is::<io::Error>()
            );
        }
        #[test]
        fn malformed_reply_returns_json_error() {
            let dir = tempfile::tempdir().unwrap();
            let worker = server(dir.path(), Some(b"not JSON"));
            let error = run_with(dir.path(), &[], Duration::from_secs(1)).unwrap_err();
            worker.join().unwrap();
            assert!(error.is::<serde_json::Error>(), "{error}");
        }
        #[test]
        fn silent_server_times_out() {
            let dir = tempfile::tempdir().unwrap();
            let worker = server(dir.path(), None);
            let error = run_with(dir.path(), &[], Duration::from_millis(100)).unwrap_err();
            worker.join().unwrap();
            let kind = error.downcast_ref::<io::Error>().unwrap().kind();
            assert!(matches!(
                kind,
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ));
        }
    }
    mod robustness {
        use super::*;
        #[test]
        fn regular_file_at_client_path_is_preserved() {
            let dir = tempfile::tempdir().unwrap();
            let path = client_path(dir.path());
            std::fs::write(&path, "keep").unwrap();
            assert!(run_with(dir.path(), &[], Duration::from_secs(1)).is_err());
            assert_eq!(std::fs::read_to_string(path).unwrap(), "keep");
        }
        #[test]
        fn stale_client_socket_does_not_block_the_next_run() {
            let dir = tempfile::tempdir().unwrap();
            drop(UnixDatagram::bind(client_path(dir.path())).unwrap());
            let worker = server(dir.path(), Some(OK));
            let result = run_with(dir.path(), &[], Duration::from_secs(1));
            assert_eq!(result.unwrap(), EXPECTED);
            worker.join().unwrap();
            assert!(!client_path(dir.path()).exists());
        }
    }
}
