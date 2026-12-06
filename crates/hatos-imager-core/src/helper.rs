//! Privilege-separated helper protocol (NDJSON over stdin/stdout).
//!
//! Unprivileged frontends (such as `hatos-imager-gui`) serialize a
//! [`HelperRequest`] to stdin of an elevated `hatos-imager internal-write-helper`
//! process and read newline-delimited [`HelperEvent`] JSON records from stdout.

use std::{fs::File, io::Write, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::{
    ImagerError, Result,
    catalog::Compression,
    customize::{apply_customization_to_file, has_customizations},
    device::discover_devices,
    plan::{Customization, PlanRequest, build_plan, resolve_implemented_target},
    targets::{MediaKind, TargetRegistry},
    writer::{
        ProgressUpdate, WriteReport, inspect_open_image, open_local_destination,
        write_open_image_to_file,
    },
};

/// Request sent over stdin to the privileged write helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperRequest {
    /// Target identifier (e.g. `rpi3b-sd` or `local-image`).
    pub target_id: String,
    /// Path to the local (possibly `.gz`-compressed) image file.
    pub image_path: PathBuf,
    /// Explicit compression override, or `None` to infer from extension.
    #[serde(default)]
    pub compression: Option<Compression>,
    /// Destination block device or local file path.
    pub device_path: PathBuf,
    /// Optional expected SHA-256 of the uncompressed image.
    pub expected_sha256: Option<String>,
    /// Optional attachment-bound approval token for physical SD card targets.
    #[serde(default)]
    pub approval_token: Option<String>,
    /// Whether to perform post-write readback verification.
    pub verify: bool,
    /// Optional customization metadata.
    #[serde(default)]
    pub customization: Customization,
}

/// Structured event streamed as one JSON line per event on stdout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum HelperEvent {
    /// Periodic progress update during hashing, writing, syncing, or verifying.
    Progress(ProgressUpdate),
    /// Final completion report when writing (and optional verification) succeeded.
    Completed(WriteReport),
    /// Terminal error message when the helper failed.
    Error {
        /// Human-readable error description.
        message: String,
    },
}

/// Serialize a [`HelperEvent`] as a single compact JSON line (without newline).
///
/// # Errors
/// Returns [`ImagerError::InvalidInput`] if JSON serialization fails.
pub fn encode_event_line(event: &HelperEvent) -> Result<String> {
    serde_json::to_string(event)
        .map_err(|err| ImagerError::InvalidInput(format!("failed to encode helper event: {err}")))
}

/// Parse one NDJSON line emitted by the write helper.
///
/// # Errors
/// Returns [`ImagerError::InvalidInput`] if `line` is not valid JSON or does
/// not match [`HelperEvent`].
pub fn decode_event_line(line: &str) -> Result<HelperEvent> {
    serde_json::from_str(line.trim())
        .map_err(|err| ImagerError::InvalidInput(format!("failed to decode helper event: {err}")))
}

/// Validate and execute a [`HelperRequest`], writing [`HelperEvent`] NDJSON
/// lines to `out`.
///
/// # Errors
/// Returns an [`ImagerError`] if validation or writing fails (after emitting an
/// [`HelperEvent::Error`] line when possible).
pub fn execute_helper_request(request: &HelperRequest, out: &mut dyn Write) -> Result<WriteReport> {
    let outcome = run_helper_inner(request, out);
    match &outcome {
        Ok(report) => {
            let line = encode_event_line(&HelperEvent::Completed(report.clone()))?;
            writeln!(out, "{line}")?;
            out.flush()?;
        }
        Err(err) => {
            if let Ok(line) = encode_event_line(&HelperEvent::Error {
                message: err.to_string(),
            }) {
                let _ = writeln!(out, "{line}");
                let _ = out.flush();
            }
        }
    }
    outcome
}

