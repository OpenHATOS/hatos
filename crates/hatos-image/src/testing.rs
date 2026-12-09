//! `corrupt-for-test`: deliberate damage to fixture images, for the smokes.
//!
//! Refuses every path outside `build/fixtures/`, so it can never be pointed at
//! the shared image or a card by mistake.

use std::{
    fmt::Write as _,
    fs::{self, File},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, MetadataExt},
    },
    path::{Path, PathBuf},
};

use hatos_fsprobe::{Ext4Super, ext4_journal_super, seal_superblock};

use crate::{
    debugfs_script::{Command, DebugfsScript, InodeField, check_stat},
    ext4::{debugfs_request, run_debugfs_text},
    invalid,
    lock::{ImageLock, lock_image},
    mbr::{Partition, decode_mbr},
    probe::{PartReader, VolumeState, probe_data},
    repair::{ExtractScopeKind, extract_range_scoped, extract_scope_tag},
    sparse::{ZeroMode, copy_range},
};

/// One kind of damage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CorruptOp {
    /// Set `ERROR_FS` in `s_state` (with a valid checksum).
    ErrorState,
    /// Rewrite sector 3 of the primary superblock from the group-1 backup, so its checksum fails.
    TearSuperblock,
    /// Raise `s_blocks_count` past p4 (with a valid checksum).
    GrowBlocks,
    /// Apply a `debugfs -w` script (parsed against the allowlist in
    /// [`crate::debugfs_script`] and run in normalized form) to a bounded copy
    /// of p4, verify the copy, and only then write it back.
    DebugfsScript(PathBuf),
}

/// The directory fixtures live in.
#[must_use]
pub fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../build/fixtures")
}

fn outside(image: &Path) -> io::Error {
    invalid(format!(
        "corrupt-for-test only touches images under build/fixtures/, not {}",
        image.display()
    ))
}

/// A cheap early refusal by path, before anything is opened or locked. The
/// authoritative check is [`check_locked_fixture`], on the locked descriptor.
fn check_fixture_path(image: &Path) -> io::Result<()> {
    let root = fs::canonicalize(fixtures_dir())
        .map_err(|e| invalid(format!("build/fixtures is not usable: {e}")))?;
    let real = fs::canonicalize(image)?;
    if real.starts_with(&root) {
        Ok(())
    } else {
        Err(outside(image))
    }
}

/// Validate the **locked descriptor**: a regular file with no other name (an
/// in-tree hard link of the shared image has two), whose real path, resolved
/// from the descriptor itself, lies under `build/fixtures/`.
fn check_locked_fixture(lock: &ImageLock) -> io::Result<()> {
    let file = lock.file();
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(invalid("corrupt-for-test needs a regular file"));
    }
    if meta.nlink() != 1 {
        return Err(invalid(format!(
            "{} has {} names; corrupt-for-test refuses hard-link aliases",
            lock.path().display(),
            meta.nlink()
        )));
    }
    let root = fs::canonicalize(fixtures_dir())
        .map_err(|e| invalid(format!("build/fixtures is not usable: {e}")))?;
    let real = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    if real.starts_with(&root) {
        Ok(())
    } else {
        Err(outside(lock.path()))
    }
}

/// The superblock occupies bytes 1024..2048 of its partition.
const SUPERBLOCK_END: u64 = 2048;

fn read_superblock(file: &File, p4: &Partition) -> io::Result<[u8; 1024]> {
    let mut sb = [0_u8; 1024];
    file.read_exact_at(&mut sb, p4.offset() + 1024)?;
    Ok(sb)
}

