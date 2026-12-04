//! `hatos-mount`: the label-aware fstab mounter for HATOS.
//!
//! It resolves `LABEL=` specs from on-disk superblocks through `hatos-fsprobe`,
//! checks every ext4 volume before a mount, mounts the entries of an fstab in
//! order, enables swap, and keeps the `/data` directory layout current. A mount
//! that is already correct is left alone, and a mount that is not is reported as
//! a conflict and never remounted. The same binary runs on the Rust kernel and
//! on the Linux fallback.
//!
//! The kernel boundary is the [`Platform`] trait, so the policy in [`apply`] is
//! tested without mounting anything; [`LinuxPlatform`] is the real one.

mod check;
mod label;
mod layout;
mod platform;

pub use check::{Ext4Check, Refusal, check_ext4, check_ext4_rw};
pub use label::{read_label, resolve_spec, resolve_spec_with};
pub use layout::{
    DataLayout, LayoutDir, LayoutFs, LayoutReport, RealLayoutFs, ensure_layout, parse_layout,
};
pub use platform::{
    LinuxPlatform, MountRecord, parse_mountinfo, parse_mountinfo_bytes, parse_swaps,
    parse_swaps_bytes,
};

use std::{
    collections::BTreeSet,
    fmt, fs, io,
    io::Write,
    path::{Path, PathBuf},
};

/// The `fstab` and layout paths the binary uses by default.
pub const DEFAULT_FSTAB: &str = "/etc/fstab";
/// The data layout manifest shipped on the root image.
pub const DEFAULT_LAYOUT: &str = "/usr/share/hatos/data-layout";

/// The per-mount flags an fstab entry can request, as `(bit, mountinfo name)`.
/// `ro` is special: an absent flag shows as `rw`.
const PER_MOUNT_FLAGS: [(libc::c_ulong, &str); 5] = [
    (libc::MS_RDONLY, "ro"),
    (libc::MS_NOSUID, "nosuid"),
    (libc::MS_NODEV, "nodev"),
    (libc::MS_NOEXEC, "noexec"),
    (libc::MS_NOATIME, "noatime"),
];

/// One fstab line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// First field: `LABEL=x`, a `/dev/...` node, a source directory or `tmpfs`.
    pub spec: String,
    /// Second field: the mount point (`none` for swap).
    pub target: PathBuf,
    /// Third field: the filesystem type.
    pub fstype: String,
    /// `MS_*` flags from the fourth field.
    pub flags: libc::c_ulong,
    /// Options this crate does not interpret, comma-joined, passed as mount data.
    pub data: String,
    /// `nofail` was given.
    pub nofail: bool,
}

/// The kind of mount an [`Entry`] asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Swap,
    Bind,
    Tmpfs,
    Block,
}

impl Entry {
    fn kind(&self) -> Kind {
        if self.fstype == "swap" {
            Kind::Swap
        } else if self.flags & libc::MS_BIND != 0 {
            Kind::Bind
        } else if self.fstype == "tmpfs" {
            Kind::Tmpfs
        } else {
            Kind::Block
        }
    }

    /// The label of a `LABEL=` spec.
    fn label(&self) -> Option<&str> {
        self.spec.strip_prefix("LABEL=")
    }
}

/// A malformed fstab line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// The file kind, `fstab` or `data layout`.
    pub file: &'static str,
    /// 1-based line number; 0 when the error is about the whole file.
    pub line: usize,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            write!(f, "{}: {}", self.file, self.message)
        } else {
            write!(f, "{} line {}: {}", self.file, self.line, self.message)
        }
    }
}

impl std::error::Error for ParseError {}

