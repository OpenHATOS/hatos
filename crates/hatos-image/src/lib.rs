//! Host-only SD image builder for HATOS.
//!
//! `hatos-image` builds and updates `build/hatos-sd.img`: an MBR with a FAT32
//! boot partition, an ext4 root, swap and an ext4 data partition. Updates
//! rewrite only p1–p3 and never p4; every writer first takes an `OFD` lock on
//! the whole image, and repair runs on a staged clone that is published with
//! one atomic `rename(2)`. It shells out to `e2fsprogs` (`mke2fs`, `debugfs`,
//! `e2fsck`) and is excluded from guest builds.

pub mod boot_env;
#[cfg(target_os = "linux")]
pub mod card;
#[cfg(target_os = "linux")]
mod card_cmd;
pub mod card_fingerprint;
#[cfg(target_os = "linux")]
mod card_image;
#[cfg(target_os = "linux")]
mod card_record;
#[cfg(target_os = "linux")]
pub mod card_sys;
pub mod cli;
pub mod debugfs_script;
pub mod ext4;
pub mod fat;
pub mod install;
pub mod lock;
pub mod mbr;
pub mod probe;
mod release_cmd;
pub mod repair;
pub mod sparse;
pub mod swap;
pub mod testing;

pub use install::{Inputs, Outcome, Plan, decide, install};
pub use mbr::{LayoutKind, PartKind, Partition, decode_mbr, encode_mbr, layout};
pub use swap::swap_header;

use std::{
    collections::HashMap,
    fs, io,
    path::{Component, Path, PathBuf},
};

/// What a list line creates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    /// A directory.
    Dir,
    /// A regular file copied from this source path.
    File(PathBuf),
    /// A symbolic link to this target.
    Symlink(String),
}

/// One entry of a `gen_init_cpio` style list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Path relative to the root, without a leading `/`.
    pub path: PathBuf,
    /// What to create.
    pub kind: EntryKind,
    /// Permission bits.
    pub mode: u32,
    /// Owner.
    pub uid: u32,
    /// Group.
    pub gid: u32,
}

pub(crate) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn relative_path(name: &str, line: usize) -> io::Result<PathBuf> {
    let mut path = PathBuf::new();
    for component in Path::new(name).components() {
        match component {
            Component::Normal(part) => path.push(part),
            Component::RootDir | Component::CurDir => {}
            _ => {
                return Err(invalid(format!(
                    "line {line}: path {name:?} contains '..' or a prefix"
                )));
            }
        }
    }
    Ok(path)
}

fn octal(token: &str, line: usize) -> io::Result<u32> {
    u32::from_str_radix(token, 8)
        .ok()
        .filter(|mode| *mode <= 0o7777)
        .ok_or_else(|| invalid(format!("line {line}: bad mode {token:?}")))
}

fn number(token: &str, line: usize) -> io::Result<u32> {
    token
        .parse()
        .map_err(|_| invalid(format!("line {line}: bad id {token:?}")))
}

/// A parsed list line: name, kind, mode, uid, gid.
type ParsedLine<'a> = (&'a str, EntryKind, u32, u32, u32);