/// Apply `op` to partition 4 of the fixture `image`.
///
/// # Errors
/// A path outside `build/fixtures/`, a held lock, a missing HATOS table, or an
/// image that cannot take the damage (for example a single-group volume has no backup superblock).
pub fn corrupt_for_test(image: &Path, op: &CorruptOp) -> io::Result<()> {
    check_fixture_path(image)?;
    let lock = lock_image(image)?;
    check_locked_fixture(&lock)?;
    let file = lock.file();
    let mut sector = [0_u8; 512];
    file.read_exact_at(&mut sector, 0)?;
    let p4 =
        decode_mbr(&sector).ok_or_else(|| invalid("the image has no HATOS partition table"))?[3];
    if p4.kind == crate::mbr::PartKind::ExtendedLba {
        return Err(invalid("partition 4 is an extended container on ab2"));
    }
    // Every edit below lands inside p4 (the superblock edits reach byte 2047 of
    // it), and p4 inside the file.
    if p4.len() < SUPERBLOCK_END {
        return Err(invalid(format!(
            "partition 4 is {} bytes, too small to hold a superblock",
            p4.len()
        )));
    }
    if p4.end() > file.metadata()?.len() {
        return Err(invalid("partition 4 extends past the end of the image"));
    }
    match op {
        CorruptOp::ErrorState => {
            let mut sb = read_superblock(file, &p4)?;
            sb[0x3a] |= 2;
            seal_superblock(&mut sb);
            file.write_all_at(&sb, p4.offset() + 1024)?;
        }
        CorruptOp::GrowBlocks => {
            let mut sb = read_superblock(file, &p4)?;
            let parsed = Ext4Super::parse(&sb).map_err(io::Error::other)?;
            let grown = u32::try_from(p4.len() / u64::from(parsed.block_size) + 1024)
                .map_err(io::Error::other)?;
            sb[4..8].copy_from_slice(&grown.to_le_bytes());
            seal_superblock(&mut sb);
            file.write_all_at(&sb, p4.offset() + 1024)?;
        }
        CorruptOp::TearSuperblock => {
            let sb = read_superblock(file, &p4)?;
            let parsed = Ext4Super::parse(&sb).map_err(io::Error::other)?;
            let backup_block =
                u64::from(parsed.first_data_block) + u64::from(parsed.blocks_per_group);
            let backup_end = (backup_block + 1) * u64::from(parsed.block_size);
            if backup_block >= parsed.blocks || backup_end > p4.len() {
                return Err(invalid(
                    "the volume has a single block group, so no backup superblock to tear from",
                ));
            }
            let mut backup = [0_u8; 1024];
            file.read_exact_at(
                &mut backup,
                p4.offset() + backup_block * u64::from(parsed.block_size),
            )?;
            if backup[512..] == sb[512..] {
                return Err(invalid(
                    "the backup superblock matches the primary; nothing to tear",
                ));
            }
            file.write_all_at(&backup[512..], p4.offset() + 1024 + 512)?;
        }
        CorruptOp::DebugfsScript(script) => {
            // Read once and parse against the allowlist before anything is
            // copied; only the normalized form of the parsed commands runs.
            let parsed = DebugfsScript::parse(&fs::read_to_string(script)?)?;
            if parsed.opens_journal() {
                check_journal_is_empty(file, &p4)?;
            }
            let work = crate::repair::with_suffix_pub(
                image,
                &format!(".corrupt-{}.p4", std::process::id()),
            );
            let scope_tag = image
                .file_name()
                .and_then(|name| extract_scope_tag(ExtractScopeKind::Corrupt, name))
                .ok_or_else(|| invalid("image path has no file name"))?;
            // Exclusive creation: an existing name (or a link planted there) is an error.
            extract_range_scoped(file, &p4, &work, &scope_tag, true)?;
            let result = (|| {
                apply_and_verify(&parsed, &work)?;
                let edited = File::open(&work)?;
                copy_range(&edited, 0, file, p4.offset(), p4.len(), ZeroMode::Punch)
            })();
            let _ = fs::remove_file(&work);
            result?;
        }
    }
    file.sync_all()
}

/// The precondition of a script that opens the journal: `debugfs`'s journal
/// writer appends to a clean, empty journal only. On a journal that needs
/// recovery it prints `Journal needs recovery, will not add csums.` on stdout
/// only, exits 0 and goes on.
fn check_journal_is_empty(file: &File, p4: &Partition) -> io::Result<()> {
    let refuse = |why: &str| {
        invalid(format!(
            "corrupt-for-test refuses a script with `jo`: {why}; rebuild the fixture first"
        ))
    };
    // HATOS: only a clean volume; `probe_data` reports errors ahead of the
    // recovery bit, and debugfs still sees RECOVER on a volume with both.
    match probe_data(file, p4)?.state {
        VolumeState::Clean => {}
        VolumeState::NeedsRecovery => {
            return Err(refuse(
                "partition 4 needs recovery (a journal is outstanding or it was not unmounted)",
            ));
        }
        VolumeState::Errors => return Err(refuse("partition 4 has errors recorded")),
    }
    if journal_of(file, p4.offset(), p4.len())?.start != 0 {
        return Err(refuse("partition 4's journal is not empty"));
    }
    Ok(())
}

/// The journal superblock of the ext4 volume at `offset..offset + len` of `file`.
fn journal_of(file: &File, offset: u64, len: u64) -> io::Result<hatos_fsprobe::Jbd2Super> {
    let mut dev = PartReader { file, offset, len };
    let mut raw = [0_u8; 1024];
    hatos_fsprobe::ReadAt::read_exact_at_offset(&mut dev, &mut raw, 1024)?;
    let sb = Ext4Super::parse(&raw).map_err(io::Error::other)?;
    ext4_journal_super(&mut dev, &sb).map_err(io::Error::other)
}

/// The number of committed transactions `debugfs logdump` lists in `work`.
fn committed_in_log(work: &Path) -> io::Result<usize> {
    Ok(debugfs_request("logdump", work)?
        .matches("type 2 (commit block)")
        .count())
}

