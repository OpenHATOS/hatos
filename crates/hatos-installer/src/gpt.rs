//! GUID partition table and protective MBR construction.
//!
//! The installer builds the complete on-disk structures in memory first, so
//! the disk is only touched once the protective MBR, the primary GPT, the
//! partition entry array and the backup GPT are all known to be consistent.

use crate::layout::Layout;
use crc32fast::hash as crc32;
// Reserve the gap after the primary entries for the redundant boot environment.
const FIRST_USABLE_LBA: u64 = 2048;
pub type Guid = [u8; 16];

/// Type GUID of an EFI system partition (C12A7328-F81F-11D2-BA4B-00A0C93EC93B).
pub const ESP_TYPE_GUID: [u8; 16] = [
    0x28, 0x73, 0x2a, 0xc1, 0xf8, 0x11, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9, 0x3b,
];
/// Type GUID of a Linux filesystem partition (0FC63DAF-8483-4772-8E79-3D69D8477DE4).
pub const DATA_TYPE_GUID: [u8; 16] = [
    0xaf, 0x3d, 0xf6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d, 0xe4,
];
/// MBR partition type for a protective GPT entry.
pub const PROTECTIVE_MBR_TYPE: u8 = 0xEE;
/// Bytes occupied by one GPT header (the rest of its sector is zero).
pub const GPT_HEADER_SIZE: usize = 92;
/// GPT revision 1.0.
const GPT_REVISION: u32 = 0x0001_0000;