fn run_helper_inner(request: &HelperRequest, out: &mut dyn Write) -> Result<WriteReport> {
    let registry = TargetRegistry::builtin();
    let target = resolve_implemented_target(&registry, &request.target_id)?;
    let discovered = discover_devices(target);
    let candidate = discovered
        .iter()
        .find(|item| item.path == request.device_path);
    if target.media_kind != MediaKind::LocalImageFile && candidate.is_none() {
        return Err(ImagerError::UnsafeDevice(vec![format!(
            "destination {} was not found among removable /dev/disk/by-id/ candidates for '{}'",
            request.device_path.display(),
            target.id
        )]));
    }

    if target.media_kind == MediaKind::LocalImageFile && is_running_elevated() {
        return Err(ImagerError::UnsafeDevice(vec![
            "refusing local-image write under elevated privileges (run unprivileged without sudo/pkexec)"
                .into(),
        ]));
    }

    let compression = request
        .compression
        .unwrap_or_else(|| Compression::detect_from_path(&request.image_path));

    // Open source ONCE, pre-verify uncompressed size & SHA-256 BEFORE any destructive I/O,
    // and stream from that exact open descriptor so a concurrent replacement cannot slip in.
    let mut src_file = File::open(&request.image_path)?;
    let (uncompressed_bytes, preverified_sha) =
        inspect_open_image(&mut src_file, compression, |update| {
            if let Ok(line) = encode_event_line(&HelperEvent::Progress(update)) {
                let _ = writeln!(out, "{line}");
                let _ = out.flush();
            }
        })?;
    if let Some(expected) = &request.expected_sha256
        && !expected.eq_ignore_ascii_case(&preverified_sha)
    {
        return Err(ImagerError::ChecksumMismatch {
            expected: expected.to_ascii_lowercase(),
            actual: preverified_sha,
        });
    }

    let plan = build_plan(
        &registry,
        &PlanRequest {
            target_id: &request.target_id,
            image_path: &request.image_path,
            compression: Some(compression),
            device_path: &request.device_path,
            expected_sha256: None,
            device_candidate: candidate,
            verify: request.verify,
            customization: request.customization.clone(),
        },
    )?;

    let report = if target.media_kind == MediaKind::SdCard {
        let expected_token = request.approval_token.as_deref().ok_or_else(|| {
            ImagerError::UnsafeDevice(vec![
                "physical SD card writes require an attachment-bound approval_token from `hatos-imager inspect-card`"
                    .into(),
            ])
        })?;
        write_physical_sd_exclusive(
            &mut src_file,
            &plan.device_path,
            compression,
            uncompressed_bytes,
            expected_token,
            plan.verify,
            &request.customization,
            out,
        )?
    } else {
        let mut dst_file = open_local_destination(&plan.image_path, &plan.device_path)?;
        let report = write_open_image_to_file(
            &mut src_file,
            &mut dst_file,
            compression,
            None,
            plan.verify,
            |update| {
                if let Ok(line) = encode_event_line(&HelperEvent::Progress(update)) {
                    let _ = writeln!(out, "{line}");
                    let _ = out.flush();
                }
            },
        )?;
        if has_customizations(&request.customization) {
            apply_customization_to_file(&mut dst_file, &request.customization)?;
        }
        report
    };

    if report.source_sha256 != preverified_sha {
        return Err(ImagerError::ChecksumMismatch {
            expected: preverified_sha,
            actual: report.source_sha256,
        });
    }

    Ok(report)
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn write_physical_sd_exclusive(
    src_file: &mut File,
    device_path: &std::path::Path,
    compression: Compression,
    uncompressed_bytes: u64,
    expected_token: &str,
    verify: bool,
    customization: &Customization,
    out: &mut dyn Write,
) -> Result<WriteReport> {
    use hatos_image::{card::InspectedCard, card_sys};

    let mut exclusive_fd = card_sys::open_exclusive(device_path, true)?;
    let card = InspectedCard::inspect(device_path, &exclusive_fd, false)?;
    if card.token() != expected_token {
        return Err(ImagerError::UnsafeDevice(vec![format!(
            "card approval token mismatch (expected {expected_token}, live device is {})",
            card.token()
        )]));
    }
    card.check_unused()?;
    if uncompressed_bytes > card.block.size_bytes {
        return Err(ImagerError::UnsafeDevice(vec![format!(
            "expanded image ({uncompressed_bytes} bytes) exceeds card capacity ({} bytes)",
            card.block.size_bytes
        )]));
    }
    let report = write_open_image_to_file(
        src_file,
        &mut exclusive_fd,
        compression,
        Some(card.block.size_bytes),
        verify,
        |update| {
            if let Ok(line) = encode_event_line(&HelperEvent::Progress(update)) {
                let _ = writeln!(out, "{line}");
                let _ = out.flush();
            }
        },
    )?;
    if has_customizations(customization) {
        // Apply customization through the exact same O_EXCL descriptor before dropping it.
        apply_customization_to_file(&mut exclusive_fd, customization)?;
    }
    Ok(report)
}

#[cfg(not(target_os = "linux"))]
#[allow(clippy::too_many_arguments)]
fn write_physical_sd_exclusive(
    _src_file: &mut File,
    _device_path: &std::path::Path,
    _compression: Compression,
    _uncompressed_bytes: u64,
    _expected_token: &str,
    _verify: bool,
    _customization: &Customization,
    _out: &mut dyn Write,
) -> Result<WriteReport> {
    Err(ImagerError::UnsupportedTarget(
        "exclusive physical SD card writing is currently implemented on Linux".into(),
    ))
}

fn is_running_elevated() -> bool {
    if std::env::var_os("PKEXEC_UID").is_some() || std::env::var_os("SUDO_UID").is_some() {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("Uid:") {
                    // Format: Uid:\treal\teffective\tsaved\tfs
                    if rest.split_whitespace().nth(1) == Some("0") {
                        return true;
                    }
                }
            }
        }
    }
    false
}
