//! Error types shared by the release crate.

use std::{fmt, io};

use crate::env::EnvError;

/// Why a release bundle was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BundleError {
    /// The stream does not start with `HATOSREL1`.
    BadMagic,
    /// The stream ended early.
    Truncated,
    /// The manifest length field exceeds the limit.
    ManifestTooLarge(u32),
    /// The ed25519 signature does not verify against the trusted key.
    BadSignature,
    /// The manifest is not valid JSON or has invalid fields.
    ManifestInvalid(String),
    /// The release is for a different board.
    WrongBoard(String),
    /// The release is for a different disk layout.
    WrongLayout(String),
    /// Unknown body encoding.
    UnsupportedEncoding(String),
    /// The body length differs from `slot_image_len`.
    LengthMismatch {
        /// Length promised by the manifest.
        expected: u64,
        /// Length found in the body.
        actual: u64,
    },
    /// The body SHA-256 differs from `slot_image_sha256`.
    DigestMismatch,
    /// Bytes follow the declared end of the body.
    TrailingData,
    /// A sparse chunk is malformed.
    BadChunk(String),
    /// The image does not fit the target slot.
    Oversized {
        /// Bytes the release needs.
        needed: u64,
        /// Bytes the slot offers.
        available: u64,
    },
}

impl fmt::Display for BundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic => f.write_str("not a HATOS release (bad magic)"),
            Self::Truncated => f.write_str("release is truncated"),
            Self::ManifestTooLarge(n) => write!(f, "manifest too large ({n} bytes)"),
            Self::BadSignature => f.write_str("release signature is not valid for the trusted key"),
            Self::ManifestInvalid(why) => write!(f, "invalid manifest: {why}"),
            Self::WrongBoard(b) => write!(f, "release is for board {b:?}, not this board"),
            Self::WrongLayout(l) => write!(f, "release is for layout {l:?}, not this layout"),
            Self::UnsupportedEncoding(e) => write!(f, "unsupported image encoding {e:?}"),
            Self::LengthMismatch { expected, actual } => {
                write!(
                    f,
                    "image length {actual} differs from manifest length {expected}"
                )
            }
            Self::DigestMismatch => f.write_str("image SHA-256 differs from the manifest"),
            Self::TrailingData => f.write_str("data follows the end of the image"),
            Self::BadChunk(why) => write!(f, "bad image chunk: {why}"),
            Self::Oversized { needed, available } => {
                write!(f, "image needs {needed} bytes but the slot has {available}")
            }
        }
    }
}

impl std::error::Error for BundleError {}

/// Any failure of an update operation.
#[derive(Debug)]
pub enum Error {
    /// Device or file I/O failed.
    Io(io::Error),
    /// The release was rejected.
    Bundle(BundleError),
    /// The boot environment is unusable.
    Env(EnvError),
    /// The signed release was already confirmed or attempted.
    NotNewer,
    /// A state rule refused the operation.
    Refused(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::Bundle(e) => e.fmt(f),
            Self::Env(e) => write!(f, "boot environment: {e}"),
            Self::NotNewer => f.write_str("no newer release"),
            Self::Refused(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Error {}

impl From<BundleError> for Error {
    fn from(e: BundleError) -> Self {
        Self::Bundle(e)
    }
}

impl From<EnvError> for Error {
    fn from(e: EnvError) -> Self {
        Self::Env(e)
    }
}

impl From<io::Error> for Error {
    /// A bundle error that travelled through `io::Read` comes back typed.
    fn from(e: io::Error) -> Self {
        if let Some(inner) = e.get_ref().and_then(|i| i.downcast_ref::<BundleError>()) {
            return Self::Bundle(inner.clone());
        }
        Self::Io(e)
    }
}

/// Wrap a bundle error so it can cross an `io::Read` boundary.
pub(crate) fn bundle_io(e: BundleError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e)
}