/// Parse an fstab. `#` comments and blank lines are ignored; fields are
/// separated by blanks or tabs, four to six per line.
///
/// # Errors
/// A line with the wrong field count, a relative mount point or a relative
/// bind source.
pub fn parse(text: &str) -> Result<Vec<Entry>, ParseError> {
    let mut entries = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let line = n + 1;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = trimmed.split_whitespace().collect();
        if !(4..=6).contains(&fields.len()) {
            return Err(ParseError {
                file: "fstab",
                line,
                message: format!("expected 4 to 6 fields, found {}", fields.len()),
            });
        }
        let target = fields[1];
        // HATOS: `none` is a target only for swap; any other entry needs an
        // absolute mount point (a relative one would be made below the cwd).
        let swap_none = target == "none" && fields[2] == "swap";
        if !swap_none && !target.starts_with('/') {
            return Err(ParseError {
                file: "fstab",
                line,
                message: format!("mount point {target:?} must be absolute (`none` only for swap)"),
            });
        }
        let mut flags = 0;
        let mut nofail = false;
        let mut data = Vec::new();
        for opt in fields[3].split(',').filter(|o| !o.is_empty()) {
            match opt {
                "defaults" | "rw" => {}
                "ro" => flags |= libc::MS_RDONLY,
                "noatime" => flags |= libc::MS_NOATIME,
                "nosuid" => flags |= libc::MS_NOSUID,
                "nodev" => flags |= libc::MS_NODEV,
                "noexec" => flags |= libc::MS_NOEXEC,
                "bind" => flags |= libc::MS_BIND,
                "nofail" => nofail = true,
                other => data.push(other),
            }
        }
        // HATOS: a bind source is a path too: a relative one would be made
        // below the cwd, and a failed mount above it would not skip it.
        if flags & libc::MS_BIND != 0 && !fields[0].starts_with('/') {
            return Err(ParseError {
                file: "fstab",
                line,
                message: format!("bind source {:?} must be an absolute path", fields[0]),
            });
        }
        entries.push(Entry {
            spec: fields[0].to_owned(),
            target: PathBuf::from(target),
            fstype: fields[2].to_owned(),
            flags,
            data: data.join(","),
            nofail,
        });
    }
    Ok(entries)
}

/// One mount as `/proc/self/mountinfo` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountState {
    /// Field 3: the backing device's `(major, minor)`.
    pub source_dev: (u32, u32),
    /// Field 4: the mount's root within its filesystem.
    pub root: PathBuf,
    /// The filesystem type.
    pub fstype: String,
    /// Field 6: the per-mount options (`rw`, `nosuid`, `noatime`, ...).
    pub mount_options: Vec<String>,
    /// The super options after the source (`rw`, `size=262144k`, ...).
    pub super_options: Vec<String>,
}

/// Whether an existing mount is what an entry asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Match {
    /// The mount is as requested.
    Same,
    /// Something else is mounted; the text finishes `HATOS mount: {target} `.
    Conflict(String),
    /// The entry's own device cannot be resolved, so nothing can be compared.
    /// This is entry-specific (the mount table itself was read fine).
    Unavailable(String),
}

/// What [`apply`] needs from the system. [`LinuxPlatform`] is the real one.
pub trait Platform {
    /// The topmost mount at `target`, if any.
    ///
    /// # Errors
    /// The mount table cannot be read.
    fn mounted(&self, target: &Path) -> io::Result<Option<MountState>>;
    /// The mount that backs `path`, with `root` set to the path's location
    /// within that filesystem.
    ///
    /// # Errors
    /// The mount table cannot be read or names no mount for the path.
    fn path_backing(&self, path: &Path) -> io::Result<MountState>;
    /// The `(major, minor)` of a device node.
    ///
    /// # Errors
    /// The node cannot be inspected.
    fn rdev(&self, dev: &Path) -> io::Result<(u32, u32)>;
    /// Create a directory and its parents.
    ///
    /// # Errors
    /// Directory creation failed.
    fn mkdir_all(&mut self, p: &Path) -> io::Result<()>;
    /// Call `mount(2)` for an entry.
    ///
    /// # Errors
    /// The kernel's error.
    fn mount(&mut self, source: &Path, entry: &Entry) -> io::Result<()>;
    /// Whether the device is an active swap area.
    ///
    /// # Errors
    /// `/proc/swaps` cannot be read.
    fn swap_active(&self, dev: &Path) -> io::Result<bool>;
    /// Call `swapon(2)`.
    ///
    /// # Errors
    /// The kernel's error.
    fn swapon(&mut self, dev: &Path) -> io::Result<()>;
    /// Turn a block spec (`LABEL=x` or `/dev/...`) into a device node.
    ///
    /// # Errors
    /// No such partition, or two with the label.
    fn resolve(&self, spec: &str) -> io::Result<PathBuf>;
    /// Check an ext4 volume before mounting it (see [`check_ext4`]).
    ///
    /// # Errors
    /// The volume is refused, with the user-facing message.
    fn check_ext4(
        &mut self,
        dev: &Path,
        expected_label: Option<&str>,
        readonly: bool,
    ) -> io::Result<()>;
    /// Create missing layout directories under `root` (see [`ensure_layout`]).
    ///
    /// # Errors
    /// A directory or the version file could not be written.
    fn ensure_layout(&mut self, root: &Path, layout: &DataLayout) -> io::Result<LayoutReport>;
    /// The tmpfs size limit Linux uses when none is given, which mountinfo
    /// then leaves out; `None` when it cannot be known.
    ///
    /// # Errors
    /// Reading the memory size failed.
    fn tmpfs_default(&self) -> io::Result<Option<TmpfsDefault>>;
}

