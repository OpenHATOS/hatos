//! Partition tables for the single-slot and A/B HATOS SD images.

use std::io;

/// Bytes per sector.
pub const SECTOR: u64 = 512;
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
/// First partition starts here (1 MiB aligned).
const FIRST_LBA: u32 = 2048;
/// Smallest accepted image.
pub const MIN_IMAGE_BYTES: u64 = 32 * GIB;
/// The size of `build/hatos-sd.img`: exactly 32 GiB, a power of two for QEMU.
pub const IMAGE_BYTES: u64 = MIN_IMAGE_BYTES;
/// The data partition ends here, so the table fits a retail 32 GB card.
const DATA_END_BYTES: u64 = 29 * GIB;

/// MBR partition types used by HATOS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartKind {
    /// FAT32 with LBA (0x0C).
    Fat32Lba,
    /// Linux filesystem (0x83).
    Linux,
    /// Linux swap (0x82).
    LinuxSwap,
    /// Extended partition with LBA addressing (0x0f).
    ExtendedLba,
}

impl PartKind {
    /// The MBR type byte.
    #[must_use]
    pub fn type_byte(self) -> u8 {
        match self {
            Self::Fat32Lba => 0x0c,
            Self::Linux => 0x83,
            Self::LinuxSwap => 0x82,
            Self::ExtendedLba => 0x0f,
        }
    }

    fn from_type_byte(byte: u8) -> Option<Self> {
        match byte {
            0x0c => Some(Self::Fat32Lba),
            0x83 => Some(Self::Linux),
            0x82 => Some(Self::LinuxSwap),
            0x0f => Some(Self::ExtendedLba),
            _ => None,
        }
    }
}

/// One partition extent or relative EBR record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Partition {
    /// First sector.
    pub start_lba: u32,
    /// Length in sectors.
    pub sectors: u32,
    /// Partition type.
    pub kind: PartKind,
}

impl Partition {
    /// Byte offset of the partition in the image.
    #[must_use]
    pub fn offset(&self) -> u64 {
        u64::from(self.start_lba) * SECTOR
    }

    /// Length of the partition in bytes.
    #[must_use]
    pub fn len(&self) -> u64 {
        u64::from(self.sectors) * SECTOR
    }

    /// Whether the partition has no sectors.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sectors == 0
    }

    /// Byte offset one past the partition's last byte.
    #[must_use]
    pub fn end(&self) -> u64 {
        self.offset() + self.len()
    }
}

fn sectors_of(bytes: u64) -> u32 {
    u32::try_from(bytes / SECTOR).expect("layout sizes are small constants")
}

/// The partition table of an image of `image_bytes`: p1 FAT32 256 MiB, p2 ext4
/// 8 GiB, p3 swap 1 GiB, p4 ext4 up to exactly 29 GiB.
///
/// # Errors
/// The size must be a power of two, at least 32 GiB, and its sector count must fit a `u32`.
pub fn layout(image_bytes: u64) -> io::Result<[Partition; 4]> {
    if !image_bytes.is_power_of_two() {
        return Err(invalid(format!(
            "image size {image_bytes} is not a power of two"
        )));
    }
    if image_bytes < MIN_IMAGE_BYTES {
        return Err(invalid(format!(
            "image size {image_bytes} is below the 32 GiB minimum"
        )));
    }
    if u32::try_from(image_bytes / SECTOR).is_err() {
        return Err(invalid(format!(
            "image size {image_bytes} needs more sectors than a u32 holds"
        )));
    }
    let p1 = Partition {
        start_lba: FIRST_LBA,
        sectors: sectors_of(256 * MIB),
        kind: PartKind::Fat32Lba,
    };
    let p2 = Partition {
        start_lba: p1.start_lba + p1.sectors,
        sectors: sectors_of(8 * GIB),
        kind: PartKind::Linux,
    };
    let p3 = Partition {
        start_lba: p2.start_lba + p2.sectors,
        sectors: sectors_of(GIB),
        kind: PartKind::LinuxSwap,
    };
    let p4_start = p3.start_lba + p3.sectors;
    let p4 = Partition {
        start_lba: p4_start,
        sectors: sectors_of(DATA_END_BYTES) - p4_start,
        kind: PartKind::Linux,
    };
    Ok([p1, p2, p3, p4])
}

