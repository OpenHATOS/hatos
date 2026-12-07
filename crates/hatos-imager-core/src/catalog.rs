//! Image catalog parsing, validation, and workspace discovery.
//!
//! Supports both HATOS-native TOML catalogs and JSON manifests (compatible in
//! spirit with `os_list.json`).

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{ImagerError, Result};

/// Supported image compression formats.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Compression {
    /// Uncompressed raw disk image (`.img`).
    #[default]
    Raw,
    /// Gzip-compressed image (`.img.gz`).
    Gzip,
    /// XZ-compressed image (`.img.xz`).
    Xz,
    /// Zstandard-compressed image (`.img.zst`).
    Zstd,
}

impl Compression {
    /// Infer compression format from a file path extension.
    #[must_use]
    pub fn detect_from_path(path: &Path) -> Self {
        match path.extension().and_then(|ext| ext.to_str()) {
            Some("gz" | "gzip") => Self::Gzip,
            Some("xz") => Self::Xz,
            Some("zst" | "zstd") => Self::Zstd,
            _ => Self::Raw,
        }
    }
}

/// Where an image payload is obtained from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ImageSource {
    /// Local file on the host filesystem.
    LocalFile {
        /// Path to the local image file.
        path: PathBuf,
    },
    /// Remote HTTPS URL (verified by SHA-256 before writing).
    RemoteUrl {
        /// HTTPS URL of the image artifact.
        url: String,
    },
}

/// One installable image entry in a [`Catalog`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageEntry {
    /// Stable identifier within the catalog.
    pub id: String,
    /// Human-readable image name.
    pub name: String,
    /// Short description of what the image contains.
    pub description: String,
    /// Target identifier (must match a [`crate::targets::TargetProfile::id`]).
    pub target_id: String,
    /// Release or build version label.
    pub version: String,
    /// Payload compression format.
    #[serde(default)]
    pub compression: Compression,
    /// Uncompressed image size in bytes, if known.
    pub size_bytes: Option<u64>,
    /// Expected lowercase hexadecimal SHA-256 of the uncompressed image, if known.
    pub sha256: Option<String>,
    /// Location of the image payload.
    pub source: ImageSource,
}

/// Declarative list of images available to `hatos-imager`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    /// Manifest schema version (currently `1`).
    pub schema_version: u32,
    /// Available images in display order.
    pub images: Vec<ImageEntry>,
}

impl Catalog {
    /// Parse and validate a catalog from TOML text.
    ///
    /// # Errors
    /// Returns [`ImagerError::InvalidInput`] if TOML parsing or schema
    /// validation fails.
    pub fn from_toml(text: &str) -> Result<Self> {
        let catalog: Self = toml::from_str(text)
            .map_err(|err| ImagerError::InvalidInput(format!("invalid TOML catalog: {err}")))?;
        catalog.validate()?;
        Ok(catalog)
    }

    /// Parse and validate a catalog from JSON text.
    ///
    /// # Errors
    /// Returns [`ImagerError::InvalidInput`] if JSON parsing or schema
    /// validation fails.
    pub fn from_json(text: &str) -> Result<Self> {
        let catalog: Self = serde_json::from_str(text)
            .map_err(|err| ImagerError::InvalidInput(format!("invalid JSON catalog: {err}")))?;
        catalog.validate()?;
        Ok(catalog)
    }

    /// Load a catalog from a `.toml` or `.json` file on disk.
    ///
    /// # Errors
    /// Returns an I/O or validation error if the file cannot be read or parsed.
    pub fn load_file(path: &Path) -> Result<Self> {
        if path
            .components()
            .any(|component| component == std::path::Component::ParentDir)
        {
            return Err(ImagerError::InvalidInput(format!(
                "catalog path {} must not contain parent directory traversal ('..')",
                path.display()
            )));
        }
        let text = fs::read_to_string(path)?;
        match path.extension().and_then(|ext| ext.to_str()) {
            Some("json") => Self::from_json(&text),
            Some("toml") => Self::from_toml(&text),
            _ => Self::from_toml(&text).or_else(|_| Self::from_json(&text)),
        }
    }