fn put_u32(buf: &mut [u8], offset: usize, value: u32) {
    buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(buf: &mut [u8], offset: usize, value: u64) {
    buf[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

/// Build the protective MBR for a disk of `disk_sectors` sectors.
///
/// It advertises one type `0xEE` partition starting at LBA 1 and covering the
/// whole disk (clamped to 32 bits, as the MBR field requires).
#[must_use]
pub fn protective_mbr(disk_sectors: u64) -> [u8; 512] {
    let mut mbr = [0_u8; 512];
    let entry = 446;
    mbr[entry] = 0x00;
    mbr[entry + 1] = 0x00;
    mbr[entry + 2] = 0x02;
    mbr[entry + 3] = 0x00;
    mbr[entry + 4] = PROTECTIVE_MBR_TYPE;
    // CHS end 0xFFFFFF: out of range, so only the LBA fields are meaningful.
    mbr[entry + 5] = 0xff;
    mbr[entry + 6] = 0xff;
    mbr[entry + 7] = 0xff;
    let size = u32::try_from(disk_sectors.saturating_sub(1)).unwrap_or(u32::MAX);
    put_u32(&mut mbr, entry + 8, 1);
    put_u32(&mut mbr, entry + 12, size);
    mbr[510] = 0x55;
    mbr[511] = 0xaa;
    mbr
}

/// Build one 128-byte GPT partition entry.
///
/// `name` is encoded as UTF-16LE and truncated to the 36 code units the entry
/// has room for.
#[must_use]
pub fn partition_entry(
    type_guid: &[u8; 16],
    unique_guid: &[u8; 16],
    start_lba: u64,
    sectors: u64,
    name: &str,
) -> [u8; 128] {
    let mut entry = [0_u8; 128];
    entry[0..16].copy_from_slice(type_guid);
    entry[16..32].copy_from_slice(unique_guid);
    put_u64(&mut entry, 32, start_lba);
    put_u64(&mut entry, 40, start_lba + sectors - 1);
    // HATOS uses GPT type-specific attribute 48 for the active system slot.
    if name == "hatos-system-a" {
        put_u64(&mut entry, 48, 1 << 48);
    }
    for (slot, unit) in entry[56..]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(name.encode_utf16())
    {
        slot.copy_from_slice(&unit.to_le_bytes());
    }
    entry
}

/// Build the complete primary entry array: 128 entries, 16 KiB.
#[must_use]
fn partition_entries(layout: &Layout, guids: &[Guid; 4], updates: bool) -> Vec<u8> {
    let mut entries = vec![0; 128 * 128];
    for (i, (part, guid)) in layout.partitions.iter().zip(guids).enumerate() {
        let kind = if i == 0 {
            ESP_TYPE_GUID
        } else {
            DATA_TYPE_GUID
        };
        let mut entry = partition_entry(&kind, guid, part.start_lba, part.sectors, part.name);
        if updates && part.name == "hatos-data" {
            // HATOS attribute 49 identifies the boot environment in the reserved gap.
            put_u64(&mut entry, 48, 1 << 49);
        }
        entries[i * 128..(i + 1) * 128].copy_from_slice(&entry);
    }
    entries
}

/// Build a 512-byte GPT header sector for the given location.
fn header_sector(
    layout: &Layout,
    disk_guid: &[u8; 16],
    entries_crc: u32,
    current_lba: u64,
    backup_lba: u64,
    entries_lba: u64,
) -> [u8; 512] {
    let mut header = [0_u8; 512];
    header[0..8].copy_from_slice(b"EFI PART");
    put_u32(&mut header, 8, GPT_REVISION);
    put_u32(&mut header, 12, 92);
    // Header CRC (16..20) is filled after the rest of the header exists.
    put_u64(&mut header, 24, current_lba);
    put_u64(&mut header, 32, backup_lba);
    put_u64(&mut header, 40, FIRST_USABLE_LBA);
    put_u64(&mut header, 48, layout.last_usable_lba());
    header[56..72].copy_from_slice(disk_guid);
    put_u64(&mut header, 72, entries_lba);
    put_u32(&mut header, 80, 128);
    put_u32(&mut header, 84, 128);
    put_u32(&mut header, 88, entries_crc);
    let crc = crc32(&header[..GPT_HEADER_SIZE]);
    header[16..20].copy_from_slice(&crc.to_le_bytes());
    header
}

/// Every byte the installer writes for the partition table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GptImage {
    /// Protective MBR for LBA 0.
    pub mbr: [u8; 512],
    /// Primary GPT header for LBA 1.
    pub primary_header: [u8; 512],
    /// Primary entry array for LBAs 2..33.
    pub entries: Vec<u8>,
    /// Backup GPT header for the last LBA.
    pub backup_header: [u8; 512],
}

/// Build the whole partition table for a disk.
#[must_use]
pub fn build(layout: &Layout, disk_guid: &[u8; 16], guids: &[Guid; 4], updates: bool) -> GptImage {
    let entries = partition_entries(layout, guids, updates);
    let entries_crc = crc32(&entries);
    let last = layout.last_lba();
    let primary_header = header_sector(layout, disk_guid, entries_crc, 1, last, 2);
    let backup_header = header_sector(
        layout,
        disk_guid,
        entries_crc,
        last,
        1,
        layout.backup_entries_lba(),
    );
    GptImage {
        mbr: protective_mbr(layout.disk_sectors),
        primary_header,
        entries,
        backup_header,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_headers_cover_four_nonoverlapping_partitions() {
        let layout = Layout::from_disk_sectors(32 * 1024 * 1024).unwrap();
        let guids = [[1; 16], [2; 16], [3; 16], [4; 16]];
        let image = build(&layout, &[5; 16], &guids, false);
        let number = |bytes: &[u8]| u64::from_le_bytes(bytes.try_into().unwrap());
        for (mut header, current, other, entries) in [
            (image.primary_header, 1, layout.last_lba(), 2),
            (
                image.backup_header,
                layout.last_lba(),
                1,
                layout.backup_entries_lba(),
            ),
        ] {
            assert_eq!(&header[..8], b"EFI PART");
            assert_eq!(number(&header[24..32]), current);
            assert_eq!(number(&header[32..40]), other);
            assert_eq!(number(&header[40..48]), layout.partitions[0].start_lba);
            assert_eq!(number(&header[72..80]), entries);
            assert_eq!(&header[88..92], &crc32(&image.entries).to_le_bytes());
            let stored = u32::from_le_bytes(header[16..20].try_into().unwrap());
            header[16..20].fill(0);
            assert_eq!(crc32(&header[..92]), stored);
        }
        let mut next = 2048;
        for (i, name) in [
            "HATOS-ESP",
            "hatos-system-a",
            "hatos-system-b",
            "hatos-data",
        ]
        .iter()
        .enumerate()
        {
            let entry = &image.entries[i * 128..(i + 1) * 128];
            assert_eq!(
                &entry[..16],
                if i == 0 {
                    &ESP_TYPE_GUID
                } else {
                    &DATA_TYPE_GUID
                }
            );
            assert_eq!(&entry[16..32], &guids[i]);
            assert_eq!(number(&entry[32..40]), next);
            next += if i == 3 { 16_777_216 } else { 2_097_152 };
            assert_eq!(number(&entry[40..48]), next - 1);
            assert_eq!(number(&entry[48..56]), if i == 1 { 1 << 48 } else { 0 });
            let units: Vec<_> = entry[56..]
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .take_while(|n| *n != 0)
                .collect();
            assert_eq!(String::from_utf16(&units).unwrap(), *name);
        }
        assert!(image.entries[512..].iter().all(|b| *b == 0));
    }

    #[test]
    fn protective_mbr_is_type_ee_over_the_whole_disk() {
        let mbr = protective_mbr(20_000_000);
        assert_eq!(mbr[510..512], [0x55, 0xaa]);
        let entry = 446;
        assert_eq!(mbr[entry], 0x00);
        assert_eq!(mbr[entry + 4], 0xee);
        assert_eq!(
            u32::from_le_bytes(mbr[entry + 8..entry + 12].try_into().unwrap()),
            1
        );
        assert_eq!(
            u32::from_le_bytes(mbr[entry + 12..entry + 16].try_into().unwrap()),
            19_999_999
        );
        assert_eq!(mbr[..entry].iter().filter(|&&byte| byte != 0).count(), 0);
    }

    #[test]
    fn protective_mbr_clamps_oversized_disks() {
        let mbr = protective_mbr(u64::from(u32::MAX) + 100);
        let entry = 446;
        assert_eq!(
            u32::from_le_bytes(mbr[entry + 12..entry + 16].try_into().unwrap()),
            u32::MAX
        );
    }
}
