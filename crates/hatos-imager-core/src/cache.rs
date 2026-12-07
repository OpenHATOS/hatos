//! HTTPS catalog fetching and SHA-256-verified local image caching.

use std::{
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::{
    ImagerError, Result,
    catalog::{Catalog, validate_sha256_hex},
    writer::{CHUNK_BYTES, ProgressStage, ProgressUpdate, hash_file},
};

/// Maximum accepted remote catalog manifest size (4 MiB).
pub const MAX_CATALOG_BYTES: usize = 4 * 1024 * 1024;

/// Default HTTPS request timeout in seconds.
const REQUEST_TIMEOUT_SECS: u64 = 60;

/// Resolve the default XDG-compliant cache directory for `hatos-imager`.
#[must_use]
pub fn default_cache_dir() -> PathBuf {
    if let Some(xdg) = env::var_os("XDG_CACHE_HOME").filter(|val| !val.is_empty()) {
        return PathBuf::from(xdg).join("hatos-imager");
    }
    if let Some(home) = env::var_os("HOME").filter(|val| !val.is_empty()) {
        return PathBuf::from(home).join(".cache").join("hatos-imager");
    }
    env::temp_dir().join("hatos-imager-cache")
}

/// Local SHA-256-addressed cache for downloaded images.
#[derive(Debug, Clone)]
pub struct ImageCache {
    root: PathBuf,
}

impl ImageCache {
    /// Create a cache rooted at `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Return the cache root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Compute the deterministic cache file path for a verified SHA-256 digest.
    ///
    /// # Errors
    /// Returns [`ImagerError::InvalidInput`] if `sha256` is not a valid 64-hex
    /// digest.
    pub fn path_for_sha256(&self, sha256: &str, extension: &str) -> Result<PathBuf> {
        validate_sha256_hex(sha256)?;
        let normalized = sha256.to_ascii_lowercase();
        let clean_ext = extension.trim_start_matches('.');
        let filename = if clean_ext.is_empty() {
            format!("{normalized}.img")
        } else {
            format!("{normalized}.{clean_ext}")
        };
        Ok(self.root.join("images").join(filename))
    }

    /// Store bytes from `reader` into the cache under `expected_sha256`,
    /// verifying the digest before atomically publishing the file.
    ///
    /// If a file with the matching digest already exists in the cache, it is
    /// verified and reused without re-reading `reader`.
    ///
    /// # Errors
    /// Returns [`ImagerError::ChecksumMismatch`] if the stream does not match
    /// `expected_sha256`, or an I/O error if the cache cannot be written.
    pub fn store_verified_stream(
        &self,
        expected_sha256: &str,
        extension: &str,
        total_bytes: Option<u64>,
        reader: &mut impl Read,
        mut on_progress: impl FnMut(ProgressUpdate),
    ) -> Result<PathBuf> {
        let target_path = self.path_for_sha256(expected_sha256, extension)?;
        if target_path.is_file() {
            let existing = hash_file(&target_path, |_| {})?;
            if existing.eq_ignore_ascii_case(expected_sha256) {
                return Ok(target_path);
            }
        }

        let parent = target_path
            .parent()
            .ok_or_else(|| ImagerError::InvalidInput("cache path has no parent".into()))?;
        fs::create_dir_all(parent)?;

        let mut tmp = NamedTempFile::new_in(parent)?;
        let mut buffer = vec![0_u8; CHUNK_BYTES];
        let mut hasher = Sha256::new();
        let mut bytes_done = 0_u64;

        loop {
            let count = reader.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            let chunk = &buffer[..count];
            hasher.update(chunk);
            tmp.write_all(chunk)?;
            bytes_done += count as u64;
            on_progress(ProgressUpdate {
                stage: ProgressStage::Downloading,
                bytes_done,
                total_bytes: total_bytes.unwrap_or(bytes_done),
            });
        }

        tmp.as_file().sync_all()?;
        let actual = encode_hex(&hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected_sha256) {
            return Err(ImagerError::ChecksumMismatch {
                expected: expected_sha256.to_ascii_lowercase(),
                actual,
            });
        }

        tmp.persist(&target_path).map_err(|err| err.error)?;
        Ok(target_path)
    }

    /// Download a remote HTTPS image and store it in the cache only if its
    /// SHA-256 matches `expected_sha256`.
    ///
    /// # Errors
    /// Returns an error if `url` is not `https://`, the network transfer fails,
    /// or the downloaded bytes do not match `expected_sha256`.
    pub fn download_https(
        &self,
        url: &str,
        expected_sha256: &str,
        extension: &str,
        on_progress: impl FnMut(ProgressUpdate),
    ) -> Result<PathBuf> {
        ensure_https(url)?;
        let target_path = self.path_for_sha256(expected_sha256, extension)?;
        if target_path.is_file() {
            let existing = hash_file(&target_path, |_| {})?;
            if existing.eq_ignore_ascii_case(expected_sha256) {
                return Ok(target_path);
            }
        }

        let agent = https_agent();
        let response = agent
            .get(url)
            .call()
            .map_err(|err| ImagerError::InvalidInput(format!("HTTPS download failed: {err}")))?;
        let total_bytes = response
            .headers()
            .get("content-length")
            .and_then(|val| val.to_str().ok())
            .and_then(|text| text.parse::<u64>().ok());
        let mut reader = response.into_body().into_reader();
        self.store_verified_stream(
            expected_sha256,
            extension,
            total_bytes,
            &mut reader,
            on_progress,
        )
    }
}

/// Fetch and validate a remote TOML or JSON [`Catalog`] over HTTPS.
///
/// # Errors
/// Returns an error if `url` does not use `https://`, the request fails, the
/// response exceeds [`MAX_CATALOG_BYTES`], or catalog validation fails.
pub fn fetch_catalog_https(url: &str) -> Result<Catalog> {
    ensure_https(url)?;
    let agent = https_agent();
    let response = agent
        .get(url)
        .call()
        .map_err(|err| ImagerError::InvalidInput(format!("HTTPS catalog fetch failed: {err}")))?;
    let mut reader = response
        .into_body()
        .into_reader()
        .take((MAX_CATALOG_BYTES + 1) as u64);
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    if bytes.len() > MAX_CATALOG_BYTES {
        return Err(ImagerError::InvalidInput(format!(
            "remote catalog exceeds {MAX_CATALOG_BYTES} byte limit"
        )));
    }
    let text = String::from_utf8(bytes)
        .map_err(|err| ImagerError::InvalidInput(format!("catalog is not valid UTF-8: {err}")))?;
    let ext = Path::new(url).extension();
    if ext.is_some_and(|e| e.eq_ignore_ascii_case("json")) {
        Catalog::from_json(&text)
    } else if ext.is_some_and(|e| e.eq_ignore_ascii_case("toml")) {
        Catalog::from_toml(&text)
    } else {
        Catalog::from_toml(&text).or_else(|_| Catalog::from_json(&text))
    }
}

/// Verify that `url` uses the `https://` scheme.
///
/// # Errors
/// Returns [`ImagerError::InvalidInput`] for any non-HTTPS URL.
pub fn ensure_https(url: &str) -> Result<()> {
    if !url.starts_with("https://") {
        return Err(ImagerError::InvalidInput(format!(
            "remote URL must use https:// (got {url:?})"
        )));
    }
    Ok(())
}

fn https_agent() -> ureq::Agent {
    let provider = Arc::new(rustls_rustcrypto::provider());
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(provider)
        .root_certs(ureq::tls::RootCerts::WebPki)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(Duration::from_secs(REQUEST_TIMEOUT_SECS)))
        .build()
        .into()
}

fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}
