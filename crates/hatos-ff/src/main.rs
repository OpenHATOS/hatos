use clap::Parser;
use hatos_ff_search::{FilePicker, FilePickerOptions, FuzzySearchOptions, QueryParser};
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

fn search(args: &Args, output: &mut impl Write) -> Result<(), Box<dyn std::error::Error>> {
    let directory = args.directory.canonicalize()?;
    if !directory.is_dir() || directory.parent().is_none() {
        return Err(io::Error::other("choose a search directory below the filesystem root").into());
    }
    let base_path = directory
        .into_os_string()
        .into_string()
        .map_err(|_| io::Error::other("the search directory must be UTF-8"))?;
    let mut picker = FilePicker::new(FilePickerOptions {
        base_path,
        watch: false,
        ..FilePickerOptions::default()
    })?;
    picker.collect_files()?;
    let parser = QueryParser::default();
    let query = parser.parse(&args.query);
    let result = picker.fuzzy_search(&query, None, FuzzySearchOptions::default());
    for item in result.items {
        writeln!(output, "{}", item.relative_path(&picker))?;
    }
    Ok(())
}

fn main() -> ExitCode {
    let args = Args::parse();
    match search(&args, &mut io::stdout().lock()) {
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
