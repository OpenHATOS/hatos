//! The `hatos-image` command line, as a library so it is tested in process.

use std::{
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::FileExt},
    path::PathBuf,
    time::Duration,
};

use crate::{
    ext4::JOURNAL_MIB,
    install::{BuildArgs, Outcome, run_build},
    lock::lock_image,
    mbr::{IMAGE_BYTES, LayoutKind, decode_mbr, layout_of},
    probe::{probe_data, read_generation_of},
    repair::{RepairMode, RepairOutcome, extract_partition, fsck_real},
    testing::{CorruptOp, corrupt_for_test},
};

/// The usage text.
pub const USAGE: &str = "usage:
  hatos-image build --image P --rootfs-list P --data-layout P --boot NAME=PATH... [--reset] [--data-label L]
      [--layout single|ab1 [--slot-kernel P] [--update-key P | --update-root-key P]]
  hatos-image build-volume --out P (--rootfs-list P | --data-layout P) [--installed-volume system-a|system-b|data] [--data-seed P] [--data-extra P]
  hatos-image fsck --image P [--check | --rollback]
  hatos-image extract --image P --part N --out F
  hatos-image probe --image P [--p1-only]
  hatos-image flash-plan --image P --device P [--initial-fingerprint SPEC] [--state-dir DIR]
  hatos-image flash --image P --device P --token TOKEN [--initial-fingerprint SPEC] [--state-dir DIR]
  hatos-image verify-card --image P --device P [--full] [--state-dir DIR]
  hatos-image recover-card --image P --device P --token TOKEN [--state-dir DIR]
  hatos-image release trust-policy --key P --epoch N --expires-unix N (--release-key P|--revoke) --out P
  hatos-image release channel --bundle P --key P --out P --expires-unix N [--x86-installed]
  hatos-image release keygen [--out-dir DIR] [--name NAME]
  hatos-image release build --root-image P --kernel P --key P --out P --version V [--generation N] [--min-slot-size BYTES] [--raw] [--x86-installed]
  hatos-image lock --image P --hold-seconds N
  hatos-image corrupt-for-test --image P --part 4 {--error-state|--tear-superblock|--grow-blocks|--debugfs-script F}";

/// The options that take a value; every other `--` word is a switch.
const VALUE_OPTIONS: [&str; 32] = [
    "--data-seed",
    "--data-extra",
    "--installed-volume",
    "--image",
    "--rootfs-list",
    "--data-layout",
    "--boot",
    "--data-label",
    "--part",
    "--out",
    "--hold-seconds",
    "--debugfs-script",
    "--device",
    "--token",
    "--state-dir",
    "--initial-fingerprint",
    "--layout",
    "--slot-kernel",
    "--update-key",
    "--update-root-key",
    // HATOS: options of `release keygen|build` (see release_cmd.rs).
    "--out-dir",
    "--name",
    "--root-image",
    "--kernel",
    "--key",
    "--version",
    "--generation",
    "--min-slot-size",
    "--bundle",
    "--expires-unix",
    "--epoch",
    "--release-key",
];

/// Command-line arguments, read in one pass: each option is paired with its
/// value as it is met, so a value that looks like an option (`--out --part`)
/// is never read as one. Operands stay OS strings (paths need not be UTF-8).
pub struct Args {
    /// `(option, value)` in command-line order; switches and stray words have no value.
    items: Vec<(OsString, Option<OsString>)>,
    /// The first option that ended without its value.
    missing: Option<String>,
}

impl Args {
    /// Read the arguments after the command name.
    #[must_use]
    pub fn new<I, S>(rest: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        let mut items = Vec::new();
        let mut missing = None;
        let mut words = rest.into_iter().map(Into::into);
        while let Some(word) = words.next() {
            if VALUE_OPTIONS.iter().any(|o| word == *o) {
                match words.next() {
                    Some(value) => items.push((word, Some(value))),
                    None => missing = missing.or(Some(word.to_string_lossy().into_owned())),
                }
            } else {
                items.push((word, None));
            }
        }
        Self { items, missing }
    }

