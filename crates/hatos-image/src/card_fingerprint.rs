//! Read removable card identities through positioned reads on one open device.

use std::io;

use hatos_fsprobe::{Ext4Super, ProbeError, ReadAt, SwapHeader, fat_identity};

use crate::mbr::{IMAGE_BYTES, LayoutKind, SECTOR, detect_layout, read_ab2_volumes};

/// Data from the card itself, independent of the reader's USB serial number.
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CardFingerprint {
    /// Device size returned by the block layer.
    pub size_bytes: u64,
    /// Device logical sector size returned by the block layer.
    pub logical_block: u32,
    /// MBR disk signature if one is present.
    pub disk_id: Option<u32>,
    /// MBR volumes in table order, including the logical volumes on ab2.
    pub parts: Vec<PartFingerprint>,
}

/// Physical layout and filesystem identity of a partition.
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PartFingerprint {
    /// Partition number, starting at 1.
    pub index: u8,
    /// MBR partition type byte.
    pub part_type: u8,
    /// First logical sector.
    pub start_lba: u32,
    /// Count of logical sectors.
    pub sectors: u32,
    /// Recognized filesystem, if present.
    pub filesystem: Option<FsFingerprint>,
}

/// The on-disk label and formatter-assigned identifier of a known volume.
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FsFingerprint {
    /// FAT32 volume identity.
    Fat {
        /// FAT volume label.
        label: String,
        /// FAT volume ID.
        volume_id: u32,
    },
    /// ext4 volume identity.
    Ext4 {
        /// Volume label.
        label: String,
        /// Volume identifier.
        uuid: [u8; 16],
    },
    /// Linux swap area identity.
    Swap {
        /// Swap label.
        label: String,
        /// Swap identifier.
        uuid: [u8; 16],
    },
}

impl CardFingerprint {
    pub(crate) fn check_exact(&self, found: &Self) -> io::Result<()> {
        compare("size", &self.size_bytes, &found.size_bytes)?;
        compare("sector", &self.logical_block, &found.logical_block)?;
        compare("disk_id", &self.disk_id, &found.disk_id)?;
        compare("parts", &self.parts.len(), &found.parts.len())?;
        for (expected, found) in self.parts.iter().zip(&found.parts) {
            let index = expected.index;
            compare(&format!("p{index}.index"), &index, &found.index)?;
            compare(
                &format!("p{index}.type"),
                &expected.part_type,
                &found.part_type,
            )?;
            compare(
                &format!("p{index}.start"),
                &expected.start_lba,
                &found.start_lba,
            )?;
            compare(
                &format!("p{index}.sectors"),
                &expected.sectors,
                &found.sectors,
            )?;
            compare(
                &format!("p{index}.filesystem"),
                &expected.filesystem,
                &found.filesystem,
            )?;
        }
        Ok(())
    }

