//! ext4 volumes made with the host's `e2fsprogs`, in the one shared HATOS format.
//!
//! Every volume is made with `config/mke2fs.conf` pinned through
//! `MKE2FS_CONFIG` (so the host's `/etc/mke2fs.conf` is never read), the
//! feature list from `config/ext4-features.conf`, and a staged directory tree
//! whose ownership and modes are then set exactly with `debugfs`.

use std::{
    collections::HashSet,
    fmt::Write as _,
    fs::{self, File},
    io::{self, Write as _},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use crate::{
    Entry, EntryKind,
    debugfs_script::{DebugfsScript, MAX_WORD_BYTES, check_debugfs_script, usage_line},
    invalid,
    probe::{Masks, PartReader},
};
use hatos_fsprobe::{Ext4Super, ReadAt, ext4_journal_super};

/// The shared feature list, one comma-separated line.
const FEATURES: &str = include_str!("../../../config/ext4-features.conf");
/// The pinned mke2fs profile.
pub const MKE2FS_CONFIG: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/mke2fs.conf");

/// Journal size in MiB for the root and data partitions.
pub const JOURNAL_MIB: u32 = 64;
/// The exact superblock masks every HATOS volume has.
pub const EXPECTED_MASKS: (u32, u32, u32) = (0x0c, 0x242, 0x46b);

/// The parameters of an ext4 volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ext4Spec {
    /// Feature names for `-O none,...`.
    pub features: Vec<String>,
    /// Journal size in MiB (`-J size=`).
    pub journal_mib: u32,
}

impl Ext4Spec {
    /// The shared format with a journal of `journal_mib`.
    #[must_use]
    pub fn shared(journal_mib: u32) -> Self {
        Self {
            features: FEATURES.trim().split(',').map(str::to_owned).collect(),
            journal_mib,
        }
    }
}

/// A parsed `e2fsprogs` version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct E2fsVersion {
    /// Major number.
    pub major: u32,
    /// Minor number.
    pub minor: u32,
    /// Patch number.
    pub patch: u32,
}

const REQUIREMENT: &str =
    "HATOS needs e2fsprogs 1.47.x (mke2fs, debugfs, e2fsck); install the e2fsprogs package";

/// Parse `mke2fs -V` output such as `mke2fs 1.47.4 (6-Mar-2025)`.
///
/// # Errors
/// Output that is not a 1.47.x version, naming the requirement.
pub fn parse_version(output: &str) -> io::Result<E2fsVersion> {
    let version = output
        .split_whitespace()
        .find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()) && w.contains('.'))
        .and_then(|w| {
            let mut it = w.split('.').map(str::parse::<u32>);
            Some(E2fsVersion {
                major: it.next()?.ok()?,
                minor: it.next()?.ok()?,
                patch: it.next().and_then(Result::ok).unwrap_or(0),
            })
        })
        .ok_or_else(|| {
            invalid(format!(
                "cannot read the mke2fs version from {output:?}; {REQUIREMENT}"
            ))
        })?;
    if version.major != 1 || version.minor != 47 {
        return Err(invalid(format!(
            "found e2fsprogs {}.{}.{}; {REQUIREMENT}",
            version.major, version.minor, version.patch
        )));
    }
    Ok(version)
}

/// Check one tool through an injected runner of `<tool> -V`.
///
/// # Errors
/// A missing tool or an unsupported version.
pub fn check_program_with(
    program: &str,
    run: impl FnOnce() -> io::Result<String>,
) -> io::Result<E2fsVersion> {
    let text = run().map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            invalid(format!("{program} not found; {REQUIREMENT}"))
        } else {
            e
        }
    })?;
    parse_version(&text)
}

/// Check the installed `mke2fs` through an injected runner of `mke2fs -V`.
///
/// # Errors
/// A missing tool or an unsupported version.
pub fn check_tools_with(run: impl FnOnce() -> io::Result<String>) -> io::Result<E2fsVersion> {
    check_program_with("mke2fs", run)
}

/// Check one installed tool (`<tool> -V` prints to stderr).
///
/// # Errors
/// A missing tool or an unsupported version.
pub fn check_program(program: &str) -> io::Result<E2fsVersion> {
    check_program_with(program, || {
        let out = Command::new(program).arg("-V").output()?;
        Ok(format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ))
    })
}

/// Check every e2fsprogs tool HATOS runs (`mke2fs`, `debugfs`, `e2fsck`).
///
/// # Errors
/// A missing tool or an unsupported version, naming the requirement.
pub fn check_tools() -> io::Result<E2fsVersion> {
    check_program("debugfs")?;
    check_program("e2fsck")?;
    check_program("mke2fs")
}

