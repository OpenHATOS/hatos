//! The `hatos-image` command line, as a library so it is tested in process.

use std::{
    fs::OpenOptions,
    io::{self, Write},
    os::unix::fs::FileExt,
    path::PathBuf,
    time::Duration,
};

use crate::{
    ext4::JOURNAL_MIB,
    install::{BuildArgs, Outcome, run_build},
    lock::lock_image,
    mbr::{IMAGE_BYTES, decode_mbr, layout},
    probe::{probe_data, read_generation_of},
    repair::{RepairMode, RepairOutcome, extract_partition, fsck_real},
    testing::{CorruptOp, corrupt_for_test},
};

/// The usage text.
pub const USAGE: &str = "usage:
  hatos-image build --image P --rootfs-list P --data-layout P --boot NAME=PATH... [--reset] [--data-label L]
  hatos-image fsck --image P [--check | --rollback]
  hatos-image extract --image P --part N --out F
  hatos-image probe --image P [--p1-only]
  hatos-image lock --image P --hold-seconds N
  hatos-image corrupt-for-test --image P --part 4 {--error-state|--tear-superblock|--grow-blocks|--debugfs-script F}";

/// Command-line arguments, consumed flag by flag.
pub struct Args {
    rest: Vec<String>,
}

impl Args {
    /// Wrap the arguments after the command name.
    #[must_use]
    pub fn new(rest: Vec<String>) -> Self {
        Self { rest }
    }

    fn value(&mut self, flag: &str) -> io::Result<Option<String>> {
        let Some(at) = self.rest.iter().position(|a| a == flag) else {
            return Ok(None);
        };
        if at + 1 >= self.rest.len() {
            return Err(usage(&format!("{flag} needs a value")));
        }
        let value = self.rest.remove(at + 1);
        self.rest.remove(at);
        Ok(Some(value))
    }

    fn values(&mut self, flag: &str) -> io::Result<Vec<String>> {
        let mut all = Vec::new();
        while let Some(v) = self.value(flag)? {
            all.push(v);
        }
        Ok(all)
    }

    fn flag(&mut self, flag: &str) -> bool {
        let before = self.rest.len();
        self.rest.retain(|a| a != flag);
        self.rest.len() != before
    }

    fn required(&mut self, flag: &str) -> io::Result<PathBuf> {
        self.value(flag)?
            .map(PathBuf::from)
            .ok_or_else(|| usage(&format!("{flag} is required")))
    }

    fn number<T: std::str::FromStr>(&mut self, flag: &str) -> io::Result<T> {
        self.value(flag)?
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| usage(&format!("{flag} N is required")))
    }

    fn finish(self) -> io::Result<()> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(usage(&format!(
                "unexpected arguments: {}",
                self.rest.join(" ")
            )))
        }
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
        "build" => cmd_build(args, out, err),
        "fsck" => cmd_fsck(args, out, err),
        "extract" => cmd_extract(args),
        "probe" => cmd_probe(args, out),
        "lock" => cmd_lock(args, out),
        "corrupt-for-test" => cmd_corrupt(args),
        other => Err(usage(&format!("unknown command {other:?}"))),
    }
}

fn cmd_build(mut args: Args, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<()> {
    let mut build = BuildArgs::new(
        args.required("--image")?,
        args.required("--rootfs-list")?,
        args.required("--data-layout")?,
    );
    for item in args.values("--boot")? {
        let (name, path) = item
            .split_once('=')
            .ok_or_else(|| usage(&format!("--boot wants NAME=PATH, got {item:?}")))?;
        build
            .boot_files
            .push((name.to_owned(), PathBuf::from(path)));
    }
    build.reset = args.flag("--reset");
    if let Some(label) = args.value("--data-label")? {
        build.data_label = label;
    }
    args.finish()?;
    let parts = layout(IMAGE_BYTES)?;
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
    } else if let Some(script) = args.value("--debugfs-script")? {
        CorruptOp::DebugfsScript(PathBuf::from(script))
    } else {
        return Err(usage("one corruption option is required"));
    };
    args.finish()?;
    corrupt_for_test(&image, &op)
}