    /// Read an MBR and its volume identities through the caller's open descriptor.
    ///
    /// # Errors
    /// Returns an error for an unreadable device, invalid MBR or partition
    /// bounds, or malformed metadata in a recognized filesystem.
    pub fn read(device: &mut impl ReadAt, size_bytes: u64, logical_block: u32) -> io::Result<Self> {
        if u64::from(logical_block) != SECTOR || size_bytes < SECTOR {
            return Err(invalid("expected a device with 512-byte sectors"));
        }
        let mut sector = [0; 512];
        device.read_exact_at_offset(&mut sector, 0)?;
        if sector[510..] != [0x55, 0xaa] && sector.iter().any(|byte| *byte != 0) {
            return Err(invalid("missing MBR boot signature"));
        }
        let disk_id = le32_at(&sector, 0x1b8);
        let mut parts = Vec::new();
        for (index, entry) in (1..=4).zip(sector[0x1be..510].as_chunks::<16>().0) {
            let part_type = entry[4];
            let start_lba = le32_at(entry, 8);
            let sectors = le32_at(entry, 12);
            if part_type == 0 && start_lba == 0 && sectors == 0 {
                continue;
            }

            let offset = u64::from(start_lba) * SECTOR;
            let length = u64::from(sectors) * SECTOR;
            if part_type == 0 || start_lba == 0 || sectors == 0 || offset + length > size_bytes {
                return Err(invalid("primary partition is outside the device"));
            }
            if parts.iter().any(|part: &PartFingerprint| {
                let prior = u64::from(part.start_lba) * SECTOR;
                let prior_end = prior + u64::from(part.sectors) * SECTOR;
                offset < prior_end && prior < offset + length
            }) {
                return Err(invalid("primary partitions overlap"));
            }
            parts.push(PartFingerprint {
                index,
                part_type,
                start_lba,
                sectors,
                filesystem: read_filesystem(device, part_type, offset, length)?,
            });
        }
        if let Some((LayoutKind::Ab2, primary)) = detect_layout(&sector, IMAGE_BYTES) {
            let logical = read_ab2_volumes(device, &primary)?;
            parts.pop();
            for (index, part) in (5..=7).zip(logical) {
                parts.push(PartFingerprint {
                    index,
                    part_type: part.kind.type_byte(),
                    start_lba: part.start_lba,
                    sectors: part.sectors,
                    filesystem: read_filesystem(
                        device,
                        part.kind.type_byte(),
                        part.offset(),
                        part.len(),
                    )?,
                });
            }
        }
        Ok(Self {
            size_bytes,
            logical_block,
            disk_id: (disk_id != 0).then_some(disk_id),
            parts,
        })
    }
}

/// The subset of the card identity approved for its first flash.
#[derive(Debug)]
pub struct InitialFingerprint {
    size_bytes: u64,
    logical_block: u32,
    part_count: usize,
    filesystems: [Option<FsFingerprint>; 7],
}

impl std::str::FromStr for InitialFingerprint {
    type Err = io::Error;

    fn from_str(spec: &str) -> io::Result<Self> {
        let mut size = None;
        let mut sector = None;
        let mut parts = None;
        let mut filesystems = std::array::from_fn(|_| None);
        for field in spec.split(',') {
            let (key, value) = field
                .split_once('=')
                .ok_or_else(|| invalid("missing fingerprint value"))?;
            match key {
                "size" if size.is_none() => size = Some(parse_number(value)?),
                "sector" if sector.is_none() => sector = Some(parse_number(value)?),
                "parts" if parts.is_none() => parts = Some(parse_number(value)?),
                "p1" | "p2" | "p3" | "p4" | "p5" | "p6" | "p7" => {
                    let index = usize::from(key.as_bytes()[1] - b'1');
                    if filesystems[index].is_some() {
                        return Err(invalid("duplicate partition fingerprint"));
                    }
                    filesystems[index] = Some(parse_fs(value)?);
                }
                _ => return Err(invalid("unknown or duplicate fingerprint field")),
            }
        }
        let part_count = parts
            .filter(|count| *count <= 6)
            .ok_or_else(|| invalid("expected zero to six volumes in fingerprint"))?;
        if filesystems.iter().flatten().count() > part_count {
            return Err(invalid("fingerprint names more volumes than partitions"));
        }
        Ok(Self {
            size_bytes: size
                .filter(|size| *size > 0)
                .ok_or_else(|| invalid("missing fingerprint size"))?,
            logical_block: sector
                .filter(|sector| *sector > 0)
                .ok_or_else(|| invalid("missing fingerprint sector size"))?,
            part_count,
            filesystems,
        })
    }
}

