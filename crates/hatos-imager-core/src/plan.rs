//! Pre-flight flash planning and customization options.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    ImagerError, Result,
    catalog::{Compression, validate_sha256_hex},
    device::{DeviceCandidate, Eligibility, evaluate_device},
    targets::{MediaKind, TargetProfile, TargetRegistry},
    writer::{inspect_image_stream, validate_local_destination},
};

/// Kernel boot mode for Raspberry Pi HATOS images.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KernelVariant {
    /// Direct firmware boot of the bare-metal Rust kernel (`kernel8.img`).
    #[default]
    Hatos,
    /// UART chainloader (`uartboot`) for bench development.
    Uartboot,
}

/// Optional first-boot customization metadata.
///
/// Sensitive credentials such as Wi-Fi passphrases are intentionally omitted
/// from this serializable struct so they are never written to plaintext config
/// files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Customization {
    /// Optional guest hostname override.
    pub hostname: Option<String>,
    /// Explicit path to an SSH public key file (never auto-discovered).
    pub ssh_authorized_key_path: Option<PathBuf>,
    /// Optional Wi-Fi SSID (passphrase is prompted interactively at write time).
    pub wifi_ssid: Option<String>,
    /// Default systemd-style HATOS boot target (e.g. `graphical.target`).
    pub boot_target: Option<String>,
    /// Raspberry Pi kernel packaging variant.
    pub kernel_variant: KernelVariant,
}

/// Validated, inspectable plan produced before any destructive write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashPlan {
    /// Selected target identifier.
    pub target_id: String,
    /// Path to the source raw image file.
    pub image_path: PathBuf,
    /// Source image length in bytes.
    pub image_size_bytes: u64,
    /// Lowercase hexadecimal SHA-256 of the source image.
    pub image_sha256: String,
    /// Destination block device or local file path.
    pub device_path: PathBuf,
    /// Whether readback verification will run after writing.
    pub verify: bool,
    /// Optional customization settings attached to the plan.
    pub customization: Customization,
}

/// Parameters for constructing a [`FlashPlan`].
#[derive(Debug, Clone)]
pub struct PlanRequest<'a> {
    /// Target identifier to resolve in [`TargetRegistry`].
    pub target_id: &'a str,
    /// Path to the source image file.
    pub image_path: &'a Path,
    /// Optional explicit compression override (`None` infers from extension).
    pub compression: Option<Compression>,
    /// Destination path (block device or local file).
    pub device_path: &'a Path,
    /// Optional expected SHA-256 digest of the source image.
    pub expected_sha256: Option<&'a str>,
    /// Optional pre-inspected device candidate for safety evaluation.
    pub device_candidate: Option<&'a DeviceCandidate>,
    /// Whether to perform readback SHA-256 verification after writing.
    pub verify: bool,
    /// Optional customization settings.
    pub customization: Customization,
}

/// Validate inputs, verify optional image checksum, and construct a [`FlashPlan`].
///
/// # Errors
/// Returns an error if the target is unknown or not implemented, the image file
/// is missing or empty, the expected SHA-256 does not match, or the destination
/// device fails safety checks.
pub fn build_plan(registry: &TargetRegistry, request: &PlanRequest<'_>) -> Result<FlashPlan> {
    let target = resolve_implemented_target(registry, request.target_id)?;

    let metadata = fs::metadata(request.image_path).map_err(|err| {
        ImagerError::InvalidInput(format!(
            "cannot read source image {}: {err}",
            request.image_path.display()
        ))
    })?;
    if !metadata.is_file() {
        return Err(ImagerError::InvalidInput(format!(
            "source image {} is not a regular file",
            request.image_path.display()
        )));
    }
    let file_len = metadata.len();
    if file_len == 0 {
        return Err(ImagerError::InvalidInput(format!(
            "source image {} is empty",
            request.image_path.display()
        )));
    }

    if let Some(expected) = request.expected_sha256 {
        validate_sha256_hex(expected)?;
    }

    let compression = request
        .compression
        .unwrap_or_else(|| Compression::detect_from_path(request.image_path));
    let (image_size_bytes, image_sha256) =
        inspect_image_stream(request.image_path, compression, |_| {})?;

    if let Some(candidate) = request.device_candidate {
        if let Eligibility::Blocked { reasons } = evaluate_device(candidate, target) {
            return Err(ImagerError::UnsafeDevice(reasons));
        }
        if candidate.size_bytes > 0 && image_size_bytes > candidate.size_bytes {
            return Err(ImagerError::UnsafeDevice(vec![format!(
                "source image ({image_size_bytes} bytes) is larger than destination ({} bytes)",
                candidate.size_bytes
            )]));
        }
    } else if target.media_kind == MediaKind::LocalImageFile {
        validate_local_destination(request.image_path, request.device_path)?;
    }

    if let Some(key_path) = &request.customization.ssh_authorized_key_path
        && !key_path.is_file()
    {
        return Err(ImagerError::InvalidInput(format!(
            "SSH public key file {} does not exist",
            key_path.display()
        )));
    }

    if let Some(expected) = request.expected_sha256
        && !expected.eq_ignore_ascii_case(&image_sha256)
    {
        return Err(ImagerError::ChecksumMismatch {
            expected: expected.to_ascii_lowercase(),
            actual: image_sha256,
        });
    }

    Ok(FlashPlan {
        target_id: target.id.clone(),
        image_path: request.image_path.to_path_buf(),
        image_size_bytes,
        image_sha256,
        device_path: request.device_path.to_path_buf(),
        verify: request.verify,
        customization: request.customization.clone(),
    })
}

/// Look up `target_id` and ensure it is implemented.
///
/// # Errors
/// Returns [`ImagerError::UnsupportedTarget`] if the target is unknown or only
/// marked as planned.
pub fn resolve_implemented_target<'a>(
    registry: &'a TargetRegistry,
    target_id: &str,
) -> Result<&'a TargetProfile> {
    let target = registry
        .get(target_id)
        .ok_or_else(|| ImagerError::UnsupportedTarget(format!("unknown target '{target_id}'")))?;
    if !target.is_implemented() {
        return Err(ImagerError::UnsupportedTarget(format!(
            "target '{}' ({}) is planned but not yet implemented",
            target.id, target.display_name
        )));
    }
    Ok(target)
}
