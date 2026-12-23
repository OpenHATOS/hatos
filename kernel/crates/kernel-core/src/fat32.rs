//! Pure-Rust MBR partition table and FAT32 + VFAT LFN read/write filesystem.
//!
//! Designed to mount a Raspberry Pi microSD card safely at `/data`:
//! - If an MBR has a second FAT32 partition, its root is mounted directly.
//! - If only the boot FAT32 partition (partition 1) exists, the mount is strictly
//!   scoped inside a `DATA` subdirectory (created automatically if absent) so
//!   userspace operations on `/data` can never modify boot files (`bootcode.bin`,
//!   `start.elf`, `config.txt`, `cmdline.txt`, `kernel8.img`).

extern crate alloc;

use crate::abi::{Stat, StatFs, d_type, errno, file_mode};
use alloc::{
    collections::BTreeSet,
    string::{String, ToString},
    vec,
    vec::Vec,
};

pub use crate::block::{BlockDevice, MbrPartition, SECTOR_SIZE, parse_mbr};
const SECTOR_SIZE_U32: u32 = 512;

/// Linux `MSDOS_SUPER_MAGIC` reported in `statfs()`.
const MSDOS_SUPER_MAGIC: u64 = 0x4d44;

const FAT32_MASK: u32 = 0x0fff_ffff;
const FAT32_EOC: u32 = 0x0fff_fff8;
const FAT32_EOC_WRITE: u32 = 0x0fff_ffff;
const FAT32_FREE: u32 = 0x0000_0000;

const ATTR_VOLUME_ID: u8 = 0x08;
const ATTR_DIRECTORY: u8 = 0x10;
const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LFN: u8 = 0x0f;

/// Directory entry metadata returned by [`Fat32Fs::list_dir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FatDirEntry {
    pub ino: u64,
    pub name: String,
    pub kind: u8,
    pub size: u32,
}

/// Mount metadata describing which partition and root scope `/data` is backed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fat32MountInfo {
    pub partition_index: u8,
    pub partition_lba: u32,
    pub total_clusters: u32,
    pub cluster_bytes: u32,
    pub scoped_to_data_subdir: bool,
}

#[derive(Debug, Clone)]
struct DirRecord {
    name: String,
    short_name: [u8; 11],
    attr: u8,
    first_cluster: u32,
    size: u32,
    /// Cluster containing the 8.3 directory entry itself.
    entry_cluster: u32,
    /// Byte offset inside `entry_cluster` of the 8.3 directory entry.
    entry_offset: usize,
    /// `(cluster, byte_offset)` of every directory slot belonging to this entry (LFN + 8.3).
    slots: Vec<(u32, usize)>,
}

/// Read-write FAT32 filesystem mounted over a [`BlockDevice`].
pub struct Fat32Fs<D: BlockDevice> {
    dev: D,
    part_index: u8,
    part_lba: u32,
    sectors_per_cluster: u32,
    reserved_sectors: u32,
    num_fats: u32,
    fat_size_sectors: u32,
    root_cluster: u32,
    fs_info_sector: u16,
    mount_root_cluster: u32,
    scoped_to_data_subdir: bool,
    total_clusters: u32,
    next_alloc_hint: u32,
}

const fn is_fat32_type(part_type: u8) -> bool {
    matches!(part_type, 0x0b | 0x0c)
}

fn looks_like_fat32_bpb(sec: &[u8; SECTOR_SIZE]) -> bool {
    if sec[510] != 0x55 || sec[511] != 0xaa {
        return false;
    }
    let bps = u16::from_le_bytes([sec[11], sec[12]]);
    let spc = sec[13];
    let reserved = u16::from_le_bytes([sec[14], sec[15]]);
    let num_fats = sec[16];
    let root_entries = u16::from_le_bytes([sec[17], sec[18]]);
    let fat16_sz = u16::from_le_bytes([sec[22], sec[23]]);
    let fat32_sz = u32::from_le_bytes([sec[36], sec[37], sec[38], sec[39]]);
    let root_cluster = u32::from_le_bytes([sec[44], sec[45], sec[46], sec[47]]);
    bps == 512
        && spc != 0
        && spc.is_power_of_two()
        && reserved > 0
        && num_fats > 0
        && root_entries == 0
        && fat16_sz == 0
        && fat32_sz > 0
        && root_cluster >= 2
}

/// Stable opened-file identity on a FAT32 volume (#47).
///
/// Captures both the directory-entry location (`entry_cluster`, `entry_offset`, `short_name`)
/// so live writes and truncations made through other open descriptors or pathnames remain
/// visible, and the open-time `(first_cluster, size)` fallback so reads still follow the
/// original file if its directory entry is renamed away or replaced by another file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FatFileHandle {
    pub first_cluster: u32,
    pub size: u32,
    pub entry_cluster: u32,
    pub entry_offset: usize,
    pub short_name: [u8; 11],
}

impl<D: BlockDevice> Fat32Fs<D> {
    /// Inspect MBR (or superfloppy BPB) and mount a safe persistent `/data` root.
    ///
    /// - If partition 2..4 is FAT32, mounts that dedicated data partition's root directly.
    /// - Otherwise, if partition 1 is FAT32 (the Raspberry Pi boot partition), creates/opens
    ///   subdirectory `DATA` and scopes all operations inside it so boot files remain untouched.
    ///
    /// # Errors
    /// Returns `-EINVAL`, `-ENODEV`, or `-EIO` if no valid FAT32 volume is found.
    pub fn mount(mut dev: D) -> Result<Self, i64> {
        let mut sec0 = [0u8; SECTOR_SIZE];
        dev.read_sector(0, &mut sec0)?;

        let parts = parse_mbr(&sec0);
        let (part_index, part_lba, part_sectors, scope_boot_subdir) = if let Some(p) = parts
            .iter()
            .find(|p| p.index >= 2 && is_fat32_type(p.part_type))
        {
            (p.index, p.start_lba, u64::from(p.sector_count), false)
        } else if let Some(p) = parts.iter().find(|p| is_fat32_type(p.part_type)) {
            (p.index, p.start_lba, u64::from(p.sector_count), true)
        } else if looks_like_fat32_bpb(&sec0) {
            (0u8, 0u32, dev.sector_count(), false)
        } else {
            return Err(-errno::ENODEV);
        };

        let part_end = u64::from(part_lba)
            .checked_add(part_sectors)
            .ok_or(-errno::EINVAL)?;
        if part_sectors == 0 || part_end > dev.sector_count() || part_end > u64::from(u32::MAX) + 1
        {
            return Err(-errno::EINVAL);
        }
        let bpb = if part_lba == 0 {
            sec0
        } else {
            let mut buf = [0u8; SECTOR_SIZE];
            dev.read_sector(part_lba, &mut buf)?;
            buf
        };
        if !looks_like_fat32_bpb(&bpb) {
            return Err(-errno::EINVAL);
        }

        let sectors_per_cluster = u32::from(bpb[13]);
        let reserved_sectors = u32::from(u16::from_le_bytes([bpb[14], bpb[15]]));
        let num_fats = u32::from(bpb[16]);
        let total_sectors_16 = u32::from(u16::from_le_bytes([bpb[19], bpb[20]]));
        let total_sectors_32 = u32::from_le_bytes([bpb[32], bpb[33], bpb[34], bpb[35]]);
        let total_sectors = if total_sectors_16 != 0 {
            total_sectors_16
        } else {
            total_sectors_32
        };
        let fat_size_sectors = u32::from_le_bytes([bpb[36], bpb[37], bpb[38], bpb[39]]);
        let root_cluster = u32::from_le_bytes([bpb[44], bpb[45], bpb[46], bpb[47]]) & FAT32_MASK;
        let fs_info_sector = u16::from_le_bytes([bpb[48], bpb[49]]);
        let data_offset = reserved_sectors
            .checked_add(
                num_fats
                    .checked_mul(fat_size_sectors)
                    .ok_or(-errno::EINVAL)?,
            )
            .ok_or(-errno::EINVAL)?;
        if total_sectors <= data_offset || u64::from(total_sectors) > part_sectors {
            return Err(-errno::EINVAL);
        }
        let total_clusters = (total_sectors - data_offset) / sectors_per_cluster;
        if !(2..=0x0fff_ffee).contains(&total_clusters)
            || u64::from(total_clusters + 2) * 4
                > u64::from(fat_size_sectors) * u64::from(SECTOR_SIZE_U32)
            || root_cluster < 2
            || root_cluster >= total_clusters + 2
        {
            return Err(-errno::EINVAL);
        }

        let mut fs = Self {
            dev,
            part_index,
            part_lba,
            sectors_per_cluster,
            reserved_sectors,
            num_fats,
            fat_size_sectors,
            root_cluster,
            fs_info_sector,
            mount_root_cluster: root_cluster,
            scoped_to_data_subdir: false,
            total_clusters,
            next_alloc_hint: 2,
        };

        if scope_boot_subdir {
            let data_cluster = match fs.find_in_dir(root_cluster, "DATA")? {
                Some(rec) if (rec.attr & ATTR_DIRECTORY) != 0 => rec.first_cluster,
                Some(_) => return Err(-errno::ENOTDIR),
                None => fs.create_dir_in(root_cluster, "DATA")?,
            };
            if data_cluster < 2 || data_cluster >= fs.total_clusters + 2 {
                return Err(-errno::EIO);
            }
            let boot_chain = fs.cluster_chain(root_cluster)?;
            let data_chain = fs.cluster_chain(data_cluster)?;
            if data_chain.last() == boot_chain.last() {
                return Err(-errno::EIO);
            }
            fs.mount_root_cluster = data_cluster;
            fs.scoped_to_data_subdir = true;
        }

        Ok(fs)
    }

