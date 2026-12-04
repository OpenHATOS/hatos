//! `corrupt-for-test`: deliberate damage to fixture images, for the smokes.
//!
//! Refuses every path outside `build/fixtures/`, so it can never be pointed at
//! the shared image or a card by mistake.

use std::{
    fs::{self, File},
    io,
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    process::Command,
};

use hatos_fsprobe::{Ext4Super, seal_superblock};

use crate::{
    invalid,
    lock::lock_image,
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

fn check_fixture_path(image: &Path) -> io::Result<()> {
    let root = fs::canonicalize(fixtures_dir())
        .map_err(|e| invalid(format!("build/fixtures is not usable: {e}")))?;
    let real = fs::canonicalize(image)?;
    if real.starts_with(&root) {
        Ok(())
    } else {
        Err(invalid(format!(
            "corrupt-for-test only touches images under build/fixtures/, not {}",
            image.display()
        )))
    }
}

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
    let file = lock.file();
    let mut sector = [0_u8; 512];
    file.read_exact_at(&mut sector, 0)?;
    let p4 =
        decode_mbr(&sector).ok_or_else(|| invalid("the image has no HATOS partition table"))?[3];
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
            if backup_block >= parsed.blocks {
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
                let edited = File::open(&work)?;
                copy_range(&edited, 0, file, p4.offset(), p4.len(), ZeroMode::Punch)
            })();
            let _ = fs::remove_file(&work);
            result?;
        }
    }
    file.sync_all()
}
