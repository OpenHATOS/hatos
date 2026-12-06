//! Streaming image hashing, decompression, raw writing, and readback verification.

use std::{
    fmt::Write as _,
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{ImagerError, Result, catalog::Compression};

/// Transfer chunk size (1 MiB) for streaming writes and verification.
pub const CHUNK_BYTES: usize = 1024 * 1024;

/// High-level stage of a download, hashing, writing, or verification job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProgressStage {
    /// Downloading a remote image artifact into the verified local cache.
    Downloading,
    /// Computing the SHA-256 digest of the source image.
    Hashing,
    /// Streaming image bytes to the destination.
    Writing,
    /// Flushing OS caches to the underlying media.
    Syncing,
    /// Reading back the written range and verifying its SHA-256 digest.
    Verifying,
    /// Operation finished successfully.
    Complete,
}

/// Structured progress event emitted during long-running I/O operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressUpdate {
    /// Current pipeline stage.
    pub stage: ProgressStage,
    /// Bytes processed so far in this stage.
    pub bytes_done: u64,
    /// Total bytes expected in this stage (may equal `bytes_done` when streaming compressed input).
    pub total_bytes: u64,
}

/// Summary returned after writing (and optionally verifying) an image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteReport {
    /// Number of uncompressed bytes written to the destination.
    pub bytes_written: u64,
    /// Lowercase hexadecimal SHA-256 of the uncompressed image bytes written.
    pub source_sha256: String,
    /// Lowercase hexadecimal SHA-256 read back from the destination, if verified.
    pub verified_sha256: Option<String>,
    /// `true` when readback verification ran and matched `source_sha256`.
    pub verified: bool,
}

/// Summary returned by standalone readback verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyReport {
    /// Number of uncompressed bytes compared.
    pub bytes_verified: u64,
    /// Source image SHA-256 digest.
    pub source_sha256: String,
    /// Destination prefix SHA-256 digest.
    pub destination_sha256: String,
    /// `true` when both digests match.
    pub matched: bool,
}

/// Compute the lowercase hexadecimal SHA-256 digest of a file.
///
/// # Errors
/// Returns an I/O error if the file cannot be opened or read.
pub fn hash_file(path: &Path, mut on_progress: impl FnMut(ProgressUpdate)) -> Result<String> {
    let mut file = File::open(path)?;
    let total_bytes = file.metadata()?.len();
    hash_reader(
        &mut file,
        total_bytes,
        ProgressStage::Hashing,
        &mut on_progress,
    )
}

/// Stream a raw uncompressed image from `source` to `destination`, flushing and
/// optionally performing full readback SHA-256 verification.
///
/// # Errors
/// Returns an error if either path cannot be opened, I/O fails, or readback
/// verification detects a checksum mismatch.
pub fn write_raw_image(
    source: &Path,
    destination: &Path,
    verify: bool,
    on_progress: impl FnMut(ProgressUpdate),
) -> Result<WriteReport> {
    write_image(source, destination, Compression::Raw, verify, on_progress)
}

