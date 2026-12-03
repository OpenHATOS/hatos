use clap::Subcommand;
use std::path::{Path, PathBuf};

#[derive(Subcommand)]
pub enum Everyday {
    /// Move tracked files or directories
    Mv {
        #[arg(short, long)]
        force: bool,
        #[arg(required = true, num_args = 2..)]
        paths: Vec<PathBuf>,
    },
    /// Show an object
    Show { revision: Option<String> },
    /// List, create or delete tags
    Tag {
        #[arg(short = 'l', long)]
        list: bool,
        #[arg(short = 'd', long)]
        delete: bool,
        #[arg(short, long)]
        force: bool,
        #[arg(short = 'a')]
        annotated: bool,
        #[arg(short, long)]
        message: Option<String>,
        names: Vec<String>,
    },
    /// Remove tracked paths
    Rm {
        #[arg(long)]
        cached: bool,
        #[arg(short = 'r')]
        recursive: bool,
        #[arg(short, long)]
        force: bool,
        #[arg(short)]
        quiet: bool,
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Restore tracked paths
    Restore {
        #[arg(short = 'S', long)]
        staged: bool,
        #[arg(short = 'W', long)]
        worktree: bool,
        #[arg(short = 's', long)]
        source: Option<String>,
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
}

#[allow(clippy::too_many_lines)]
pub fn run(command: Everyday, repo: &gix::Repository, cwd: &Path) -> hatos_git::Result<()> {
    match command {
        Everyday::Mv { force, mut paths } => {
            let destination = paths.pop().expect("clap requires a destination");
            hatos_git::rename(repo, cwd, &paths, &destination, force)
        }
        Everyday::Show { revision } => {
            use std::io::Write;
            std::io::stdout().write_all(&hatos_git::show(repo, revision.as_deref())?)?;
            Ok(())
        }
        Everyday::Tag {
            list,
            delete,
            force,
            annotated,
            message,
            names,
        } => {
            if delete && (list || force || annotated || message.is_some()) {
                return Err(hatos_git::Error::from(std::io::Error::other(
                    "incompatible tag delete options",
                )));
            }
            if annotated && message.is_none() {
                return Err(hatos_git::Error::from(std::io::Error::other(
                    "annotated tags need -m",
                )));
            }
            if delete {
                if names.is_empty() {
                    return Err(hatos_git::Error::from(std::io::Error::other(
                        "tag -d needs a name",
                    )));
                }
                for name in names {
                    println!("{}", hatos_git::delete_tag(repo, &name)?);
                }
            } else if list || names.is_empty() {
                if !names.is_empty() || message.is_some() || annotated || force {
                    return Err(hatos_git::Error::from(std::io::Error::other(
                        "tag listing options or missing tag name are not supported",
                    )));
                }
                for name in hatos_git::tags(repo)? {
                    println!("{name}");
                }
            } else {
                if names.len() > 2 {
                    return Err(hatos_git::Error::from(std::io::Error::other(
                        "too many tag arguments",
                    )));
                }
                if let Some(update) = hatos_git::create_tag(
                    repo,
                    &names[0],
                    names.get(1).map(String::as_str),
                    message.as_deref(),
                    force,
                )? {
                    println!("{update}");
                }
            }
            Ok(())
        }
        Everyday::Rm {
            cached,
            recursive,
            force,
            quiet,
            paths,
        } => {
            for path in hatos_git::remove(
                repo,
                cwd,
                &paths,
                &hatos_git::RemoveOptions {
                    cached,
                    recursive,
                    force,
                },
            )? {
                if !quiet {
                    println!("rm '{path}'");
                }
            }
            Ok(())
        }
        Everyday::Restore {
            staged,
            worktree,
            source,
            paths,
        } => hatos_git::restore(
            repo,
            cwd,
            &paths,
            &hatos_git::RestoreOptions {
                staged,
                worktree,
                source,
            },
        ),
    }
}
