extern crate alloc;

use alloc::vec::Vec;

use crate::{
    abi::errno,
    block::{BlockDevice, SECTOR_SIZE, read_bytes},
};

use super::{
    format::{self, BLOCK_SIZE, Block, Super, be32},
    tid_geq,
};

const SECTORS_PER_BLOCK: u32 = 8;
const _: () = assert!(SECTORS_PER_BLOCK as usize * SECTOR_SIZE == BLOCK_SIZE);

/// The failing stage of journal recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Scan,
    Revoke,
    Replay,
    FailedCommit,
}

/// Journal failure context for the mount diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryError {
    pub errno: i64,
    pub phase: Phase,
    pub transaction: u32,
    pub log_block: u32,
    pub replayed_before_failure: bool,
}

/// Durable result of replay. The caller still needs to close the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryReport {
    pub transactions: u32,
    pub blocks_replayed: u32,
    pub revoked: u32,
    pub end_transaction: u32,
    pub head_block: u32,
    wrote_home_sector: bool,
}

/// Validated mapping of the internal journal file and its log geometry.
pub struct Journal {
    blocks: Vec<u32>,
    sorted_blocks: Vec<u32>,
    fs_blocks: u64,
    pub(super) superblock: Super,
}

impl Journal {
    /// Read and validate the journal after the filesystem maps its internal inode.
    ///
    /// # Errors
    /// Returns an errno on an invalid mapping, incompatible journal, or I/O failure.
    pub fn open(dev: &mut impl BlockDevice, blocks: Vec<u32>, fs_blocks: u64) -> Result<Self, i64> {
        let Some(&first) = blocks.first() else {
            return Err(-errno::EINVAL);
        };
        if blocks
            .iter()
            .any(|&block| block == 0 || u64::from(block) >= fs_blocks)
        {
            return Err(-errno::EINVAL);
        }
        let mut sorted_blocks = Vec::new();
        sorted_blocks
            .try_reserve_exact(blocks.len())
            .map_err(|_| -errno::ENOMEM)?;
        sorted_blocks.extend_from_slice(&blocks);
        sorted_blocks.sort_unstable();
        if sorted_blocks.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(-errno::EINVAL);
        }
        let mut raw = [0; BLOCK_SIZE];
        read_block(dev, first, &mut raw)?;
        let superblock = Super::parse(
            &raw,
            u32::try_from(blocks.len()).map_err(|_| -errno::EINVAL)?,
        )?;
        Ok(Self {
            blocks,
            sorted_blocks,
            fs_blocks,
            superblock,
        })
    }

    /// UUID from the internal journal superblock.
    #[must_use]
    pub fn uuid(&self) -> [u8; 16] {
        self.superblock.uuid
    }

    /// Replay committed home blocks and flush them before returning.
    ///
    /// # Errors
    /// Returns the first phase error, or a write/flush error if all passes succeeded.
    pub fn recover(&self, dev: &mut impl BlockDevice) -> Result<RecoveryReport, RecoveryError> {
        let sb = &self.superblock;
        let mut report = RecoveryReport {
            transactions: 0,
            blocks_replayed: 0,
            revoked: 0,
            end_transaction: sb.sequence,
            head_block: if sb.start == 0 { sb.head } else { sb.start },
            wrote_home_sector: false,
        };
        if sb.start == 0 {
            return Ok(report);
        }
        let result = self.recover_dirty(dev, &mut report);
        let flush = dev.flush().map_err(|err| {
            failure(
                Phase::Replay,
                err,
                report.end_transaction,
                report.head_block,
            )
        });
        result.and(flush).map(|()| report).map_err(|mut err| {
            err.replayed_before_failure = report.wrote_home_sector;
            err
        })
    }

    fn recover_dirty(
        &self,
        dev: &mut impl BlockDevice,
        report: &mut RecoveryReport,
    ) -> Result<(), RecoveryError> {
        let failed_commit = self.scan(dev, report)?;
        let mut revokes = Vec::new();
        self.walk(
            dev,
            report.end_transaction,
            Phase::Revoke,
            |_, record, raw, cursor| {
                if let Record::Revoke = record {
                    let blocks = self.superblock.revoked(raw)?;
                    revokes
                        .try_reserve(blocks.size_hint().1.unwrap_or(BLOCK_SIZE / 4))
                        .map_err(|_| -errno::ENOMEM)?;
                    revokes.extend(
                        blocks.map(|block| {
                            (block, cursor.seq.wrapping_sub(self.superblock.sequence))
                        }),
                    );
                }
                Ok(())
            },
        )?;
        revokes.sort_unstable();

        let mut io_error = None;
        self.walk(
            dev,
            report.end_transaction,
            Phase::Replay,
            |dev, record, raw, cursor| {
                if let Record::Descriptor = record {
                    let mut data = [0; BLOCK_SIZE];
                    for tag in self.superblock.tags(raw) {
                        let log_block = cursor.take()?;
                        let seq = cursor.seq;
                        self.check_tag_destination(&tag)?;
                        let tx = seq.wrapping_sub(self.superblock.sequence);
                        let newest = revokes.partition_point(|(block, _)| *block <= tag.home);
                        if newest != 0
                            && revokes[newest - 1].0 == tag.home
                            && revokes[newest - 1].1 >= tx
                        {
                            report.revoked += 1;
                            continue;
                        }
                        let result = self.read_log(dev, log_block, &mut data).and_then(|()| {
                            if !self.superblock.data_ok(&data, &tag, seq) {
                                return Err(-errno::EBADMSG);
                            }
                            if tag.escaped {
                                data[..4].copy_from_slice(&format::MAGIC.to_be_bytes());
                            }
                            if tag.home == 0 {
                                replay_primary_superblock(dev, &data, &mut report.wrote_home_sector)
                            } else {
                                write_block(dev, tag.home, &data, || {
                                    report.wrote_home_sector = true;
                                })
                            }
                        });
                        match result {
                            Ok(()) => report.blocks_replayed += 1,
                            Err(errno) => {
                                io_error.get_or_insert_with(|| {
                                    failure(Phase::Replay, errno, seq, log_block)
                                });
                            }
                        }
                    }
                }
                Ok(())
            },
        )?;
        if let Some(err) = io_error {
            return Err(err);
        }
        // Linux uses zero as the "no failed commit" sentinel, even at wrap.
        if let Some((seq, block)) = failed_commit.filter(|(seq, _)| *seq != 0) {
            return Err(failure(Phase::FailedCommit, -errno::EUCLEAN, seq, block));
        }
        Ok(())
    }

    fn scan(
        &self,
        dev: &mut impl BlockDevice,
        report: &mut RecoveryReport,
    ) -> Result<Option<(u32, u32)>, RecoveryError> {
        let mut cursor = Cursor::new(&self.superblock);
        let mut last_time = 0;
        let mut tail_mismatch = false;
        let mut raw = [0; BLOCK_SIZE];
        loop {
            let log_block = cursor.block;
            let err = |errno| failure(Phase::Scan, errno, report.end_transaction, log_block);
            cursor.take().map_err(err)?;
            let Some(record) = self
                .record(dev, log_block, cursor.seq, &mut raw)
                .map_err(err)?
            else {
                return Ok(None);
            };
            match record {
                Record::Descriptor => {
                    tail_mismatch |= !self.superblock.tail_ok(&raw);
                    cursor
                        .skip(self.superblock.tags(&raw).count())
                        .map_err(err)?;
                }
                Record::Revoke => {
                    tail_mismatch |= !self.superblock.tail_ok(&raw);
                    let _ = self.superblock.revoked(&raw).map_err(err)?;
                }
                Record::Commit => {
                    let time = format::commit_time(&raw);
                    if tail_mismatch {
                        if time < last_time {
                            return Ok(None);
                        }
                        return Err(err(-errno::EBADMSG));
                    }
                    if !self.superblock.commit_ok(&raw) {
                        return Ok((time >= last_time).then_some((cursor.seq, log_block)));
                    }
                    last_time = time;
                    cursor.seq = cursor.seq.wrapping_add(1);
                    report.transactions += 1;
                    report.end_transaction = cursor.seq;
                    report.head_block = cursor.block;
                }
            }
        }
    }

    fn walk<D: BlockDevice>(
        &self,
        dev: &mut D,
        end: u32,
        phase: Phase,
        mut visit: impl FnMut(&mut D, Record, &Block, &mut Cursor<'_>) -> Result<(), i64>,
    ) -> Result<(), RecoveryError> {
        let mut cursor = Cursor::new(&self.superblock);
        let mut raw = [0; BLOCK_SIZE];
        while !tid_geq(cursor.seq, end) {
            let log_block = cursor.block;
            let seq = cursor.seq;
            let err = |errno| failure(phase, errno, seq, log_block);
            cursor.take().map_err(err)?;
            let record = self
                .record(dev, log_block, seq, &mut raw)
                .map_err(err)?
                .ok_or_else(|| err(-errno::EIO))?;
            match record {
                Record::Descriptor if !self.superblock.tail_ok(&raw) => {
                    return Err(err(-errno::EBADMSG));
                }
                Record::Descriptor if phase == Phase::Revoke => {
                    for tag in self.superblock.tags(&raw) {
                        self.check_tag_destination(&tag).map_err(err)?;
                        cursor.take().map_err(err)?;
                    }
                }
                Record::Commit => cursor.seq = cursor.seq.wrapping_add(1),
                _ => {}
            }
            visit(dev, record, &raw, &mut cursor).map_err(err)?;
        }
        Ok(())
    }

    fn check_tag_destination(&self, tag: &format::Tag) -> Result<(), i64> {
        // Deleted tags are outside the HATOS journal format. Refuse them
        // before replay, rather than allowing the tagged block to be written.
        if tag.deleted || tag.high != 0 || tag.unknown_flags || !self.valid_home(tag.home) {
            return Err(-errno::EUCLEAN);
        }
        Ok(())
    }

    fn record(
        &self,
        dev: &mut impl BlockDevice,
        block: u32,
        sequence: u32,
        raw: &mut Block,
    ) -> Result<Option<Record>, i64> {
        self.read_log(dev, block, raw)?;
        if be32(raw, 0) != format::MAGIC || be32(raw, 8) != sequence {
            return Ok(None);
        }
        Ok(match be32(raw, 4) {
            format::DESCRIPTOR => Some(Record::Descriptor),
            format::REVOKE => Some(Record::Revoke),
            format::COMMIT => Some(Record::Commit),
            _ => None,
        })
    }

    pub(super) fn read_log(
        &self,
        dev: &mut impl BlockDevice,
        block: u32,
        raw: &mut Block,
    ) -> Result<(), i64> {
        read_block(dev, self.blocks[block as usize], raw)
    }

    pub(super) fn valid_home(&self, block: u32) -> bool {
        u64::from(block) < self.fs_blocks && self.sorted_blocks.binary_search(&block).is_err()
    }

    pub(super) fn write_log(
        &self,
        dev: &mut impl BlockDevice,
        logical: u32,
        raw: &Block,
    ) -> Result<(), i64> {
        write_block(dev, self.blocks[logical as usize], raw, || {})
    }

    pub(super) fn write_super_sector(
        &self,
        dev: &mut impl BlockDevice,
        raw: &Block,
    ) -> Result<(), i64> {
        // These updates and the superblock checksum fit in the first sector.
        dev.write_sector(
            self.blocks[0]
                .checked_mul(SECTORS_PER_BLOCK)
                .ok_or(-errno::EIO)?,
            &raw.as_chunks::<SECTOR_SIZE>().0[0],
        )
    }

    /// Retire the log after home blocks and filesystem recovery state are durable.
    ///
    /// # Errors
    /// Returns the device error if the journal superblock cannot be read, written or flushed.
    pub fn mark_empty(
        &self,
        dev: &mut impl BlockDevice,
        report: RecoveryReport,
    ) -> Result<(), i64> {
        if self.superblock.start == 0 {
            return Ok(());
        }
        let mut raw = [0; BLOCK_SIZE];
        self.read_log(dev, 0, &mut raw)?;
        self.superblock.set_position(
            &mut raw,
            report.end_transaction.wrapping_add(1),
            0,
            report.head_block,
        );
        self.write_super_sector(dev, &raw)?;
        dev.flush()
    }
}

