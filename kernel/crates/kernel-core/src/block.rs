//! Sector I/O, bounded partition devices, and clean-sector caching.

extern crate alloc;

use crate::abi::errno;
use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};

/// Standard 512-byte sector size for SD/SDHC/SDXC block devices and FAT32.
pub const SECTOR_SIZE: usize = 512;
/// A device with 512-byte sectors and 32-bit sector addresses.
pub trait BlockDevice {
    /// Read one 512-byte sector at logical block address `lba`.
    ///
    /// # Errors
    /// Returns a negative Linux errno (for example `-EIO`).
    fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64>;

    /// Write one 512-byte sector at logical block address `lba`.
    ///
    /// # Errors
    /// Returns a negative Linux errno (for example `-EIO`).
    fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64>;

    /// Flush preceding writes. Devices without write-back complete them before returning.
    ///
    /// # Errors
    /// Returns the device error if pending writes cannot be flushed.
    fn flush(&mut self) -> Result<(), i64> {
        Ok(())
    }

    /// Whether the device can accept writes, including journal replay.
    fn read_only(&self) -> bool {
        false
    }

    /// Total number of 512-byte sectors on the underlying device.
    fn sector_count(&self) -> u64;
}

/// Parsed MBR partition table entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MbrPartition {
    pub index: u8,
    pub part_type: u8,
    pub start_lba: u32,
    pub sector_count: u32,
}

/// Parse the 4 primary MBR partition records from LBA 0.
#[must_use]
pub fn parse_mbr(sector0: &[u8; SECTOR_SIZE]) -> Vec<MbrPartition> {
    if sector0[510] != 0x55 || sector0[511] != 0xaa {
        return Vec::new();
    }
    let mut parts = Vec::new();
    for i in 0..4usize {
        let base = 446 + i * 16;
        let part_type = sector0[base + 4];
        let start_lba = u32::from_le_bytes([
            sector0[base + 8],
            sector0[base + 9],
            sector0[base + 10],
            sector0[base + 11],
        ]);
        let sector_count = u32::from_le_bytes([
            sector0[base + 12],
            sector0[base + 13],
            sector0[base + 14],
            sector0[base + 15],
        ]);
        if part_type != 0 && start_lba != 0 && sector_count != 0 {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "MBR primary partition index is 1..=4"
            )]
            parts.push(MbrPartition {
                index: (i + 1) as u8,
                part_type,
                start_lba,
                sector_count,
            });
        }
    }
    parts
}

fn is_extended(part: MbrPartition) -> bool {
    matches!(part.part_type, 0x05 | 0x0f | 0x85)
}

fn partition_end(part: MbrPartition) -> u64 {
    u64::from(part.start_lba) + u64::from(part.sector_count)
}

/// Read primary and logical MBR partitions, omitting the extended container.
///
/// Logical partitions use Linux numbering starting at five. The EBR's data
/// address is relative to that EBR, while its next link is relative to the
/// extended container. Both must stay inside the container.
///
/// # Errors
/// Returns the underlying I/O error or `-EINVAL` for an inconsistent layout.
pub fn read_mbr_partitions<D: BlockDevice>(dev: &mut D) -> Result<Vec<MbrPartition>, i64> {
    let mut sector = [0; SECTOR_SIZE];
    dev.read_sector(0, &mut sector)?;
    let mut parts = parse_mbr(&sector);
    let sectors = dev.sector_count();
    validate_partitions(sectors, &parts)?;
    let Some(index) = parts.iter().position(|&part| is_extended(part)) else {
        return Ok(parts);
    };
    let extended = parts.remove(index);
    if parts.iter().copied().any(is_extended) {
        return Err(-errno::EINVAL);
    }
    read_extended_partitions(dev, extended, &mut parts, &mut sector)?;
    validate_partitions(sectors, &parts)?;
    Ok(parts)
}

