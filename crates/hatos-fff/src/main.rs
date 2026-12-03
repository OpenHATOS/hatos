use clap::Parser;
use std::{
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

#[derive(Parser)]
#[command(about = "Find file paths by fuzzy matching with FFF")]
struct Args {
    /// Fuzzy file name or path query
    query: String,
    /// Directory to search
    #[arg(default_value = ".")]
    directory: PathBuf,
}

fn print_matches(args: &Args, output: &mut impl Write) -> Result<(), Box<dyn std::error::Error>> {
    for path in hatos_fff::search(&args.directory, &args.query, 100)? {
        writeln!(output, "{path}")?;
    }
    Ok(())
}

fn report(result: Result<(), Box<dyn std::error::Error>>) -> Option<String> {
    match result {
        Ok(()) => None,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::BrokenPipe) =>
        {
            None
        }
        Err(error) => Some(format!("fff: {error}")),
    }
}

fn main() -> ExitCode {
    let args = Args::parse();
    match report(print_matches(&args, &mut io::stdout().lock())) {
        None => ExitCode::SUCCESS,
        Some(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    mod positive {
        #[test]
        fn report_treats_success_as_success() {
            assert_eq!(super::super::report(Ok(())), None);
        }
    }
    mod robustness {
        #[test]
        fn report_treats_a_broken_pipe_as_success() {
            assert_eq!(
                super::super::report(Err(
                    std::io::Error::from(std::io::ErrorKind::BrokenPipe).into()
                )),
                None
            );
        }
    }
    mod negative {
        #[test]
        fn report_prefixes_other_errors() {
            assert_eq!(
                super::super::report(Err(std::io::Error::other("x").into())),
                Some("fff: x".into())
            );
        }
    }
}