impl InitialFingerprint {
    /// Compare the on-disk data with the owner-approved first-flash values.
    ///
    /// # Errors
    /// Returns an error naming the first mismatching field.
    pub fn check(&self, found: &CardFingerprint) -> io::Result<()> {
        compare("size", &self.size_bytes, &found.size_bytes)?;
        compare("sector", &self.logical_block, &found.logical_block)?;
        compare("parts", &self.part_count, &found.parts.len())?;
        for (slot, expected) in self.filesystems.iter().enumerate() {
            let Some(expected) = expected else { continue };
            let index = slot + 1;
            let actual = found
                .parts
                .iter()
                .find(|part| usize::from(part.index) == index)
                .and_then(|part| part.filesystem.as_ref());
            match (expected, actual) {
                (
                    FsFingerprint::Fat {
                        label: a,
                        volume_id: x,
                    },
                    Some(FsFingerprint::Fat {
                        label: b,
                        volume_id: y,
                    }),
                ) => {
                    compare(&format!("p{index}.label"), a, b)?;
                    if x != y {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "fingerprint: MISMATCH p{index}.volume_id: expected {:04X}-{:04X}, found {:04X}-{:04X}",
                                x >> 16,
                                x & 0xffff,
                                y >> 16,
                                y & 0xffff,
                            ),
                        ));
                    }
                }
                (
                    FsFingerprint::Ext4 { label: a, uuid: x },
                    Some(FsFingerprint::Ext4 { label: b, uuid: y }),
                )
                | (
                    FsFingerprint::Swap { label: a, uuid: x },
                    Some(FsFingerprint::Swap { label: b, uuid: y }),
                ) => {
                    compare(&format!("p{index}.label"), a, b)?;
                    compare(&format!("p{index}.uuid"), x, y)?;
                }
                _ => compare(&format!("p{index}.filesystem"), &Some(expected), &actual)?,
            }
        }
        Ok(())
    }
}

fn parse_number<T: std::str::FromStr>(value: &str) -> io::Result<T> {
    value
        .parse()
        .map_err(|_| invalid("invalid number in fingerprint"))
}

fn parse_fs(value: &str) -> io::Result<FsFingerprint> {
    let mut pieces = value.split(':');
    let (Some(kind), Some(label), Some(id), None) =
        (pieces.next(), pieces.next(), pieces.next(), pieces.next())
    else {
        return Err(invalid("expected filesystem:label:id in fingerprint"));
    };
    let label = label.to_owned();
    match kind {
        "vfat" => Ok(FsFingerprint::Fat {
            label,
            volume_id: u32::from_be_bytes(parse_hex(id, &[4, 4])?),
        }),
        "ext4" | "swap" => {
            let uuid = parse_hex(id, &[8, 4, 4, 4, 12])?;
            if kind == "ext4" {
                Ok(FsFingerprint::Ext4 { label, uuid })
            } else {
                Ok(FsFingerprint::Swap { label, uuid })
            }
        }
        _ => Err(invalid("unknown filesystem in fingerprint")),
    }
}

fn parse_hex<const N: usize>(word: &str, widths: &[usize]) -> io::Result<[u8; N]> {
    if !word.is_ascii() || !word.split('-').map(str::len).eq(widths.iter().copied()) {
        return Err(invalid("invalid volume ID or UUID in fingerprint"));
    }
    let compact = word.replace('-', "");
    let mut parsed = [0; N];
    for (i, byte) in parsed.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&compact[2 * i..2 * i + 2], 16)
            .map_err(|_| invalid("invalid volume ID or UUID in fingerprint"))?;
    }
    Ok(parsed)
}

fn compare<T: PartialEq + std::fmt::Debug>(field: &str, expected: &T, found: &T) -> io::Result<()> {
    if expected == found {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        format!("fingerprint: MISMATCH {field}: expected {expected:?}, found {found:?}"),
    ))
}

