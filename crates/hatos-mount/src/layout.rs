//! The `/data` directory layout: a version and the directories to keep.

use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

/// The file under the data root that records the applied layout version.
const VERSION_FILE: &str = ".hatos-layout";

/// One directory of the layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutDir {
    /// Absolute path below the data root, such as `/var/log`.
    pub path: PathBuf,
    /// Permission bits for a directory created here.
    pub mode: u32,
}

/// The layout manifest (`config/data-layout`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataLayout {
    /// Bumped whenever directories are added.
    pub version: u32,
    /// Directories, parents first.
    pub dirs: Vec<LayoutDir>,
}

/// What [`ensure_layout`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutReport {
    /// Directories created, as listed in the layout.
    pub created: Vec<PathBuf>,
    /// The recorded version after the run (never lower than before).
    pub version: u32,
}

fn bad(line: usize, why: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("line {line}: {why}"))
}

/// Parse `version N` followed by `dir PATH MODE` lines (parents first).
///
/// # Errors
/// A missing or repeated version, or a malformed, relative, escaping,
/// duplicate or orphaned directory line.
pub fn parse_layout(text: &str) -> io::Result<DataLayout> {
    let mut version = None;
    let mut dirs: Vec<LayoutDir> = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let line = n + 1;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        match tokens.as_slice() {
            ["version", v] => {
                if version.is_some() {
                    return Err(bad(line, "version given twice"));
                }
                version = Some(
                    v.parse::<u32>()
                        .map_err(|_| bad(line, "version is not a number"))?,
                );
            }
            ["dir", name, mode] => {
                if version.is_none() {
                    return Err(bad(line, "the first entry must be `version N`"));
                }
                let path = PathBuf::from(name);
                let clean = path.is_absolute()
                    && path.components().count() > 1
                    && path
                        .components()
                        .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
                if !clean {
                    return Err(bad(
                        line,
                        format!("{name:?} must be an absolute path without `..`"),
                    ));
                }
                if dirs.iter().any(|d| d.path == path) {
                    return Err(bad(line, format!("duplicate directory {name:?}")));
                }
                if let Some(parent) = path.parent().filter(|p| p.components().count() > 1)
                    && !dirs.iter().any(|d| d.path == parent)
                {
                    return Err(bad(
                        line,
                        format!("parent of {name:?} is not listed before it"),
                    ));
                }
                let mode = u32::from_str_radix(mode, 8)
                    .ok()
                    .filter(|m| *m <= 0o7777)
                    .ok_or_else(|| bad(line, format!("{mode:?} is not an octal mode")))?;
                dirs.push(LayoutDir { path, mode });
            }
            _ => return Err(bad(line, "expected `version N` or `dir PATH MODE`")),
        }
    }
    let version = version.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "data layout has no `version N` line",
        )
    })?;
    Ok(DataLayout { version, dirs })
}

/// The filesystem operations [`ensure_layout`] needs.
pub trait LayoutFs {
    /// `Some(true)` for a directory, `Some(false)` for anything else, `None` when absent.
    ///
    /// # Errors
    /// Other I/O errors.
    fn is_dir(&self, p: &Path) -> io::Result<Option<bool>>;
    /// Create one directory with exactly `mode`.
    ///
    /// # Errors
    /// Creation failed.
    fn mkdir(&mut self, p: &Path, mode: u32) -> io::Result<()>;
    /// Read a small text file; `None` when absent.
    ///
    /// # Errors
    /// Other I/O errors.
    fn read(&self, p: &Path) -> io::Result<Option<String>>;
    /// Replace a small text file.
    ///
    /// # Errors
    /// Writing failed.
    fn write(&mut self, p: &Path, text: &str) -> io::Result<()>;
}

/// The real filesystem.
#[derive(Debug, Default, Clone, Copy)]
pub struct RealLayoutFs;

impl LayoutFs for RealLayoutFs {
    fn is_dir(&self, p: &Path) -> io::Result<Option<bool>> {
        match fs::symlink_metadata(p) {
            Ok(m) => Ok(Some(m.is_dir())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn mkdir(&mut self, p: &Path, mode: u32) -> io::Result<()> {
        fs::DirBuilder::new().mode(mode).create(p)?;
        // The umask may have stripped bits from the creation mode.
        fs::set_permissions(p, fs::Permissions::from_mode(mode))
    }

    fn read(&self, p: &Path) -> io::Result<Option<String>> {
        match fs::read_to_string(p) {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn write(&mut self, p: &Path, text: &str) -> io::Result<()> {
        fs::write(p, text)
    }
}

/// The version recorded in a version file: its last token, when numeric.
fn recorded_version(text: &str) -> Option<u32> {
    text.split_whitespace().last()?.parse().ok()
}

/// Create every missing directory of `layout` below `root` with its mode,
/// never touching existing ones, and record the layout version in
/// `root/.hatos-layout` only when it grows.
///
/// # Errors
/// A path that exists but is not a directory, or any filesystem failure.
pub fn ensure_layout(
    root: &Path,
    layout: &DataLayout,
    fs: &mut impl LayoutFs,
) -> io::Result<LayoutReport> {
    let mut created = Vec::new();
    for dir in &layout.dirs {
        let full = root.join(dir.path.strip_prefix("/").unwrap_or(&dir.path));
        match fs.is_dir(&full)? {
            Some(true) => {}
            Some(false) => {
                return Err(io::Error::other(format!(
                    "{} exists and is not a directory",
                    full.display()
                )));
            }
            None => {
                fs.mkdir(&full, dir.mode)?;
                created.push(dir.path.clone());
            }
        }
    }
    let file = root.join(VERSION_FILE);
    let recorded = fs.read(&file)?.as_deref().and_then(recorded_version);
    let version = recorded.map_or(layout.version, |r| r.max(layout.version));
    if recorded.is_none_or(|r| r < layout.version) {
        fs.write(&file, &format!("version {}\n", layout.version))?;
    }
    Ok(LayoutReport { created, version })
}