#[derive(Clone, Copy)]
enum Record {
    Descriptor,
    Revoke,
    Commit,
}

struct Cursor<'a> {
    sb: &'a Super,
    block: u32,
    seq: u32,
    left: u32,
}

impl<'a> Cursor<'a> {
    fn new(sb: &'a Super) -> Self {
        Self {
            sb,
            block: sb.start,
            seq: sb.sequence,
            left: sb.end - sb.first,
        }
    }

    fn take(&mut self) -> Result<u32, i64> {
        let block = self.block;
        self.left = self.left.checked_sub(1).ok_or(-errno::EUCLEAN)?;
        self.block = self.sb.advance(block);
        Ok(block)
    }

    fn skip(&mut self, blocks: usize) -> Result<(), i64> {
        for _ in 0..blocks {
            self.take()?;
        }
        Ok(())
    }
}

fn replay_primary_superblock(
    dev: &mut impl BlockDevice,
    new: &Block,
    wrote_sector: &mut bool,
) -> Result<(), i64> {
    // On HATOS volumes, block zero contains the primary superblock at bytes
    // 1024 to 2047. Replay may update its counters but must preserve the areas
    // outside that structure and the identity and geometry of the volume.
    let mut old = [0; BLOCK_SIZE];
    read_block(dev, 0, &mut old)?;
    let (old_sb, new_sb) = (&old[1024..2048], &new[1024..2048]);
    let parse = |raw: &[u8]| {
        let raw = <&[u8; 1024]>::try_from(raw).map_err(|_| -errno::EUCLEAN)?;
        hatos_fsprobe::Ext4Super::parse(raw).map_err(|_| -errno::EUCLEAN)
    };
    let before = parse(old_sb)?;
    let after = parse(new_sb)?;
    if !after.checksum_ok
        || old[..1024] != new[..1024]
        || old[2048..] != new[2048..]
        || before.uuid != after.uuid
        || before.blocks != after.blocks
        || before.block_size != after.block_size
        || before.first_data_block != after.first_data_block
        || before.inodes_per_group != after.inodes_per_group
        || before.blocks_per_group != after.blocks_per_group
        || before.inode_size != after.inode_size
        || before.compat != after.compat
        || before.ro_compat != after.ro_compat
        || before.incompat != after.incompat
        || before.journal_inum != after.journal_inum
        || old_sb[..12] != new_sb[..12]
        || old_sb[0x14..0x2c] != new_sb[0x14..0x2c]
        || old_sb[0x48..0x54] != new_sb[0x48..0x54]
        || old_sb[0x54..0x5a] != new_sb[0x54..0x5a]
        || old_sb[0xce..0xd0] != new_sb[0xce..0xd0]
    {
        return Err(-errno::EUCLEAN);
    }
    // Block zero contains unrelated boot bytes. Checkpoint only the two
    // sectors occupied by the ext4 primary superblock.
    let sectors = new.as_chunks::<SECTOR_SIZE>().0;
    dev.write_sector(2, &sectors[2])?;
    *wrote_sector = true;
    dev.write_sector(3, &sectors[3])?;
    Ok(())
}

