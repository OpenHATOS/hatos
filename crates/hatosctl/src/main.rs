mod cli;
mod logs;
mod play;
mod timespec;
mod transport;
mod update;
use hatos_service::{RUNTIME, Request, Response};
use std::{
    error::Error,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
struct SocketPath(PathBuf);
impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
fn run() -> Result<(), Box<dyn Error>> {
    run_with(
        std::env::args().skip(1),
        Path::new(RUNTIME),
        transport::TIMEOUT,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
    )
}
/// Renders a status response as the message followed by one line per unit.
fn render(response: &Response) -> String {
    let mut output = response.message.clone();
    for status in &response.units {
        use std::fmt::Write as _;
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
/// Runs one command against the control socket under `runtime`, writing to `out` and `err`.
fn run_with(
    args: impl Iterator<Item = String>,
    runtime: &Path,
    timeout: Duration,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<(), Box<dyn Error>> {
    let command = cli::parse(args)?;
    match command {
        cli::Command::Logs(options) => {
            let filter = logs::Filter::new(&options, logs::system_now_ms())?;
            let mut control = transport::Control::connect_with(runtime, timeout)?;
            logs::run(
                &mut control,
                &mut logs::SystemClock,
                &options,
                &filter,
                out,
                err,
            )
        }
        cli::Command::Play(play_args) => play::run_play_to(play_args.into_iter(), out),
        cli::Command::Update(rest) => update::run_system(&rest, runtime, timeout, out),
        cli::Command::Other { command, unit } => {
            let control = transport::Control::connect_with(runtime, timeout)?;
            let response = control.query(&Request {
                command,
                unit,
                cursor: 0,
            })?;
            writeln!(out, "{}", render(&response))?;
            Ok(())
        }
    }
}
fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            report_error(error.as_ref(), &mut std::io::stderr().lock()).ok();
            std::process::ExitCode::FAILURE
        }
    }
}
fn report_error(error: &dyn Error, out: &mut impl std::io::Write) -> std::io::Result<()> {
    writeln!(out, "hatosctl: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use hatos_service::Status;
    use std::{io, os::unix::net::UnixDatagram, thread};

    fn args(values: &[&str]) -> impl Iterator<Item = String> {
        values
            .iter()
            .map(|s| (*s).to_owned())
            .collect::<Vec<_>>()
            .into_iter()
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
        values: &[&str],
        timeout: Duration,
    ) -> Result<String, Box<dyn Error>> {
        let mut output = Vec::new();
        run_with(args(values), runtime, timeout, &mut output, &mut Vec::new())?;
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
        fn logs_prints_one_escaped_line_per_journal_entry() {
            const PAGE: &[u8] = br#"{"ok":true,"message":"ok","units":[],"journal":{"entries":[{"sequence":1,"unix_ms":1500,"unit":"a.service","pid":3,"stream":"stdout","message":"hi\u001b[0m","truncated":false},{"sequence":2,"unix_ms":2007,"unit":"b.service","pid":4,"stream":"stderr","message":"long","truncated":true}],"cursor":2,"latest":2,"skipped":false}}"#;
            let dir = tempfile::tempdir().unwrap();
            let worker = server(dir.path(), Some(PAGE));
            assert_eq!(
                run_str(dir.path(), &["logs"], Duration::from_secs(1)).unwrap(),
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
                    &["status", "sshd.service"],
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
        fn invalid_filters_precede_connection() {
            let runtime = Path::new("/nonexistent/hatosctl-test-runtime");
            for (values, expected) in [
                (vec!["logs", "--grep", "("], "regex parse error"),
                (
                    vec!["logs", "--since", "2", "--until", "1"],
                    "--since is later than --until",
                ),
            ] {
                let error = run_str(runtime, &values, Duration::from_secs(1)).unwrap_err();
                assert!(error.to_string().contains(expected), "{error}");
            }
        }
        #[test]
        fn logs_without_a_journal_page_is_an_error() {
            let dir = tempfile::tempdir().unwrap();
            let worker = server(dir.path(), Some(OK));
            let error = run_str(dir.path(), &["logs"], Duration::from_secs(1)).unwrap_err();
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
