//! Shared host-side media creation engine for HATOS.
//!
//! `hatos-imager-core` contains the UI-independent domain logic shared by
//! `hatos-imager-cli` and the planned Iced `hatos-imager-gui` frontend:
//!
//! - [`targets`]: multi-target hardware registry (`rpi3b-sd` first, extensible
//!   to additional boards and transports)
//! - [`catalog`]: validated TOML/JSON image catalogs and workspace discovery
//! - [`device`]: deterministic destination safety evaluation and Linux
//!   `/dev/disk/by-id/` discovery
//! - [`plan`]: inspectable pre-flight [`plan::FlashPlan`] and opt-in
//!   customization metadata
//! - [`writer`]: streaming SHA-256 hashing, raw writes, and readback
//!   verification with structured progress events

pub mod cache;
pub mod catalog;
pub mod customize;
pub mod device;
pub mod helper;
pub mod plan;
pub mod rpi_sd;
pub mod targets;
pub mod writer;

use std::{fmt, io};

/// Result alias using [`ImagerError`].
pub type Result<T> = std::result::Result<T, ImagerError>;

/// Errors returned by `hatos-imager-core` operations.
#[derive(Debug)]
pub enum ImagerError {
    /// Underlying operating-system I/O error.
    Io(io::Error),
    /// Invalid configuration, manifest, or user argument.
    InvalidInput(String),
    /// Requested target does not exist or is not yet implemented.
    UnsupportedTarget(String),
    /// Destination device failed one or more safety checks.
    UnsafeDevice(Vec<String>),
    /// Computed SHA-256 digest did not match the expected value.
    ChecksumMismatch {
        /// Expected hexadecimal SHA-256 digest.
        expected: String,
        /// Observed hexadecimal SHA-256 digest.
        actual: String,
    },
}

impl fmt::Display for ImagerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::UnsupportedTarget(msg) => write!(f, "unsupported target: {msg}"),
            Self::UnsafeDevice(reasons) => {
                write!(
                    f,
                    "device is not eligible for flashing: {}",
                    reasons.join("; ")
                )
            }
            Self::ChecksumMismatch { expected, actual } => {
                write!(f, "SHA-256 mismatch: expected {expected}, got {actual}")
            }
        }
    }
}

impl std::error::Error for ImagerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for ImagerError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}