    pub(crate) fn value_os(&mut self, flag: &str) -> io::Result<Option<OsString>> {
        if self.missing.as_deref() == Some(flag) {
            return Err(usage(&format!("{flag} needs a value")));
        }
        let Some(at) = self
            .items
            .iter()
            .position(|(f, v)| v.is_some() && f == flag)
        else {
            return Ok(None);
        };
        Ok(self.items.remove(at).1)
    }

    pub(crate) fn value(&mut self, flag: &str) -> io::Result<Option<String>> {
        self.value_os(flag)?
            .map(|v| {
                v.into_string()
                    .map_err(|v| usage(&format!("{flag} {} is not valid UTF-8", v.display())))
            })
            .transpose()
    }

    fn values_os(&mut self, flag: &str) -> io::Result<Vec<OsString>> {
        let mut all = Vec::new();
        while let Some(v) = self.value_os(flag)? {
            all.push(v);
        }
        Ok(all)
    }

    /// HATOS: take the first bare word (a subcommand such as `keygen`).
    pub(crate) fn word(&mut self) -> Option<String> {
        let at = self
            .items
            .iter()
            .position(|(f, v)| v.is_none() && !f.to_string_lossy().starts_with("--"))?;
        Some(self.items.remove(at).0.to_string_lossy().into_owned())
    }

    pub(crate) fn flag(&mut self, flag: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|(f, v)| v.is_some() || f != flag);
        self.items.len() != before
    }

    pub(crate) fn required(&mut self, flag: &str) -> io::Result<PathBuf> {
        self.value_os(flag)?
            .map(PathBuf::from)
            .ok_or_else(|| usage(&format!("{flag} is required")))
    }

    pub(crate) fn number<T: std::str::FromStr>(&mut self, flag: &str) -> io::Result<T> {
        self.value(flag)?
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| usage(&format!("{flag} N is required")))
    }

    pub(crate) fn finish(self) -> io::Result<()> {
        if let Some(flag) = self.missing {
            return Err(usage(&format!("{flag} needs a value")));
        }
        if self.items.is_empty() {
            return Ok(());
        }
        let rest: Vec<String> = self
            .items
            .iter()
            .flat_map(|(f, v)| std::iter::once(f).chain(v))
            .map(|w| w.to_string_lossy().into_owned())
            .collect();
        Err(usage(&format!("unexpected arguments: {}", rest.join(" "))))
    }
}

fn usage(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("{message}\n{USAGE}"))
}

