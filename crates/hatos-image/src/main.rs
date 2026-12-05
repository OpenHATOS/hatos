//! `hatos-image`: build, update, repair and inspect the HATOS SD image.

use std::{env, io, process::ExitCode};

use hatos_image::cli::{Args, USAGE, run};

fn main() -> ExitCode {
    // HATOS: OS strings, so a path operand that is not UTF-8 is an ordinary
    // input error instead of a panic in `env::args`.
    let mut all = env::args_os().skip(1);
    let command = match all.next() {
        None => None,
        Some(c) if c == "--help" || c == "-h" => None,
        Some(c) => Some(c.to_string_lossy().into_owned()),
    };
    let Some(command) = command else {
        println!("{USAGE}");
        return ExitCode::from(2);
    };
    match run(
        &command,
        Args::new(all),
        &mut io::stdout(),
        &mut io::stderr(),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hatos-image: {e}");
            match (command.as_str(), e.kind()) {
                ("flash-plan" | "flash", io::ErrorKind::ResourceBusy) => ExitCode::from(4),
                ("flash-plan" | "flash", _)
                    if e.to_string().starts_with("fingerprint: MISMATCH") =>
                {
                    ExitCode::from(3)
                }
                _ => ExitCode::FAILURE,
            }
        }
    }
}
