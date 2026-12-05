//! Checksums for ext4 metadata under the supported UUID-seeded format.

use hatos_fsprobe::crc32c_raw;

pub(super) fn fs_seed(uuid: &[u8; 16]) -> u32 {
    crc32c_raw(u32::MAX, uuid)
}

pub(super) fn inode_seed(seed: u32, ino: u32, generation: u32) -> u32 {
    crc32c_raw(
        crc32c_raw(seed, &ino.to_le_bytes()),
        &generation.to_le_bytes(),
    )
}

/// Linux ext4 `metadata_csum` for an allocation bitmap in a 32-byte descriptor.
pub(super) fn allocation_bitmap(volume_seed: u32, bitmap: &[u8]) -> u16 {
    // Linux fs/ext4/bitmap.c computes ext4_chksum(s_csum_seed, bytes, size).
    // The group number is part of the separate group descriptor checksum.
    trunc(crc32c_raw(volume_seed, bitmap))
}

pub(super) fn group_desc(seed: u32, group: u32, mut desc: [u8; 32]) -> u16 {
    desc[30..32].fill(0);
    trunc(crc32c_raw(crc32c_raw(seed, &group.to_le_bytes()), &desc))
}

pub(super) fn trunc(value: u32) -> u16 {
    let [lo, hi, ..] = value.to_le_bytes();
    u16::from_le_bytes([lo, hi])
}

/// Match ext4's inode checksum, clearing the low field and the high field
/// only when the inode's extra size includes it.
pub(super) fn verify_inode(seed: u32, raw: &[u8], extra_size: usize) -> bool {
    let provided_lo = super::le16(raw, 124);
    let crc = crc32c_raw(crc32c_raw(seed, &raw[..124]), &[0; 2]);
    if extra_size < 4 {
        return provided_lo == trunc(crc32c_raw(crc, &raw[126..]));
    }
    let provided = u32::from(provided_lo) | u32::from(super::le16(raw, 130)) << 16;
    let crc = crc32c_raw(crc32c_raw(crc, &raw[126..130]), &[0; 2]);
    provided == crc32c_raw(crc, &raw[132..])
}

pub(super) fn seal_inode(seed: u32, raw: &mut [u8], extra_size: usize) {
    raw[124..126].fill(0);
    if extra_size >= 4 {
        raw[130..132].fill(0);
    }
    let sum = crc32c_raw(seed, raw).to_le_bytes();
    raw[124..126].copy_from_slice(&sum[..2]);
    if extra_size >= 4 {
        raw[130..132].copy_from_slice(&sum[2..]);
    }
}
