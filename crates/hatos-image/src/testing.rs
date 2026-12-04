//! `corrupt-for-test`: deliberate damage to fixture images, for the smokes.
//!
//! Refuses every path outside `build/fixtures/`, so it can never be pointed at
//! the shared image or a card by mistake.

use std::{
    fs::{self, File},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, MetadataExt},
    },
    path::{Path, PathBuf},
    process::Command,
};

use hatos_fsprobe::{Ext4Super, seal_superblock};

use crate::{
    ext4::debugfs_script_failure,
    invalid,
    lock::{ImageLock, lock_image},
    mbr::{Partition, decode_mbr},
    repair::extract_range,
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
    /// Apply a `debugfs -w -f` script to a bounded copy of p4 and write it back.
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
            let work = crate::repair::with_suffix_pub(
                image,
                &format!(".corrupt-{}.p4", std::process::id()),
            );
            // Exclusive creation: an existing name (or a link planted there) is an error.
            extract_range(file, &p4, &work)?;
            let result = (|| {
                let output = Command::new("debugfs")
                    .args(["-w", "-f"])
                    .arg(script)
                    .arg(&work)
                    .output()?;
                if !output.status.success() {
                    return Err(io::Error::other(format!(
                        "debugfs failed: {}",
                        String::from_utf8_lossy(&output.stderr)
                    )));
                }
                // Exit status 0 does not mean every command worked.
                let transcript = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                if let Some(line) = debugfs_script_failure(&transcript) {
                    return Err(io::Error::other(format!("debugfs script failed: {line}")));
                }
                let edited = File::open(&work)?;
                copy_range(&edited, 0, file, p4.offset(), p4.len(), ZeroMode::Punch)
            })();
            let _ = fs::remove_file(&work);
            result?;
        }
    }
    file.sync_all()
}