/// Which partition layout an image has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LayoutKind {
    /// p1 boot, p2 root, p3 swap, p4 data.
    #[default]
    Single,
    /// p1 boot, p2 slot A, p3 slot B, p4 data, no swap (A/B updates, issue #93).
    Ab1,
    /// Bootstrap FAT, firmware banks, and logical system and data volumes.
    Ab2,
}

impl LayoutKind {
    /// The name used on the command line, in card records and in docs.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Ab1 => "ab1",
            Self::Ab2 => "ab2",
        }
    }

    /// Parse [`LayoutKind::name`].
    ///
    /// # Errors
    /// Any other word.
    pub fn parse(text: &str) -> io::Result<Self> {
        match text {
            "single" => Ok(Self::Single),
            "ab1" => Ok(Self::Ab1),
            "ab2" => Ok(Self::Ab2),
            other => Err(invalid(format!(
                "unknown layout {other:?}; expected single, ab1 or ab2"
            ))),
        }
    }

    /// Filesystem labels in on-disk order, excluding the ab2 extended container.
    #[must_use]
    pub fn labels(self) -> &'static [&'static str] {
        match self {
            Self::Single => &["HATOS-BOOT", "hatos-root", "hatos-swap", "hatos-data"],
            Self::Ab1 => &["HATOS-BOOT", "hatos-root-a", "hatos-root-b", "hatos-data"],
            Self::Ab2 => &[
                "HATOS-BOOT",
                "HATOS-FWA",
                "HATOS-FWB",
                "hatos-root-a",
                "hatos-root-b",
                "hatos-data",
            ],
        }
    }
}

/// The size of each A/B system slot.
pub const SLOT_BYTES: u64 = 4 * GIB;

/// The partition table of `kind` for an image of `image_bytes`.
///
/// # Errors
/// As [`layout`].
pub fn layout_of(kind: LayoutKind, image_bytes: u64) -> io::Result<[Partition; 4]> {
    match kind {
        LayoutKind::Single => layout(image_bytes),
        LayoutKind::Ab1 => ab1_layout(image_bytes),
        LayoutKind::Ab2 => Ok(ab2_layout(image_bytes)?.primary),
    }
}

/// The `ab1` table: p1 FAT32 256 MiB at sector 2048, p2 and p3 ext4 slots of
/// [`SLOT_BYTES`] each, p4 ext4 up to exactly 29 GiB (the same end as the
/// single layout, so the same retail 32 GB cards fit).
///
/// # Errors
/// As [`layout`].
pub fn ab1_layout(image_bytes: u64) -> io::Result<[Partition; 4]> {
    let single = layout(image_bytes)?;
    let p1 = single[0];
    let p2 = Partition {
        start_lba: p1.start_lba + p1.sectors,
        sectors: sectors_of(SLOT_BYTES),
        kind: PartKind::Linux,
    };
    let p3 = Partition {
        start_lba: p2.start_lba + p2.sectors,
        sectors: sectors_of(SLOT_BYTES),
        kind: PartKind::Linux,
    };
    let p4_start = p3.start_lba + p3.sectors;
    let p4 = Partition {
        start_lba: p4_start,
        sectors: single[3].start_lba + single[3].sectors - p4_start,
        kind: PartKind::Linux,
    };
    Ok([p1, p2, p3, p4])
}

/// Size in bytes of each FAT32 partition on an ab2 card.
pub const BOOT_BANK_BYTES: u64 = 64 * MIB;

/// Primary and logical partitions of a Pi 3 card with paired firmware banks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ab2Layout {
    /// Bootstrap FAT, firmware A, firmware B, and the extended container.
    pub primary: [Partition; 4],
    /// Root A, root B and shared data (p5, p6 and p7).
    pub logical: [Partition; 3],
}