/// Pi 3 A/B media with a bootstrap FAT, two firmware banks and logical volumes.
#[must_use]
pub fn is_ab2_layout(parts: &[MbrPartition]) -> bool {
    let [bootstrap, boot_a, boot_b, root_a, root_b, data] = parts else {
        return false;
    };
    [
        bootstrap.index,
        boot_a.index,
        boot_b.index,
        root_a.index,
        root_b.index,
        data.index,
    ] == [1, 2, 3, 5, 6, 7]
        && parts[..3].iter().all(|part| part.part_type == 0x0c)
        && parts[3..].iter().all(|part| part.part_type == 0x83)
        && bootstrap.start_lba == 2048
        && boot_a.sector_count == boot_b.sector_count
        && root_a.sector_count == root_b.sector_count
        && parts
            .windows(2)
            .all(|pair| partition_end(pair[0]) <= u64::from(pair[1].start_lba))
}

fn read_extended_partitions<D: BlockDevice>(
    dev: &mut D,
    extended: MbrPartition,
    parts: &mut Vec<MbrPartition>,
    sector: &mut [u8; SECTOR_SIZE],
) -> Result<(), i64> {
    let end = partition_end(extended);
    let mut ebr = extended.start_lba;
    let mut records = Vec::new();
    loop {
        let index = u8::try_from(5 + records.len()).map_err(|_| -errno::EINVAL)?;
        if records.contains(&ebr) {
            return Err(-errno::EINVAL);
        }
        records.push(ebr);
        dev.read_sector(ebr, sector)?;
        // An EBR may leave its next-link record empty. Reject any other
        // incomplete entry instead of accepting a silently truncated chain.
        let entries = parse_mbr(sector);
        let nonempty = sector[446..510]
            .as_chunks::<16>()
            .0
            .iter()
            .filter(|entry| entry.iter().any(|&byte| byte != 0))
            .count();
        if entries.len() != nonempty {
            return Err(-errno::EINVAL);
        }
        let (mut logical, next) = match *entries.as_slice() {
            [data] if data.index == 1 => (data, None),
            [data, link] if data.index == 1 && link.index == 2 && is_extended(link) => {
                (data, Some(link))
            }
            _ => return Err(-errno::EINVAL),
        };
        if is_extended(logical) {
            return Err(-errno::EINVAL);
        }
        logical.index = index;
        logical.start_lba = ebr.checked_add(logical.start_lba).ok_or(-errno::EINVAL)?;
        if partition_end(logical) > end {
            return Err(-errno::EINVAL);
        }
        parts.push(logical);
        let Some(mut next) = next else {
            break;
        };
        next.start_lba = extended
            .start_lba
            .checked_add(next.start_lba)
            .ok_or(-errno::EINVAL)?;
        if partition_end(next) > end {
            return Err(-errno::EINVAL);
        }
        ebr = next.start_lba;
    }

    if records.iter().any(|&ebr| {
        parts
            .iter()
            .any(|part| part.start_lba <= ebr && u64::from(ebr) < partition_end(*part))
    }) {
        return Err(-errno::EINVAL);
    }
    Ok(())
}

/// Read at most `dst.len()` bytes, ending at the device boundary.
///
/// # Errors
/// Returns the device error if any requested sector cannot be read.
pub fn read_bytes<D: BlockDevice>(dev: &mut D, offset: u64, dst: &mut [u8]) -> Result<usize, i64> {
    let size = dev.sector_count().saturating_mul(SECTOR_SIZE as u64);
    let count = dst
        .len()
        .min(usize::try_from(size.saturating_sub(offset)).unwrap_or(usize::MAX));
    let mut sector = [0; SECTOR_SIZE];
    let mut done = 0;
    while done < count {
        let position = offset + done as u64;
        let (lba, within) = sector_location(position)?;
        let chunk = (SECTOR_SIZE - within).min(count - done);
        dev.read_sector(lba, &mut sector)?;
        dst[done..done + chunk].copy_from_slice(&sector[within..within + chunk]);
        done += chunk;
    }
    Ok(done)
}

