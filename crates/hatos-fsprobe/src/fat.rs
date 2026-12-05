//! FAT32 boot-sector label probe.

use crate::{ProbeError, label_string, le32};

/// Identity stored in the FAT32 extended boot record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FatIdentity {
    /// Volume label, without padding.
    pub label: String,
    /// Formatter-assigned volume ID.
    pub volume_id: u32,
}

/// Read the volume label of a FAT32 volume from its boot sector.
///
/// # Errors
/// [`ProbeError::BadSignature`] when the sector has no boot signature or is not FAT32.
pub fn fat_label(sector: &[u8; 512]) -> Result<String, ProbeError> {
    Ok(fat_identity(sector)?.label)
}

/// Read the FAT32 label and volume ID from the same boot sector.
///
/// # Errors
/// Returns a signature error when the boot sector is not FAT32.
pub fn fat_identity(sector: &[u8; 512]) -> Result<FatIdentity, ProbeError> {
    if sector[510] != 0x55 || sector[511] != 0xaa {
        return Err(ProbeError::BadSignature(
            "fat: missing boot signature 55 AA",
        ));
    }
    if &sector[82..87] != b"FAT32" {
        return Err(ProbeError::BadSignature("fat: not a FAT32 volume"));
    }
    Ok(FatIdentity {
        label: label_string(&sector[71..82]),
        volume_id: le32(sector, 67),
    })
}