/// The default tmpfs size limit: `mm/shmem.c` `shmem_default_max_blocks`,
/// half of `totalram_pages()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TmpfsDefault {
    /// The kernel page size in bytes.
    pub page_size: u64,
    /// The default limit in pages.
    pub max_pages: u64,
}

/// Parse a kernel size option (`256m`, `262144k`, `4096`) into bytes.
fn size_bytes(value: &str) -> Option<u64> {
    let (digits, shift) = match value.as_bytes().last()? {
        b'k' | b'K' => (&value[..value.len() - 1], 10),
        b'm' | b'M' => (&value[..value.len() - 1], 20),
        b'g' | b'G' => (&value[..value.len() - 1], 30),
        _ => (value, 0),
    };
    digits.parse::<u64>().ok()?.checked_mul(1 << shift)
}

/// Parse an octal `mode=` value.
fn mode_bits(value: &str) -> Option<u32> {
    u32::from_str_radix(value, 8).ok()
}

/// The tmpfs root mode Linux leaves out of mountinfo (`mm/shmem.c`
/// `shmem_show_options` prints `mode=` only when it differs from this).
const TMPFS_DEFAULT_MODE: u32 = 0o1777;

/// Whether the mount's super options carry `option`, comparing sizes by value.
fn has_super_option(state: &MountState, option: &str, default: Option<TmpfsDefault>) -> bool {
    let (key, value) = option.split_once('=').unwrap_or((option, ""));
    // HATOS: Linux omits a tmpfs `size=` whose page count is the default
    // (totalram_pages / 2); a requested size is rounded up to whole pages.
    if key == "size"
        && state.fstype == "tmpfs"
        && !state
            .super_options
            .iter()
            .any(|o| o.split_once('=').is_some_and(|(k, _)| k == "size"))
    {
        return default.is_some_and(|d| {
            d.page_size > 0
                && size_bytes(value).map(|b| b.div_ceil(d.page_size)) == Some(d.max_pages)
        });
    }
    // HATOS: Linux omits a tmpfs `mode=` equal to its default; a missing mode
    // is that default, never "any mode".
    if key == "mode"
        && state.fstype == "tmpfs"
        && !state
            .super_options
            .iter()
            .any(|o| o.split_once('=').is_some_and(|(k, _)| k == "mode"))
    {
        return mode_bits(value) == Some(TMPFS_DEFAULT_MODE);
    }
    state.super_options.iter().any(|have| {
        let (hkey, hvalue) = have.split_once('=').unwrap_or((have, ""));
        hkey == key
            && (hvalue == value
                || (key == "size"
                    && size_bytes(hvalue).is_some()
                    && size_bytes(hvalue) == size_bytes(value))
                // HATOS: `01777` and `1777` are the same octal mode.
                || (key == "mode"
                    && mode_bits(hvalue).is_some()
                    && mode_bits(hvalue) == mode_bits(value)))
    })
}

/// The requested per-mount flags that differ from the mount's.
fn differing_flags(entry: &Entry, state: &MountState) -> Vec<&'static str> {
    PER_MOUNT_FLAGS
        .iter()
        .filter(|(bit, name)| {
            let wanted = entry.flags & bit != 0;
            let have = state.mount_options.iter().any(|o| o == name);
            wanted != have
        })
        .map(|(_, name)| *name)
        .collect()
}