/// Write bytes, reading and preserving the untouched portion of partial sectors.
///
/// # Errors
/// Returns `-EIO` without writing if the input extends past the device. An I/O
/// failure can leave a prefix written. Transactional callers must journal it.
pub fn write_bytes<D: BlockDevice>(dev: &mut D, offset: u64, src: &[u8]) -> Result<(), i64> {
    if src.is_empty() {
        return Ok(());
    }
    let end = offset.checked_add(src.len() as u64).ok_or(-errno::EIO)?;
    let (last, _) = sector_location(end - 1)?;
    if u64::from(last) >= dev.sector_count() {
        return Err(-errno::EIO);
    }
    let mut done = 0;
    let mut sector = [0; SECTOR_SIZE];
    while done < src.len() {
        let (lba, within) = sector_location(offset + done as u64)?;
        let chunk = (SECTOR_SIZE - within).min(src.len() - done);
        if chunk != SECTOR_SIZE {
            dev.read_sector(lba, &mut sector)?;
        }
        sector[within..within + chunk].copy_from_slice(&src[done..done + chunk]);
        dev.write_sector(lba, &sector)?;
        done += chunk;
    }
    Ok(())
}

fn sector_location(position: u64) -> Result<(u32, usize), i64> {
    let lba = u32::try_from(position / SECTOR_SIZE as u64).map_err(|_| -errno::EIO)?;
    let within = usize::try_from(position % SECTOR_SIZE as u64).map_err(|_| -errno::EIO)?;
    Ok((lba, within))
}

/// A partition view whose sector addresses are relative to its start.
pub struct PartitionDevice<D> {
    inner: D,
    start_lba: u32,
    sectors: u32,
}

impl<D: BlockDevice> PartitionDevice<D> {
    /// Construct a bounded partition on a device.
    ///
    /// # Errors
    /// Returns `-EINVAL` for an empty or out-of-range partition.
    pub fn new(inner: D, start_lba: u32, sectors: u32) -> Result<Self, i64> {
        let end = u64::from(start_lba) + u64::from(sectors);
        if sectors == 0 || end > inner.sector_count() || end > u64::from(u32::MAX) + 1 {
            return Err(-errno::EINVAL);
        }
        Ok(Self {
            inner,
            start_lba,
            sectors,
        })
    }

    fn translate(&self, lba: u32) -> Result<u32, i64> {
        if lba >= self.sectors {
            return Err(-errno::EIO);
        }
        self.start_lba.checked_add(lba).ok_or(-errno::EIO)
    }
}

impl<D: BlockDevice> BlockDevice for PartitionDevice<D> {
    fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
        self.inner.read_sector(self.translate(lba)?, buf)
    }

    fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
        self.inner.write_sector(self.translate(lba)?, buf)
    }

    fn flush(&mut self) -> Result<(), i64> {
        self.inner.flush()
    }

    fn read_only(&self) -> bool {
        self.inner.read_only()
    }

    fn sector_count(&self) -> u64 {
        u64::from(self.sectors)
    }
}

struct CachedSector {
    bytes: [u8; SECTOR_SIZE],
    use_count: u64,
}

/// Bounded cache of clean sectors. Writes reach the underlying device first.
pub struct ReadCache<D> {
    inner: D,
    capacity: usize,
    sectors: BTreeMap<u32, CachedSector>,
    recency: BTreeSet<(u64, u32)>,
    clock: u64,
}

impl<D> ReadCache<D> {
    pub const fn new(inner: D, capacity: usize) -> Self {
        Self {
            inner,
            capacity,
            sectors: BTreeMap::new(),
            recency: BTreeSet::new(),
            clock: 0,
        }
    }

    fn remember(&mut self, lba: u32, bytes: &[u8; SECTOR_SIZE]) {
        if self.capacity == 0 {
            return;
        }
        self.clock = self.clock.saturating_add(1);
        let sector = CachedSector {
            bytes: *bytes,
            use_count: self.clock,
        };
        if let Some(previous) = self.sectors.insert(lba, sector) {
            self.recency.remove(&(previous.use_count, lba));
        }
        self.recency.insert((self.clock, lba));
        if self.sectors.len() > self.capacity
            && let Some((_, oldest)) = self.recency.pop_first()
        {
            self.sectors.remove(&oldest);
        }
    }
}

