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
    run_at(std::env::args().skip(1), Path::new(RUNTIME))
}
fn run_at(args: impl Iterator<Item = String>, runtime: &Path) -> Result<(), Box<dyn Error>> {
    let command = cli::parse(args)?;
    match command {
        cli::Command::Logs(options) => {
            let filter = logs::Filter::new(&options, logs::system_now_ms())?;
            let mut control = transport::Control::connect(runtime)?;
            logs::run(
                &mut control,
                &mut logs::SystemClock,
                &options,
                &filter,
                &mut std::io::stdout().lock(),
                &mut std::io::stderr().lock(),
            )
        }
        cli::Command::Other { command, unit } => {
            let control = transport::Control::connect(runtime)?;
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
    #[test]
    fn invalid_filters_precede_connection() {
        let runtime = Path::new("/nonexistent/hatosctl-test-runtime");
        for (args, expected) in [
            (vec!["logs", "--grep", "("], "regex parse error"),
            (
                vec!["logs", "--since", "2", "--until", "1"],
                "--since is later than --until",
            ),
        ] {
            let error = run_at(args.into_iter().map(str::to_owned), runtime).unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }
}
