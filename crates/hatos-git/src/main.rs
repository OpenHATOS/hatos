mod cli_net;

use clap::{Parser, Subcommand};
use hatos_git::{Change, Result};
use std::{path::PathBuf, process::ExitCode};

#[derive(Parser)]
#[command(
    name = "hgit",
    about = "A small local Git client for HATOS (gitoxide, pure Rust)",
    version
)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(flatten)]
    Net(cli_net::Network),
    /// Create a repository
    Init {
        #[arg(default_value = ".")]
        directory: PathBuf,
    },
    /// Show changed files
    Status,
    /// Stage new, modified and deleted files
    Add {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Commit the staged changes
    Commit {
        #[arg(short, long)]
        message: String,
        #[arg(long)]
        allow_empty: bool,
    },
    /// Show commit history
    Log {
        /// Show at most this many commits
        #[arg(short = 'n', long, default_value_t = 20)]
        max_count: usize,
        /// One line per commit
        #[arg(long)]
        oneline: bool,
    },
    /// Show changes as a unified diff
    Diff {
        /// Compare the index with HEAD instead of the working tree with the index
        #[arg(long, alias = "staged")]
        cached: bool,
        paths: Vec<PathBuf>,
    },
    /// List branches, or create one
    Branch {
        name: Option<String>,
        /// Branch, tag or commit to start from
        start: Option<String>,
    },
    /// Switch branches or commits
    Checkout {
        /// Create the branch at HEAD and switch to it
        #[arg(short = 'b')]
        create: bool,
        target: String,
    },
}

fn run(args: Args) -> Result<()> {
    let cwd = std::env::current_dir()?;
    if let Command::Init { directory } = &args.command {
        let repo = hatos_git::init(directory)?;
        println!(
            "Initialized empty repository in {}",
            repo.git_dir().display()
        );
        return Ok(());
    }
    if let Command::Net(command) = args.command {
        return cli_net::run(command, &cwd);
    }
    let repo = hatos_git::open(&cwd)?;
    match args.command {
        Command::Net(_) | Command::Init { .. } => unreachable!("handled above"),
        Command::Status => {
            match hatos_git::current_branch(&repo) {
                Some(name) => println!("## {name}"),
                None => println!("## HEAD (detached)"),
            }
            for entry in hatos_git::status(&repo)? {
                let code = if entry.unstaged == Some(Change::Untracked) {
                    "??".to_owned()
                } else {
                    let letter = |c: Option<Change>| c.map_or(' ', Change::letter);
                    format!("{}{}", letter(entry.staged), letter(entry.unstaged))
                };
                println!("{code} {}", entry.path);
            }
        }
        Command::Add { paths } => {
            hatos_git::add(&repo, &cwd, &paths)?;
        }
        Command::Commit {
            message,
            allow_empty,
        } => {
            let id = hatos_git::commit(&repo, &message, allow_empty)?;
            let branch = hatos_git::current_branch(&repo).unwrap_or_else(|| "HEAD".to_owned());
            println!(
                "[{branch} {}] {}",
                id.to_hex_with_len(7),
                message.lines().next().unwrap_or_default()
            );
        }
        Command::Log { max_count, oneline } => {
            for entry in hatos_git::log(&repo, max_count)? {
                let subject = entry.message.lines().next().unwrap_or_default();
                if oneline {
                    println!("{} {subject}", &entry.id[..7]);
                } else {
                    println!(
                        "commit {}\nAuthor: {}\nDate:   {}\n",
                        entry.id, entry.author, entry.date
                    );
                    for line in entry.message.trim_end().lines() {
                        println!("    {line}");
                    }
                    println!();
                }
            }
        }
        Command::Diff { cached, paths } => {
            print!("{}", hatos_git::diff(&repo, cached, &paths, &cwd)?);
        }
        Command::Branch {
            name: Some(name),
            start,
        } => {
            hatos_git::create_branch(&repo, &name, start.as_deref())?;
        }
        Command::Branch { name: None, .. } => {
            let current = hatos_git::current_branch(&repo);
            for name in hatos_git::branches(&repo)? {
                let marker = if current.as_deref() == Some(name.as_str()) {
                    '*'
                } else {
                    ' '
                };
                println!("{marker} {name}");
            }
        }
        Command::Checkout { create, target } => {
            hatos_git::checkout(&repo, &target, create)?;
            if create {
                println!("Switched to a new branch '{target}'");
            } else {
                println!("Switched to '{target}'");
            }
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hgit: {error}");
            ExitCode::FAILURE
        }
    }
}