/// Run `parsed` on the plain p4 copy `work`, then check that it did what it
/// says: every `sif` is shown by `stat`, and the journal holds exactly the
/// transactions the script committed, with checksums when `jo -c` asked.
/// `debugfs` reports some failures on stdout only and ignores some commands
/// without a word, so its output alone is not trusted.
///
/// HATOS: each `sif` target is resolved by a `stat` run just before it, in
/// the same run, so a later command that changes what the path names (for
/// example a parent directory's mode) cannot move the check to another inode.
/// The final values are then checked by inode number.
fn apply_and_verify(parsed: &DebugfsScript, work: &Path) -> io::Result<()> {
    let before = if parsed.opens_journal() {
        committed_in_log(work)?
    } else {
        0
    };
    let probed = with_target_probes(parsed);
    let output = run_debugfs_text(&["-w"], &probed.emit(), work)?;
    let fail = |why: String| {
        io::Error::other(format!(
            "debugfs script check failed: {why}; nothing was written back"
        ))
    };
    // (inode, path, field, value): the last write of each (inode, field).
    let mut finals: Vec<(Option<u64>, &str, InodeField, u64)> = Vec::new();
    for (command, ino) in parsed.commands.iter().zip(probe_results(&probed, &output)) {
        if let Command::SetInodeField {
            path, field, value, ..
        } = command
        {
            match finals
                .iter_mut()
                .find(|(i, _, f, _)| f == field && i.is_some() && *i == ino)
            {
                Some(slot) => slot.3 = *value,
                None => finals.push((ino, path, *field, *value)),
            }
        }
    }
    if !finals.is_empty() {
        let mut script = String::new();
        let mut seen = std::collections::HashSet::new();
        for ino in finals.iter().filter_map(|f| f.0) {
            if seen.insert(ino) {
                let _ = writeln!(script, "stat <{ino}>");
            }
        }
        let text = run_debugfs_text(&[], &script, work)?;
        for (ino, path, field, value) in finals {
            // A target that named no inode when its `sif` ran shows no field.
            let block = ino.map_or("", |i| stat_block(&text, &format!("<{i}>")));
            check_stat(block, field, value).map_err(|why| fail(format!("{path}: {why}")))?;
        }
    }
    if parsed.opens_journal() {
        let after = committed_in_log(work)?;
        let len = fs::metadata(work)?.len();
        let journal = journal_of(&File::open(work)?, 0, len)?;
        parsed
            .check_journal(before, after, journal.incompat)
            .map_err(fail)?;
    }
    Ok(())
}

/// `parsed` with a `stat PATH` before every `sif PATH ...`.
fn with_target_probes(parsed: &DebugfsScript) -> DebugfsScript {
    let mut commands = Vec::new();
    for command in &parsed.commands {
        if let Command::SetInodeField { path, .. } = command {
            commands.push(Command::Stat { path: path.clone() });
        }
        commands.push(command.clone());
    }
    DebugfsScript { commands }
}

/// For each command of the original script, the inode its probe `stat`
/// showed (`None` for a command without a probe, or a target that named no
/// inode). `output` is the stdout of `probed`, which echoes each command as
/// `debugfs: LINE`; the echoes are matched in order.
fn probe_results(probed: &DebugfsScript, output: &str) -> Vec<Option<u64>> {
    let emitted = probed.emit();
    let lines: Vec<&str> = emitted.lines().collect();
    let mut cursor = 0;
    let mut echo_at = Vec::with_capacity(lines.len());
    for line in &lines {
        let marker = format!("debugfs: {line}\n");
        let at = output[cursor..]
            .find(&marker)
            .map(|i| cursor + i + marker.len());
        echo_at.push(at);
        if let Some(at) = at {
            cursor = at;
        }
    }
    let block = |i: usize| -> &str {
        let Some(start) = echo_at[i] else { return "" };
        let rest = &output[start..];
        rest.find("debugfs: ").map_or(rest, |end| &rest[..end])
    };
    let mut results = Vec::new();
    let mut i = 0;
    while i < probed.commands.len() {
        let probe = matches!(
            probed.commands.get(i + 1),
            Some(Command::SetInodeField { .. })
        ) && matches!(probed.commands[i], Command::Stat { .. });
        if probe {
            results.push(stat_inode(block(i)));
            i += 2;
        } else {
            results.push(None);
            i += 1;
        }
    }
    results
}

/// The inode number `debugfs stat` shows (`Inode: 12   Type: ...`).
fn stat_inode(block: &str) -> Option<u64> {
    let at = block.find("Inode: ")? + "Inode: ".len();
    block[at..].split_whitespace().next()?.parse().ok()
}

/// The output of `stat <path>` in `text`, the stdout of a `stat` script.
fn stat_block<'a>(text: &'a str, path: &str) -> &'a str {
    let marker = format!("debugfs: stat {path}\n");
    text.find(&marker).map_or("", |start| {
        let block = &text[start + marker.len()..];
        block.find("debugfs: ").map_or(block, |end| &block[..end])
    })
}