fn dev_text(dev: (u32, u32)) -> String {
    format!("{}:{}", dev.0, dev.1)
}

/// Compare an existing mount with an entry, per entry type, then the
/// per-mount flags. A difference is a [`Match::Conflict`], never a remount.
///
/// # Errors
/// Inspection failed (device, mount table).
pub fn matches(entry: &Entry, state: &MountState, p: &impl Platform) -> io::Result<Match> {
    let have = format!("has {} from {}", state.fstype, dev_text(state.source_dev));
    let conflict = |expected: String| Ok(Match::Conflict(format!("{have}, expected {expected}")));
    match entry.kind() {
        Kind::Swap => return conflict("no mount for a swap entry".to_owned()),
        Kind::Tmpfs => {
            if state.fstype != "tmpfs" {
                return conflict(format!("tmpfs {}", entry.data));
            }
            // Only an omitted size needs the kernel default.
            let default = if entry.data.split(',').any(|o| o.starts_with("size="))
                && !state.super_options.iter().any(|o| o.starts_with("size="))
            {
                p.tmpfs_default()?
            } else {
                None
            };
            if let Some(missing) = entry
                .data
                .split(',')
                .filter(|o| !o.is_empty())
                .find(|o| !has_super_option(state, o, default))
            {
                return conflict(format!("tmpfs with {missing}"));
            }
        }
        Kind::Bind => {
            let source = Path::new(&entry.spec);
            let backing = p.path_backing(source)?;
            if backing.source_dev != state.source_dev || backing.root != state.root {
                return conflict(format!(
                    "bind of {} ({} root {})",
                    entry.spec,
                    dev_text(backing.source_dev),
                    backing.root.display()
                ));
            }
        }
        Kind::Block => {
            // HATOS: a missing label or node is this entry's problem (so `nofail`
            // applies), not a failure to read the shared mount table.
            let wanted = match p.resolve(&entry.spec).and_then(|dev| p.rdev(&dev)) {
                Ok(wanted) => wanted,
                Err(e) => return Ok(Match::Unavailable(e.to_string())),
            };
            // HATOS: a bind of a subtree of the right device has root != "/";
            // the entry asks for the whole filesystem.
            if state.fstype != entry.fstype
                || state.source_dev != wanted
                || state.root != Path::new("/")
            {
                let root = if state.root == Path::new("/") {
                    String::new()
                } else {
                    format!(
                        " at its root, not a subtree (root {})",
                        state.root.display()
                    )
                };
                return conflict(format!("{} from {}{root}", entry.fstype, dev_text(wanted)));
            }
        }
    }
    let flags = differing_flags(entry, state);
    if flags.is_empty() {
        Ok(Match::Same)
    } else {
        Ok(Match::Conflict(format!(
            "{have} with differing mount flags ({}); unmount it or fix the fstab",
            flags.join(", ")
        )))
    }
}

/// The data layout manifest given to [`apply`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutInput<'a> {
    /// No manifest exists (it is optional): `/data` gets no layout upkeep.
    Absent,
    /// The manifest was loaded.
    Loaded(&'a DataLayout),
    /// A manifest exists but could not be read or parsed (the reason). The
    /// layout step fails, so `/data` is unavailable to the entries below it.
    Failed(&'a str),
}

/// What one [`apply`] run did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ApplyReport {
    /// Targets mounted or enabled by this run.
    pub applied: Vec<PathBuf>,
    /// Entries that were already correct.
    pub already: usize,
    /// `nofail` entries that failed and were skipped.
    pub skipped: Vec<PathBuf>,
    /// Entries skipped because their source lies below a failed required target.
    pub skipped_dependents: Vec<PathBuf>,
    /// Required entries that failed, with the reason.
    pub failures: Vec<(PathBuf, String)>,
    /// The mount table or a device node could not be inspected, which stopped
    /// the run (nothing can be decided safely).
    pub inspection_error: Option<String>,
}

