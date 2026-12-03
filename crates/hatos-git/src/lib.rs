//! Git operations for the `hgit` command, built on gitoxide (`gix`).
//!
//! This is original HATOS code that uses the unmodified `gix` crates from
//! <https://github.com/GitoxideLabs/gitoxide> (MIT OR Apache-2.0). It is not a
//! drop-in `git`: it covers a small set of commands and anonymous network
//! access over HTTP(S) only. See the package README for the exact scope and limits.

mod branch;
mod commit;
mod diff;
mod pathspec;
mod status;
mod worktree;

pub use branch::{branches, checkout, create_branch};
pub use commit::{LogEntry, add, commit, log};
pub use diff::diff;
pub use status::{Change, StatusEntry, current_branch, status};

use std::fmt;

/// Error for every `hgit` operation. It carries a readable message.
#[derive(Debug)]
pub struct Error(String);

impl Error {
    pub(crate) fn msg(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<E: std::error::Error> From<E> for Error {
    fn from(error: E) -> Self {
        Self(error.to_string())
    }
}

/// Result alias for `hgit` operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Create a repository (with a `main` branch) in `directory`.
///
/// # Errors
///
/// Returns an error if the repository cannot be created.
pub fn init(directory: &std::path::Path) -> Result<gix::Repository> {
    std::fs::create_dir_all(directory)?;
    Ok(gix::init(directory)?)
}

/// Open the repository containing `directory`, searching its parents.
///
/// # Errors
///
/// Returns an error if no repository is found.
pub fn open(directory: &std::path::Path) -> Result<gix::Repository> {
    gix::discover(directory).map_err(|_| Error::msg("not a git repository (or any parent)"))
}

pub(crate) fn workdir(repo: &gix::Repository) -> Result<std::path::PathBuf> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| Error::msg("this is a bare repository"))?;
    Ok(std::fs::canonicalize(workdir)?)
}

/// Write `index` with the default options and the umask for permissions.
#[allow(clippy::default_trait_access)] // `gix::fs` is not re-exported, so the type cannot be named
pub(crate) fn write_index(index: &mut gix::index::File) -> Result<()> {
    index.write(gix::index::write::Options::default(), Default::default())?;
    Ok(())
}

mod restore;
pub use restore::{RestoreOptions, restore};

mod remove;
pub use remove::{RemoveOptions, remove};

mod tag;
pub use tag::{create_tag, delete_tag, tags};

mod amend;
pub use amend::amend;

mod revdiff;
pub use revdiff::revision_diff;

mod show;
pub use show::show;

mod rename;
pub use rename::rename;

#[allow(dead_code)]
#[path = "net/http.rs"]
mod net_http;

#[path = "net/safe_tree.rs"]
mod net_safe_tree;
pub use net_safe_tree::check_tree_safe;

mod net;
pub use net::{
    CloneOutcome, FetchUpdate, RefUpdateKind, Remote, clone, fetch, remote_add, remotes,
};