/// The exact `mke2fs` command for a volume (not yet run).
#[must_use]
pub fn mke2fs_command(
    spec: &Ext4Spec,
    out: &Path,
    bytes: u64,
    label: &str,
    stage: Option<&Path>,
) -> Command {
    let mut cmd = Command::new("mke2fs");
    cmd.env("MKE2FS_CONFIG", MKE2FS_CONFIG);
    cmd.args(["-q", "-F", "-T", "hatos", "-O"]);
    cmd.arg(format!("none,{}", spec.features.join(",")));
    cmd.args(["-b", "4096", "-I", "256", "-J"]);
    cmd.arg(format!("size={}", spec.journal_mib));
    cmd.args([
        "-E",
        "lazy_itable_init=0,lazy_journal_init=0,root_owner=0:0",
        "-L",
        label,
    ]);
    if let Some(stage) = stage {
        cmd.arg("-d").arg(stage);
    }
    cmd.arg(out);
    cmd.arg(format!("{}k", bytes / 1024));
    cmd
}

fn run(mut cmd: Command, what: &str) -> io::Result<Output> {
    cmd.output().map_err(|e| tool_error(e, what))
}

fn tool_error(e: io::Error, what: &str) -> io::Error {
    if e.kind() == io::ErrorKind::NotFound {
        invalid(format!("{what} not found; {REQUIREMENT}"))
    } else {
        e
    }
}

/// Copy `entries` into `dir`, refusing any path that passes through a staged symlink.
///
/// # Errors
/// A path through a symlink, or an I/O error.
pub fn stage_entries(entries: &[Entry], dir: &Path) -> io::Result<()> {
    let mut links: HashSet<PathBuf> = HashSet::new();
    for entry in entries {
        if entry.path.ancestors().skip(1).any(|a| links.contains(a)) {
            return Err(invalid(format!(
                "entry /{} passes through a symbolic link",
                entry.path.display()
            )));
        }
        let target = dir.join(&entry.path);
        match &entry.kind {
            EntryKind::Dir => fs::create_dir_all(&target)?,
            EntryKind::File(source) => {
                fs::copy(source, &target)
                    .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", source.display())))?;
            }
            EntryKind::Symlink(to) => {
                symlink(to, &target)?;
                links.insert(entry.path.clone());
            }
        }
    }
    Ok(())
}

fn type_bits(kind: &EntryKind) -> u32 {
    match kind {
        EntryKind::Dir => 0o040_000,
        EntryKind::File(_) => 0o100_000,
        EntryKind::Symlink(_) => 0o120_000,
    }
}

fn debugfs_path(entry: &Entry) -> io::Result<String> {
    let text = format!("/{}", entry.path.display());
    if text
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | '\0'))
    {
        return Err(invalid(format!(
            "path {text:?} contains characters debugfs cannot take"
        )));
    }
    // HATOS: the script allowlist takes words of at most MAX_WORD_BYTES.
    if text.len() > MAX_WORD_BYTES {
        return Err(invalid(format!(
            "path /{}... is {} bytes; debugfs scripts take paths of at most {MAX_WORD_BYTES} bytes",
            entry
                .path
                .iter()
                .next()
                .map_or_else(String::new, |c| c.to_string_lossy().into_owned()),
            text.len()
        )));
    }
    Ok(text)
}

/// Build the volume at `out` (`bytes` long) from `entries`, label `label`.
///
/// Stages the tree under a temporary directory next to `out` (never `/tmp`),
/// runs `mke2fs -d`, then sets every entry's mode and ownership with `debugfs`
/// (the staged files belong to the host user) and verifies the result.
///
/// # Errors
/// A missing tool, a failing command, an unstageable entry, or a volume that
/// does not match `entries`.
pub fn make_ext4(
    entries: &[Entry],
    out: &Path,
    bytes: u64,
    label: &str,
    journal_mib: u32,
) -> io::Result<()> {
    make_ext4_gated(check_tools, entries, out, bytes, label, journal_mib)
}

/// [`make_ext4`] with an injected tool check, run before anything is created.
///
/// # Errors
/// The gate's error, or as [`make_ext4`].
pub fn make_ext4_gated(
    gate: impl FnOnce() -> io::Result<E2fsVersion>,
    entries: &[Entry],
    out: &Path,
    bytes: u64,
    label: &str,
    journal_mib: u32,
) -> io::Result<()> {
    gate()?;
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stage = tempfile::Builder::new()
        .prefix(".hatos-stage-")
        .tempdir_in(parent)?;
    stage_entries(entries, stage.path())?;
    File::create(out)?.set_len(bytes)?;
    let spec = Ext4Spec::shared(journal_mib);
    let output = run(
        mke2fs_command(&spec, out, bytes, label, Some(stage.path())),
        "mke2fs",
    )?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "mke2fs failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    let script = ownership_script(entries)?;
    // HATOS: the script goes to this child's stdin, never through a shared file.
    run_debugfs_text(&["-w"], &script, out)
        .map_err(|e| io::Error::other(format!("debugfs ownership pass failed: {e}")))?;
    verify_ext4(entries, out)
}

