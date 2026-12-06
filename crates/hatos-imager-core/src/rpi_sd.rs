//! Raspberry Pi physical SD card inspection bridge backed by `hatos-image`.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Result;

/// Summary of an inspected physical Raspberry Pi SD card attachment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhysicalCardSummary {
    /// Approved `/dev/disk/by-id/` basename.
    pub by_id_name: String,
    /// Attachment-bound approval token (`name:disk_sequence:size_bytes`).
    pub approval_token: String,
    /// Total capacity in bytes.
    pub size_bytes: u64,
    /// Logical sector size in bytes.
    pub logical_block_size: u32,
    /// Number of partitions currently detected on the card.
    pub partition_count: usize,
    /// Active mount/swap consumers currently holding the card.
    pub busy_uses: Vec<String>,
}

/// Inspect a physical SD card link under `/dev/disk/by-id/` using
/// `hatos-image`'s hardened card checks.
///
/// # Errors
/// Returns an error if the device cannot be opened, is not a removable USB/MMC
/// disk, has an unsupported geometry, or (on non-Linux hosts) is unsupported.
#[cfg(target_os = "linux")]
pub fn inspect_physical_sd(link: &Path, allow_loop: bool) -> Result<PhysicalCardSummary> {
    use std::{fs::File, path::Component};

    use hatos_image::{card::InspectedCard, card_sys};

    if link
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(crate::ImagerError::InvalidInput(format!(
            "device path {} must not contain parent directory traversal ('..')",
            link.display()
        )));
    }
    let file = File::open(link)?;
    let card = InspectedCard::inspect(link, &file, allow_loop)?;
    let mounts = card_sys::mounts().unwrap_or_default();
    let swaps = card_sys::swaps().unwrap_or_default();
    let busy_uses = card
        .usage(&mounts, &swaps)
        .into_iter()
        .map(|use_item| use_item.to_string())
        .collect();

    Ok(PhysicalCardSummary {
        by_id_name: card.name.clone(),
        approval_token: card.token(),
        size_bytes: card.block.size_bytes,
        logical_block_size: card.block.logical_block,
        partition_count: card.fingerprint.parts.len(),
        busy_uses,
    })
}

/// Non-Linux stub for physical SD inspection.
///
/// # Errors
/// Always returns [`crate::ImagerError::UnsupportedTarget`] on non-Linux hosts.
#[cfg(not(target_os = "linux"))]
pub fn inspect_physical_sd(_link: &Path, _allow_loop: bool) -> Result<PhysicalCardSummary> {
    Err(crate::ImagerError::UnsupportedTarget(
        "physical SD inspection via hatos-image is currently Linux-only".into(),
    ))
}