    /// Return static mount geometry and boot-safety scoping information.
    #[must_use]
    pub const fn mount_info(&self) -> Fat32MountInfo {
        Fat32MountInfo {
            partition_index: self.part_index,
            partition_lba: self.part_lba,
            total_clusters: self.total_clusters,
            cluster_bytes: self.sectors_per_cluster * SECTOR_SIZE_U32,
            scoped_to_data_subdir: self.scoped_to_data_subdir,
        }
    }

    /// Borrow the underlying block device (primarily for tests/diagnostics).
    #[must_use]
    pub const fn device(&self) -> &D {
        &self.dev
    }

    const fn cluster_bytes(&self) -> usize {
        (self.sectors_per_cluster as usize) * SECTOR_SIZE
    }

    const fn fat_start_lba(&self) -> u32 {
        self.part_lba + self.reserved_sectors
    }

    const fn data_start_lba(&self) -> u32 {
        self.part_lba + self.reserved_sectors + self.num_fats * self.fat_size_sectors
    }

    fn cluster_to_lba(&self, cluster: u32) -> Result<u32, i64> {
        if cluster < 2 || cluster >= self.total_clusters + 2 {
            return Err(-errno::EIO);
        }
        Ok(self.data_start_lba() + (cluster - 2) * self.sectors_per_cluster)
    }

    fn read_fat_entry(&mut self, cluster: u32) -> Result<u32, i64> {
        if cluster < 2 || cluster >= self.total_clusters + 2 {
            return Err(-errno::EIO);
        }
        let fat_offset = cluster * 4;
        let lba = self.fat_start_lba() + fat_offset / SECTOR_SIZE_U32;
        let off = (fat_offset as usize) % SECTOR_SIZE;
        let mut sec = [0u8; SECTOR_SIZE];
        self.dev.read_sector(lba, &mut sec)?;
        let val = u32::from_le_bytes([sec[off], sec[off + 1], sec[off + 2], sec[off + 3]]);
        Ok(val & FAT32_MASK)
    }

    fn write_fat_entry(&mut self, cluster: u32, value: u32) -> Result<(), i64> {
        if cluster < 2 || cluster >= self.total_clusters + 2 {
            return Err(-errno::EIO);
        }
        let fat_offset = cluster * 4;
        let rel_sec = fat_offset / SECTOR_SIZE_U32;
        let off = (fat_offset as usize) % SECTOR_SIZE;
        let mut sec = [0u8; SECTOR_SIZE];
        let lba0 = self.fat_start_lba() + rel_sec;
        self.dev.read_sector(lba0, &mut sec)?;
        let existing = u32::from_le_bytes([sec[off], sec[off + 1], sec[off + 2], sec[off + 3]]);
        let merged = (existing & !FAT32_MASK) | (value & FAT32_MASK);
        sec[off..off + 4].copy_from_slice(&merged.to_le_bytes());
        for fat_idx in 0..self.num_fats {
            let lba = self.fat_start_lba() + fat_idx * self.fat_size_sectors + rel_sec;
            self.dev.write_sector(lba, &sec)?;
        }
        Ok(())
    }

    fn read_cluster(&mut self, cluster: u32, out: &mut [u8]) -> Result<(), i64> {
        let base_lba = self.cluster_to_lba(cluster)?;
        let mut sec = [0u8; SECTOR_SIZE];
        for s in 0..self.sectors_per_cluster {
            self.dev.read_sector(base_lba + s, &mut sec)?;
            let start = (s as usize) * SECTOR_SIZE;
            out[start..start + SECTOR_SIZE].copy_from_slice(&sec);
        }
        Ok(())
    }

    fn write_cluster(&mut self, cluster: u32, data: &[u8]) -> Result<(), i64> {
        let base_lba = self.cluster_to_lba(cluster)?;
        let mut sec = [0u8; SECTOR_SIZE];
        for s in 0..self.sectors_per_cluster {
            let start = (s as usize) * SECTOR_SIZE;
            sec.copy_from_slice(&data[start..start + SECTOR_SIZE]);
            self.dev.write_sector(base_lba + s, &sec)?;
        }
        Ok(())
    }

    fn zero_cluster(&mut self, cluster: u32) -> Result<(), i64> {
        let base_lba = self.cluster_to_lba(cluster)?;
        let zeros = [0u8; SECTOR_SIZE];
        for s in 0..self.sectors_per_cluster {
            self.dev.write_sector(base_lba + s, &zeros)?;
        }
        Ok(())
    }

    fn cluster_chain(&mut self, start_cluster: u32) -> Result<Vec<u32>, i64> {
        if start_cluster < 2 {
            return Ok(Vec::new());
        }
        let mut chain = Vec::new();
        let mut cur = start_cluster;
        // Brent cycle detection adds constant space and detects short cycles promptly.
        let mut checkpoint = cur;
        let mut power = 1u32;
        let mut distance = 0u32;
        for _ in 0..self.total_clusters {
            chain.try_reserve(1).map_err(|_| -errno::ENOMEM)?;
            chain.push(cur);
            let next = self.read_fat_entry(cur)?;
            if next >= FAT32_EOC {
                return Ok(chain);
            }
            if next < 2 {
                return Err(-errno::EIO);
            }
            distance += 1;
            if next == checkpoint {
                return Err(-errno::EIO);
            }
            if distance == power {
                checkpoint = next;
                power = power.saturating_mul(2);
                distance = 0;
            }
            cur = next;
        }
        Err(-errno::EIO)
    }

    fn update_fs_info_delta(&mut self, delta: i32) {
        if self.fs_info_sector == 0 || u32::from(self.fs_info_sector) >= self.reserved_sectors {
            return;
        }
        let lba = self.part_lba + u32::from(self.fs_info_sector);
        let mut sec = [0u8; SECTOR_SIZE];
        if self.dev.read_sector(lba, &mut sec).is_err() {
            return;
        }
        let lead = u32::from_le_bytes([sec[0], sec[1], sec[2], sec[3]]);
        let struc = u32::from_le_bytes([sec[484], sec[485], sec[486], sec[487]]);
        let trail = u32::from_le_bytes([sec[508], sec[509], sec[510], sec[511]]);
        if lead != 0x4161_5252 || struc != 0x6141_7272 || trail != 0xaa55_0000 {
            return;
        }
        let cur = u32::from_le_bytes([sec[488], sec[489], sec[490], sec[491]]);
        if cur != 0xffff_ffff {
            let next = if delta >= 0 {
                cur.saturating_add(delta.cast_unsigned())
                    .min(self.total_clusters)
            } else {
                cur.saturating_sub(delta.unsigned_abs())
            };
            sec[488..492].copy_from_slice(&next.to_le_bytes());
        }
        sec[492..496].copy_from_slice(&self.next_alloc_hint.to_le_bytes());
        let _ = self.dev.write_sector(lba, &sec);
    }

    fn alloc_cluster(&mut self) -> Result<u32, i64> {
        let max_cluster = self.total_clusters + 2;
        let start = self.next_alloc_hint.clamp(2, max_cluster - 1);
        let mut sec = [0u8; SECTOR_SIZE];
        let mut cached_sec: Option<u32> = None;

        for pass in 0..2 {
            let (from, to) = if pass == 0 {
                (start, max_cluster)
            } else {
                (2, start)
            };
            for c in from..to {
                let rel_sec = (c * 4) / SECTOR_SIZE_U32;
                if cached_sec != Some(rel_sec) {
                    self.dev
                        .read_sector(self.fat_start_lba() + rel_sec, &mut sec)?;
                    cached_sec = Some(rel_sec);
                }
                let off = ((c * 4) as usize) % SECTOR_SIZE;
                let val = u32::from_le_bytes([sec[off], sec[off + 1], sec[off + 2], sec[off + 3]])
                    & FAT32_MASK;
                if val == FAT32_FREE {
                    self.write_fat_entry(c, FAT32_EOC_WRITE)?;
                    self.next_alloc_hint = if c + 1 < max_cluster { c + 1 } else { 2 };
                    self.update_fs_info_delta(-1);
                    return Ok(c);
                }
            }
        }
        Err(-errno::ENOSPC)
    }

    fn free_chain(&mut self, start_cluster: u32) -> Result<(), i64> {
        let chain = self.cluster_chain(start_cluster)?;
        self.free_validated_chain(chain)
    }

    fn free_validated_chain(&mut self, chain: Vec<u32>) -> Result<(), i64> {
        let freed = i32::try_from(chain.len()).unwrap_or(0);
        for c in chain {
            self.write_fat_entry(c, FAT32_FREE)?;
            if c < self.next_alloc_hint {
                self.next_alloc_hint = c;
            }
        }
        if freed > 0 {
            self.update_fs_info_delta(freed);
        }
        Ok(())
    }