/// The ownership pass: mode, owner and group of `/` and every entry, and the
/// host's `security.selinux` label removed. Always passes
/// [`check_debugfs_script`] (asserted in debug builds and by a test).
///
/// # Errors
/// A path `debugfs` cannot take.
pub fn ownership_script(entries: &[Entry]) -> io::Result<String> {
    let mut script =
        String::from("sif / mode 040755\nsif / uid 0\nsif / gid 0\nea_rm / security.selinux\n");
    for entry in entries {
        let path = debugfs_path(entry)?;
        let _ = writeln!(
            script,
            "sif {path} mode 0{:o}",
            type_bits(&entry.kind) | entry.mode
        );
        let _ = writeln!(script, "sif {path} uid {}", entry.uid);
        let _ = writeln!(script, "sif {path} gid {}", entry.gid);
        let _ = writeln!(script, "ea_rm {path} security.selinux");
    }
    debug_assert!(check_debugfs_script(&script).is_ok(), "{script}");
    Ok(script)
}

/// The verification script: `stat` of every entry, with the paths in order.
/// Always passes [`check_debugfs_script`] (asserted in debug builds and by a test).
///
/// # Errors
/// A path `debugfs` cannot take.
pub fn verify_script(entries: &[Entry]) -> io::Result<(String, Vec<String>)> {
    let mut script = String::new();
    let mut paths = Vec::with_capacity(entries.len());
    for entry in entries {
        let path = debugfs_path(entry)?;
        let _ = writeln!(script, "stat {path}");
        paths.push(path);
    }
    debug_assert!(check_debugfs_script(&script).is_ok(), "{script}");
    Ok((script, paths))
}

/// Run `debugfs <flags> <script> <image>` and return its stdout.
///
/// `debugfs` exits 0 even when a command fails. It writes most command errors
/// to stderr, so a nonzero exit status or any stderr line besides the version
/// banner is an error, and so is an allowlisted command's `Usage:` line on
/// stdout. This is a second guard: scripts are first checked against the
/// allowlist ([`check_debugfs_script`]), because some errors reach stdout only.
///
/// # Errors
/// A missing `debugfs`, a nonzero exit status, or a command error.
pub fn run_debugfs(flags: &[&str], script: &Path, image: &Path) -> io::Result<String> {
    let mut cmd = Command::new("debugfs");
    cmd.args(flags).arg(script).arg(image);
    debugfs_result(&run(cmd, "debugfs")?)
}

/// Parse `script` against the allowlist, then run its normalized form
/// ([`DebugfsScript::emit`]) with `debugfs -w -f -` on `image`. The user's text
/// never reaches `debugfs`: comments and blank lines are dropped and every
/// line is rebuilt from the parsed command. Returns stdout.
///
/// # Errors
/// A refused line (before `debugfs` runs), or as [`run_debugfs`].
pub fn run_checked_debugfs_script(script: &str, image: &Path) -> io::Result<String> {
    let parsed = DebugfsScript::parse(script)?;
    run_debugfs_text(&["-w"], &parsed.emit(), image)
}

/// Run `debugfs <flags> -f - <image>` with `text` on stdin (so no file can
/// change between a check and the run). Returns stdout.
///
/// # Errors
/// As [`run_debugfs`].
///
/// # Panics
/// Never: the child's stdin is always piped.
pub fn run_debugfs_text(flags: &[&str], text: &str, image: &Path) -> io::Result<String> {
    let mut child = Command::new("debugfs")
        .args(flags)
        .args(["-f", "-"])
        .arg(image)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| tool_error(e, "debugfs"))?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let text = text.to_owned();
    let writer = std::thread::spawn(move || stdin.write_all(text.as_bytes()));
    let output = child.wait_with_output()?;
    writer
        .join()
        .map_err(|_| io::Error::other("debugfs stdin writer panicked"))??;
    debugfs_result(&output)
}

/// Run the read-only request `debugfs -R <request> <image>` (for example
/// `logdump`). Returns stdout.
///
/// # Errors
/// As [`run_debugfs`].
pub fn debugfs_request(request: &str, image: &Path) -> io::Result<String> {
    let mut cmd = Command::new("debugfs");
    cmd.args(["-R", request]).arg(image);
    debugfs_result(&run(cmd, "debugfs")?)
}

fn debugfs_result(output: &Output) -> io::Result<String> {
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        return Err(io::Error::other(format!("debugfs failed: {stderr}")));
    }
    if let Some(line) = debugfs_script_failure(&stderr) {
        return Err(io::Error::other(format!("debugfs script failed: {line}")));
    }
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if let Some(line) = usage_line(&stdout) {
        return Err(io::Error::other(format!("debugfs script failed: {line}")));
    }
    Ok(stdout)
}

