//! Linux swap (`SWAPSPACE2`, version 1) header probe.

use crate::{ProbeError, label_string};

const SIGNATURE_OFFSET: usize = 4086;
const LABEL_OFFSET: usize = 1052;

/// Read the volume label of a swap area from its first 4 KiB page.
///
/// # Errors
/// [`ProbeError::BadSignature`] when the page lacks `SWAPSPACE2` or is not version 1.
pub fn swap_label(page: &[u8; 4096]) -> Result<String, ProbeError> {
    if &page[SIGNATURE_OFFSET..] != b"SWAPSPACE2" {
        return Err(ProbeError::BadSignature(
            "swap: missing SWAPSPACE2 signature",
        ));
    }
    if u32::from_le_bytes([page[1024], page[1025], page[1026], page[1027]]) != 1 {
        return Err(ProbeError::BadSignature("swap: unsupported header version"));
    }
    Ok(label_string(&page[LABEL_OFFSET..LABEL_OFFSET + 16]))
}
