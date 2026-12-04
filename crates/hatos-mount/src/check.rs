//! The superblock check that runs before every ext4 `mount(2)`.

use std::{fmt, io};

use hatos_fsprobe::{Ext4Super, ProbeError, ReadAt, ext4_journal_super};

/// `s_state` bit 1: errors recorded.
const STATE_ERROR: u16 = 2;
/// The shared HATOS ext4 format plus `recover`; mirrors `hatos-image`'s
/// `probe.rs` and `config/ext4-features.conf`.
const COMPAT_ALLOWED: u32 = 0x4 | 0x8;
/// `has_journal`: the shared format is journaled.
const COMPAT_REQUIRED: u32 = 0x4;
const INCOMPAT_ALLOWED: u32 = 0x2 | 0x4 | 0x40 | 0x200;
const INCOMPAT_REQUIRED: u32 = 0x2 | 0x40;
const INCOMPAT_RECOVER: u32 = 0x4;
const RO_COMPAT_ALLOWED: u32 = 0x1 | 0x2 | 0x8 | 0x20 | 0x40 | 0x400;
/// Without `metadata_csum` the superblock checksum is vacuously true.
const RO_COMPAT_REQUIRED: u32 = 0x400;
/// The shared format's block size.
const BLOCK_SIZE: u32 = 4096;
/// The journal replay policy (shared with `hatos-image`): any subset of
/// `revoke` (0x1) and `csum_v3` (0x10).
const JOURNAL_INCOMPAT_ALLOWED: u32 = 0x1 | 0x10;
/// Journal compat `checksum`: v1 crc32 commit checksums, which the HATOS
/// replay policy refuses (Linux's recovery path for it is not implemented).
const JOURNAL_COMPAT_CHECKSUM: u32 = 0x1;

/// A volume the mounter refuses; the text is the message to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal(pub String);

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refusal {}

impl From<Refusal> for io::Error {
    fn from(r: Refusal) -> Self {
        Self::other(r)
    }
}

/// What a passing check learned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ext4Check {
    /// A journal is outstanding; the kernel replays it at mount.
    pub needs_recovery: bool,
}

/// Check an ext4 volume before a read/write mount (see [`check_ext4`]).
///
/// # Errors
/// A [`Refusal`] carrying the message.
pub fn check_ext4_rw(
    dev: &mut impl ReadAt,
    part_bytes: u64,
    expected_label: Option<&str>,
) -> Result<Ext4Check, Refusal> {
    check_ext4(dev, part_bytes, expected_label, false)
}

/// Read the primary superblock from the block node (read-only) and refuse a
/// volume that is not safe to mount: bad magic, a checksum mismatch, a label
/// other than the `LABEL=` spec, a filesystem larger than its partition,
/// features outside the shared format plus `recover`, a block size other than
/// 4096, a journal outside the replay policy, or (unless `readonly`)
/// recorded errors. `needs_recovery` is allowed: the kernel replays it.
///
/// # Errors
/// A [`Refusal`] carrying the message.
pub fn check_ext4(
    dev: &mut impl ReadAt,
    part_bytes: u64,
    expected_label: Option<&str>,
    readonly: bool,
) -> Result<Ext4Check, Refusal> {
    let name = expected_label.unwrap_or("device");
    let refuse = |label: &str, why: &str| Refusal(format!("HATOS mount: {label}: {why}"));
    let mut raw = [0_u8; 1024];
    dev.read_exact_at_offset(&mut raw, 1024)
        .map_err(|e| refuse(name, &format!("cannot read the superblock: {e}")))?;
    let sb = Ext4Super::parse(&raw).map_err(|e| match e {
        ProbeError::BadSignature(_) => refuse(name, "not an ext4 filesystem (bad magic)"),
        other => refuse(name, &other.to_string()),
    })?;
    let label = if sb.label.is_empty() { name } else { &sb.label };
    if !sb.checksum_ok {
        return Err(refuse(
            label,
            "superblock checksum mismatch; run just sd-fsck",
        ));
    }
    if let Some(expected) = expected_label
        && sb.label != expected
    {
        return Err(refuse(
            expected,
            &format!("label {:?} does not match LABEL={expected}", sb.label),
        ));
    }
    let fs_bytes = sb.blocks.saturating_mul(u64::from(sb.block_size));
    if fs_bytes > part_bytes {
        return Err(refuse(
            label,
            &format!(
                "filesystem ({fs_bytes} bytes) is larger than its partition ({part_bytes} bytes)"
            ),
        ));
    }
    let foreign = sb.compat & !COMPAT_ALLOWED != 0
        || sb.incompat & !INCOMPAT_ALLOWED != 0
        || sb.ro_compat & !RO_COMPAT_ALLOWED != 0
        || sb.compat & COMPAT_REQUIRED != COMPAT_REQUIRED
        || sb.incompat & INCOMPAT_REQUIRED != INCOMPAT_REQUIRED
        || sb.ro_compat & RO_COMPAT_REQUIRED != RO_COMPAT_REQUIRED;
    if foreign {
        return Err(refuse(
            label,
            &format!(
                "unsupported features (compat {:#x}, incompat {:#x}, ro_compat {:#x}); not a HATOS volume",
                sb.compat, sb.incompat, sb.ro_compat
            ),
        ));
    }
    // HATOS: the rest of the shared format: 4096-byte blocks and a journal
    // within the replay policy.
    if sb.block_size != BLOCK_SIZE {
        return Err(refuse(
            label,
            &format!(
                "block size {} is not the HATOS format's {BLOCK_SIZE}; not a HATOS volume",
                sb.block_size
            ),
        ));
    }
    let journal = ext4_journal_super(dev, &sb)
        .map_err(|e| refuse(label, &format!("cannot read the journal superblock: {e}")))?;
    if journal.incompat & !JOURNAL_INCOMPAT_ALLOWED != 0 {
        return Err(refuse(
            label,
            &format!(
                "journal features {:#x} are outside the HATOS replay policy (revoke, csum_v3); not a HATOS volume",
                journal.incompat
            ),
        ));
    }
    if journal.compat & JOURNAL_COMPAT_CHECKSUM != 0 {
        return Err(refuse(
            label,
            &format!(
                "journal compat features {:#x} include the v1 checksum, which is outside the HATOS replay policy; not a HATOS volume",
                journal.compat
            ),
        ));
    }
    if !readonly && sb.state & STATE_ERROR != 0 {
        return Err(refuse(label, "errors recorded; run just sd-fsck"));
    }
    Ok(Ext4Check {
        needs_recovery: sb.incompat & INCOMPAT_RECOVER != 0,
    })
}