/// Run one command, writing its report to `out` and its warnings to `err`.
///
/// # Errors
/// Any failure of the command; the caller prints it and exits non-zero.
pub fn run(command: &str, args: Args, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<()> {
    match command {
        #[cfg(target_os = "linux")]
        "flash-plan" | "flash" | "verify-card" | "recover-card" => {
            crate::card_cmd::run(command, args, out)
        }
        "release" => crate::release_cmd::run(args, out),
        "build" => cmd_build(args, out, err),
        "build-volume" => cmd_build_volume(args),
        "fsck" => cmd_fsck(args, out, err),
        "extract" => cmd_extract(args),
        "probe" => cmd_probe(args, out),
        "lock" => cmd_lock(args, out),
        "corrupt-for-test" => cmd_corrupt(args),
        other => Err(usage(&format!("unknown command {other:?}"))),
    }
}

fn cmd_build_volume(mut args: Args) -> io::Result<()> {
    let output = args.required("--out")?;
    let root = args.value_os("--rootfs-list")?.map(PathBuf::from);
    let data = args.value_os("--data-layout")?.map(PathBuf::from);
    let installed = args.value("--installed-volume")?;
    let seed = args.value_os("--data-seed")?;
    let extra = args.value_os("--data-extra")?;
    if seed.is_some() && installed.as_deref() != Some("data") {
        return Err(usage("--data-seed requires --installed-volume data"));
    }
    if extra.is_some() && (data.is_none() || installed.as_deref() != Some("data")) {
        return Err(usage("--data-extra requires --data-layout and --installed-volume data"));
    }
    args.finish()?;
    let (entries, label, mib) = match (root, data) {
        (Some(path), None) => {
            let entries = crate::parse_list(&fs::read_to_string(path)?)?;
            crate::check_root_entries(&entries)?;
            let (label, mib) = match installed.as_deref() {
                None => ("hatos-root", 512),
                Some("system-a") => ("hatos-system-a", 1024),
                Some("system-b") => ("hatos-system-b", 1024),
                Some(_) => return Err(usage("root requires system-a or system-b")),
            };
            (entries, label, mib)
        }
        (None, Some(path)) => {
            let mut layout = crate::parse_layout(&fs::read_to_string(path)?)?;
            if let Some(seed) = seed {
                let local = std::path::Path::new("var/lib/hatos/etc-local");
                if !layout.dirs.iter().any(|dir| dir.path == local) {
                    return Err(usage("data layout lacks /var/lib/hatos/etc-local"));
                }
                let declared = layout.dirs.len();
                for mut entry in crate::parse_list(&fs::read_to_string(seed)?)? {
                    entry.path = local.join(entry.path);
                    // parse_list synthesizes parents at 0755. The volume layout
                    // owns the mode of any directory it already declares.
                    if layout.dirs[..declared]
                        .iter()
                        .any(|dir| dir.path == entry.path)
                    {
                        if entry.kind != crate::EntryKind::Dir {
                            return Err(usage("seed file conflicts with a data directory"));
                        }
                        continue;
                    }
                    layout.dirs.push(entry);
                }
            }
            if let Some(extra) = extra {
                crate::merge_root_entries(&mut layout, &crate::read_list(std::path::Path::new(&extra))?)?;
            }
            let mib = match installed.as_deref() {
                None => 256,
                Some("data") => 8192,
                Some(_) => return Err(usage("data layout requires the data volume")),
            };
            (layout.dirs, "hatos-data", mib)
        }
        _ => return Err(usage("build-volume requires one volume manifest")),
    };
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let temp = tempfile::NamedTempFile::new_in(parent)?;
    crate::ext4::make_ext4(&entries, temp.path(), mib * 1024 * 1024, label, JOURNAL_MIB)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(output)
        .map_err(|error| error.error)?;
    Ok(())
}

fn cmd_build(mut args: Args, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<()> {
    let mut build = BuildArgs::new(
        args.required("--image")?,
        args.required("--rootfs-list")?,
        args.required("--data-layout")?,
    );
    for item in args.values_os("--boot")? {
        // HATOS: split NAME=PATH as bytes, so PATH may be any OS string.
        let bytes = item.as_bytes();
        let at = bytes
            .iter()
            .position(|b| *b == b'=')
            .ok_or_else(|| usage(&format!("--boot wants NAME=PATH, got {}", item.display())))?;
        let name = std::str::from_utf8(&bytes[..at]).map_err(|_| {
            usage(&format!(
                "--boot name in {} is not valid UTF-8",
                item.display()
            ))
        })?;
        build.boot_files.push((
            name.to_owned(),
            PathBuf::from(OsStr::from_bytes(&bytes[at + 1..])),
        ));
    }
    build.reset = args.flag("--reset");
    if let Some(label) = args.value("--data-label")? {
        build.data_label = label;
    }
    if let Some(name) = args.value("--layout")? {
        build.layout = LayoutKind::parse(&name)?;
    }
    build.slot_kernel = args.value_os("--slot-kernel")?.map(PathBuf::from);
    build.update_key = args.value_os("--update-key")?.map(PathBuf::from);
    build.update_root_key = args.value_os("--update-root-key")?.map(PathBuf::from);
    args.finish()?;
    let parts = layout_of(build.layout, IMAGE_BYTES)?;
    let mut warnings = Vec::new();
    let outcome = run_build(&build, &parts, IMAGE_BYTES, JOURNAL_MIB, &mut |w| {
        warnings.push(w.to_owned());
    })?;
    for w in warnings {
        writeln!(err, "HATOS warning: {w}")?;
    }
    writeln!(
        out,
        "{}",
        match outcome {
            Outcome::Created => "HATOS image created",
            Outcome::Updated => "HATOS image updated (data partition kept)",
            Outcome::Reset => "HATOS image reset (data partition erased)",
        }
    )
}

fn cmd_fsck(mut args: Args, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<()> {
    let image = args.required("--image")?;
    let check = args.flag("--check");
    let rollback = args.flag("--rollback");
    args.finish()?;
    let mode = match (check, rollback) {
        (false, false) => RepairMode::Repair,
        (true, false) => RepairMode::Check,
        (false, true) => RepairMode::Rollback,
        (true, true) => return Err(usage("--check and --rollback exclude each other")),
    };
    match fsck_real(&image, mode)? {
        RepairOutcome::Repaired { checker_exit } => writeln!(
            out,
            "HATOS image repaired (e2fsck exit {checker_exit}); the original is kept as {}.pre-fsck",
            image.display()
        ),
        RepairOutcome::Checked {
            checker_exit,
            notice,
        } => {
            if let Some(notice) = notice {
                writeln!(err, "HATOS {notice}")?;
            }
            writeln!(
                out,
                "HATOS data partition check finished (e2fsck exit {checker_exit})"
            )?;
            if checker_exit == 0 {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "e2fsck -fn exited {checker_exit}; run just sd-fsck to repair it"
                )))
            }
        }
        RepairOutcome::RolledBack => writeln!(
            out,
            "HATOS image restored from {}.pre-fsck",
            image.display()
        ),
    }
}

