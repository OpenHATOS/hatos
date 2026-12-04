//! FAT32 boot-sector label probe.

use crate::{ProbeError, label_string};

/// Read the volume label of a FAT32 volume from its boot sector.
///
/// # Errors
/// [`ProbeError::BadSignature`] when the sector has no boot signature or is not FAT32.
pub fn fat_label(sector: &[u8; 512]) -> Result<String, ProbeError> {
    if sector[510] != 0x55 || sector[511] != 0xaa {
        return Err(ProbeError::BadSignature(
            "fat: missing boot signature 55 AA",
        ));
    }
    if &sector[82..87] != b"FAT32" {
        return Err(ProbeError::BadSignature("fat: not a FAT32 volume"));
    }
    Ok(label_string(&sector[71..82]))
}