impl<D: BlockDevice> BlockDevice for ReadCache<D> {
    fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
        if let Some(cached) = self.sectors.get(&lba) {
            *buf = cached.bytes;
        } else {
            self.inner.read_sector(lba, buf)?;
        }
        self.remember(lba, buf);
        Ok(())
    }

    fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
        self.inner.write_sector(lba, buf)?;
        self.remember(lba, buf);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), i64> {
        self.inner.flush()
    }

    fn read_only(&self) -> bool {
        self.inner.read_only()
    }

    fn sector_count(&self) -> u64 {
        self.inner.sector_count()
    }
}

/// SD layouts recognized by the legacy auto-mount decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardLayout {
    Hatos,
    Legacy,
    Invalid,
}

/// An explicit system root leaves data mounting to userspace.
#[must_use]
pub fn has_explicit_root(cmdline: &str) -> bool {
    cmdline
        .split_whitespace()
        .any(|arg| arg.starts_with("hatos.root="))
}

/// Reject out-of-range and overlapping partitions before exposing devices.
///
/// # Errors
/// Returns `-EINVAL` when the table is inconsistent with the device geometry.
pub fn validate_partitions(sectors: u64, parts: &[MbrPartition]) -> Result<(), i64> {
    for (i, part) in parts.iter().enumerate() {
        let start = u64::from(part.start_lba);
        let end = start + u64::from(part.sector_count);
        if part.start_lba == 0
            || part.sector_count == 0
            || end > sectors
            || end > u64::from(u32::MAX) + 1
            || parts[..i].iter().any(|other| {
                let other_start = u64::from(other.start_lba);
                let other_end = other_start + u64::from(other.sector_count);
                start < other_end && other_start < end
            })
        {
            return Err(-errno::EINVAL);
        }
    }
    Ok(())
}

/// Recognize AB2 by its partition table and single-root cards by their root label
/// before allowing legacy mounts.
pub fn classify(
    parts: &[MbrPartition],
    root_label_matches: impl FnOnce(MbrPartition) -> bool,
) -> CardLayout {
    if is_ab2_layout(parts) {
        return CardLayout::Hatos;
    }

    if let [boot, root, swap, data] = parts
        && [boot.index, root.index, swap.index, data.index] == [1, 2, 3, 4]
        && [
            boot.part_type,
            root.part_type,
            swap.part_type,
            data.part_type,
        ] == [0x0c, 0x83, 0x82, 0x83]
        && root_label_matches(*root)
    {
        CardLayout::Hatos
    } else {
        CardLayout::Legacy
    }
}

/// Check the signature and exact root label without relying on ext4 metadata.
/// The ext4 mount must independently validate the superblock checksum.
pub fn hatos_root_label<D: BlockDevice>(dev: &mut D, part: MbrPartition) -> bool {
    let Ok(mut root) = PartitionDevice::new(dev, part.start_lba, part.sector_count) else {
        return false;
    };
    let mut sb = [0; SECTOR_SIZE];
    root.read_sector(2, &mut sb).is_ok()
        && sb[56..58] == [0x53, 0xef]
        && sb[120..136] == *b"hatos-root\0\0\0\0\0\0"
}

impl<D: BlockDevice + ?Sized> BlockDevice for &mut D {
    fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
        (**self).read_sector(lba, buf)
    }
    fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
        (**self).write_sector(lba, buf)
    }
    fn flush(&mut self) -> Result<(), i64> {
        (**self).flush()
    }
    fn sector_count(&self) -> u64 {
        (**self).sector_count()
    }
    fn read_only(&self) -> bool {
        (**self).read_only()
    }
}

/// R1 card-status errors relevant to writes and their programming-completion polls.
pub const R1_WRITE_ERRORS: u32 = 0xe7ff_0000;
/// R1 card-status errors relevant to reads.
pub const R1_READ_ERRORS: u32 = R1_WRITE_ERRORS & !(1 << 26);