    fn parse_dir_records(&mut self, dir_cluster: u32) -> Result<Vec<DirRecord>, i64> {
        let chain = self.cluster_chain(dir_cluster)?;
        let cbytes = self.cluster_bytes();
        let mut buf = vec![0u8; cbytes];
        let mut records = Vec::new();
        let mut lfn_parts: Vec<(u8, String, (u32, usize), u8)> = Vec::new();

        'outer: for cluster in chain {
            self.read_cluster(cluster, &mut buf)?;
            for off in (0..cbytes).step_by(32) {
                let ent = &buf[off..off + 32];
                if ent[0] == 0x00 {
                    break 'outer;
                }
                if ent[0] == 0xe5 {
                    lfn_parts.clear();
                    continue;
                }
                let attr = ent[11];
                if attr == ATTR_LFN {
                    let seq = ent[0] & 0x3f;
                    let checksum = ent[13];
                    let piece = decode_lfn_chunk(ent);
                    lfn_parts.push((seq, piece, (cluster, off), checksum));
                    continue;
                }
                if (attr & ATTR_VOLUME_ID) != 0 {
                    lfn_parts.clear();
                    continue;
                }
                let mut short_name = [0u8; 11];
                short_name.copy_from_slice(&ent[0..11]);
                let expected_cksum = short_name_checksum(&short_name);
                let mut slots = Vec::new();
                let name = if !lfn_parts.is_empty()
                    && lfn_parts.iter().all(|(_, _, _, ck)| *ck == expected_cksum)
                {
                    lfn_parts.sort_by_key(|(seq, _, _, _)| *seq);
                    let mut full = String::new();
                    for (_, piece, slot, _) in &lfn_parts {
                        full.push_str(piece);
                        slots.push(*slot);
                    }
                    full
                } else {
                    decode_short_name(&short_name)
                };
                slots.push((cluster, off));
                lfn_parts.clear();

                let hi = u32::from(u16::from_le_bytes([ent[20], ent[21]]));
                let lo = u32::from(u16::from_le_bytes([ent[26], ent[27]]));
                let first_cluster = ((hi << 16) | lo) & FAT32_MASK;
                let size = u32::from_le_bytes([ent[28], ent[29], ent[30], ent[31]]);
                records.push(DirRecord {
                    name,
                    short_name,
                    attr,
                    first_cluster,
                    size,
                    entry_cluster: cluster,
                    entry_offset: off,
                    slots,
                });
            }
        }
        Ok(records)
    }

    fn find_in_dir(&mut self, dir_cluster: u32, target: &str) -> Result<Option<DirRecord>, i64> {
        let records = self.parse_dir_records(dir_cluster)?;
        Ok(records
            .into_iter()
            .find(|r| r.name.eq_ignore_ascii_case(target)))
    }

    fn resolve_dir_with_ancestors(
        &mut self,
        components: &[&str],
    ) -> Result<(u32, BTreeSet<u32>), i64> {
        let mut cur = self.mount_root_cluster;
        let mut ancestors: BTreeSet<u32> = self.cluster_chain(cur)?.into_iter().collect();
        if self.scoped_to_data_subdir {
            ancestors.extend(self.cluster_chain(self.root_cluster)?);
        }
        for &comp in components {
            if comp == ".." {
                return Err(-errno::EINVAL);
            }
            let rec = self.find_in_dir(cur, comp)?.ok_or(-errno::ENOENT)?;
            if (rec.attr & ATTR_DIRECTORY) == 0 {
                return Err(-errno::ENOTDIR);
            }
            if rec.first_cluster < 2 {
                return Err(-errno::EIO);
            }
            let chain = self.cluster_chain(rec.first_cluster)?;
            if chain.iter().any(|c| ancestors.contains(c)) {
                return Err(-errno::EIO);
            }
            ancestors.extend(chain);
            cur = rec.first_cluster;
        }
        Ok((cur, ancestors))
    }

    fn resolve_dir(&mut self, components: &[&str]) -> Result<u32, i64> {
        self.resolve_dir_with_ancestors(components)
            .map(|(dir, _)| dir)
    }

    fn resolve_parent<'a>(&mut self, rel_path: &'a str) -> Result<(u32, &'a str), i64> {
        let comps = split_components(rel_path);
        let (&leaf, parent) = comps.split_last().ok_or(-errno::EINVAL)?;
        if leaf == "." || leaf == ".." || leaf.is_empty() {
            return Err(-errno::EINVAL);
        }
        let parent_cluster = self.resolve_dir(parent)?;
        Ok((parent_cluster, leaf))
    }

    fn resolve_record(&mut self, rel_path: &str) -> Result<Option<(u32, DirRecord)>, i64> {
        let comps = split_components(rel_path);
        if comps.is_empty() {
            return Ok(None);
        }
        let (&leaf, parent) = comps.split_last().ok_or(-errno::EINVAL)?;
        let (parent_cluster, ancestors) = self.resolve_dir_with_ancestors(parent)?;
        let rec = self
            .find_in_dir(parent_cluster, leaf)?
            .ok_or(-errno::ENOENT)?;
        if rec.attr & ATTR_DIRECTORY != 0
            && (rec.first_cluster < 2
                || self
                    .cluster_chain(rec.first_cluster)?
                    .iter()
                    .any(|c| ancestors.contains(c)))
        {
            return Err(-errno::EIO);
        }
        Ok(Some((parent_cluster, rec)))
    }

    fn insert_dir_entry(
        &mut self,
        dir_cluster: u32,
        name: &str,
        attr: u8,
        first_cluster: u32,
        size: u32,
    ) -> Result<(), i64> {
        let existing = self.parse_dir_records(dir_cluster)?;
        if existing.iter().any(|r| r.name.eq_ignore_ascii_case(name)) {
            return Err(-errno::EEXIST);
        }
        let (short_name, need_lfn) = generate_short_name(name, &existing);
        let raw_entries = build_raw_entries(name, &short_name, need_lfn, attr, first_cluster, size);
        let needed = raw_entries.len();

        let mut chain = self.cluster_chain(dir_cluster)?;
        let cbytes = self.cluster_bytes();
        let slots_per_cluster = cbytes / 32;
        let mut flat_slots: Vec<(u32, usize, bool)> = Vec::new();
        let mut buf = vec![0u8; cbytes];

        for &c in &chain {
            self.read_cluster(c, &mut buf)?;
            for s in 0..slots_per_cluster {
                let b0 = buf[s * 32];
                let free = b0 == 0x00 || b0 == 0xe5;
                flat_slots.push((c, s * 32, free));
            }
        }

        // Find `needed` contiguous free slots; grow directory by one cluster if needed.
        let mut start_idx = find_contiguous_free(&flat_slots, needed);
        if start_idx.is_none() {
            let new_c = self.alloc_cluster()?;
            self.zero_cluster(new_c)?;
            let last_c = *chain.last().ok_or(-errno::EIO)?;
            self.write_fat_entry(last_c, new_c)?;
            chain.push(new_c);
            for s in 0..slots_per_cluster {
                flat_slots.push((new_c, s * 32, true));
            }
            start_idx = find_contiguous_free(&flat_slots, needed);
        }
        let start = start_idx.ok_or(-errno::ENOSPC)?;

        // Write entries into the target cluster(s).
        let mut cur_cluster: Option<u32> = None;
        for (i, raw) in raw_entries.iter().enumerate() {
            let (c, off, _) = flat_slots[start + i];
            if cur_cluster != Some(c) {
                if let Some(prev) = cur_cluster {
                    self.write_cluster(prev, &buf)?;
                }
                self.read_cluster(c, &mut buf)?;
                cur_cluster = Some(c);
            }
            buf[off..off + 32].copy_from_slice(raw);
        }
        if let Some(prev) = cur_cluster {
            self.write_cluster(prev, &buf)?;
        }
        Ok(())
    }

    fn update_record_meta(
        &mut self,
        rec: &DirRecord,
        first_cluster: u32,
        size: u32,
    ) -> Result<(), i64> {
        let cbytes = self.cluster_bytes();
        let mut buf = vec![0u8; cbytes];
        self.read_cluster(rec.entry_cluster, &mut buf)?;
        let ent = &mut buf[rec.entry_offset..rec.entry_offset + 32];
        let hi = (first_cluster >> 16) as u16;
        let lo = (first_cluster & 0xffff) as u16;
        ent[20..22].copy_from_slice(&hi.to_le_bytes());
        ent[26..28].copy_from_slice(&lo.to_le_bytes());
        ent[28..32].copy_from_slice(&size.to_le_bytes());
        self.write_cluster(rec.entry_cluster, &buf)
    }

    fn mark_record_deleted(&mut self, rec: &DirRecord) -> Result<(), i64> {
        let cbytes = self.cluster_bytes();
        let mut buf = vec![0u8; cbytes];
        let mut cur_cluster: Option<u32> = None;
        for &(c, off) in &rec.slots {
            if cur_cluster != Some(c) {
                if let Some(prev) = cur_cluster {
                    self.write_cluster(prev, &buf)?;
                }
                self.read_cluster(c, &mut buf)?;
                cur_cluster = Some(c);
            }
            buf[off] = 0xe5;
        }
        if let Some(prev) = cur_cluster {
            self.write_cluster(prev, &buf)?;
        }
        Ok(())
    }

    fn create_dir_in(&mut self, parent_cluster: u32, name: &str) -> Result<u32, i64> {
        let new_cluster = self.alloc_cluster()?;
        let cbytes = self.cluster_bytes();
        let mut buf = vec![0u8; cbytes];

        let mut dot = [0u8; 32];
        dot[0..11].copy_from_slice(b".          ");
        dot[11] = ATTR_DIRECTORY;
        set_entry_cluster(&mut dot, new_cluster);
        buf[0..32].copy_from_slice(&dot);

        let mut dotdot = [0u8; 32];
        dotdot[0..11].copy_from_slice(b"..         ");
        dotdot[11] = ATTR_DIRECTORY;
        let parent_ref = if parent_cluster == self.root_cluster {
            0
        } else {
            parent_cluster
        };
        set_entry_cluster(&mut dotdot, parent_ref);
        buf[32..64].copy_from_slice(&dotdot);

        self.write_cluster(new_cluster, &buf)?;
        if let Err(err) =
            self.insert_dir_entry(parent_cluster, name, ATTR_DIRECTORY, new_cluster, 0)
        {
            let _ = self.free_chain(new_cluster);
            return Err(err);
        }
        Ok(new_cluster)
    }

    /// List directory entries at `rel_path` (relative to the mounted `/data` root).
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-ENOTDIR`, or `-EIO`.
    pub fn list_dir(&mut self, rel_path: &str) -> Result<Vec<FatDirEntry>, i64> {
        let comps = split_components(rel_path);
        let dir_cluster = self.resolve_dir(&comps)?;
        let records = self.parse_dir_records(dir_cluster)?;
        let mut out = Vec::with_capacity(records.len() + 2);
        out.push(FatDirEntry {
            ino: u64::from(dir_cluster),
            name: ".".to_string(),
            kind: d_type::DT_DIR,
            size: 0,
        });
        out.push(FatDirEntry {
            ino: u64::from(self.mount_root_cluster),
            name: "..".to_string(),
            kind: d_type::DT_DIR,
            size: 0,
        });
        for rec in records {
            if rec.name == "." || rec.name == ".." {
                continue;
            }
            let is_dir = (rec.attr & ATTR_DIRECTORY) != 0;
            out.push(FatDirEntry {
                ino: record_ino(&rec),
                name: rec.name,
                kind: if is_dir {
                    d_type::DT_DIR
                } else {
                    d_type::DT_REG
                },
                size: rec.size,
            });
        }
        Ok(out)
    }

    /// Return POSIX `Stat` metadata for `rel_path` inside `/data`.
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-ENOTDIR`, or `-EIO`.
    pub fn stat(&mut self, rel_path: &str) -> Result<Stat, i64> {
        match self.resolve_record(rel_path)? {
            None => Ok(make_stat(
                u64::from(self.mount_root_cluster),
                file_mode::S_IFDIR | 0o755,
                0,
                self.cluster_bytes(),
            )),
            Some((_, rec)) => {
                let is_dir = (rec.attr & ATTR_DIRECTORY) != 0;
                let mode = if is_dir {
                    file_mode::S_IFDIR | 0o755
                } else {
                    file_mode::S_IFREG | 0o644
                };
                Ok(make_stat(
                    record_ino(&rec),
                    mode,
                    u64::from(rec.size),
                    self.cluster_bytes(),
                ))
            }
        }
    }

    /// Create an empty regular file at `rel_path` (no-op if it already exists as a regular file).
    ///
    /// # Errors
    /// Returns `-EISDIR`, `-ENOENT`, `-ENOSPC`, or `-EIO`.
    pub fn create_file(&mut self, rel_path: &str, exclusive: bool) -> Result<(), i64> {
        let (parent_cluster, leaf) = self.resolve_parent(rel_path)?;
        if let Some(existing) = self.find_in_dir(parent_cluster, leaf)? {
            if exclusive {
                return Err(-errno::EEXIST);
            }
            if (existing.attr & ATTR_DIRECTORY) != 0 {
                return Err(-errno::EISDIR);
            }
            return Ok(());
        }
        self.insert_dir_entry(parent_cluster, leaf, ATTR_ARCHIVE, 0, 0)
    }

    /// Capture a stable opened-file handle for regular file `rel_path` (#47).
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-EISDIR`, or `-EIO`.
    pub fn open_handle(&mut self, rel_path: &str) -> Result<FatFileHandle, i64> {
        let (_, rec) = self.resolve_record(rel_path)?.ok_or(-errno::EISDIR)?;
        if (rec.attr & ATTR_DIRECTORY) != 0 {
            return Err(-errno::EISDIR);
        }
        Ok(FatFileHandle {
            first_cluster: rec.first_cluster,
            size: rec.size,
            entry_cluster: rec.entry_cluster,
            entry_offset: rec.entry_offset,
            short_name: rec.short_name,
        })
    }

    /// Resolve the live `(first_cluster, size)` for an opened [`FatFileHandle`].
    ///
    /// Inspects the captured on-disk directory entry slot first so writes and truncations via
    /// sibling descriptors or `truncate(path)` are visible immediately, falling back to the
    /// open-time `(first_cluster, size)` if the entry was deleted, moved, or replaced by a
    /// different file.
    fn resolve_handle_state(&mut self, handle: FatFileHandle) -> Result<(u32, u32), i64> {
        let cbytes = self.cluster_bytes();
        if handle.entry_cluster >= 2
            && handle.entry_cluster < self.total_clusters + 2
            && handle.entry_offset + 32 <= cbytes
        {
            let mut buf = Vec::new();
            buf.try_reserve_exact(cbytes).map_err(|_| -errno::ENOMEM)?;
            buf.resize(cbytes, 0);
            if self.read_cluster(handle.entry_cluster, &mut buf).is_ok() {
                let raw = &buf[handle.entry_offset..handle.entry_offset + 32];
                let alive = raw[0] != 0x00 && raw[0] != 0xe5;
                let regular = (raw[11] & (ATTR_DIRECTORY | ATTR_VOLUME_ID)) == 0;
                if alive && regular && raw[0..11] == handle.short_name {
                    let hi = u32::from(u16::from_le_bytes([raw[20], raw[21]]));
                    let lo = u32::from(u16::from_le_bytes([raw[26], raw[27]]));
                    let live_cluster = ((hi << 16) | lo) & FAT32_MASK;
                    let live_size = u32::from_le_bytes([raw[28], raw[29], raw[30], raw[31]]);
                    let same_file = handle.first_cluster == 0
                        || live_cluster == 0
                        || live_cluster == handle.first_cluster;
                    if same_file {
                        return Ok((live_cluster, live_size));
                    }
                }
            }
        }
        Ok((handle.first_cluster, handle.size))
    }

    /// Return the current byte size of an opened [`FatFileHandle`] (#47).
    ///
    /// # Errors
    /// Returns `-ENOMEM` or `-EIO`.
    pub fn handle_size(&mut self, handle: FatFileHandle) -> Result<u64, i64> {
        let (_, size) = self.resolve_handle_state(handle)?;
        Ok(u64::from(size))
    }

    /// Stream up to `len` bytes from `handle` starting at `offset` into `sink(copied_so_far, chunk)`
    /// using a single bounded FAT cluster-chain walk with zero chain-vector allocation (#47).
    ///
    /// # Errors
    /// Returns `-EIO` on a truncated or cyclic FAT chain, or any error returned by `sink`.
    pub fn read_handle_into(
        &mut self,
        handle: FatFileHandle,
        offset: usize,
        len: usize,
        mut sink: impl FnMut(usize, &[u8]) -> Result<(), i64>,
    ) -> Result<usize, i64> {
        let (first_cluster, size) = self.resolve_handle_state(handle)?;
        let file_len = size as usize;
        if offset >= file_len || len == 0 {
            return Ok(0);
        }
        if first_cluster < 2 {
            return Err(-errno::EIO);
        }
        let to_read = len.min(file_len - offset);
        let cbytes = self.cluster_bytes();
        let first_idx = offset / cbytes;
        let last_idx = (offset + to_read - 1) / cbytes;

        let mut buf = Vec::new();
        buf.try_reserve_exact(cbytes).map_err(|_| -errno::ENOMEM)?;
        buf.resize(cbytes, 0);

        let mut cur = first_cluster;
        // Brent cycle detection in O(1) space bounded to `last_idx` clusters.
        let mut checkpoint = cur;
        let mut power = 1u32;
        let mut distance = 0u32;
        let mut copied = 0usize;

        for c_idx in 0..=last_idx {
            if c_idx >= first_idx {
                self.read_cluster(cur, &mut buf)?;
                let c_off = if c_idx == first_idx {
                    offset % cbytes
                } else {
                    0
                };
                let take = (cbytes - c_off).min(to_read - copied);
                sink(copied, &buf[c_off..c_off + take])?;
                copied += take;
                if copied >= to_read {
                    return Ok(copied);
                }
            }
            if c_idx == last_idx {
                break;
            }
            let next = self.read_fat_entry(cur)?;
            if !(2..FAT32_EOC).contains(&next) {
                return Err(-errno::EIO);
            }
            distance += 1;
            if next == checkpoint || u32::try_from(c_idx).unwrap_or(u32::MAX) >= self.total_clusters
            {
                return Err(-errno::EIO);
            }
            if distance == power {
                checkpoint = next;
                power = power.saturating_mul(2);
                distance = 0;
            }
            cur = next;
        }
        Ok(copied)
    }

    /// Read up to `dst.len()` bytes from an opened [`FatFileHandle`] starting at `offset` (#47).
    ///
    /// # Errors
    /// Returns `-EIO` or `-ENOMEM`.
    pub fn read_handle(
        &mut self,
        handle: FatFileHandle,
        offset: usize,
        dst: &mut [u8],
    ) -> Result<usize, i64> {
        self.read_handle_into(handle, offset, dst.len(), |pos, chunk| {
            dst[pos..pos + chunk.len()].copy_from_slice(chunk);
            Ok(())
        })
    }

    /// Read up to `dst.len()` bytes from regular file `rel_path` starting at `offset`.
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-EISDIR`, or `-EIO`.
    pub fn read_file(
        &mut self,
        rel_path: &str,
        offset: usize,
        dst: &mut [u8],
    ) -> Result<usize, i64> {
        let handle = self.open_handle(rel_path)?;
        self.read_handle(handle, offset, dst)
    }

    /// Write `src` bytes into regular file `rel_path` at `offset`, extending clusters as needed.
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-EISDIR`, `-ENOSPC`, or `-EIO`.
    pub fn write_file(&mut self, rel_path: &str, offset: usize, src: &[u8]) -> Result<usize, i64> {
        let (_, rec) = self.resolve_record(rel_path)?.ok_or(-errno::EISDIR)?;
        if (rec.attr & ATTR_DIRECTORY) != 0 {
            return Err(-errno::EISDIR);
        }
        if src.is_empty() {
            return Ok(0);
        }
        let end = offset.checked_add(src.len()).ok_or(-errno::EFBIG)?;
        let end_u32 = u32::try_from(end).map_err(|_| -errno::EFBIG)?;
        let cbytes = self.cluster_bytes();
        let needed_clusters = end.div_ceil(cbytes);

        let mut chain = self.cluster_chain(rec.first_cluster)?;
        let mut first_cluster = rec.first_cluster;
        while chain.len() < needed_clusters {
            let next_c = self.alloc_cluster()?;
            self.zero_cluster(next_c)?;
            if let Some(&last_c) = chain.last() {
                self.write_fat_entry(last_c, next_c)?;
            } else {
                first_cluster = next_c;
            }
            chain.push(next_c);
        }

        let mut buf = vec![0u8; cbytes];
        let mut written = 0usize;
        while written < src.len() {
            let pos = offset + written;
            let c_idx = pos / cbytes;
            let c_off = pos % cbytes;
            let take = (cbytes - c_off).min(src.len() - written);
            let cluster = *chain.get(c_idx).ok_or(-errno::EIO)?;
            if c_off != 0 || take < cbytes {
                self.read_cluster(cluster, &mut buf)?;
            }
            buf[c_off..c_off + take].copy_from_slice(&src[written..written + take]);
            self.write_cluster(cluster, &buf)?;
            written += take;
        }

        let new_size = rec.size.max(end_u32);
        if first_cluster != rec.first_cluster || new_size != rec.size {
            self.update_record_meta(&rec, first_cluster, new_size)?;
        }
        Ok(written)
    }

    /// Resize regular file `rel_path` to `new_len` bytes, freeing trailing clusters or zero-extending.
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-EISDIR`, `-ENOSPC`, or `-EIO`.
    pub fn truncate_file(&mut self, rel_path: &str, new_len: usize) -> Result<(), i64> {
        let (_, rec) = self.resolve_record(rel_path)?.ok_or(-errno::EISDIR)?;
        if (rec.attr & ATTR_DIRECTORY) != 0 {
            return Err(-errno::EISDIR);
        }
        let new_u32 = u32::try_from(new_len).map_err(|_| -errno::EFBIG)?;
        let cbytes = self.cluster_bytes();
        let needed = new_len.div_ceil(cbytes);
        let mut chain = self.cluster_chain(rec.first_cluster)?;
        let mut first_cluster = rec.first_cluster;

        if needed == 0 {
            if first_cluster >= 2 {
                self.free_chain(first_cluster)?;
                first_cluster = 0;
            }
        } else if chain.len() > needed {
            let last_kept = chain[needed - 1];
            let first_freed = chain[needed];
            self.write_fat_entry(last_kept, FAT32_EOC_WRITE)?;
            self.free_chain(first_freed)?;
            if !new_len.is_multiple_of(cbytes) {
                let mut buf = vec![0u8; cbytes];
                self.read_cluster(last_kept, &mut buf)?;
                buf[new_len % cbytes..].fill(0);
                self.write_cluster(last_kept, &buf)?;
            }
        } else {
            while chain.len() < needed {
                let next_c = self.alloc_cluster()?;
                self.zero_cluster(next_c)?;
                if let Some(&last_c) = chain.last() {
                    self.write_fat_entry(last_c, next_c)?;
                } else {
                    first_cluster = next_c;
                }
                chain.push(next_c);
            }
        }
        self.update_record_meta(&rec, first_cluster, new_u32)
    }

    /// Create a subdirectory at `rel_path`.
    ///
    /// # Errors
    /// Returns `-EEXIST`, `-ENOENT`, `-ENOSPC`, or `-EIO`.
    pub fn mkdir(&mut self, rel_path: &str) -> Result<(), i64> {
        let (parent_cluster, leaf) = self.resolve_parent(rel_path)?;
        let _ = self.create_dir_in(parent_cluster, leaf)?;
        Ok(())
    }

    /// Unlink a regular file (`rmdir == false`) or remove an empty directory (`rmdir == true`).
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-EISDIR`, `-ENOTDIR`, `-ENOTEMPTY`, or `-EIO`.
    pub fn unlink(&mut self, rel_path: &str, rmdir: bool) -> Result<(), i64> {
        let (_, rec) = self.resolve_record(rel_path)?.ok_or(-errno::EBUSY)?;
        let is_dir = (rec.attr & ATTR_DIRECTORY) != 0;
        if rmdir && !is_dir {
            return Err(-errno::ENOTDIR);
        }
        if !rmdir && is_dir {
            return Err(-errno::EISDIR);
        }
        if is_dir {
            let children = self.parse_dir_records(rec.first_cluster)?;
            if children.iter().any(|c| c.name != "." && c.name != "..") {
                return Err(-errno::ENOTEMPTY);
            }
        }
        let chain = self.cluster_chain(rec.first_cluster)?;
        self.mark_record_deleted(&rec)?;
        self.free_validated_chain(chain)?;
        Ok(())
    }

    /// Rename or move an entry within `/data` (overwriting an existing target file if present).
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-EINVAL`, `-EISDIR`, `-ENOTDIR`, `-ENOSPC`, or `-EIO`.
    pub fn rename(&mut self, old_path: &str, new_path: &str) -> Result<(), i64> {
        if old_path.eq_ignore_ascii_case(new_path) {
            return Ok(());
        }
        let (_, old_rec) = self.resolve_record(old_path)?.ok_or(-errno::EBUSY)?;
        let dst_comps = split_components(new_path);
        let (&dst_leaf, dst_parent_comps) = dst_comps.split_last().ok_or(-errno::EINVAL)?;
        if dst_leaf == "." || dst_leaf == ".." || dst_leaf.is_empty() {
            return Err(-errno::EINVAL);
        }
        let (dst_parent, dst_ancestors) = self.resolve_dir_with_ancestors(dst_parent_comps)?;
        let moving_dir = (old_rec.attr & ATTR_DIRECTORY) != 0;
        if moving_dir
            && old_rec.first_cluster >= 2
            && dst_ancestors.contains(&old_rec.first_cluster)
        {
            return Err(-errno::EINVAL);
        }
        let mut old_dst_chain = None;
        if let Some(existing) = self.find_in_dir(dst_parent, dst_leaf)? {
            if (existing.attr & ATTR_DIRECTORY) != 0 {
                return Err(-errno::EISDIR);
            }
            if moving_dir {
                return Err(-errno::ENOTDIR);
            }
            old_dst_chain = Some(self.cluster_chain(existing.first_cluster)?);
            self.mark_record_deleted(&existing)?;
        }
        self.insert_dir_entry(
            dst_parent,
            dst_leaf,
            old_rec.attr,
            old_rec.first_cluster,
            old_rec.size,
        )?;
        if let Err(err) = self.mark_record_deleted(&old_rec) {
            if let Ok(Some(inserted)) = self.find_in_dir(dst_parent, dst_leaf) {
                let _ = self.mark_record_deleted(&inserted);
            }
            return Err(err);
        }
        if let Some(chain) = old_dst_chain {
            self.free_validated_chain(chain)?;
        }
        if moving_dir && old_rec.first_cluster >= 2 {
            // Update `..` pointer inside moved directory.
            let cbytes = self.cluster_bytes();
            let mut buf = vec![0u8; cbytes];
            self.read_cluster(old_rec.first_cluster, &mut buf)?;
            if &buf[32..43] == b"..         " {
                let parent_ref = if dst_parent == self.root_cluster {
                    0
                } else {
                    dst_parent
                };
                set_entry_cluster(&mut buf[32..64], parent_ref);
                self.write_cluster(old_rec.first_cluster, &buf)?;
            }
        }
        Ok(())
    }

    /// Compute filesystem capacity and free clusters for `statfs("/data")`.
    #[must_use]
    pub fn statfs(&mut self) -> StatFs {
        let mut free_clusters = 0u64;
        let mut sec = [0u8; SECTOR_SIZE];
        let max_cluster = self.total_clusters + 2;
        let mut c = 2u32;
        let mut s = 0u32;
        while c < max_cluster && s < self.fat_size_sectors {
            if self
                .dev
                .read_sector(self.fat_start_lba() + s, &mut sec)
                .is_err()
            {
                break;
            }
            for i in 0..(SECTOR_SIZE / 4) {
                let cluster = s * (SECTOR_SIZE_U32 / 4) + u32::try_from(i).unwrap_or(0);
                if cluster < 2 {
                    continue;
                }
                if cluster >= max_cluster {
                    break;
                }
                let off = i * 4;
                let val = u32::from_le_bytes([sec[off], sec[off + 1], sec[off + 2], sec[off + 3]])
                    & FAT32_MASK;
                if val == FAT32_FREE {
                    free_clusters += 1;
                }
            }
            s += 1;
            c = s * (SECTOR_SIZE_U32 / 4);
        }
        let bsize = u64::from(self.sectors_per_cluster) * (SECTOR_SIZE as u64);
        StatFs {
            f_type: MSDOS_SUPER_MAGIC,
            f_bsize: bsize,
            f_blocks: u64::from(self.total_clusters),
            f_bfree: free_clusters,
            f_bavail: free_clusters,
            f_files: u64::from(self.total_clusters),
            f_ffree: free_clusters,
            f_fsid: [0, 0],
            f_namelen: 255,
            f_frsize: bsize,
            f_flags: 0,
            f_spare: [0; 4],
        }
    }
}