impl ApplyReport {
    /// No required entry failed.
    #[must_use]
    pub fn is_success(&self) -> bool {
        self.failures.is_empty() && self.inspection_error.is_none()
    }
}

/// How one entry ended.
enum Outcome {
    Already,
    Applied,
    /// A failed or conflicting entry; `nofail` entries are skipped instead.
    /// A conflict never replaces what is mounted.
    Failed {
        conflict: bool,
        message: String,
    },
}

fn fail(e: &io::Error) -> Outcome {
    Outcome::Failed {
        conflict: false,
        message: e.to_string(),
    }
}

fn note(log: &mut impl Write, args: fmt::Arguments<'_>) {
    // A closed log must never stop the mounts.
    let _ = writeln!(log, "HATOS mount: {args}");
}

fn apply_swap(entry: &Entry, p: &mut impl Platform) -> io::Result<Outcome> {
    let dev = match p.resolve(&entry.spec) {
        Ok(dev) => dev,
        Err(e) => return Ok(fail(&e)),
    };
    if p.swap_active(&dev)? {
        return Ok(Outcome::Already);
    }
    Ok(match p.swapon(&dev) {
        Ok(()) => Outcome::Applied,
        Err(e) => fail(&e),
    })
}

fn apply_mount(entry: &Entry, p: &mut impl Platform) -> io::Result<Outcome> {
    if let Some(state) = p.mounted(&entry.target)? {
        return Ok(match matches(entry, &state, p)? {
            Match::Same => Outcome::Already,
            Match::Conflict(message) => Outcome::Failed {
                conflict: true,
                message,
            },
            Match::Unavailable(message) => Outcome::Failed {
                conflict: false,
                message,
            },
        });
    }
    let kind = entry.kind();
    if kind == Kind::Bind
        && let Err(e) = p.mkdir_all(Path::new(&entry.spec))
    {
        return Ok(fail(&e));
    }
    if let Err(e) = p.mkdir_all(&entry.target) {
        return Ok(fail(&e));
    }
    let source = if kind == Kind::Block {
        match p.resolve(&entry.spec) {
            Ok(dev) => dev,
            Err(e) => return Ok(fail(&e)),
        }
    } else {
        PathBuf::from(&entry.spec)
    };
    if kind == Kind::Block
        && entry.fstype == "ext4"
        && let Err(e) = p.check_ext4(&source, entry.label(), entry.flags & libc::MS_RDONLY != 0)
    {
        return Ok(fail(&e));
    }
    Ok(match p.mount(&source, entry) {
        Ok(()) => Outcome::Applied,
        Err(e) => fail(&e),
    })
}

