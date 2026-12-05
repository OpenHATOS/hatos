//! Big-endian JBD2 v2 records for the 4 KiB HATOS ext4 format.

use crate::abi::errno;
use hatos_fsprobe::crc32c_raw;

pub const BLOCK_SIZE: usize = BLOCK_SIZE_U32 as usize;
const BLOCK_SIZE_U32: u32 = 4096;
pub type Block = [u8; BLOCK_SIZE];
pub const MAGIC: u32 = 0xc03b_3998;
const SUPER_V2: u32 = 4;
const CSUM_V3: u32 = 0x10;
const REVOKE_FEATURE: u32 = 1;
const FLAG_DELETED: u32 = 4;
const SUPER_CHECKSUM: usize = 252;
const COMMIT_HEADER_SIZE: usize = 64;
// The checksum array starts at byte 16 and contains eight 32-bit words.
const COMMIT_SECONDS: usize = 16 + 8 * 4;
const ZEROES: Block = [0; BLOCK_SIZE];
const TAG_SIZE: usize = 16;
const HEADER_SIZE: usize = 12;
const UUID_SIZE: usize = 16;
const ESCAPE: u32 = 1;
const SAME_UUID: u32 = 2;
const LAST_TAG: u32 = 8;
pub(super) const DESCRIPTOR_TAGS: usize = (BLOCK_SIZE - 4 - HEADER_SIZE - UUID_SIZE) / TAG_SIZE;

pub(super) const DESCRIPTOR: u32 = 1;
pub(super) const COMMIT: u32 = 2;
pub(super) const REVOKE: u32 = 5;

#[derive(Debug)]
pub(super) struct Super {
    pub first: u32,
    pub end: u32,
    pub sequence: u32,
    pub start: u32,
    pub head: u32,
    pub(super) checksummed: bool,
    pub uuid: [u8; UUID_SIZE],
    seed: u32,
}

impl Super {
    pub fn parse(raw: &Block, mapped: u32) -> Result<Self, i64> {
        let incompat = be32(raw, 40);
        if be32(raw, 0) != MAGIC
            || be32(raw, 4) != SUPER_V2
            || be32(raw, 12) != BLOCK_SIZE_U32
            || be32(raw, 36) != 0
            || incompat & !(CSUM_V3 | REVOKE_FEATURE) != 0
            || be32(raw, 44) != 0
            || be32(raw, 64) != 1
            || be32(raw, 84) != 0
        {
            return Err(-errno::EINVAL);
        }
        let checksummed = incompat & CSUM_V3 != 0;
        if checksummed {
            if raw[80] != 4 {
                return Err(-errno::EINVAL);
            }
            if !verify_field(!0, &raw[..1024], SUPER_CHECKSUM, &[]) {
                return Err(-errno::EBADMSG);
            }
        }
        let end = be32(raw, 16);
        let first = be32(raw, 20);
        let start = be32(raw, 28);
        let head = be32(raw, 88);
        if first == 0
            || first >= end
            || end > mapped
            || (start != 0 && !(first..end).contains(&start))
        {
            return Err(-errno::EINVAL);
        }
        Ok(Self {
            first,
            end,
            sequence: be32(raw, 24),
            start,
            head: if (first..end).contains(&head) {
                head
            } else {
                first
            },
            checksummed,
            uuid: raw[48..64].try_into().unwrap(),
            seed: crc32c_raw(!0, &raw[48..64]),
        })
    }

    pub fn advance(&self, block: u32) -> u32 {
        if block + 1 == self.end {
            self.first
        } else {
            block + 1
        }
    }

    pub fn tail_ok(&self, raw: &Block) -> bool {
        !self.checksummed || verify_field(self.seed, raw, BLOCK_SIZE - 4, &[])
    }

    pub fn commit_ok(&self, raw: &Block) -> bool {
        !self.checksummed
            || verify_field(self.seed, raw, 16, &[])
            // The first sector can be durable while later sectors still contain
            // old ring contents. Linux also checks the header with a zero suffix.
            || verify_field(self.seed, &raw[..COMMIT_HEADER_SIZE], 16, &ZEROES[COMMIT_HEADER_SIZE..])
    }

