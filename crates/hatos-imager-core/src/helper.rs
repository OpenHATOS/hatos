//! Privilege-separated helper protocol (NDJSON over stdin/stdout).
//!
//! Unprivileged frontends (such as `hatos-imager-gui`) serialize a
//! [`HelperRequest`] to stdin of an elevated `hatos-imager internal-write-helper`
//! process and read newline-delimited [`HelperEvent`] JSON records from stdout.

use std::{io::Write, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::{
    ImagerError, Result,
    catalog::Compression,
    customize::{apply_customization, has_customizations},
    device::discover_devices,
    plan::{Customization, PlanRequest, build_plan, resolve_implemented_target},
    rpi_sd::inspect_physical_sd,
    targets::{MediaKind, TargetRegistry},
    writer::{ProgressUpdate, WriteReport, write_image},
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

    if target.media_kind == MediaKind::SdCard
        && let Some(expected_token) = &request.approval_token
    {
        let summary = inspect_physical_sd(&request.device_path, false)?;
        if summary.approval_token != *expected_token {
            return Err(ImagerError::UnsafeDevice(vec![format!(
                "card approval token mismatch (expected {expected_token}, live device is {})",
                summary.approval_token
            )]));
        }
        if !summary.busy_uses.is_empty() {
            return Err(ImagerError::UnsafeDevice(summary.busy_uses));
        }
    }

    let compression = request
        .compression
        .unwrap_or_else(|| Compression::detect_from_path(&request.image_path));
    let expected_for_plan = if compression == Compression::Raw {
        request.expected_sha256.as_deref()
    } else {
        None
    };

    let plan = build_plan(
        &registry,
        &PlanRequest {
            target_id: &request.target_id,
            image_path: &request.image_path,
            device_path: &request.device_path,
            expected_sha256: expected_for_plan,
            device_candidate: candidate,
            verify: request.verify,
            customization: request.customization.clone(),
        },
    )?;

    let report = write_image(
        &plan.image_path,
        &plan.device_path,
        compression,
        plan.verify,
        |update| {
            if let Ok(line) = encode_event_line(&HelperEvent::Progress(update)) {
                let _ = writeln!(out, "{line}");
                let _ = out.flush();
            }
        },
    )?;

    if let Some(expected) = &request.expected_sha256
        && !expected.eq_ignore_ascii_case(&report.source_sha256)
    {
        return Err(ImagerError::ChecksumMismatch {
            expected: expected.to_ascii_lowercase(),
            actual: report.source_sha256,
        });
    }

    if has_customizations(&request.customization) {
        apply_customization(&plan.device_path, &request.customization)?;
    }

    Ok(report)
}