/// Apply `entries` in order.
///
/// Each entry that is already mounted as requested is skipped; one that
/// conflicts, or fails and is not `nofail`, is a failure, after which the
/// entries whose source lies below its target are skipped and the independent
/// ones still run. After the `/data` entry is mounted or matched and a `layout`
/// is loaded, missing layout directories are created before the binds run; a
/// failed layout step or a manifest that could not be loaded makes `/data`
/// unavailable to the entries below it.
///
/// An inspection error (the mount table, a device node) cannot be decided
/// safely, so the run stops and the report carries it in `inspection_error`.
/// A missing device for one entry is that entry's failure, not an inspection
/// error.
pub fn apply(
    entries: &[Entry],
    layout: LayoutInput<'_>,
    p: &mut impl Platform,
    log: &mut impl Write,
) -> ApplyReport {
    let mut report = ApplyReport::default();
    let mut unavailable: BTreeSet<PathBuf> = BTreeSet::new();
    for entry in entries {
        let target = &entry.target;
        if let Some(down) = unavailable
            .iter()
            .find(|t| Path::new(&entry.spec).starts_with(t))
        {
            note(
                log,
                format_args!(
                    "{} skipped: {} unavailable",
                    target.display(),
                    down.display()
                ),
            );
            report.skipped_dependents.push(target.clone());
            unavailable.insert(target.clone());
            continue;
        }
        let outcome = if entry.kind() == Kind::Swap {
            apply_swap(entry, p)
        } else {
            apply_mount(entry, p)
        };
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(e) => {
                note(log, format_args!("cannot inspect mounts: {e}"));
                report.inspection_error = Some(e.to_string());
                return report;
            }
        };
        match outcome {
            Outcome::Already => {
                report.already += 1;
                if entry.kind() == Kind::Swap {
                    note(log, format_args!("swap {} already active", entry.spec));
                } else {
                    note(log, format_args!("{} already mounted", target.display()));
                }
            }
            Outcome::Applied => {
                note(
                    log,
                    format_args!("{} mounted from {}", target.display(), entry.spec),
                );
                report.applied.push(target.clone());
            }
            Outcome::Failed { conflict, message } => {
                if entry.nofail {
                    // HATOS: `nofail` also covers a conflict; the existing mount stays.
                    note(log, format_args!("{} skipped: {message}", target.display()));
                    report.skipped.push(target.clone());
                } else {
                    if conflict {
                        note(log, format_args!("{} {message}", target.display()));
                    } else {
                        note(log, format_args!("{} failed: {message}", target.display()));
                    }
                    report.failures.push((target.clone(), message));
                    unavailable.insert(target.clone());
                }
                continue;
            }
        }
        if target != Path::new("/data") {
            continue;
        }
        let result = match layout {
            LayoutInput::Absent => continue,
            LayoutInput::Loaded(layout) => p.ensure_layout(target, layout),
            // HATOS: a broken manifest must not let the binds create their
            // sources on an incomplete layout.
            LayoutInput::Failed(reason) => Err(io::Error::other(reason)),
        };
        match result {
            Ok(r) => note(
                log,
                format_args!(
                    "data layout v{} ({} directories created)",
                    r.version,
                    r.created.len()
                ),
            ),
            Err(e) => {
                note(log, format_args!("data layout failed: {e}"));
                report
                    .failures
                    .push((PathBuf::from("data layout"), e.to_string()));
                // HATOS: entries backed by /data wait for a complete layout.
                unavailable.insert(target.clone());
            }
        }
    }
    if !entries.is_empty() && report.already == entries.len() {
        note(log, format_args!("nothing to do"));
    }
    report
}

/// The optional `FSTAB` operand of `hatos-mount [FSTAB]` (the arguments after
/// the program name).
///
/// # Errors
/// More than one operand, as the usage text to print.
pub fn fstab_arg(
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> Result<Option<PathBuf>, String> {
    let mut args = args.into_iter();
    let first = args.next().map(PathBuf::from);
    if let Some(extra) = args.next() {
        return Err(format!(
            "unexpected argument {:?}\nusage: hatos-mount [FSTAB]",
            extra.to_string_lossy()
        ));
    }
    Ok(first)
}

/// The whole program: read the fstab (`fstab` if given, else `default_fstab`)
/// and the layout manifest, apply them, and return the exit status.
///
/// A missing *default* fstab is not an error (initramfs boots have none); a
/// missing explicit one is.
pub fn run(
    fstab: Option<&Path>,
    default_fstab: &Path,
    layout_path: &Path,
    p: &mut impl Platform,
    log: &mut impl Write,
) -> i32 {
    let path = fstab.unwrap_or(default_fstab);
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound && fstab.is_none() => {
            note(
                log,
                format_args!("{} not found; nothing to mount", path.display()),
            );
            return 0;
        }
        Err(e) => {
            note(log, format_args!("{}: {e}", path.display()));
            return 1;
        }
    };
    let entries = match parse(&text) {
        Ok(entries) => entries,
        Err(e) => {
            note(log, format_args!("{}: {e}", path.display()));
            return 1;
        }
    };
    let layout = match fs::read_to_string(layout_path) {
        Ok(text) => parse_layout(&text).map(Some).map_err(|e| e.to_string()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
    .map_err(|e| format!("{}: {e}", layout_path.display()));
    let input = match &layout {
        Ok(Some(layout)) => LayoutInput::Loaded(layout),
        Ok(None) => LayoutInput::Absent,
        Err(failure) => {
            note(log, format_args!("data layout {failure}"));
            LayoutInput::Failed(failure)
        }
    };
    let status = i32::from(layout.is_err());
    if apply(&entries, input, p, log).is_success() {
        status
    } else {
        1
    }
}

#[cfg(test)]
mod tests;
