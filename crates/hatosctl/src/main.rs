mod play;

use hatos_service::{RUNTIME, Request, Response};
use std::{
    io::{self, Write},
    os::unix::net::UnixDatagram,
    path::PathBuf,
    time::Duration,
};
struct SocketPath(PathBuf);
impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
const USAGE: &str = "usage: hatosctl status [UNIT] | start/stop/restart UNIT | isolate TARGET | logs [UNIT] [--follow] | play --video <src> [--audio <src>] [--fps N] [--seconds N] | poweroff | reboot";

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "status".into());
    if command == "play" {
        return play::run_play(args);
    }
    let mut unit = None;
    let mut follow = false;
    for arg in args {
        if command == "logs" && (arg == "--follow" || arg == "-f") && !follow {
            follow = true;
        } else if !arg.starts_with('-') && unit.is_none() {
            unit = Some(arg);
        } else {
            return Err(USAGE.into());
        }
    }
    match command.as_str() {
        "status" | "logs" => {}
        "poweroff" | "reboot" if unit.is_none() => {}
        "start" | "stop" | "restart" | "isolate" if unit.is_some() => {}
        _ => return Err(USAGE.into()),
    }
    let mut request = Request {
        command,
        unit,
        cursor: 0,
    };
    let path = PathBuf::from(format!("{RUNTIME}/client-{}.sock", std::process::id()));
    let socket = UnixDatagram::bind(&path)?;
    let _cleanup = SocketPath(path);
    socket.set_read_timeout(Some(Duration::from_secs(3)))?;
    socket.connect(format!("{RUNTIME}/control.sock"))?;
    if request.command == "logs" {
        return show_logs(&socket, &mut request, follow);
    }
    let response = query(&socket, &request)?;
    println!("{}", response.message);
    for status in response.units {
        println!(
            "{} {} pid={} starts={} desired={} — {}",
            status.name,
            status.state,
            status.pid.map_or_else(|| "-".into(), |p| p.to_string()),
            status.starts,
            status.desired,
            status.detail
        );
    }
    Ok(())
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
) -> Result<(), Box<dyn std::error::Error>> {
    let mut snapshot_end = None;
    let mut output = io::stdout().lock();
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
fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hatosctl: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