    /// Build a default local catalog rooted at `workspace_root`.
    ///
    /// Inspects `build/hatos-sd.img` so developers working inside a HATOS
    /// checkout immediately see their freshly built SD image.
    #[must_use]
    pub fn default_for_workspace(workspace_root: &Path) -> Self {
        let sd_image = workspace_root.join("build").join("hatos-sd.img");
        let size_bytes = fs::metadata(&sd_image).ok().map(|meta| meta.len());
        let description = if size_bytes.is_some() {
            "Locally built HATOS SD card image ready for Raspberry Pi 3 B or QEMU.".to_owned()
        } else {
            "Local HATOS SD image (run `just sd-image-pi` to build build/hatos-sd.img).".to_owned()
        };
        Self {
            schema_version: 1,
            images: vec![
                ImageEntry {
                    id: "hatos-rpi3b-local".into(),
                    name: "HATOS (Local Build — Raspberry Pi 3 B)".into(),
                    description,
                    target_id: "rpi3b-sd".into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                    compression: Compression::Raw,
                    size_bytes,
                    sha256: None,
                    source: ImageSource::LocalFile {
                        path: sd_image.clone(),
                    },
                },
                ImageEntry {
                    id: "hatos-local-image".into(),
                    name: "HATOS (Local Build — File / QEMU Target)".into(),
                    description:
                        "Copy and verify build/hatos-sd.img into a local raw image destination."
                            .into(),
                    target_id: "local-image".into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                    compression: Compression::Raw,
                    size_bytes,
                    sha256: None,
                    source: ImageSource::LocalFile { path: sd_image },
                },
            ],
        }
    }

    /// Filter catalog entries matching a specific `target_id`.
    #[must_use]
    pub fn images_for_target(&self, target_id: &str) -> Vec<&ImageEntry> {
        self.images
            .iter()
            .filter(|entry| entry.target_id == target_id)
            .collect()
    }

    /// Validate schema invariants on every catalog entry.
    ///
    /// # Errors
    /// Returns [`ImagerError::InvalidInput`] on unsupported schema versions,
    /// empty identifiers, insecure remote URLs, or malformed SHA-256 digests.
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != 1 {
            return Err(ImagerError::InvalidInput(format!(
                "unsupported catalog schema_version {} (expected 1)",
                self.schema_version
            )));
        }
        for entry in &self.images {
            if entry.id.trim().is_empty() {
                return Err(ImagerError::InvalidInput(
                    "catalog image entry has an empty id".into(),
                ));
            }
            if entry.name.trim().is_empty() {
                return Err(ImagerError::InvalidInput(format!(
                    "catalog image '{}' has an empty name",
                    entry.id
                )));
            }
            if entry.target_id.trim().is_empty() {
                return Err(ImagerError::InvalidInput(format!(
                    "catalog image '{}' has an empty target_id",
                    entry.id
                )));
            }
            if let Some(hash) = &entry.sha256 {
                validate_sha256_hex(hash)?;
            }
            if let ImageSource::RemoteUrl { url } = &entry.source
                && !url.starts_with("https://")
            {
                return Err(ImagerError::InvalidInput(format!(
                    "catalog image '{}' remote URL must use https://",
                    entry.id
                )));
            }
        }
        Ok(())
    }
}

/// Validate that `digest` is a 64-character hexadecimal SHA-256 string.
///
/// # Errors
/// Returns [`ImagerError::InvalidInput`] if the length or characters are invalid.
pub fn validate_sha256_hex(digest: &str) -> Result<()> {
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(ImagerError::InvalidInput(format!(
            "expected a 64-character hexadecimal SHA-256 digest, got {digest:?}"
        )));
    }
    Ok(())
}