fn read_filesystem(
    device: &mut impl ReadAt,
    part_type: u8,
    offset: u64,
    length: u64,
) -> io::Result<Option<FsFingerprint>> {
    let result = match part_type {
        0x0b | 0x0c if length >= SECTOR => {
            let mut sector = [0; 512];
            device.read_exact_at_offset(&mut sector, offset)?;
            fat_identity(&sector).map(|info| FsFingerprint::Fat {
                label: info.label,
                volume_id: info.volume_id,
            })
        }
        0x83 if length >= 2048 => {
            let mut superblock = [0; 1024];
            device.read_exact_at_offset(&mut superblock, offset + 1024)?;
            Ext4Super::parse(&superblock).and_then(|superblock| {
                if !superblock.checksum_ok {
                    return Err(ProbeError::Checksum("ext4 identity superblock"));
                }
                Ok(FsFingerprint::Ext4 {
                    label: superblock.label,
                    uuid: superblock.uuid,
                })
            })
        }
        0x82 if length >= 4096 => {
            let mut page = [0; 4096];
            device.read_exact_at_offset(&mut page, offset)?;
            SwapHeader::parse(&page).map(|swap| FsFingerprint::Swap {
                label: swap.label(),
                uuid: swap.uuid,
            })
        }
        _ => return Ok(None),
    };
    match result {
        Ok(identity) => Ok(Some(identity)),
        Err(ProbeError::BadSignature(_)) => Ok(None),
        Err(error) => Err(io::Error::new(io::ErrorKind::InvalidData, error)),
    }
}

fn le32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_fat_volume() -> Vec<u8> {
        let mut bytes = vec![0; 4096];
        bytes[0x1b8..0x1bc].copy_from_slice(&123_u32.to_le_bytes());
        bytes[0x1c2] = 0x0c;
        bytes[0x1c6..0x1ca].copy_from_slice(&1_u32.to_le_bytes());
        bytes[0x1ca..0x1ce].copy_from_slice(&7_u32.to_le_bytes());
        bytes[510..512].copy_from_slice(&[0x55, 0xaa]);
        bytes[512 + 67..512 + 71].copy_from_slice(&0x3030_cf8a_u32.to_le_bytes());
        bytes[512 + 71..512 + 82].copy_from_slice(b"HATOS      ");
        bytes[512 + 82..512 + 87].copy_from_slice(b"FAT32");
        bytes[1022..1024].copy_from_slice(&[0x55, 0xaa]);
        bytes
    }

    #[test]
    fn differentiates_same_size_media_with_a_reused_reader() {
        let mut approved = one_fat_volume();
        let first = CardFingerprint::read(&mut approved, 4096, 512).unwrap();
        assert_eq!(first.disk_id, Some(123));
        assert_eq!(
            first.parts[0].filesystem,
            Some(FsFingerprint::Fat {
                label: "HATOS".into(),
                volume_id: 0x3030_cf8a,
            })
        );
        approved[512 + 67..512 + 71].copy_from_slice(&0x1234_abcd_u32.to_le_bytes());
        let replacement = CardFingerprint::read(&mut approved, 4096, 512).unwrap();
        assert_ne!(first, replacement);
        let expected: InitialFingerprint = "size=4096,sector=512,parts=1,p1=vfat:HATOS:3030-CF8A"
            .parse()
            .unwrap();
        expected.check(&first).unwrap();
        assert_eq!(
            expected.check(&replacement).unwrap_err().to_string(),
            "fingerprint: MISMATCH p1.volume_id: expected 3030-CF8A, found 1234-ABCD"
        );
    }

    #[test]
    fn refuses_bad_initial_fingerprint_specs() {
        for spec in [
            "size=4096,sector=512",
            "size=4096,sector=512,parts=1,p1=vfat:HATOS:3030-CF8X",
            "size=4096,sector=512,parts=1,p1=vfat:HATOS:3030-CF8A,p1=vfat:HATOS:3030-CF8A",
            "size=4096,sector=512,parts=1,bad=123",
        ] {
            assert!(spec.parse::<InitialFingerprint>().is_err(), "{spec}");
        }
    }

    #[test]
    fn refuses_partition_outside_device() {
        let mut bytes = one_fat_volume();
        assert!(CardFingerprint::read(&mut bytes, 3584, 512).is_err());
    }

    #[test]
    fn refuses_overlapping_partitions() {
        let mut bytes = one_fat_volume();
        bytes.copy_within(0x1be..0x1ce, 0x1ce);
        assert!(CardFingerprint::read(&mut bytes, 4096, 512).is_err());
    }
}