fn split_components(path: &str) -> Vec<&str> {
    path.split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect()
}

fn record_ino(rec: &DirRecord) -> u64 {
    if rec.first_cluster >= 2 {
        u64::from(rec.first_cluster)
    } else {
        (u64::from(rec.entry_cluster) << 20) | (rec.entry_offset as u64) | (1 << 62)
    }
}

fn make_stat(ino: u64, mode: u32, size: u64, blksize: usize) -> Stat {
    Stat {
        st_dev: 9,
        st_ino: ino,
        st_mode: mode,
        st_nlink: 1,
        st_uid: 0,
        st_gid: 0,
        st_rdev: 0,
        pad0: 0,
        st_size: size.cast_signed(),
        st_blksize: i32::try_from(blksize).unwrap_or(4096),
        pad1: 0,
        st_blocks: size.div_ceil(512).cast_signed(),
        st_atime: 0,
        st_atime_nsec: 0,
        st_mtime: 0,
        st_mtime_nsec: 0,
        st_ctime: 0,
        st_ctime_nsec: 0,
        unused: [0; 2],
    }
}

fn set_entry_cluster(ent: &mut [u8], cluster: u32) {
    let hi = (cluster >> 16) as u16;
    let lo = (cluster & 0xffff) as u16;
    ent[20..22].copy_from_slice(&hi.to_le_bytes());
    ent[26..28].copy_from_slice(&lo.to_le_bytes());
}