/// Validate the response before initiating or completing data transfer.
///
/// # Errors
/// Returns `-EIO` when the card reports an error.
pub fn check_sd_status(status: u32, errors: u32) -> Result<(), i64> {
    if status & errors == 0 {
        Ok(())
    } else {
        Err(-errno::EIO)
    }
}

/// The card is ready to accept more data and has returned to Transfer state.
#[must_use]
pub const fn sd_transfer_ready(status: u32) -> bool {
    (status >> 8) & 0x1f == 0x9
}

/// A wrap-safe hardware-counter deadline for a sequence of controller operations.
#[derive(Clone, Copy)]
pub struct SdDeadline {
    start: u64,
    budget: u64,
}

impl SdDeadline {
    #[must_use]
    pub const fn new(start: u64, budget: u64) -> Self {
        Self { start, budget }
    }

    #[must_use]
    pub const fn remaining(self, now: u64) -> u64 {
        self.budget.saturating_sub(now.wrapping_sub(self.start))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    struct Memory {
        sectors: Vec<[u8; SECTOR_SIZE]>,
        reads: usize,
        writes: usize,
        fail_write: bool,
    }

    impl Memory {
        fn new(sectors: usize) -> Self {
            Self {
                sectors: vec![[0x55; SECTOR_SIZE]; sectors],
                reads: 0,
                writes: 0,
                fail_write: false,
            }
        }
    }

    impl BlockDevice for Memory {
        fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
            self.reads += 1;
            *buf = *self.sectors.get(lba as usize).ok_or(-errno::EIO)?;
            Ok(())
        }

        fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
            self.writes += 1;
            if self.fail_write {
                return Err(-errno::EIO);
            }
            *self.sectors.get_mut(lba as usize).ok_or(-errno::EIO)? = *buf;
            Ok(())
        }