/// One list line's `(name, kind, mode, uid, gid)`, or `None` for skipped node kinds.
fn parse_entry<'a>(tokens: &[&'a str], line: usize) -> io::Result<Option<ParsedLine<'a>>> {
    let need = |count: usize| {
        if tokens.len() < count {
            Err(invalid(format!(
                "line {line}: {:?} needs {} fields",
                tokens[0],
                count - 1
            )))
        } else {
            Ok(())
        }
    };
    Ok(Some(match tokens[0] {
        "nod" | "pipe" | "sock" => return Ok(None),
        "dir" => {
            need(5)?;
            (
                tokens[1],
                EntryKind::Dir,
                octal(tokens[2], line)?,
                number(tokens[3], line)?,
                number(tokens[4], line)?,
            )
        }
        "file" => {
            need(6)?;
            let source = PathBuf::from(tokens[2]);
            if !source.is_file() {
                return Err(invalid(format!(
                    "line {line}: source file {} does not exist",
                    source.display()
                )));
            }
            (
                tokens[1],
                EntryKind::File(source),
                octal(tokens[3], line)?,
                number(tokens[4], line)?,
                number(tokens[5], line)?,
            )
        }
        "slink" => {
            need(6)?;
            (
                tokens[1],
                EntryKind::Symlink(tokens[2].to_owned()),
                octal(tokens[3], line)?,
                number(tokens[4], line)?,
                number(tokens[5], line)?,
            )
        }
        other => {
            return Err(invalid(format!(
                "line {line}: unknown entry kind {other:?}"
            )));
        }
    }))
}

/// Parse `gen_init_cpio` list text (`dir`, `file`, `slink`; `nod`, `pipe` and
/// `sock` are skipped). Missing parent directories are inserted as mode 0755
/// ahead of their children, `..` components are rejected, and a `file` source
/// that does not exist is an error naming the line.
///
/// # Errors
/// Any malformed line, duplicate path, or missing source file.
pub fn parse_list(text: &str) -> io::Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut index: HashMap<PathBuf, usize> = HashMap::new();
    for (n, raw) in text.lines().enumerate() {
        let line = n + 1;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        let Some((name, kind, mode, uid, gid)) = parse_entry(&tokens, line)? else {
            continue;
        };
        let path = relative_path(name, line)?;
        if path.as_os_str().is_empty() {
            continue;
        }
        let mut ancestors: Vec<PathBuf> = path
            .ancestors()
            .skip(1)
            .filter(|a| !a.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .collect();
        ancestors.reverse();
        for parent in ancestors {
            if !index.contains_key(&parent) {
                index.insert(parent.clone(), entries.len());
                entries.push(Entry {
                    path: parent,
                    kind: EntryKind::Dir,
                    mode: 0o755,
                    uid: 0,
                    gid: 0,
                });
            }
        }
        match index.get(&path) {
            Some(&at) if kind == EntryKind::Dir && entries[at].kind == EntryKind::Dir => {
                entries[at].mode = mode;
                entries[at].uid = uid;
                entries[at].gid = gid;
            }
            Some(_) => return Err(invalid(format!("line {line}: duplicate entry {name:?}"))),
            None => {
                index.insert(path.clone(), entries.len());
                entries.push(Entry {
                    path,
                    kind,
                    mode,
                    uid,
                    gid,
                });
            }
        }
    }
    Ok(entries)
}

/// Directories the root image must not populate: they are backed by the data
/// partition or tmpfs at run time, so the root ships only the empty directories.
const DATA_BACKED: [&str; 6] = ["home", "var", "usr/local", "etc/local", "data", "tmp"];

/// Reject any entry strictly below `/home`, `/var`, `/usr/local`, `/etc/local`,
/// `/data` or `/tmp`.
///
/// # Errors
/// The first offending entry.
pub fn check_root_entries(entries: &[Entry]) -> io::Result<()> {
    for entry in entries {
        for mount in DATA_BACKED {
            if entry.path.starts_with(mount) && entry.path != Path::new(mount) {
                return Err(invalid(format!(
                    "root image entry /{} lies below /{mount}, which is a data-backed mount point",
                    entry.path.display()
                )));
            }
        }
    }
    Ok(())
}

/// The marker `hatos-mount` keeps at the root of the data partition; the
/// manifest may not name a top-level directory starting with it.
const LAYOUT_MARKER: &str = ".hatos-layout";

/// The data partition layout: a version and the directories to create.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataLayout {
    /// Layout version; bumped when directories are added.
    pub version: u32,
    /// Directories, parents first.
    pub dirs: Vec<Entry>,
}

