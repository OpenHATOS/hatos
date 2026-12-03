use hatos_service::{RUNTIME, Request, Response};
use std::{
    io::{self, Write},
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
const USAGE: &str = "usage: hatosctl status [UNIT] | start/stop/restart UNIT | isolate TARGET | logs [UNIT] [--follow] | poweroff";

/// Parses command-line arguments into a control request and whether `logs` should follow.
fn parse(args: &[String]) -> Result<(Request, bool), String> {
    let mut args = args.iter();
    let command = args.next().map_or("status", String::as_str).to_owned();
    let mut unit = None;
    let mut follow = false;
    for arg in args {
        if command == "logs" && (arg == "--follow" || arg == "-f") && !follow {
            follow = true;
        } else if !arg.starts_with('-') && unit.is_none() {
            unit = Some(arg.clone());
        } else {
            return Err(USAGE.into());
        }
    }
    match command.as_str() {
        "status" | "logs" => {}
        "poweroff" if unit.is_none() => {}
        "start" | "stop" | "restart" | "isolate" if unit.is_some() => {}
        _ => return Err(USAGE.into()),
    }
    Ok((
        Request {
            command,
            unit,
            cursor: 0,
        },
        follow,
    ))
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
/// Binds this process's client socket under `runtime`, removing only a stale socket left at that path.
fn connect(
    runtime: &Path,
    timeout: Duration,
) -> Result<(UnixDatagram, SocketPath), Box<dyn std::error::Error>> {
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
    Ok((socket, cleanup))
}
fn query(socket: &UnixDatagram, request: &Request) -> Result<Response, Box<dyn std::error::Error>> {
    socket.send(&serde_json::to_vec(request)?)?;
    let mut buffer = vec![0; 65_536];
    let size = socket.recv(&mut buffer)?;
    let response: Response = serde_json::from_slice(&buffer[..size])?;
    if !response.ok {
        return Err(io::Error::other(response.message).into());
    }
    Ok(response)
}
fn show_logs(
    socket: &UnixDatagram,
    request: &mut Request,
    follow: bool,
    output: &mut dyn Write,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut snapshot_end = None;
    loop {
        let page = query(socket, request)?
            .journal
            .ok_or("missing journal page")?;
        let end = *snapshot_end.get_or_insert(page.latest);
        if page.skipped {
            eprintln!("hatosctl: journal entries expired while reading");
        }
        for entry in page
            .entries
            .iter()
            .filter(|entry| follow || entry.sequence <= end)
        {
            // Keep terminal control characters in log messages printable.
            let mut message = String::new();
            for ch in entry.message.chars() {
                if ch.is_control() {
                    message.extend(ch.escape_default());
                } else {
                    message.push(ch);
                }
            }
            let suffix = if entry.truncated { " [truncated]" } else { "" };
            writeln!(
                output,
                "{}.{:03} {}[{}] {}: {message}{suffix}",
                entry.unix_ms / 1000,
                entry.unix_ms % 1000,
                entry.unit,
                entry.pid,
                entry.stream,
            )?;
        }
        output.flush()?;
        request.cursor = page.cursor;
        if !follow && request.cursor >= end {
            return Ok(());
        }
        if request.cursor == page.latest {
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}
fn run_with(
    runtime: &Path,
    args: &[String],
    timeout: Duration,
    output: &mut dyn Write,
) -> Result<(), Box<dyn std::error::Error>> {
    let (mut request, follow) = parse(args)?;
    let (socket, _cleanup) = connect(runtime, timeout)?;
    if request.command == "logs" {
        return show_logs(&socket, &mut request, follow, output);
    }
    let response = query(&socket, &request)?;
    writeln!(output, "{}", render(&response))?;
    Ok(())
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    run_with(
        Path::new(RUNTIME),
        &args,
        Duration::from_secs(3),
        &mut io::stdout().lock(),
    )
}
fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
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
            journal: None,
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
    /// Runs the CLI and returns its output without the trailing newline.
    fn run_str(
        runtime: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let mut output = Vec::new();
        run_with(runtime, args, timeout, &mut output)?;
        Ok(String::from_utf8(output)?.trim_end_matches('\n').to_owned())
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
                (&["poweroff"][..], "poweroff", None),
                (&["logs"][..], "logs", None),
                (&["logs", "sshd.service"][..], "logs", Some("sshd.service")),
            ] {
                let (request, follow) = parse(&args(input)).unwrap();
                assert!(!follow);
                assert_eq!(
                    (request.command.as_str(), request.unit.as_deref()),
                    (command, unit)
                );
            }
        }
        #[test]
        fn parse_accepts_follow_only_for_logs_in_either_position() {
            for input in [
                &["logs", "--follow"][..],
                &["logs", "-f"][..],
                &["logs", "sshd.service", "-f"][..],
                &["logs", "-f", "sshd.service"][..],
            ] {
                let (request, follow) = parse(&args(input)).unwrap();
                assert_eq!(request.command, "logs");
                assert!(follow, "{input:?}");
            }
        }
        #[test]
        fn logs_prints_one_escaped_line_per_journal_entry() {
            const PAGE: &[u8] = br#"{"ok":true,"message":"ok","units":[],"journal":{"entries":[{"sequence":1,"unix_ms":1500,"unit":"a.service","pid":3,"stream":"stdout","message":"hi\u001b[0m","truncated":false},{"sequence":2,"unix_ms":2007,"unit":"b.service","pid":4,"stream":"stderr","message":"long","truncated":true}],"cursor":2,"latest":2,"skipped":false}}"#;
            let dir = tempfile::tempdir().unwrap();
            let worker = server(dir.path(), Some(PAGE));
            assert_eq!(
                run_str(dir.path(), &args(&["logs"]), Duration::from_secs(1)).unwrap(),
                "1.500 a.service[3] stdout: hi\\u{1b}[0m\n2.007 b.service[4] stderr: long [truncated]"
            );
            let request = worker.join().unwrap();
            assert_eq!(
                (request.command.as_str(), request.unit, request.cursor),
                ("logs", None, 0)
            );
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
                run_str(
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
                &["poweroff", "a"][..],
                &["status", "--follow"][..],
                &["logs", "a", "b"][..],
                &["logs", "-f", "-f"][..],
            ] {
                assert!(parse(&args(input)).unwrap_err().starts_with("usage:"));
            }
        }
        #[test]
        fn logs_without_a_journal_page_is_an_error() {
            let dir = tempfile::tempdir().unwrap();
            let worker = server(dir.path(), Some(OK));
            let error = run_str(dir.path(), &args(&["logs"]), Duration::from_secs(1)).unwrap_err();
            worker.join().unwrap();
            assert_eq!(error.to_string(), "missing journal page");
        }
        #[test]
        fn run_with_surfaces_server_refusal() {
            let dir = tempfile::tempdir().unwrap();
            let worker = server(
                dir.path(),
                Some(br#"{"ok":false,"message":"access denied","units":[]}"#),
            );
            assert_eq!(
                run_str(dir.path(), &[], Duration::from_secs(1))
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
                run_str(dir.path(), &[], Duration::from_secs(1))
                    .unwrap_err()
                    .is::<io::Error>()
            );
        }
        #[test]
        fn malformed_reply_returns_json_error() {
            let dir = tempfile::tempdir().unwrap();
            let worker = server(dir.path(), Some(b"not JSON"));
            let error = run_str(dir.path(), &[], Duration::from_secs(1)).unwrap_err();
            worker.join().unwrap();
            assert!(error.is::<serde_json::Error>(), "{error}");
        }
        #[test]
        fn silent_server_times_out() {
            let dir = tempfile::tempdir().unwrap();
            let worker = server(dir.path(), None);
            let error = run_str(dir.path(), &[], Duration::from_millis(100)).unwrap_err();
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
            assert!(run_str(dir.path(), &[], Duration::from_secs(1)).is_err());
            assert_eq!(std::fs::read_to_string(path).unwrap(), "keep");
        }
        #[test]
        fn stale_client_socket_does_not_block_the_next_run() {
            let dir = tempfile::tempdir().unwrap();
            drop(UnixDatagram::bind(client_path(dir.path())).unwrap());
            let worker = server(dir.path(), Some(OK));
            let result = run_str(dir.path(), &[], Duration::from_secs(1));
            assert_eq!(result.unwrap(), EXPECTED);
            worker.join().unwrap();
            assert!(!client_path(dir.path()).exists());
        }
    }
}
