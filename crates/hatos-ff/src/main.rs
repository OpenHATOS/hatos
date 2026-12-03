use clap::Parser;
use std::{
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

#[derive(Parser)]
#[command(about = "Find file paths by fuzzy matching (HATOS build of the FFF engine)")]
struct Args {
    /// Fuzzy file name or path query
    query: String,
    /// Directory to search
    #[arg(default_value = ".")]
    directory: PathBuf,
}

fn print_matches(args: &Args, output: &mut impl Write) -> Result<(), Box<dyn std::error::Error>> {
    for path in hatos_ff::search(&args.directory, &args.query, 100)? {
        writeln!(output, "{path}")?;
    }
    Ok(())
}

fn main() -> ExitCode {
    let args = Args::parse();
    match print_matches(&args, &mut io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::BrokenPipe) =>
        {
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("hff: {error}");
            ExitCode::FAILURE
        }
    }
}