fn short_name_checksum(short: &[u8; 11]) -> u8 {
    let mut sum = 0u8;
    for &b in short {
        sum = sum.rotate_right(1).wrapping_add(b);
    }
    sum
}

fn decode_short_name(short: &[u8; 11]) -> String {
    let base = core::str::from_utf8(&short[0..8]).unwrap_or("").trim_end();
    let ext = core::str::from_utf8(&short[8..11]).unwrap_or("").trim_end();
    let mut out = String::new();
    for ch in base.chars() {
        out.push(ch.to_ascii_lowercase());
    }
    if !ext.is_empty() {
        out.push('.');
        for ch in ext.chars() {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

fn decode_lfn_chunk(ent: &[u8]) -> String {
    const OFFSETS: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
    let mut out = String::new();
    for &o in &OFFSETS {
        let code = u16::from_le_bytes([ent[o], ent[o + 1]]);
        if code == 0x0000 || code == 0xffff {
            break;
        }
        if let Some(ch) = char::from_u32(u32::from(code)) {
            out.push(ch);
        } else {
            out.push('?');
        }
    }
    out
}

fn is_valid_short_char(b: u8) -> bool {
    b.is_ascii_uppercase()
        || b.is_ascii_digit()
        || matches!(
            b,
            b'$' | b'%' | b'\'' | b'-' | b'_' | b'@' | b'~' | b'`' | b'!' | b'(' | b')'
        )
}

fn try_exact_short_name(name: &str) -> Option<[u8; 11]> {
    if name.is_empty() || name.starts_with('.') || name.ends_with('.') {
        return None;
    }
    let (base, ext) = match name.split_once('.') {
        Some((b, e)) => {
            if e.contains('.') {
                return None;
            }
            (b, e)
        }
        None => (name, ""),
    };
    if base.is_empty() || base.len() > 8 || ext.len() > 3 {
        return None;
    }
    let mut out = [b' '; 11];
    for (i, b) in base.bytes().enumerate() {
        if !is_valid_short_char(b) {
            return None;
        }
        out[i] = b;
    }
    for (i, b) in ext.bytes().enumerate() {
        if !is_valid_short_char(b) {
            return None;
        }
        out[8 + i] = b;
    }
    Some(out)
}

fn generate_short_name(name: &str, existing: &[DirRecord]) -> ([u8; 11], bool) {
    if let Some(exact) = try_exact_short_name(name)
        && !existing.iter().any(|r| r.short_name == exact)
    {
        return (exact, false);
    }

    let (raw_base, raw_ext) = match name.rsplit_once('.') {
        Some((b, e)) if !b.is_empty() => (b, e),
        _ => (name, ""),
    };
    let clean_base: Vec<u8> = raw_base
        .bytes()
        .filter_map(|b| {
            let up = b.to_ascii_uppercase();
            if up == b' ' || up == b'.' {
                None
            } else if is_valid_short_char(up) {
                Some(up)
            } else {
                Some(b'_')
            }
        })
        .collect();
    let clean_ext: Vec<u8> = raw_ext
        .bytes()
        .filter_map(|b| {
            let up = b.to_ascii_uppercase();
            if is_valid_short_char(up) {
                Some(up)
            } else {
                None
            }
        })
        .take(3)
        .collect();

    for n in 1u32..=999_999 {
        let mut suffix_buf = [0u8; 8];
        let suffix = format_tilde_suffix(n, &mut suffix_buf);
        let prefix_len = 8usize.saturating_sub(suffix.len()).min(clean_base.len());
        let mut candidate = [b' '; 11];
        candidate[..prefix_len].copy_from_slice(&clean_base[..prefix_len]);
        candidate[prefix_len..prefix_len + suffix.len()].copy_from_slice(suffix);
        candidate[8..8 + clean_ext.len()].copy_from_slice(&clean_ext);
        if !existing.iter().any(|r| r.short_name == candidate) {
            return (candidate, true);
        }
    }
    (*b"HATOS~01DAT", true)
}

fn format_tilde_suffix(mut n: u32, buf: &mut [u8; 8]) -> &[u8] {
    let mut digits = [0u8; 7];
    let mut len = 0usize;
    while n > 0 && len < digits.len() {
        let d = (n % 10) as u8;
        digits[len] = b'0' + d;
        len += 1;
        n /= 10;
    }
    buf[0] = b'~';
    for i in 0..len {
        buf[1 + i] = digits[len - 1 - i];
    }
    &buf[..=len]
}

fn build_raw_entries(
    name: &str,
    short_name: &[u8; 11],
    need_lfn: bool,
    attr: u8,
    first_cluster: u32,
    size: u32,
) -> Vec<[u8; 32]> {
    const OFFSETS: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
    let mut out = Vec::new();
    if need_lfn {
        let utf16: Vec<u16> = name.encode_utf16().collect();
        let chunks = utf16.len().div_ceil(13).max(1);
        let cksum = short_name_checksum(short_name);
        for idx in (0..chunks).rev() {
            let mut lfn = [0xffu8; 32];
            #[expect(
                clippy::cast_possible_truncation,
                reason = "VFAT LFN permits at most 20 chunks"
            )]
            let seq = (idx + 1) as u8;
            lfn[0] = if idx + 1 == chunks { seq | 0x40 } else { seq };
            lfn[11] = ATTR_LFN;
            lfn[12] = 0;
            lfn[13] = cksum;
            lfn[26] = 0;
            lfn[27] = 0;
            let base = idx * 13;
            for (j, &off) in OFFSETS.iter().enumerate() {
                let code = match (base + j).cmp(&utf16.len()) {
                    core::cmp::Ordering::Less => utf16[base + j],
                    core::cmp::Ordering::Equal => 0x0000,
                    core::cmp::Ordering::Greater => 0xffff,
                };
                lfn[off..off + 2].copy_from_slice(&code.to_le_bytes());
            }
            out.push(lfn);
        }
    }

    let mut short_ent = [0u8; 32];
    short_ent[0..11].copy_from_slice(short_name);
    short_ent[11] = attr;
    set_entry_cluster(&mut short_ent, first_cluster);
    short_ent[28..32].copy_from_slice(&size.to_le_bytes());
    out.push(short_ent);
    out
}

fn find_contiguous_free(slots: &[(u32, usize, bool)], needed: usize) -> Option<usize> {
    let mut run = 0usize;
    for (i, &(_, _, free)) in slots.iter().enumerate() {
        if free {
            run += 1;
            if run == needed {
                return Some(i + 1 - needed);
            }
        } else {
            run = 0;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RamDisk {
        sectors: Vec<[u8; SECTOR_SIZE]>,
    }

    impl RamDisk {
        fn formatted_mbr_fat32(num_partitions: usize) -> Self {
            let total_sectors = 8192usize;
            let mut sectors = vec![[0u8; SECTOR_SIZE]; total_sectors];
            // MBR signature
            sectors[0][510] = 0x55;
            sectors[0][511] = 0xaa;

            let format_part =
                |sectors: &mut [[u8; SECTOR_SIZE]], part_idx: usize, start_lba: u32, count: u32| {
                    let base = 446 + part_idx * 16;
                    sectors[0][base + 4] = 0x0c; // FAT32 LBA
                    sectors[0][base + 8..base + 12].copy_from_slice(&start_lba.to_le_bytes());
                    sectors[0][base + 12..base + 16].copy_from_slice(&count.to_le_bytes());

                    let bpb = &mut sectors[start_lba as usize];
                    bpb[11..13].copy_from_slice(&512u16.to_le_bytes());
                    bpb[13] = 2; // 2 sectors/cluster = 1024 B clusters
                    bpb[14..16].copy_from_slice(&32u16.to_le_bytes()); // reserved
                    bpb[16] = 2; // 2 FATs
                    bpb[32..36].copy_from_slice(&count.to_le_bytes());
                    let fat_sectors = 16u32;
                    bpb[36..40].copy_from_slice(&fat_sectors.to_le_bytes());
                    bpb[44..48].copy_from_slice(&2u32.to_le_bytes()); // root cluster 2
                    bpb[510] = 0x55;
                    bpb[511] = 0xaa;

                    for fat_i in 0..2u32 {
                        let fat_lba = (start_lba + 32 + fat_i * fat_sectors) as usize;
                        sectors[fat_lba][0..4].copy_from_slice(&0x0fff_fff8u32.to_le_bytes());
                        sectors[fat_lba][4..8].copy_from_slice(&0x0fff_ffffu32.to_le_bytes());
                        sectors[fat_lba][8..12].copy_from_slice(&0x0fff_ffffu32.to_le_bytes());
                    }
                };

            if num_partitions >= 1 {
                format_part(&mut sectors, 0, 64, 2048);
            }
            if num_partitions >= 2 {
                format_part(&mut sectors, 1, 2112, 4096);
            }
            Self { sectors }
        }
    }

    impl BlockDevice for RamDisk {
        fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
            let s = self.sectors.get(lba as usize).ok_or(-errno::EIO)?;
            buf.copy_from_slice(s);
            Ok(())
        }

        fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
            let s = self.sectors.get_mut(lba as usize).ok_or(-errno::EIO)?;
            s.copy_from_slice(buf);
            Ok(())
        }

        fn sector_count(&self) -> u64 {
            self.sectors.len() as u64
        }
    }

    #[test]
    fn single_partition_scopes_inside_data_subdir_protecting_boot_root() {
        let mut disk = RamDisk::formatted_mbr_fat32(1);
        // Place a simulated boot file in partition 1 root before mounting.
        let mut fs_raw = Fat32Fs::mount(disk).expect("mount");
        assert_eq!(fs_raw.mount_info().partition_index, 1);
        assert!(fs_raw.mount_info().scoped_to_data_subdir);

        fs_raw
            .create_file("/hello-long-filename.txt", true)
            .expect("create");
        let payload = b"HATOS persistent data across reboot!";
        assert_eq!(
            fs_raw
                .write_file("/hello-long-filename.txt", 0, payload)
                .expect("write"),
            payload.len()
        );

        // Remount from the persisted sectors and confirm both content and LFN survive.
        disk = fs_raw.dev;
        let mut remounted = Fat32Fs::mount(disk).expect("remount");
        let entries = remounted.list_dir("/").expect("list");
        assert!(entries.iter().any(|e| e.name == "hello-long-filename.txt"));
        let mut out = vec![0u8; 64];
        let n = remounted
            .read_file("/hello-long-filename.txt", 0, &mut out)
            .expect("read");
        assert_eq!(&out[..n], payload);
    }

    #[test]
    fn two_partitions_mounts_second_partition_and_handles_multicluster_crud() {
        let disk = RamDisk::formatted_mbr_fat32(2);
        let mut fs = Fat32Fs::mount(disk).expect("mount");
        assert_eq!(fs.mount_info().partition_index, 2);
        assert!(!fs.mount_info().scoped_to_data_subdir);

        fs.mkdir("/notes").expect("mkdir");
        fs.create_file("/notes/crab_rave_1080p_test.bin", false)
            .expect("create");

        // Write 5 KiB across 5 clusters (1024 B/cluster).
        let big: Vec<u8> = (0..5120u32)
            .map(|i| (i.wrapping_mul(31) & 0xff) as u8)
            .collect();
        assert_eq!(
            fs.write_file("/notes/crab_rave_1080p_test.bin", 0, &big)
                .expect("write big"),
            big.len()
        );
        let st = fs.stat("/notes/crab_rave_1080p_test.bin").expect("stat");
        assert_eq!(st.st_size, 5120);

        let mut got = vec![0u8; 5120];
        let n = fs
            .read_file("/notes/crab_rave_1080p_test.bin", 0, &mut got)
            .expect("read big");
        assert_eq!(n, 5120);
        assert_eq!(got, big);

        // Rename, truncate, unlink, and verify free clusters return.
        fs.rename("/notes/crab_rave_1080p_test.bin", "/notes/renamed.bin")
            .expect("rename");
        fs.truncate_file("/notes/renamed.bin", 123)
            .expect("truncate");
        assert_eq!(fs.stat("/notes/renamed.bin").expect("stat2").st_size, 123);

        let before_free = fs.statfs().f_bfree;
        fs.unlink("/notes/renamed.bin", false).expect("unlink");
        assert!(fs.statfs().f_bfree > before_free);
        fs.unlink("/notes", true).expect("rmdir");
        assert_eq!(fs.stat("/notes").unwrap_err(), -errno::ENOENT);
    }
    #[test]
    fn long_sparse_chain_supports_file_operations() {
        use alloc::collections::BTreeMap;
        const LAST: u32 = 1_048_580;
        const FAT_SECTORS: u32 = (LAST + 128) / 128;
        struct Sparse {
            changed: BTreeMap<u32, [u8; SECTOR_SIZE]>,
            cached_lba: u32,
            cached: [u8; SECTOR_SIZE],
        }
        impl BlockDevice for Sparse {
            fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
                if lba != self.cached_lba {
                    self.cached = [0; SECTOR_SIZE];
                    if let Some(data) = self.changed.get(&lba) {
                        self.cached = *data;
                    } else if lba < FAT_SECTORS {
                        for (i, entry) in self.cached.as_chunks_mut::<4>().0.iter_mut().enumerate()
                        {
                            let c = lba * 128 + u32::try_from(i).unwrap();
                            let value = if c == 2 || c == LAST {
                                FAT32_EOC_WRITE
                            } else if (3..LAST).contains(&c) {
                                c + 1
                            } else {
                                0
                            };
                            entry.copy_from_slice(&value.to_le_bytes());
                        }
                    }
                    self.cached_lba = lba;
                }
                *buf = self.cached;
                Ok(())
            }
            fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
                self.cached_lba = lba;
                self.cached = *buf;
                self.changed.insert(lba, *buf);
                Ok(())
            }
            fn sector_count(&self) -> u64 {
                u64::from(FAT_SECTORS + LAST + 1)
            }
        }
        let mut fs = Fat32Fs {
            dev: Sparse {
                changed: BTreeMap::new(),
                cached_lba: u32::MAX,
                cached: [0; SECTOR_SIZE],
            },
            part_index: 1,
            part_lba: 0,
            sectors_per_cluster: 1,
            reserved_sectors: 0,
            num_fats: 1,
            fat_size_sectors: FAT_SECTORS,
            root_cluster: 2,
            fs_info_sector: 0,
            mount_root_cluster: 2,
            scoped_to_data_subdir: false,
            total_clusters: LAST,
            next_alloc_hint: 3,
        };
        let length = (LAST - 2) as usize * SECTOR_SIZE;
        fs.insert_dir_entry(
            2,
            "long.bin",
            ATTR_ARCHIVE,
            3,
            u32::try_from(length).unwrap(),
        )
        .unwrap();
        assert_eq!(fs.read_file("/long.bin", length - 1, &mut [0]).unwrap(), 1);
        fs.truncate_file("/long.bin", length - SECTOR_SIZE).unwrap();
        assert_eq!(
            usize::try_from(fs.stat("/long.bin").unwrap().st_size).unwrap(),
            length - SECTOR_SIZE
        );
        fs.unlink("/long.bin", false).unwrap();
        assert_eq!(fs.stat("/long.bin").unwrap_err(), -errno::ENOENT);
    }

    #[test]
    fn short_cycle_on_large_volume_is_detected_without_scanning_volume() {
        struct Counted {
            disk: RamDisk,
            reads: usize,
        }
        impl BlockDevice for Counted {
            fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
                self.reads += 1;
                self.disk.read_sector(lba, buf)
            }
            fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
                self.disk.write_sector(lba, buf)
            }
            fn sector_count(&self) -> u64 {
                self.disk.sector_count()
            }
        }
        let disk = Counted {
            disk: RamDisk::formatted_mbr_fat32(2),
            reads: 0,
        };
        let mut fs = Fat32Fs::mount(disk).unwrap();
        fs.write_fat_entry(2, 3).unwrap();
        fs.write_fat_entry(3, 2).unwrap();
        fs.total_clusters = 10_000_000;
        fs.dev.reads = 0;
        assert_eq!(fs.cluster_chain(2).unwrap_err(), -errno::EIO);
        assert!(fs.dev.reads <= 4);
    }

    #[test]
    fn rejects_invalid_geometry_and_fat_chains() {
        let mut disk = RamDisk::formatted_mbr_fat32(2);
        disk.sectors[0][474..478].copy_from_slice(&9000u32.to_le_bytes());
        assert!(Fat32Fs::mount(disk).is_err());
        let mut disk = RamDisk::formatted_mbr_fat32(2);
        disk.sectors[2112][32..36].copy_from_slice(&4097u32.to_le_bytes());
        assert!(Fat32Fs::mount(disk).is_err());
        let mut disk = RamDisk::formatted_mbr_fat32(2);
        disk.sectors[2112][36..40].copy_from_slice(&1u32.to_le_bytes());
        assert!(Fat32Fs::mount(disk).is_err());
        let mut fs = Fat32Fs::mount(RamDisk::formatted_mbr_fat32(2)).unwrap();
        fs.write_fat_entry(2, 3).unwrap();
        fs.write_fat_entry(3, 2).unwrap();
        assert_eq!(fs.cluster_chain(2).unwrap_err(), -errno::EIO);
        fs.write_fat_entry(3, 0).unwrap();
        assert_eq!(fs.cluster_chain(2).unwrap_err(), -errno::EIO);
        for marker in [0x0fff_fff0, 0x0fff_fff7] {
            fs.write_fat_entry(3, marker).unwrap();
            assert_eq!(fs.cluster_chain(2).unwrap_err(), -errno::EIO);
        }
    }

    #[test]
    fn malformed_directory_cannot_escape_data_root() {
        for bad in [0, 1] {
            let mut fs = Fat32Fs::mount(RamDisk::formatted_mbr_fat32(1)).unwrap();
            let root = fs.mount_root_cluster;
            fs.insert_dir_entry(root, "alias", ATTR_DIRECTORY, bad, 0)
                .unwrap();
            assert_eq!(
                fs.read_file("/alias/boot", 0, &mut [0; 4]).unwrap_err(),
                -errno::EIO
            );
            assert_eq!(
                fs.write_file("/alias/boot", 0, b"x").unwrap_err(),
                -errno::EIO
            );
            assert_eq!(fs.rename("/alias/boot", "/x").unwrap_err(), -errno::EIO);
            assert_eq!(fs.unlink("/alias/boot", false).unwrap_err(), -errno::EIO);
            assert_eq!(fs.stat("/alias/boot").unwrap_err(), -errno::EIO);
            assert_eq!(fs.stat("/../boot").unwrap_err(), -errno::EINVAL);
        }
    }
    #[test]
    fn rejects_crosslinked_data_and_nested_directories() {
        for bad in [0, 1, 2, 9999] {
            let mut fs = Fat32Fs::mount(RamDisk::formatted_mbr_fat32(1)).unwrap();
            let rec = fs.find_in_dir(fs.root_cluster, "DATA").unwrap().unwrap();
            let (cluster, off) = *rec.slots.last().unwrap();
            let mut buf = vec![0; fs.cluster_bytes()];
            fs.read_cluster(cluster, &mut buf).unwrap();
            set_entry_cluster(&mut buf[off..off + 32], bad);
            fs.write_cluster(cluster, &buf).unwrap();
            assert!(Fat32Fs::mount(fs.dev).is_err());
        }
        let mut fs = Fat32Fs::mount(RamDisk::formatted_mbr_fat32(1)).unwrap();
        fs.mkdir("/child").unwrap();
        let child = fs.resolve_dir(&["child"]).unwrap();
        fs.insert_dir_entry(child, "alias", ATTR_DIRECTORY, fs.root_cluster, 0)
            .unwrap();
        assert_eq!(fs.stat("/child/alias").unwrap_err(), -errno::EIO);
        let extra = fs.alloc_cluster().unwrap();
        fs.write_fat_entry(extra, fs.root_cluster).unwrap();
        fs.insert_dir_entry(child, "chain", ATTR_DIRECTORY, extra, 0)
            .unwrap();
        assert_eq!(fs.stat("/child/chain/file").unwrap_err(), -errno::EIO);
    }

    #[test]
    fn invalid_chains_leave_unlink_and_rename_records_intact() {
        let mut fs = Fat32Fs::mount(RamDisk::formatted_mbr_fat32(2)).unwrap();
        for path in ["/src", "/dst"] {
            fs.create_file(path, false).unwrap();
            fs.write_file(path, 0, b"x").unwrap();
        }
        let rec = fs.resolve_record("/dst").unwrap().unwrap().1;
        fs.write_fat_entry(rec.first_cluster, rec.first_cluster)
            .unwrap();
        assert_eq!(fs.unlink("/dst", false), Err(-errno::EIO));
        assert_eq!(fs.rename("/src", "/dst"), Err(-errno::EIO));
        assert!(fs.stat("/src").is_ok());
        assert!(fs.stat("/dst").is_ok());
    }

    #[test]
    fn rename_rejects_cycles_and_type_mismatches_without_losing_data() {
        let mut fs = Fat32Fs::mount(RamDisk::formatted_mbr_fat32(2)).unwrap();
        fs.mkdir("/parent").unwrap();
        fs.mkdir("/parent/child").unwrap();
        fs.create_file("/file", false).unwrap();
        fs.write_file("/file", 0, b"keep").unwrap();

        assert_eq!(
            fs.rename("/parent", "/parent/child/moved"),
            Err(-errno::EINVAL)
        );
        assert!(fs.stat("/parent/child").is_ok());

        assert_eq!(fs.rename("/parent", "/file"), Err(-errno::ENOTDIR));
        let mut buf = [0u8; 4];
        assert_eq!(fs.read_file("/file", 0, &mut buf), Ok(4));
        assert_eq!(&buf, b"keep");
    }

    #[test]
    fn open_handle_reads_original_file_after_rename_with_bounded_traversal() {
        let mut fs = Fat32Fs::mount(RamDisk::formatted_mbr_fat32(2)).unwrap();
        fs.create_file("/target", false).unwrap();
        let payload: Vec<u8> = (0..10_000usize)
            .map(|i| u8::try_from((i * 31 + 7) & 0xff).unwrap_or(0))
            .collect();
        fs.write_file("/target", 0, &payload).unwrap();
        let handle = fs.open_handle("/target").unwrap();

        // Rename /target away and replace /target with different data.
        fs.rename("/target", "/moved").unwrap();
        fs.create_file("/target", false).unwrap();
        fs.write_file("/target", 0, b"replacement").unwrap();

        // Reading via the captured handle still yields the original file bytes.
        let mut out = vec![0u8; 4096];
        assert_eq!(fs.read_handle(handle, 4096, &mut out), Ok(4096));
        assert_eq!(&out, &payload[4096..8192]);
        let mut tail = vec![0u8; 4096];
        assert_eq!(fs.read_handle(handle, 8192, &mut tail), Ok(10_000 - 8192));
        assert_eq!(&tail[..10_000 - 8192], &payload[8192..]);

        // Sibling descriptor opened on an empty file observes later writes and truncations.
        fs.create_file("/shared", false).unwrap();
        let handle_a = fs.open_handle("/shared").unwrap();
        assert_eq!(fs.handle_size(handle_a), Ok(0));
        fs.write_file("/shared", 0, b"written-by-b").unwrap();
        assert_eq!(fs.handle_size(handle_a), Ok(12));
        let mut seen = [0u8; 12];
        assert_eq!(fs.read_handle(handle_a, 0, &mut seen), Ok(12));
        assert_eq!(&seen, b"written-by-b");
        fs.truncate_file("/shared", 7).unwrap();
        assert_eq!(fs.handle_size(handle_a), Ok(7));
        fs.truncate_file("/shared", 0).unwrap();
        assert_eq!(fs.handle_size(handle_a), Ok(0));
    }
}
