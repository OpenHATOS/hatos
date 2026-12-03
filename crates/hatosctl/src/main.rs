use hatos_service::{RUNTIME, Request, Response};
use std::{io, os::unix::net::UnixDatagram, path::PathBuf, time::Duration};
struct SocketPath(PathBuf);
impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let command = args.first().map_or("status", String::as_str);
    if !["status", "start", "stop", "restart", "isolate"].contains(&command)
        || args.len() > 2
        || (command != "status" && args.len() != 2)
    {
        return Err(
            "usage: hatosctl status [UNIT] | start/stop/restart UNIT | isolate TARGET".into(),
        );
    }
    let request = Request {
        command: command.into(),
        unit: args.get(1).cloned(),
    };
    let path = PathBuf::from(format!("{RUNTIME}/client-{}.sock", std::process::id()));
    let socket = UnixDatagram::bind(&path)?;
    let _cleanup = SocketPath(path);
    socket.set_read_timeout(Some(Duration::from_secs(3)))?;
    socket.connect(format!("{RUNTIME}/control.sock"))?;
    socket.send(&serde_json::to_vec(&request)?)?;
    let mut buffer = vec![0; 65_536];
    let size = socket.recv(&mut buffer)?;
    let response: Response = serde_json::from_slice(&buffer[..size])?;
    if !response.ok {
        return Err(io::Error::other(response.message).into());
    }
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
fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hatosctl: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