impl Ab2Layout {
    /// Extended partition records and their absolute byte offsets.
    #[must_use]
    pub fn extended_records(&self) -> [(u64, [u8; 512]); 3] {
        let extended = self.primary[3];
        std::array::from_fn(|index| {
            let logical = self.logical[index];
            let lba = logical.start_lba - FIRST_LBA;
            let data = Partition {
                start_lba: FIRST_LBA,
                ..logical
            };
            let link = self.logical.get(index + 1).map(|next| {
                let next_ebr = next.start_lba - FIRST_LBA;
                Partition {
                    start_lba: next_ebr - extended.start_lba,
                    sectors: extended.start_lba + extended.sectors - next_ebr,
                    kind: PartKind::ExtendedLba,
                }
            });
            (
                u64::from(lba) * SECTOR,
                partition_sector(&[Some(data), link, None, None], 0),
            )
        })
    }

    /// Write the MBR and EBR chain for a new image.
    /// Each logical volume starts 1 MiB past its EBR.
    /// # Errors
    /// Any error writing an MBR or EBR sector.
    pub fn write_tables(&self, image: &std::fs::File, disk_id: u32) -> io::Result<()> {
        use std::os::unix::fs::FileExt;
        for (offset, sector) in self.extended_records() {
            image.write_all_at(&sector, offset)?;
        }
        image.write_all_at(&encode_mbr(&self.primary, disk_id), 0)
    }
}

/// Verify the EBR chain before opening the logical volumes of an ab2 disk.
/// # Errors
/// A read failed or the EBRs differ from the HATOS geometry.
pub(crate) fn read_ab2_volumes(
    device: &mut impl hatos_fsprobe::ReadAt,
    primary: &[Partition; 4],
) -> io::Result<[Partition; 3]> {
    let layout = ab2_layout(IMAGE_BYTES)?;
    if layout.primary != *primary {
        return Err(invalid(
            "the ab2 MBR does not match the HATOS layout".into(),
        ));
    }
    for (offset, expected) in layout.extended_records() {
        let mut actual = [0; 512];
        device.read_exact_at_offset(&mut actual, offset)?;
        if actual != expected {
            return Err(invalid(format!(
                "incorrect ab2 extended partition record at byte {offset}"
            )));
        }
    }
    Ok(layout.logical)
}

/// Construct the ab2 disk geometry, ending at the same 29 GiB limit as ab1.
/// # Errors
/// As [layout].
pub fn ab2_layout(image_bytes: u64) -> io::Result<Ab2Layout> {
    layout(image_bytes)?;
    let boot_sectors = sectors_of(BOOT_BANK_BYTES);
    let root_sectors = sectors_of(SLOT_BYTES);
    let data_end = sectors_of(DATA_END_BYTES);
    let extended_start = FIRST_LBA + 3 * boot_sectors;
    let first_root = extended_start + FIRST_LBA;
    let second_root = first_root + root_sectors + FIRST_LBA;
    let data_start = second_root + root_sectors + FIRST_LBA;
    let bank = |index| Partition {
        start_lba: FIRST_LBA + index * boot_sectors,
        sectors: boot_sectors,
        kind: PartKind::Fat32Lba,
    };
    let primary = [
        bank(0),
        bank(1),
        bank(2),
        Partition {
            start_lba: extended_start,
            sectors: data_end - extended_start,
            kind: PartKind::ExtendedLba,
        },
    ];
    let logical = [
        Partition {
            start_lba: first_root,
            sectors: root_sectors,
            kind: PartKind::Linux,
        },
        Partition {
            start_lba: second_root,
            sectors: root_sectors,
            kind: PartKind::Linux,
        },
        Partition {
            start_lba: data_start,
            sectors: data_end - data_start,
            kind: PartKind::Linux,
        },
    ];
    Ok(Ab2Layout { primary, logical })
}