fn failure(phase: Phase, errno: i64, transaction: u32, log_block: u32) -> RecoveryError {
    RecoveryError {
        phase,
        errno,
        transaction,
        log_block,
        replayed_before_failure: false,
    }
}

pub(super) fn read_block(
    dev: &mut impl BlockDevice,
    block: u32,
    dst: &mut Block,
) -> Result<(), i64> {
    if read_bytes(dev, u64::from(block) * BLOCK_SIZE as u64, dst)? == dst.len() {
        Ok(())
    } else {
        Err(-errno::EIO)
    }
}

pub(super) fn write_block(
    dev: &mut impl BlockDevice,
    block: u32,
    src: &Block,
    mut on_sector: impl FnMut(),
) -> Result<(), i64> {
    let first = block.checked_mul(SECTORS_PER_BLOCK).ok_or(-errno::EIO)?;
    for (offset, bytes) in (0..SECTORS_PER_BLOCK).zip(src.as_chunks::<SECTOR_SIZE>().0) {
        dev.write_sector(first + offset, bytes)?;
        on_sector();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{BLOCK_SIZE, BlockDevice, SECTOR_SIZE, errno, write_block};

    #[test]
    fn last_addressable_block_includes_sector_u32_max() {
        struct LastSector(u32);
        impl BlockDevice for LastSector {
            fn read_sector(&mut self, _: u32, _: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
                Err(-errno::EIO)
            }

            fn write_sector(&mut self, lba: u32, _: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
                self.0 = lba;
                Ok(())
            }

            fn sector_count(&self) -> u64 {
                u64::from(u32::MAX) + 1
            }
        }

        let mut disk = LastSector(0);
        let mut count = 0;
        assert_eq!(
            write_block(&mut disk, u32::MAX / 8, &[0; BLOCK_SIZE], || count += 1),
            Ok(())
        );
        assert_eq!(count, 8);
        assert_eq!(disk.0, u32::MAX);
    }
}
