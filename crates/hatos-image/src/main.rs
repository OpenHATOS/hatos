//! `hatos-image`: build, update, repair and inspect the HATOS SD image.

use std::{env, io, process::ExitCode};

use hatos_image::cli::{Args, USAGE, run};

fn main() -> ExitCode {
    let mut all: Vec<String> = env::args().skip(1).collect();
    if all.is_empty() || all[0] == "--help" || all[0] == "-h" {
        println!("{USAGE}");
        return ExitCode::from(2);
    }
    let command = all.remove(0);
    match run(
        &command,
        Args::new(all),
        &mut io::stdout(),
        &mut io::stderr(),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hatos-image: {e}");
            ExitCode::FAILURE
        }
    }
}