/// Parse `config/data-layout`: `version N`, then `dir PATH MODE` lines.
///
/// # Errors
/// A missing or repeated `version`, or a malformed or escaping `dir` line.
pub fn parse_layout(text: &str) -> io::Result<DataLayout> {
    let mut version = None;
    let mut dirs: Vec<Entry> = Vec::new();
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
                    return Err(invalid(format!("line {line}: version given twice")));
                }
                version = Some(number(v, line)?);
            }
            ["dir", name, mode] => {
                if version.is_none() {
                    return Err(invalid(format!(
                        "line {line}: the first entry must be `version N`"
                    )));
                }
                // HATOS: the same rules as hatos-mount's parser, which reads
                // this manifest again at every boot: absolute paths only, and
                // the top-level `.hatos-layout*` names hold its marker files.
                if !name.starts_with('/') {
                    return Err(invalid(format!(
                        "line {line}: {name:?} must be an absolute path"
                    )));
                }
                let path = relative_path(name, line)?;
                if path.components().next().is_some_and(|c| {
                    c.as_os_str()
                        .as_encoded_bytes()
                        .starts_with(LAYOUT_MARKER.as_bytes())
                }) {
                    return Err(invalid(format!(
                        "line {line}: {name:?} is reserved for the layout marker ({LAYOUT_MARKER}*)"
                    )));
                }
                if path.as_os_str().is_empty() || dirs.iter().any(|d| d.path == path) {
                    return Err(invalid(format!(
                        "line {line}: empty or duplicate directory {name:?}"
                    )));
                }
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
                    && !dirs.iter().any(|d| d.path == parent)
                {
                    return Err(invalid(format!(
                        "line {line}: parent of {name:?} is not listed before it"
                    )));
                }
                dirs.push(Entry {
                    path,
                    kind: EntryKind::Dir,
                    mode: octal(mode, line)?,
                    uid: 0,
                    gid: 0,
                });
            }
            _ => {
                return Err(invalid(format!(
                    "line {line}: expected `version N` or `dir PATH MODE`"
                )));
            }
        }
    }
    let version = version.ok_or_else(|| invalid("data layout has no `version N` line"))?;
    Ok(DataLayout { version, dirs })
}

/// Add `gen_init_cpio` list entries to a data volume at the paths they name
/// (relative to the data root), keeping the layout's own directories when both
/// name the same directory. The extra list may not touch a layout marker.
///
/// # Errors
/// A path that collides with a non-directory layout entry, or a reserved
/// top-level name.
pub fn merge_root_entries(layout: &mut DataLayout, entries: &[Entry]) -> io::Result<()> {
    for entry in entries {
        if entry.path.components().next().is_some_and(|c| {
            c.as_os_str()
                .as_encoded_bytes()
                .starts_with(LAYOUT_MARKER.as_bytes())
        }) {
            return Err(invalid(format!(
                "data entry /{} is reserved for the layout marker ({LAYOUT_MARKER}*)",
                entry.path.display()
            )));
        }
        match layout.dirs.iter().find(|d| d.path == entry.path) {
            Some(existing) if existing.kind == EntryKind::Dir && entry.kind == EntryKind::Dir => {}
            Some(_) => {
                return Err(invalid(format!(
                    "data entry /{} conflicts with the data layout",
                    entry.path.display()
                )));
            }
            None => layout.dirs.push(entry.clone()),
        }
    }
    Ok(())
}

/// Read and parse a list file, naming the file in any error.
///
/// # Errors
/// Read or parse failure.
pub fn read_list(path: &Path) -> io::Result<Vec<Entry>> {
    let text = fs::read_to_string(path)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    parse_list(&text).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

/// Read and parse a data layout file, naming the file in any error.
///
/// # Errors
/// Read or parse failure.
pub fn read_layout(path: &Path) -> io::Result<DataLayout> {
    let text = fs::read_to_string(path)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    parse_layout(&text).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

#[cfg(test)]
mod tests;