/// Which HATOS layout `sector` holds for an image of `image_bytes`.
#[must_use]
pub fn detect_layout(sector: &[u8; 512], image_bytes: u64) -> Option<(LayoutKind, [Partition; 4])> {
    let decoded = decode_mbr(sector)?;
    [LayoutKind::Single, LayoutKind::Ab1, LayoutKind::Ab2]
        .into_iter()
        .find_map(|kind| {
            let parts = layout_of(kind, image_bytes).ok()?;
            (parts == decoded).then_some((kind, parts))
        })
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// Encode a 512-byte MBR with the four entries and the `55 AA` signature.
#[must_use]
pub fn encode_mbr(parts: &[Partition; 4], disk_id: u32) -> [u8; 512] {
    partition_sector(&parts.map(Some), disk_id)
}

fn partition_sector(parts: &[Option<Partition>; 4], disk_id: u32) -> [u8; 512] {
    let mut sector = [0_u8; 512];
    sector[0x1b8..0x1bc].copy_from_slice(&disk_id.to_le_bytes());
    for (i, part) in parts.iter().enumerate() {
        let Some(part) = part else {
            continue;
        };
        let at = 0x1be + i * 16;
        sector[at] = 0;
        sector[at + 1..at + 4].copy_from_slice(&[0xfe, 0xff, 0xff]);
        sector[at + 4] = part.kind.type_byte();
        sector[at + 5..at + 8].copy_from_slice(&[0xfe, 0xff, 0xff]);
        sector[at + 8..at + 12].copy_from_slice(&part.start_lba.to_le_bytes());
        sector[at + 12..at + 16].copy_from_slice(&part.sectors.to_le_bytes());
    }
    sector[510] = 0x55;
    sector[511] = 0xaa;
    sector
}

/// Decode a HATOS MBR: the signature and exactly four known, non-empty,
/// ascending, non-overlapping primary entries.
#[must_use]
pub fn decode_mbr(sector: &[u8; 512]) -> Option<[Partition; 4]> {
    if sector[510] != 0x55 || sector[511] != 0xaa {
        return None;
    }
    let mut parts = [Partition {
        start_lba: 0,
        sectors: 0,
        kind: PartKind::Linux,
    }; 4];
    let mut previous_end = 0_u64;
    for (i, part) in parts.iter_mut().enumerate() {
        let at = 0x1be + i * 16;
        let kind = PartKind::from_type_byte(sector[at + 4])?;
        let start_lba = u32::from_le_bytes(sector[at + 8..at + 12].try_into().ok()?);
        let sectors = u32::from_le_bytes(sector[at + 12..at + 16].try_into().ok()?);
        if sectors == 0 || u64::from(start_lba) < previous_end {
            return None;
        }
        previous_end = u64::from(start_lba) + u64::from(sectors);
        *part = Partition {
            start_lba,
            sectors,
            kind,
        };
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::FileExt;

    #[test]
    fn ab2_tables_keep_ebr_links_relative_to_the_extended_partition() {
        let image = tempfile::tempfile().unwrap();
        image.set_len(IMAGE_BYTES).unwrap();
        let ab2 = ab2_layout(IMAGE_BYTES).unwrap();
        ab2.write_tables(&image, 7).unwrap();
        let mut sector = [0; 512];
        image.read_exact_at(&mut sector, 0).unwrap();
        assert_eq!(decode_mbr(&sector), Some(ab2.primary));
        assert_eq!(ab2.logical[2].end(), DATA_END_BYTES);

        let record_start = |sector: &[u8; 512], offset| {
            u32::from_le_bytes(sector[offset..offset + 4].try_into().unwrap())
        };
        for (index, logical) in ab2.logical.iter().enumerate() {
            let ebr_lba = logical.start_lba - FIRST_LBA;
            image
                .read_exact_at(&mut sector, u64::from(ebr_lba) * SECTOR)
                .unwrap();
            assert_eq!(&sector[510..], &[0x55, 0xaa]);
            assert_eq!(sector[450], 0x83);
            assert_eq!(ebr_lba + record_start(&sector, 454), logical.start_lba);
            if let Some(next) = ab2.logical.get(index + 1) {
                assert_eq!(sector[466], 0x0f);
                assert_eq!(
                    ab2.primary[3].start_lba + record_start(&sector, 470) + FIRST_LBA,
                    next.start_lba,
                );
            } else {
                assert_eq!(sector[462..510], [0; 48]);
            }
        }
    }
}