fn cmd_extract(mut args: Args) -> io::Result<()> {
    let image = args.required("--image")?;
    let part: usize = args.number("--part")?;
    let out = args.required("--out")?;
    args.finish()?;
    let file = OpenOptions::new().read(true).open(&image)?;
    extract_partition(&file, part, &out)
}

fn cmd_probe(mut args: Args, out: &mut dyn Write) -> io::Result<()> {
    let image = args.required("--image")?;
    let p1_only = args.flag("--p1-only");
    args.finish()?;
    let file = OpenOptions::new().read(true).open(&image)?;
    if p1_only {
        return writeln!(out, "generation={}", read_generation_of(&file)?);
    }
    let mut sector = [0_u8; 512];
    file.read_exact_at(&mut sector, 0)?;
    let parts = decode_mbr(&sector)
        .ok_or_else(|| io::Error::other("image has no HATOS partition table"))?;
    let id = probe_data(&file, &parts[3])?;
    writeln!(out, "label={}", id.label)?;
    writeln!(out, "blocks={}", id.blocks)?;
    writeln!(out, "block_size={}", id.block_size)?;
    writeln!(out, "state={:?}", id.state)?;
    writeln!(
        out,
        "compat=0x{:x} incompat=0x{:x} ro_compat=0x{:x}",
        id.masks.compat, id.masks.incompat, id.masks.ro_compat
    )?;
    writeln!(out, "journal_incompat=0x{:x}", id.masks.journal_incompat)?;
    writeln!(out, "generation={}", read_generation_of(&file)?)
}

fn cmd_lock(mut args: Args, out: &mut dyn Write) -> io::Result<()> {
    let image = args.required("--image")?;
    let seconds: u64 = args.number("--hold-seconds")?;
    args.finish()?;
    let _lock = lock_image(&image)?;
    writeln!(out, "HATOS image locked")?;
    out.flush()?;
    std::thread::sleep(Duration::from_secs(seconds));
    Ok(())
}

fn cmd_corrupt(mut args: Args) -> io::Result<()> {
    let image = args.required("--image")?;
    if args.value("--part")?.as_deref() != Some("4") {
        return Err(usage("--part 4 is required"));
    }
    let op = if args.flag("--error-state") {
        CorruptOp::ErrorState
    } else if args.flag("--tear-superblock") {
        CorruptOp::TearSuperblock
    } else if args.flag("--grow-blocks") {
        CorruptOp::GrowBlocks
    } else if let Some(script) = args.value_os("--debugfs-script")? {
        CorruptOp::DebugfsScript(PathBuf::from(script))
    } else {
        return Err(usage("one corruption option is required"));
    };
    args.finish()?;
    corrupt_for_test(&image, &op)
}
