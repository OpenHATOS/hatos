use clap::Subcommand;
use std::path::{Path, PathBuf};

#[derive(Subcommand)]
pub enum Everyday {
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