/// Validate that `destination` is safe for a `local-image` target: rejects
/// symlinks, block/character devices, directories, FIFOs, sockets, and any
/// path or hard-link alias resolving to `source`.
///
/// # Errors
/// Returns [`ImagerError::InvalidInput`] or [`ImagerError::UnsafeDevice`] if
/// `destination` is not a safe distinct regular file path.
pub fn validate_local_destination(source: &Path, destination: &Path) -> Result<()> {
    if source == destination {
        return Err(ImagerError::InvalidInput(
            "source image path and destination file path must be different".into(),
        ));
    }
    if destination
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(ImagerError::InvalidInput(format!(
            "local-image destination {} must not contain parent directory traversal ('..')",
            destination.display()
        )));
    }
    if let (Ok(canon_src), Ok(canon_dst)) = (
        std::fs::canonicalize(source),
        std::fs::canonicalize(destination),
    ) && canon_src == canon_dst
    {
        return Err(ImagerError::InvalidInput(
            "source image path and destination file path resolve to the same file".into(),
        ));
    }
    if let Ok(dst_meta) = std::fs::symlink_metadata(destination) {
        let ft = dst_meta.file_type();
        if ft.is_symlink() {
            return Err(ImagerError::UnsafeDevice(vec![format!(
                "local-image destination {} must not be a symlink",
                destination.display()
            )]));
        }
        if !ft.is_file() {
            return Err(ImagerError::UnsafeDevice(vec![format!(
                "local-image destination {} must be a regular file, not a device or directory",
                destination.display()
            )]));
        }
        if let Ok(src_meta) = std::fs::metadata(source)
            && same_file_identity(&src_meta, &dst_meta)
        {
            return Err(ImagerError::InvalidInput(
                "source image path and destination file path refer to the same file".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn same_file_identity(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_file_identity(_a: &std::fs::Metadata, _b: &std::fs::Metadata) -> bool {
    false
}

/// Safely open a `local-image` regular file destination after verifying it is
/// not a symlink, block device, or alias to `source`.
///
/// # Errors
/// Returns an error if validation fails or the file cannot be opened.
pub fn open_local_destination(source: &Path, destination: &Path) -> Result<File> {
    validate_local_destination(source, destination)?;
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // O_NOFOLLOW (0x20000 on x86_64/aarch64 Linux) prevents symlink races.
        opts.custom_flags(0x20000);
    }
    let file = opts.open(destination)?;
    let dst_meta = file.metadata()?;
    if !dst_meta.is_file() {
        return Err(ImagerError::UnsafeDevice(vec![format!(
            "local-image destination {} is not a regular file",
            destination.display()
        )]));
    }
    Ok(file)
}

/// Compute the uncompressed byte length and lowercase hexadecimal SHA-256 of an
/// already-opened source `File` descriptor, leaving the cursor at offset 0.
///
/// # Errors
/// Returns an error if the file is empty, uses an unsupported compression
/// format, or I/O fails.
pub fn inspect_open_image(
    src_file: &mut File,
    compression: Compression,
    mut on_progress: impl FnMut(ProgressUpdate),
) -> Result<(u64, String)> {
    let file_len = src_file.metadata()?.len();
    if file_len == 0 {
        return Err(ImagerError::InvalidInput("source image is empty".into()));
    }
    src_file.seek(SeekFrom::Start(0))?;
    let (bytes, digest) = match compression {
        Compression::Raw => {
            let digest = hash_reader(src_file, file_len, ProgressStage::Hashing, &mut on_progress)?;
            (file_len, digest)
        }
        Compression::Gzip => {
            let mut decoder = GzDecoder::new(&*src_file);
            hash_reader_counted(&mut decoder, ProgressStage::Hashing, &mut on_progress)?
        }
        Compression::Xz | Compression::Zstd => {
            return Err(ImagerError::InvalidInput(format!(
                "streaming decompression for {compression:?} is not yet enabled (use .img or .img.gz)"
            )));
        }
    };
    if bytes == 0 {
        return Err(ImagerError::InvalidInput(
            "decompressed image is empty".into(),
        ));
    }
    src_file.seek(SeekFrom::Start(0))?;
    Ok((bytes, digest))
}

/// Compute the uncompressed byte length and lowercase hexadecimal SHA-256 of
/// `source` without opening any destination device.
///
/// # Errors
/// Returns an error if the file cannot be read, is empty, or uses an
/// unsupported compression format.
pub fn inspect_image_stream(
    source: &Path,
    compression: Compression,
    on_progress: impl FnMut(ProgressUpdate),
) -> Result<(u64, String)> {
    let mut src_file = File::open(source)?;
    inspect_open_image(&mut src_file, compression, on_progress)
}

/// Stream an image from an already-opened source `File` into an already-opened
/// read/write destination `File` descriptor, enforcing an optional `max_bytes`
/// ceiling and performing readback verification through the same destination fd.
///
/// # Errors
/// Returns an error if the image is empty, exceeds `max_bytes`, I/O fails, or
/// readback verification detects a checksum mismatch.
pub fn write_open_image_to_file(
    src_file: &mut File,
    dst: &mut File,
    compression: Compression,
    max_bytes: Option<u64>,
    verify: bool,
    mut on_progress: impl FnMut(ProgressUpdate),
) -> Result<WriteReport> {
    let file_len = src_file.metadata()?.len();
    if file_len == 0 {
        return Err(ImagerError::InvalidInput("source image is empty".into()));
    }
    src_file.seek(SeekFrom::Start(0))?;
    dst.seek(SeekFrom::Start(0))?;

    let (bytes_written, source_sha256) = match compression {
        Compression::Raw => {
            stream_and_hash(src_file, dst, Some(file_len), max_bytes, &mut on_progress)?
        }
        Compression::Gzip => {
            let mut decoder = GzDecoder::new(&*src_file);
            stream_and_hash(&mut decoder, dst, None, max_bytes, &mut on_progress)?
        }
        Compression::Xz | Compression::Zstd => {
            return Err(ImagerError::InvalidInput(format!(
                "streaming decompression for {compression:?} is not yet enabled (use .img or .img.gz)"
            )));
        }
    };

    if bytes_written == 0 {
        return Err(ImagerError::InvalidInput(
            "decompressed image is empty".into(),
        ));
    }

    on_progress(ProgressUpdate {
        stage: ProgressStage::Syncing,
        bytes_done: bytes_written,
        total_bytes: bytes_written,
    });
    dst.flush()?;
    dst.sync_all()?;

    let verified_sha256 = if verify {
        dst.seek(SeekFrom::Start(0))?;
        let digest = hash_exact_prefix(
            dst,
            bytes_written,
            ProgressStage::Verifying,
            &mut on_progress,
        )?;
        if digest != source_sha256 {
            return Err(ImagerError::ChecksumMismatch {
                expected: source_sha256,
                actual: digest,
            });
        }
        Some(digest)
    } else {
        None
    };

    on_progress(ProgressUpdate {
        stage: ProgressStage::Complete,
        bytes_done: bytes_written,
        total_bytes: bytes_written,
    });

    Ok(WriteReport {
        bytes_written,
        source_sha256,
        verified_sha256,
        verified: verify,
    })
}

/// Stream an image (raw `.img` or gzip `.img.gz`) from `source` into an
/// already-opened read/write destination `File` descriptor, enforcing an
/// optional `max_bytes` ceiling and performing readback verification through
/// the same descriptor.
///
/// # Errors
/// Returns an error if the image is empty, exceeds `max_bytes`, I/O fails, or
/// readback verification detects a checksum mismatch.
pub fn write_image_to_file(
    source: &Path,
    dst: &mut File,
    compression: Compression,
    max_bytes: Option<u64>,
    verify: bool,
    on_progress: impl FnMut(ProgressUpdate),
) -> Result<WriteReport> {
    let mut src_file = File::open(source)?;
    write_open_image_to_file(
        &mut src_file,
        dst,
        compression,
        max_bytes,
        verify,
        on_progress,
    )
}

/// Stream an image (raw `.img` or gzip `.img.gz`) from `source` to
/// `destination`, computing the uncompressed SHA-256 on the fly and optionally
/// verifying the written range on readback.
///
/// # Errors
/// Returns an error if the compression format is unsupported, the source is
/// empty, I/O fails, or readback verification detects a checksum mismatch.
pub fn write_image(
    source: &Path,
    destination: &Path,
    compression: Compression,
    verify: bool,
    on_progress: impl FnMut(ProgressUpdate),
) -> Result<WriteReport> {
    let mut src_file = File::open(source)?;
    let mut dst = open_local_destination(source, destination)?;
    write_open_image_to_file(
        &mut src_file,
        &mut dst,
        compression,
        None,
        verify,
        on_progress,
    )
}

/// Compare the SHA-256 of a raw `source` image against the prefix of
/// `destination`.
///
/// # Errors
/// Returns an error if either file cannot be read, if `destination` is shorter
/// than `source`, or if the digests do not match.
pub fn verify_raw_image(
    source: &Path,
    destination: &Path,
    on_progress: impl FnMut(ProgressUpdate),
) -> Result<VerifyReport> {
    verify_image(source, destination, Compression::Raw, on_progress)
}

/// Compare the uncompressed SHA-256 of `source` (raw or `.gz`) against the
/// matching byte prefix of `destination`.
///
/// # Errors
/// Returns an error if the compression format is unsupported, either file
/// cannot be read, `destination` is shorter than the uncompressed source, or
/// the digests do not match.
pub fn verify_image(
    source: &Path,
    destination: &Path,
    compression: Compression,
    mut on_progress: impl FnMut(ProgressUpdate),
) -> Result<VerifyReport> {
    let src_file = File::open(source)?;
    let file_len = src_file.metadata()?.len();
    let (total_bytes, source_sha256) = match compression {
        Compression::Raw => {
            let mut reader = src_file;
            let digest = hash_reader(
                &mut reader,
                file_len,
                ProgressStage::Hashing,
                &mut on_progress,
            )?;
            (file_len, digest)
        }
        Compression::Gzip => {
            let mut decoder = GzDecoder::new(src_file);
            hash_reader_counted(&mut decoder, ProgressStage::Hashing, &mut on_progress)?
        }
        Compression::Xz | Compression::Zstd => {
            return Err(ImagerError::InvalidInput(format!(
                "verification for {compression:?} is not yet enabled (use .img or .img.gz)"
            )));
        }
    };

    if total_bytes == 0 {
        return Err(ImagerError::InvalidInput(format!(
            "decompressed image {} is empty",
            source.display()
        )));
    }

    let mut dst = File::open(destination)?;
    let destination_sha256 = hash_exact_prefix(
        &mut dst,
        total_bytes,
        ProgressStage::Verifying,
        &mut on_progress,
    )?;
    let matched = source_sha256 == destination_sha256;
    if !matched {
        return Err(ImagerError::ChecksumMismatch {
            expected: source_sha256,
            actual: destination_sha256,
        });
    }

    on_progress(ProgressUpdate {
        stage: ProgressStage::Complete,
        bytes_done: total_bytes,
        total_bytes,
    });

    Ok(VerifyReport {
        bytes_verified: total_bytes,
        source_sha256,
        destination_sha256,
        matched,
    })
}

fn stream_and_hash(
    reader: &mut impl Read,
    writer: &mut impl Write,
    known_total: Option<u64>,
    max_bytes: Option<u64>,
    on_progress: &mut impl FnMut(ProgressUpdate),
) -> Result<(u64, String)> {
    let mut buffer = vec![0_u8; CHUNK_BYTES];
    let mut hasher = Sha256::new();
    let mut bytes_written = 0_u64;

    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        let next_total = bytes_written.saturating_add(count as u64);
        if let Some(limit) = max_bytes
            && next_total > limit
        {
            return Err(ImagerError::UnsafeDevice(vec![format!(
                "expanded image exceeds destination capacity ({limit} bytes)"
            )]));
        }
        let chunk = &buffer[..count];
        hasher.update(chunk);
        writer.write_all(chunk)?;
        bytes_written = next_total;
        on_progress(ProgressUpdate {
            stage: ProgressStage::Writing,
            bytes_done: bytes_written,
            total_bytes: known_total.unwrap_or(bytes_written),
        });
    }

    Ok((bytes_written, encode_hex(&hasher.finalize())))
}

fn hash_reader(
    reader: &mut impl Read,
    total_bytes: u64,
    stage: ProgressStage,
    on_progress: &mut impl FnMut(ProgressUpdate),
) -> Result<String> {
    let mut buffer = vec![0_u8; CHUNK_BYTES];
    let mut hasher = Sha256::new();
    let mut bytes_done = 0_u64;
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
        bytes_done += count as u64;
        on_progress(ProgressUpdate {
            stage,
            bytes_done,
            total_bytes,
        });
    }
    Ok(encode_hex(&hasher.finalize()))
}

fn hash_reader_counted(
    reader: &mut impl Read,
    stage: ProgressStage,
    on_progress: &mut impl FnMut(ProgressUpdate),
) -> Result<(u64, String)> {
    let mut buffer = vec![0_u8; CHUNK_BYTES];
    let mut hasher = Sha256::new();
    let mut bytes_done = 0_u64;
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
        bytes_done += count as u64;
        on_progress(ProgressUpdate {
            stage,
            bytes_done,
            total_bytes: bytes_done,
        });
    }
    Ok((bytes_done, encode_hex(&hasher.finalize())))
}

fn hash_exact_prefix(
    reader: &mut impl Read,
    expected_bytes: u64,
    stage: ProgressStage,
    on_progress: &mut impl FnMut(ProgressUpdate),
) -> Result<String> {
    let mut buffer = vec![0_u8; CHUNK_BYTES];
    let mut hasher = Sha256::new();
    let mut remaining = expected_bytes;
    let mut bytes_done = 0_u64;
    while remaining > 0 {
        let to_read = usize::try_from(remaining).map_or(CHUNK_BYTES, |rem| rem.min(CHUNK_BYTES));
        let count = reader.read(&mut buffer[..to_read])?;
        if count == 0 {
            return Err(ImagerError::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "destination ended early after {bytes_done} bytes (expected {expected_bytes})"
                ),
            )));
        }
        hasher.update(&buffer[..count]);
        bytes_done += count as u64;
        remaining -= count as u64;
        on_progress(ProgressUpdate {
            stage,
            bytes_done,
            total_bytes: expected_bytes,
        });
    }
    Ok(encode_hex(&hasher.finalize()))
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}
