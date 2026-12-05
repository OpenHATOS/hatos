//! Feature bits and access policy for a Rust ext4 mount.

use super::{Error, MountOptions};
use hatos_fsprobe::Ext4Super;

const INCOMPAT_REQUIRED: u32 = 0x0000_0042; // filetype, extents
pub(super) const INCOMPAT_RECOVER: u32 = 0x0000_0004;
const INCOMPAT_ALLOWED: u32 = INCOMPAT_REQUIRED | INCOMPAT_RECOVER | 0x0000_0200;
const RO_COMPAT_ALLOWED: u32 = 0x0000_046b;
const COMPAT_REFUSED: u32 = 0x0000_1600; // orphan_file, sparse_super2, fast_commit
pub(super) const METADATA_CSUM: u32 = 0x0400;

const INCOMPAT_NAMES: &[(u32, &str)] = &[
    (0x0001, "compression"),
    (0x0008, "journal_dev"),
    (0x0010, "meta_bg"),
    (0x0080, "64bit"),
    (0x0100, "mmp"),
    (0x0400, "ea_inode"),
    (0x1000, "dirdata"),
    (0x2000, "csum_seed"),
    (0x4000, "largedir"),
    (0x8000, "inline_data"),
    (0x1_0000, "encrypt"),
    (0x2_0000, "casefold"),
];

const RO_COMPAT_NAMES: &[(u32, &str)] = &[
    (0x0010, "gdt_csum"),
    (0x0080, "has_snapshot"),
    (0x0100, "quota"),
    (0x0200, "bigalloc"),
    (0x0800, "replica"),
    (0x1000, "readonly"),
    (0x2000, "project"),
    (0x8000, "verity"),
    (0x1_0000, "orphan_present"),
];

fn reject_bits(
    bits: u32,
    names: &[(u32, &'static str)],
    fallback: &'static str,
) -> Result<(), Error> {
    if bits == 0 {
        return Ok(());
    }
    let name = names
        .iter()
        .find_map(|(bit, name)| (bits & bit != 0).then_some(*name))
        .unwrap_or(fallback);
    Err(Error::Unsupported(name))
}

pub(super) fn check(sb: &Ext4Super, options: MountOptions) -> Result<(), Error> {
    reject_bits(
        sb.incompat & !INCOMPAT_ALLOWED,
        INCOMPAT_NAMES,
        "unknown incompat",
    )?;
    if sb.incompat & INCOMPAT_REQUIRED != INCOMPAT_REQUIRED {
        return Err(Error::Unsupported("missing filetype or extents"));
    }
    reject_bits(
        sb.ro_compat & !RO_COMPAT_ALLOWED,
        RO_COMPAT_NAMES,
        "unknown read-only compatible",
    )?;
    reject_bits(
        sb.compat & COMPAT_REFUSED,
        &[
            (0x0200, "sparse_super2"),
            (0x0400, "fast_commit"),
            (0x1000, "orphan_file"),
        ],
        "unknown compatible",
    )?;
    if !options.read_only {
        if sb.state & 2 != 0 {
            return Err(Error::HasErrors);
        }
        if options.no_recovery {
            return Err(Error::BadOption);
        }
        if sb.block_size != 4096
            || sb.inode_size != 256
            || sb.ro_compat & METADATA_CSUM == 0
            || sb.compat & (0x10 | 0x20) != 0
        {
            return Err(Error::Unsupported("writable volume profile"));
        }
    }
    Ok(())
}
