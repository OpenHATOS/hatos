mod cli;
mod logs;
mod timespec;
mod transport;
use hatos_service::{RUNTIME, Request};
use std::{
    error::Error,
    path::{Path, PathBuf},
};
struct SocketPath(PathBuf);
impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
fn run() -> Result<(), Box<dyn Error>> {
    let command = cli::parse(std::env::args().skip(1))?;
    let mut control = transport::Control::connect(Path::new(RUNTIME))?;
    match command {
        cli::Command::Logs(options) => logs::run(
            &mut control,
            &mut logs::SystemClock,
            &options,
            &mut std::io::stdout().lock(),
            &mut std::io::stderr().lock(),
        ),
        cli::Command::Other { command, unit } => {
            let response = control.query(&Request {
                command,
                unit,
                cursor: 0,
            })?;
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
