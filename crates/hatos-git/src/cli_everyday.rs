use clap::Subcommand;
use std::path::{Path, PathBuf};

#[derive(Subcommand)]
pub enum Everyday {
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

pub fn run(command: Everyday, repo: &gix::Repository, cwd: &Path) -> hatos_git::Result<()> {
    match command {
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