/// The first line of `debugfs` stderr that reports a failed command.
///
/// `debugfs` exits 0 (and sometimes 1 only for the last command) when a command
/// in a script fails, but it writes every command error to stderr. The only
/// legitimate stderr line is the version banner `debugfs 1.47.x (date)`.
#[must_use]
pub fn debugfs_script_failure(stderr: &str) -> Option<String> {
    stderr
        .lines()
        .map(str::trim_end)
        .find(|line| !line.is_empty() && !is_debugfs_banner(line))
        .map(str::to_owned)
}

fn is_debugfs_banner(line: &str) -> bool {
    line.strip_prefix("debugfs ")
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()) && rest.ends_with(')'))
}

/// Check every entry of `entries` in the ext4 volume at `image` with `debugfs
/// stat`: type, owner, group, mode and (short) symlink target.
///
/// `debugfs` exits 0 even when a command fails, so its stderr is checked too.
///
/// # Errors
/// The first mismatch, naming the path.
pub fn verify_ext4(entries: &[Entry], image: &Path) -> io::Result<()> {
    let (script, paths) = verify_script(entries)?;
    let text = run_debugfs_text(&[], &script, image)?;
    for (entry, path) in entries.iter().zip(&paths) {
        let marker = format!("debugfs: stat {path}\n");
        let start = text
            .find(&marker)
            .ok_or_else(|| io::Error::other(format!("debugfs gave no answer for {path}")))?;
        let block = &text[start + marker.len()..];
        let block = block.find("\ndebugfs: ").map_or(block, |end| &block[..end]);
        verify_block(entry, path, block)?;
    }
    Ok(())
}

fn field<'a>(block: &'a str, key: &str) -> Option<&'a str> {
    let at = block.find(key)? + key.len();
    block[at..].split_whitespace().next()
}

fn verify_block(entry: &Entry, path: &str, block: &str) -> io::Result<()> {
    let fail =
        |what: &str| io::Error::other(format!("ext4 verification failed for {path}: {what}"));
    if block.contains("File not found") {
        return Err(fail("missing"));
    }
    let kind = field(block, "Type:").ok_or_else(|| fail("no type"))?;
    let expected = match entry.kind {
        EntryKind::Dir => "directory",
        EntryKind::File(_) => "regular",
        EntryKind::Symlink(_) => "symlink",
    };
    if kind != expected {
        return Err(fail(&format!("type {kind}, expected {expected}")));
    }
    let mode = field(block, "Mode:")
        .and_then(|m| u32::from_str_radix(m, 8).ok())
        .ok_or_else(|| fail("no mode"))?;
    if mode != entry.mode {
        return Err(fail(&format!("mode {mode:o}, expected {:o}", entry.mode)));
    }
    let uid: u32 = field(block, "User:")
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| fail("no owner"))?;
    let gid: u32 = field(block, "Group:")
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| fail("no group"))?;
    if (uid, gid) != (entry.uid, entry.gid) {
        return Err(fail(&format!(
            "owner {uid}:{gid}, expected {}:{}",
            entry.uid, entry.gid
        )));
    }
    if let EntryKind::Symlink(to) = &entry.kind
        && let Some(at) = block.find("Fast link dest: \"")
    {
        // HATOS: debugfs prints the target verbatim between its own quotes;
        // the target itself may hold a quote, so take the whole line.
        let rest = &block[at + "Fast link dest: \"".len()..];
        let line = rest.lines().next().unwrap_or_default();
        let dest = line.strip_suffix('"').unwrap_or(line);
        if dest != to {
            return Err(fail(&format!("link target {dest:?}, expected {to:?}")));
        }
    }
    Ok(())
}

/// The feature and journal masks of the ext4 volume that starts at byte 0 of `path`.
///
/// # Errors
/// A non-ext4 file or an unreadable journal.
pub fn read_masks(path: &Path) -> io::Result<Masks> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    read_masks_at(&file, 0, len)
}

/// The masks of the ext4 volume at `[offset, offset + len)` of `file`, through `hatos-fsprobe`.
///
/// # Errors
/// A non-ext4 range or an unreadable journal.
pub fn read_masks_at(file: &File, offset: u64, len: u64) -> io::Result<Masks> {
    let mut dev = PartReader { file, offset, len };
    let mut raw = [0_u8; 1024];
    dev.read_exact_at_offset(&mut raw, 1024)?;
    let sb = Ext4Super::parse(&raw).map_err(io::Error::other)?;
    let journal = ext4_journal_super(&mut dev, &sb).map_err(io::Error::other)?;
    Ok(Masks {
        compat: sb.compat,
        incompat: sb.incompat,
        ro_compat: sb.ro_compat,
        journal_compat: journal.compat,
        journal_incompat: journal.incompat,
    })
}