    pub fn tags<'a>(&self, raw: &'a Block) -> impl Iterator<Item = Tag> + use<'a> {
        let size = if self.checksummed { TAG_SIZE } else { 8 };
        let end = self.records_end();
        let mut remaining = &raw[HEADER_SIZE..end];
        core::iter::from_fn(move || {
            let record = remaining.get(..size)?;
            let flags = if size == TAG_SIZE {
                be32(record, 4)
            } else {
                u32::from(be16(record, 6))
            };
            let tag = Tag {
                home: be32(record, 0),
                high: if size == TAG_SIZE { be32(record, 8) } else { 0 },
                deleted: flags & FLAG_DELETED != 0,
                unknown_flags: flags & !(ESCAPE | SAME_UUID | FLAG_DELETED | LAST_TAG) != 0,
                escaped: flags & ESCAPE != 0,
                checksum: if size == TAG_SIZE {
                    be32(record, 12)
                } else {
                    0
                },
            };
            let uuid_bytes = if flags & SAME_UUID == 0 { UUID_SIZE } else { 0 };
            remaining = if flags & LAST_TAG == 0 {
                remaining.get(size + uuid_bytes..).unwrap_or_default()
            } else {
                &[]
            };
            Some(tag)
        })
    }

    pub fn data_ok(&self, raw: &Block, tag: &Tag, sequence: u32) -> bool {
        !self.checksummed || self.tag_checksum(sequence, raw, false) == tag.checksum
    }

    pub fn revoked<'a>(&self, raw: &'a Block) -> Result<impl Iterator<Item = u32> + use<'a>, i64> {
        let count = be32(raw, 12) as usize;
        if count > self.records_end() {
            return Err(-errno::EINVAL);
        }
        Ok(raw[16..count.max(16)]
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_be_bytes))
    }

    fn records_end(&self) -> usize {
        BLOCK_SIZE - if self.checksummed { 4 } else { 0 }
    }

    pub fn enable_checksums(&mut self, raw: &mut Block) {
        self.checksummed = true;
        let incompat = be32(raw, 40) | CSUM_V3;
        raw[40..44].copy_from_slice(&incompat.to_be_bytes());
        raw[80] = 4; // CRC-32C
        self.seal(raw);
    }

    pub fn descriptor<'a>(
        &self,
        raw: &mut Block,
        seq: u32,
        entries: impl ExactSizeIterator<Item = (u32, &'a Block)>,
    ) {
        header(raw, DESCRIPTOR, seq);
        let count = entries.len();
        let mut offset = HEADER_SIZE;
        for (index, (home, data)) in entries.enumerate() {
            let escape = needs_escape(data);
            let mut flags = if escape { ESCAPE } else { 0 };
            if index > 0 {
                flags |= SAME_UUID;
            }
            if index + 1 == count {
                flags |= LAST_TAG;
            }
            raw[offset..offset + 4].copy_from_slice(&home.to_be_bytes());
            raw[offset + 4..offset + 8].copy_from_slice(&flags.to_be_bytes());
            let crc = self.tag_checksum(seq, data, escape);
            raw[offset + 12..offset + TAG_SIZE].copy_from_slice(&crc.to_be_bytes());
            offset += TAG_SIZE;
            if index == 0 {
                raw[offset..offset + UUID_SIZE].copy_from_slice(&self.uuid);
                offset += UUID_SIZE;
            }
        }
        let tail = BLOCK_SIZE - 4;
        let crc = checksum(self.seed, raw, tail, &[]);
        raw[tail..].copy_from_slice(&crc.to_be_bytes());
    }

    pub fn commit(&self, raw: &mut Block, seq: u32, seconds: u64) {
        header(raw, COMMIT, seq);
        raw[COMMIT_SECONDS..COMMIT_SECONDS + 8].copy_from_slice(&seconds.to_be_bytes());
        let crc = checksum(self.seed, raw, 16, &[]);
        raw[16..20].copy_from_slice(&crc.to_be_bytes());
    }

    fn tag_checksum(&self, sequence: u32, data: &Block, escape: bool) -> u32 {
        let seed = crc32c_raw(self.seed, &sequence.to_be_bytes());
        if escape {
            crc32c_raw(crc32c_raw(seed, &[0; 4]), &data[4..])
        } else {
            crc32c_raw(seed, data)
        }
    }

    pub fn set_position(&self, raw: &mut Block, sequence: u32, start: u32, head: u32) {
        raw[24..28].copy_from_slice(&sequence.to_be_bytes());
        raw[28..32].copy_from_slice(&start.to_be_bytes());
        raw[88..92].copy_from_slice(&head.to_be_bytes());
        self.seal(raw);
    }

    fn seal(&self, raw: &mut Block) {
        if self.checksummed {
            let checksum = checksum(!0, &raw[..1024], SUPER_CHECKSUM, &[]);
            raw[SUPER_CHECKSUM..SUPER_CHECKSUM + 4].copy_from_slice(&checksum.to_be_bytes());
        }
    }
}

pub(super) fn needs_escape(data: &Block) -> bool {
    be32(data, 0) == MAGIC
}

fn header(raw: &mut Block, kind: u32, sequence: u32) {
    raw.fill(0);
    raw[..4].copy_from_slice(&MAGIC.to_be_bytes());
    raw[4..8].copy_from_slice(&kind.to_be_bytes());
    raw[8..12].copy_from_slice(&sequence.to_be_bytes());
}

pub(super) struct Tag {
    pub home: u32,
    pub high: u32,
    pub deleted: bool,
    pub unknown_flags: bool,
    pub escaped: bool,
    checksum: u32,
}

fn checksum(seed: u32, raw: &[u8], field: usize, suffix: &[u8]) -> u32 {
    let seed = crc32c_raw(seed, &raw[..field]);
    let seed = crc32c_raw(seed, &[0; 4]);
    let seed = crc32c_raw(seed, &raw[field + 4..]);
    crc32c_raw(seed, suffix)
}

fn verify_field(seed: u32, raw: &[u8], field: usize, suffix: &[u8]) -> bool {
    be32(raw, field) == checksum(seed, raw, field, suffix)
}

fn be16(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes(bytes[at..at + 2].try_into().unwrap())
}

pub(super) fn be32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())
}

pub(super) fn commit_time(bytes: &Block) -> u64 {
    u64::from_be_bytes(
        bytes[COMMIT_SECONDS..COMMIT_SECONDS + 8]
            .try_into()
            .unwrap(),
    )
}

#[cfg(test)]
mod tests {
    use super::{BLOCK_SIZE, commit_time};

    #[test]
    fn commit_time_follows_all_eight_checksum_words() {
        let mut bytes = [0; BLOCK_SIZE];
        bytes[40..48].fill(0xff);
        bytes[48..56].copy_from_slice(&1_766_000_000u64.to_be_bytes());
        assert_eq!(commit_time(&bytes), 1_766_000_000);
    }
}