        fn sector_count(&self) -> u64 {
            self.sectors.len() as u64
        }
    }

    fn partition_record(
        sector: &mut [u8; SECTOR_SIZE],
        index: usize,
        kind: u8,
        start: u32,
        count: u32,
    ) {
        let entry = 446 + 16 * index;
        sector[entry + 4] = kind;
        sector[entry + 8..entry + 12].copy_from_slice(&start.to_le_bytes());
        sector[entry + 12..entry + 16].copy_from_slice(&count.to_le_bytes());
        sector[510..].copy_from_slice(&[0x55, 0xaa]);
    }

    fn boot_bank_disk() -> Memory {
        let mut disk = Memory::new(100);
        for lba in [0, 15, 30, 60] {
            disk.sectors[lba] = [0; SECTOR_SIZE];
        }
        for (index, start) in [1, 5, 10].into_iter().enumerate() {
            partition_record(&mut disk.sectors[0], index, 0x0c, start, 4);
        }
        partition_record(&mut disk.sectors[0], 3, 0x0f, 15, 85);
        partition_record(&mut disk.sectors[15], 0, 0x83, 1, 10);
        partition_record(&mut disk.sectors[15], 1, 0x0f, 15, 70);
        partition_record(&mut disk.sectors[30], 0, 0x83, 1, 20);
        partition_record(&mut disk.sectors[30], 1, 0x0f, 45, 40);
        partition_record(&mut disk.sectors[60], 0, 0x83, 2, 38);
        disk
    }

    #[test]
    fn reads_boot_fat_banks_and_logical_system_and_data_partitions() {
        let mut disk = boot_bank_disk();
        let found = read_mbr_partitions(&mut disk)
            .unwrap()
            .into_iter()
            .map(|p| (p.index, p.part_type, p.start_lba, p.sector_count))
            .collect::<Vec<_>>();
        assert_eq!(
            found,
            [
                (1, 0x0c, 1, 4),
                (2, 0x0c, 5, 4),
                (3, 0x0c, 10, 4),
                (5, 0x83, 16, 10),
                (6, 0x83, 31, 20),
                (7, 0x83, 62, 38),
            ]
        );
        assert_eq!(disk.reads, 4);
        assert_eq!(disk.writes, 0);
    }

    #[test]
    fn firmware_layout_requires_paired_fat_and_root_partitions() {
        let mut disk = boot_bank_disk();
        let mut parts = read_mbr_partitions(&mut disk).unwrap();
        for part in &mut parts {
            part.start_lba += 2047;
        }
        parts[3].sector_count = 10;
        parts[4].sector_count = 10;
        assert!(is_ab2_layout(&parts));
        assert_eq!(
            classify(&parts, |_| panic!("AB2 uses the partition table")),
            CardLayout::Hatos,
        );
        parts[4].sector_count -= 1;
        assert!(!is_ab2_layout(&parts));
        parts[4].sector_count += 1;
        parts[2].part_type = 0x83;
        assert!(!is_ab2_layout(&parts));
    }

    #[test]
    fn rejects_extended_loops_overruns_and_overlapping_metadata() {
        for (lba, entry, kind, start, count) in [
            (30, 1, 0x0f, 15, 70), // link back to the same record
            (60, 0, 0x83, 2, 39),  // logical extent leaves the container
            (30, 1, 0x0f, 45, 41), // link extent leaves the container
            (15, 0, 0x83, 1, 15),  // logical extent includes the next EBR
            (0, 2, 0x05, 10, 4),   // second extended container
            (15, 1, 0x0f, 15, 0),  // partial link cannot terminate the chain
        ] {
            let mut disk = boot_bank_disk();
            partition_record(&mut disk.sectors[lba], entry, kind, start, count);
            assert_eq!(read_mbr_partitions(&mut disk), Err(-errno::EINVAL));
            assert_eq!(disk.writes, 0);
        }
    }

    #[test]
    fn partition_offsets_end_and_partial_sector_writes() {
        let mut memory = Memory::new(6);
        {
            let mut view = PartitionDevice::new(&mut memory, 2, 3).unwrap();
            assert_eq!(write_bytes(&mut view, 510, b"partition"), Ok(()));
            assert_eq!(write_bytes(&mut view, 1535, b"past end"), Err(-errno::EIO));
            let mut got = [0; 15];
            assert_eq!(read_bytes(&mut view, 508, &mut got), Ok(15));
            assert_eq!(&got, b"UUpartitionUUUU");
            assert_eq!(read_bytes(&mut view, 1534, &mut got), Ok(2));
            assert_eq!(read_bytes(&mut view, 1536, &mut got), Ok(0));
            assert_eq!(view.read_sector(3, &mut [0; SECTOR_SIZE]), Err(-errno::EIO));
            assert_eq!(view.write_sector(3, &[0; SECTOR_SIZE]), Err(-errno::EIO));
        }
        assert_eq!(memory.writes, 2);
        assert_eq!(&memory.sectors[2][510..], b"pa");
        assert_eq!(&memory.sectors[3][..7], b"rtition");
        assert_eq!(memory.sectors[5], [0x55; SECTOR_SIZE]);
        assert!(matches!(PartitionDevice::new(memory, 5, 2), Err(e) if e == -errno::EINVAL));
    }

    #[test]
    fn cache_reuses_reads_evicts_the_oldest_and_only_updates_after_write() {
        let mut dev = ReadCache::new(Memory::new(4), 2);
        let mut buf = [0; SECTOR_SIZE];
        for lba in [0, 1, 0, 2, 0, 1] {
            dev.read_sector(lba, &mut buf).unwrap();
        }
        // 0 stayed hot, so 1 was evicted by sector 2.
        assert_eq!(dev.inner.reads, 4);
        dev.inner.fail_write = true;
        assert_eq!(dev.write_sector(0, &[0x11; SECTOR_SIZE]), Err(-errno::EIO));
        dev.read_sector(0, &mut buf).unwrap();
        assert_eq!(buf, [0x55; SECTOR_SIZE]);
        assert_eq!(dev.inner.reads, 4);

        dev.inner.fail_write = false;
        dev.write_sector(0, &[0x22; SECTOR_SIZE]).unwrap();
        assert_eq!(dev.inner.sectors[0], [0x22; SECTOR_SIZE]);
        dev.read_sector(0, &mut buf).unwrap();
        assert_eq!(buf, [0x22; SECTOR_SIZE]);
        assert_eq!(dev.inner.reads, 4);
    }

    #[test]
    fn only_the_expected_partition_table_and_exact_label_identify_hatos() {
        let mut memory = Memory::new(32);
        let parts = core::array::from_fn::<_, 4, _>(|i| MbrPartition {
            index: u8::try_from(i + 1).unwrap(),
            part_type: [0x0c, 0x83, 0x82, 0x83][i],
            start_lba: u32::try_from(i).unwrap() * 4 + 1,
            sector_count: 4,
        });
        let sb = &mut memory.sectors[7];
        sb[56..58].copy_from_slice(&[0x53, 0xef]);
        sb[120..136].copy_from_slice(b"hatos-root\0\0\0\0\0\0");
        assert_eq!(
            classify(&parts, |part| hatos_root_label(&mut memory, part)),
            CardLayout::Hatos
        );
        assert_eq!(
            classify(&parts[..2], |_| unreachable!("skip label probe")),
            CardLayout::Legacy
        );
        memory.sectors[7][130] = b'x';
        assert_eq!(
            classify(&parts, |part| hatos_root_label(&mut memory, part)),
            CardLayout::Legacy
        );
        let short = MbrPartition {
            sector_count: 2,
            ..parts[1]
        };
        assert!(!hatos_root_label(&mut memory, short));
    }

    #[test]
    fn partition_tables_reject_overlap_and_oversized_ranges() {
        let p1 = MbrPartition {
            index: 1,
            part_type: 0x0c,
            start_lba: 2,
            sector_count: 8,
        };
        let p2 = MbrPartition {
            index: 2,
            part_type: 0x83,
            start_lba: 10,
            sector_count: 22,
        };
        assert_eq!(validate_partitions(32, &[p1, p2]), Ok(()));
        assert_eq!(validate_partitions(31, &[p1, p2]), Err(-errno::EINVAL));
        assert_eq!(
            validate_partitions(32, &[p1, MbrPartition { start_lba: 9, ..p2 }]),
            Err(-errno::EINVAL)
        );
    }

    #[test]
    fn card_status_requires_ready_transfer_and_rejects_each_write_error() {
        let ready = (4 << 9) | (1 << 8);
        assert!(sd_transfer_ready(ready));
        assert!(!sd_transfer_ready(4 << 9));
        assert!(!sd_transfer_ready((7 << 9) | (1 << 8)));
        assert!(!sd_transfer_ready((6 << 9) | (1 << 8)));
        for bit in 0..32 {
            let bit = 1 << bit;
            let status = ready | bit;
            if bit & R1_WRITE_ERRORS != 0 {
                assert_eq!(check_sd_status(status, R1_WRITE_ERRORS), Err(-errno::EIO));
            } else {
                assert_eq!(check_sd_status(status, R1_WRITE_ERRORS), Ok(()));
            }
        }
        assert_eq!(check_sd_status(ready | (1 << 26), R1_READ_ERRORS), Ok(()));
    }

    #[test]
    fn one_deadline_carries_remaining_ticks_across_counter_wrap() {
        let deadline = SdDeadline::new(u64::MAX - 2, 6);
        assert_eq!(deadline.remaining(u64::MAX - 1), 5);
        assert_eq!(deadline.remaining(1), 2);
        assert_eq!(deadline.remaining(3), 0);
        assert_eq!(deadline.remaining(15), 0);
    }
}
#[test]
fn only_a_hatos_root_argument_disables_legacy_mounts() {
    assert!(has_explicit_root(
        "console=ttyAMA0 hatos.root=/dev/mmcblk0p3"
    ));
    assert!(has_explicit_root("hatos.root="));
    assert!(!has_explicit_root("other.hatos.root=/dev/mmcblk0p3"));
    assert!(!has_explicit_root(
        "hatos.root_extra=/dev/mmcblk0p3 hatos.root"
    ));
}
