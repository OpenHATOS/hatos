//! Signed release bundle format.
//!
//! ```text
//! "HATOSREL1"                     9 bytes magic
//! manifest_len                    u32 little endian, at most 64 KiB
//! manifest                        JSON bytes
//! signature                       64 bytes, ed25519 over the manifest bytes
//! body                            root image, then firmware A and B for ab2
//! ```
//!
//! The body is the raw image (`encoding` `raw`, the default) or a chunk
//! stream (`encoding` `sparse1`) in which zero runs are not stored:
//! `0x01 u32le len, bytes` is data, `0x02 u64le len` is a run of zeros. The
//! manifest's lengths and SHA-256 digests describe the decoded images. Each
//! section ends at its declared decoded length and starts a fresh chunk stream.

use std::io::{self, Read, Seek, SeekFrom, Write};

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{BundleError, Error, bundle_io};
use crate::{hex, state::Slot};

/// Bundle magic.
pub const MAGIC: &[u8; 9] = b"HATOSREL1";
/// The only supported board.
pub const BOARD: &str = "rpi3b";
/// The root-only A/B disk layout.
pub const LAYOUT: &str = "ab1";
/// A/B disk layout with paired firmware banks.
pub const FIRMWARE_LAYOUT: &str = "ab2";
/// The x86-64 UEFI board identifier.
pub const X86_BOARD: &str = "x86_64";
/// GPT layout with paired EFI and root partitions.
pub const UEFI_LAYOUT: &str = "uefi-ab";

/// Board associated with a supported release layout.
#[must_use]
pub fn layout_board(layout: &str) -> Option<&'static str> {
    match layout {
        LAYOUT | FIRMWARE_LAYOUT => Some(BOARD),
        UEFI_LAYOUT => Some(X86_BOARD),
        _ => None,
    }
}

/// Whether the layout stages a complete FAT image alongside its root.
#[must_use]
pub fn has_firmware_banks(layout: &str) -> bool {
    matches!(layout, FIRMWARE_LAYOUT | UEFI_LAYOUT)
}
/// Largest signed firmware bank.
const MAX_FIRMWARE_BANK: u64 = 256 * 1024 * 1024;
/// Largest accepted manifest.
pub const MAX_MANIFEST: u32 = 64 * 1024;
/// Largest data chunk in a sparse body.
pub const MAX_CHUNK: u32 = 4 * 1024 * 1024;
/// Granularity at which the builder looks for zero runs.
pub const SPARSE_BLOCK: usize = 4096;

const TAG_DATA: u8 = 1;
const TAG_ZERO: u8 = 2;

fn default_encoding() -> String {
    "raw".to_owned()
}

/// Signed release metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Target board identifier.
    pub board: String,
    /// Target disk layout identifier.
    pub layout: String,
    /// Human release version.
    pub version: String,
    /// Monotonic release counter.
    pub generation: u64,
    /// Decoded image length in bytes.
    pub slot_image_len: u64,
    /// Hex SHA-256 of the decoded image.
    pub slot_image_sha256: String,
    /// Smallest slot (bytes) the image may be written to.
    pub min_slot_size: u64,
    /// Hex SHA-256 of `/boot/Image` inside the image.
    pub kernel_sha256: String,
    /// `raw` or `sparse1`.
    #[serde(default = "default_encoding")]
    pub encoding: String,
    /// Full FAT image metadata in physical bank order A, then B.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware: Option<[FirmwareImage; 2]>,
}

/// Signed metadata for a full firmware FAT image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirmwareImage {
    /// Decoded image length in bytes.
    pub len: u64,
    /// Hex SHA-256 of the decoded image.
    pub sha256: String,
}

impl FirmwareImage {
    /// Decode the signed image digest.
    #[must_use]
    pub fn digest(&self) -> Option<[u8; 32]> {
        hex::decode_array(&self.sha256)
    }
}

/// One image in the ordered bundle body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImagePart {
    /// The common ext4 root image.
    Root,
    /// The FAT image for a specific bank.
    Firmware(Slot),
}

impl Manifest {
    /// The image digest as bytes.
    #[must_use]
    pub fn image_digest(&self) -> Option<[u8; 32]> {
        hex::decode_array(&self.slot_image_sha256)
    }

    fn validate(&self) -> Result<(), BundleError> {
        let board = layout_board(&self.layout)
            .ok_or_else(|| BundleError::WrongLayout(self.layout.clone()))?;
        if self.board != board {
            return Err(BundleError::WrongBoard(self.board.clone()));
        }
        match (self.layout.as_str(), &self.firmware) {
            (LAYOUT, None) => {}
            (FIRMWARE_LAYOUT | UEFI_LAYOUT, Some([a, b]))
                if (4096..=MAX_FIRMWARE_BANK).contains(&a.len)
                    && a.len.is_multiple_of(512)
                    && a.len == b.len
                    && a.digest().is_some()
                    && b.digest().is_some() => {}
            _ => {
                return Err(BundleError::ManifestInvalid(
                    "invalid firmware bank metadata".into(),
                ));
            }
        }
        if self.encoding != "raw" && self.encoding != "sparse1" {
            return Err(BundleError::UnsupportedEncoding(self.encoding.clone()));
        }
        let invalid = |why: &str| Err(BundleError::ManifestInvalid(why.to_owned()));
        if self.version.is_empty() || self.version.len() > 64 {
            return invalid("version must be 1 to 64 bytes");
        }
        if self.image_digest().is_none() {
            return invalid("slot_image_sha256 must be 64 hex digits");
        }
        if hex::decode_array::<32>(&self.kernel_sha256).is_none() {
            return invalid("kernel_sha256 must be 64 hex digits");
        }
        if self.slot_image_len < 4096 {
            return invalid("slot_image_len is too small for an ext4 image");
        }
        if self.min_slot_size < self.slot_image_len {
            return invalid("min_slot_size is smaller than slot_image_len");
        }
        Ok(())
    }
}

/// Parse a hex public key file (64 hex digits, surrounding whitespace allowed).
///
/// # Errors
/// The text is not a valid ed25519 public key.
pub fn parse_public_key(text: &str) -> Result<VerifyingKey, Error> {
    let raw = hex::decode_array::<32>(text.trim())
        .ok_or_else(|| Error::Refused("trusted key is not 64 hex digits".into()))?;
    VerifyingKey::from_bytes(&raw)
        .map_err(|_| Error::Refused("trusted key is not a valid ed25519 public key".into()))
}

/// Parse a hex private seed file (64 hex digits).
///
/// # Errors
/// The text is not 64 hex digits.
pub fn parse_signing_key(text: &str) -> Result<SigningKey, Error> {
    let seed = hex::decode_array::<32>(text.trim())
        .ok_or_else(|| Error::Refused("signing key is not 64 hex digits".into()))?;
    Ok(SigningKey::from_bytes(&seed))
}

fn read_exact_bundle(r: &mut impl Read, buf: &mut [u8]) -> Result<(), BundleError> {
    r.read_exact(buf).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            BundleError::Truncated
        } else {
            BundleError::ManifestInvalid(format!("read failed: {e}"))
        }
    })
}

/// A bundle whose header (magic, signature, manifest) has been verified.
pub struct VerifiedBundle<R> {
    manifest: Manifest,
    inner: R,
}

impl<R: Read> VerifiedBundle<R> {
    /// Read and verify the header. Nothing is trusted until the signature
    /// over the exact manifest bytes verifies; board, layout and field checks
    /// follow. No image byte is consumed.
    ///
    /// # Errors
    /// Any [`BundleError`] for the header.
    pub fn open(mut reader: R, trusted: &VerifyingKey) -> Result<Self, BundleError> {
        let mut magic = [0_u8; 9];
        read_exact_bundle(&mut reader, &mut magic)?;
        if &magic != MAGIC {
            return Err(BundleError::BadMagic);
        }
        let mut len = [0_u8; 4];
        read_exact_bundle(&mut reader, &mut len)?;
        let len = u32::from_le_bytes(len);
        if len == 0 || len > MAX_MANIFEST {
            return Err(BundleError::ManifestTooLarge(len));
        }
        let mut bytes = vec![0_u8; len as usize];
        read_exact_bundle(&mut reader, &mut bytes)?;
        let mut sig = [0_u8; 64];
        read_exact_bundle(&mut reader, &mut sig)?;
        trusted
            .verify_strict(&bytes, &Signature::from_bytes(&sig))
            .map_err(|_| BundleError::BadSignature)?;
        let manifest: Manifest = serde_json::from_slice(&bytes)
            .map_err(|e| BundleError::ManifestInvalid(e.to_string()))?;
        manifest.validate()?;
        Ok(Self {
            manifest,
            inner: reader,
        })
    }

    /// The verified manifest.
    #[must_use]
    pub const fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Decode and verify each signed image, rejecting trailing bytes after the last.
    /// The sink must keep the images inactive until the entire stream verifies.
    /// # Errors
    /// A sink error, invalid framing, bad length or digest, or I/O error.
    pub fn stream(
        mut self,
        mut sink: impl FnMut(ImagePart, u64, &[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let sparse = self.manifest.encoding == "sparse1";
        stream_image(
            &mut self.inner,
            sparse,
            self.manifest.slot_image_len,
            self.manifest.image_digest(),
            self.manifest.firmware.is_none(),
            |offset, bytes| sink(ImagePart::Root, offset, bytes),
        )?;
        if let Some(banks) = &self.manifest.firmware {
            for (slot, bank) in [Slot::A, Slot::B].into_iter().zip(banks) {
                stream_image(
                    &mut self.inner,
                    sparse,
                    bank.len,
                    bank.digest(),
                    slot == Slot::B,
                    |offset, bytes| sink(ImagePart::Firmware(slot), offset, bytes),
                )?;
            }
        }
        Ok(())
    }
}

enum Chunk {
    Idle,
    Data(u64),
    Zero(u64),
}

/// Decodes one section into the raw image, enforcing the declared length.
struct ImageReader<R> {
    inner: R,
    sparse: bool,
    total: u64,
    produced: u64,
    last: bool,
    chunk: Chunk,
}

impl<R: Read> ImageReader<R> {
    fn truncated(e: &io::Error) -> io::Error {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            bundle_io(BundleError::Truncated)
        } else {
            io::Error::new(e.kind(), e.to_string())
        }
    }

    fn next_chunk(&mut self) -> io::Result<()> {
        if !self.sparse {
            self.chunk = Chunk::Data(self.total - self.produced);
            return Ok(());
        }
        let mut tag = [0_u8; 1];
        self.inner
            .read_exact(&mut tag)
            .map_err(|e| Self::truncated(&e))?;
        let left = self.total - self.produced;
        match tag[0] {
            TAG_DATA => {
                let mut n = [0_u8; 4];
                self.inner
                    .read_exact(&mut n)
                    .map_err(|e| Self::truncated(&e))?;
                let n = u32::from_le_bytes(n);
                if n == 0 || n > MAX_CHUNK || u64::from(n) > left {
                    return Err(bundle_io(BundleError::BadChunk(format!(
                        "data chunk of {n} bytes with {left} left"
                    ))));
                }
                self.chunk = Chunk::Data(u64::from(n));
            }
            TAG_ZERO => {
                let mut n = [0_u8; 8];
                self.inner
                    .read_exact(&mut n)
                    .map_err(|e| Self::truncated(&e))?;
                let n = u64::from_le_bytes(n);
                if n == 0 || n > left {
                    return Err(bundle_io(BundleError::BadChunk(format!(
                        "zero run of {n} bytes with {left} left"
                    ))));
                }
                self.chunk = Chunk::Zero(n);
            }
            other => {
                return Err(bundle_io(BundleError::BadChunk(format!(
                    "unknown chunk tag {other}"
                ))));
            }
        }
        Ok(())
    }
}

impl<R: Read> Read for ImageReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.produced == self.total {
            if self.last && self.inner.read(&mut [0])? != 0 {
                return Err(bundle_io(BundleError::TrailingData));
            }
            return Ok(0);
        }
        if matches!(self.chunk, Chunk::Idle) {
            self.next_chunk()?;
        }
        let cap = buf.len();
        let want = |left: u64| usize::try_from(left).map_or(cap, |l| l.min(cap));
        let n = match &mut self.chunk {
            Chunk::Data(left) => {
                let n = self
                    .inner
                    .read(&mut buf[..want(*left)])
                    .map_err(|e| Self::truncated(&e))?;
                if n == 0 {
                    return Err(bundle_io(BundleError::Truncated));
                }
                *left -= n as u64;
                n
            }
            Chunk::Zero(left) => {
                let n = want(*left);
                buf[..n].fill(0);
                *left -= n as u64;
                n
            }
            Chunk::Idle => unreachable!("a chunk was just loaded"),
        };
        if matches!(self.chunk, Chunk::Data(0) | Chunk::Zero(0)) {
            self.chunk = Chunk::Idle;
        }
        self.produced += n as u64;
        Ok(n)
    }
}

fn stream_image(
    reader: &mut impl Read,
    sparse: bool,
    len: u64,
    expected: Option<[u8; 32]>,
    last: bool,
    mut sink: impl FnMut(u64, &[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut image = ImageReader {
        inner: reader,
        sparse,
        total: len,
        produced: 0,
        last,
        chunk: Chunk::Idle,
    };
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; 64 * 1024];
    let mut offset = 0_u64;
    loop {
        let n = image.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        sink(offset, &buf[..n])?;
        offset += n as u64;
    }
    if offset != len {
        return Err(BundleError::LengthMismatch {
            expected: len,
            actual: offset,
        }
        .into());
    }
    let digest: [u8; 32] = hasher.finalize().into();
    if Some(digest) != expected {
        return Err(BundleError::DigestMismatch.into());
    }
    Ok(())
}

/// Inputs for [`build_bundle`] besides the key and the image.
#[derive(Debug, Clone)]
pub struct BuildParams {
    /// Release version string.
    pub version: String,
    /// Monotonic release counter.
    pub generation: u64,
    /// Smallest slot size; defaults to the image length.
    pub min_slot_size: Option<u64>,
    /// SHA-256 of the kernel inside the image.
    pub kernel_sha256: [u8; 32],
    /// Use the sparse body encoding.
    pub sparse: bool,
}

fn read_block(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            m => n += m,
        }
    }
    Ok(n)
}

/// Build and sign a bundle from a raw slot image.
///
/// # Errors
/// I/O failure or an image too small to be a filesystem.
pub fn build_bundle<I: Read + Seek, W: Write>(
    out: &mut W,
    key: &SigningKey,
    params: &BuildParams,
    image: &mut I,
) -> io::Result<Manifest> {
    build(out, key, params, image, None, LAYOUT)
}

/// Build a paired release containing the common root and both banks' FAT images.
/// # Errors
/// Image sizes are invalid or reading, signing or writing fails.
pub fn build_firmware_bundle<I: Read + Seek, W: Write>(
    out: &mut W,
    key: &SigningKey,
    params: &BuildParams,
    root: &mut I,
    firmware: &mut [I; 2],
) -> io::Result<Manifest> {
    build(out, key, params, root, Some(firmware), FIRMWARE_LAYOUT)
}

/// Build a paired x86-64 UEFI release with both banks' FAT images.
///
/// # Errors
/// Image sizes are invalid or reading, signing or writing fails.
pub fn build_uefi_bundle<I: Read + Seek, W: Write>(
    out: &mut W,
    key: &SigningKey,
    params: &BuildParams,
    root: &mut I,
    firmware: &mut [I; 2],
) -> io::Result<Manifest> {
    build(out, key, params, root, Some(firmware), UEFI_LAYOUT)
}

fn describe_image(image: &mut (impl Read + Seek)) -> io::Result<FirmwareImage> {
    image.seek(SeekFrom::Start(0))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    let mut len = 0;
    loop {
        let n = read_block(image, &mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        len += n as u64;
    }
    image.seek(SeekFrom::Start(0))?;
    Ok(FirmwareImage {
        len,
        sha256: hex::encode(&hasher.finalize()),
    })
}

fn build<I: Read + Seek>(
    out: &mut impl Write,
    key: &SigningKey,
    params: &BuildParams,
    image: &mut I,
    mut firmware: Option<&mut [I; 2]>,
    layout: &str,
) -> io::Result<Manifest> {
    let root = describe_image(image)?;
    let firmware_info = if let Some([a, b]) = firmware.as_deref_mut() {
        Some([describe_image(a)?, describe_image(b)?])
    } else {
        None
    };
    let manifest = Manifest {
        board: layout_board(layout)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unknown release layout"))?
            .to_owned(),
        layout: layout.to_owned(),
        version: params.version.clone(),
        generation: params.generation,
        slot_image_len: root.len,
        slot_image_sha256: root.sha256,
        min_slot_size: params.min_slot_size.unwrap_or(root.len),
        kernel_sha256: hex::encode(&params.kernel_sha256),
        encoding: if params.sparse { "sparse1" } else { "raw" }.to_owned(),
        firmware: firmware_info,
    };
    manifest
        .validate()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let bytes = serde_json::to_vec(&manifest).map_err(io::Error::other)?;
    out.write_all(MAGIC)?;
    out.write_all(
        &u32::try_from(bytes.len())
            .map_err(io::Error::other)?
            .to_le_bytes(),
    )?;
    out.write_all(&bytes)?;
    out.write_all(&key.sign(&bytes).to_bytes())?;
    let images = core::iter::once(image).chain(firmware.into_iter().flatten());
    for part in images {
        if params.sparse {
            write_sparse(out, part)?;
        } else {
            io::copy(part, out)?;
        }
    }
    Ok(manifest)
}

fn write_sparse(out: &mut impl Write, image: &mut impl Read) -> io::Result<()> {
    let mut block = [0_u8; SPARSE_BLOCK];
    let mut data: Vec<u8> = Vec::new();
    let mut zeros = 0_u64;
    let flush_data = |out: &mut dyn Write, data: &mut Vec<u8>| -> io::Result<()> {
        if !data.is_empty() {
            out.write_all(&[TAG_DATA])?;
            out.write_all(
                &u32::try_from(data.len())
                    .map_err(io::Error::other)?
                    .to_le_bytes(),
            )?;
            out.write_all(data)?;
            data.clear();
        }
        Ok(())
    };
    loop {
        let n = read_block(image, &mut block)?;
        if n == 0 {
            break;
        }
        if block[..n].iter().all(|b| *b == 0) {
            flush_data(out, &mut data)?;
            zeros += n as u64;
        } else {
            if zeros > 0 {
                out.write_all(&[TAG_ZERO])?;
                out.write_all(&zeros.to_le_bytes())?;
                zeros = 0;
            }
            data.extend_from_slice(&block[..n]);
            if data.len() >= MAX_CHUNK as usize - SPARSE_BLOCK {
                flush_data(out, &mut data)?;
            }
        }
    }
    flush_data(out, &mut data)?;
    if zeros > 0 {
        out.write_all(&[TAG_ZERO])?;
        out.write_all(&zeros.to_le_bytes())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    pub(crate) fn key() -> SigningKey {
        SigningKey::from_bytes(&[7_u8; 32])
    }

    pub(crate) fn sample_image(len: usize) -> Vec<u8> {
        let mut v = vec![0_u8; len];
        for (i, b) in v.iter_mut().enumerate().take(8192) {
            *b = (i % 249) as u8 + 1;
        }
        let tail = len - 4096;
        v[tail..].fill(0xaa);
        v
    }

    pub(crate) fn bundle(image: &[u8], sparse: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let params = BuildParams {
            version: "1.2.3".into(),
            generation: 5,
            min_slot_size: None,
            kernel_sha256: [9; 32],
            sparse,
        };
        build_bundle(&mut out, &key(), &params, &mut Cursor::new(image)).unwrap();
        out
    }

    fn decode(bytes: &[u8]) -> Result<Vec<u8>, Error> {
        let b = VerifiedBundle::open(Cursor::new(bytes), &key().verifying_key())?;
        let mut out = Vec::new();
        b.stream(|_, _, d| {
            out.extend_from_slice(d);
            Ok(())
        })?;
        Ok(out)
    }

    fn bundle_error(r: Result<Vec<u8>, Error>) -> BundleError {
        match r {
            Err(Error::Bundle(e)) => e,
            other => panic!("expected a bundle error, got {other:?}"),
        }
    }

    #[test]
    fn valid_bundles_round_trip_raw_and_sparse() {
        let image = sample_image(64 * 1024);
        for sparse in [false, true] {
            let b = bundle(&image, sparse);
            assert_eq!(decode(&b).unwrap(), image, "sparse={sparse}");
        }
        assert!(bundle(&image, true).len() < bundle(&image, false).len());
    }

    #[test]
    fn paired_bundle_authenticates_each_bank_and_rejects_crossed_or_truncated_sections() {
        let root = sample_image(16 * 1024);
        let bank_a = vec![0; 8192];
        let bank_b = vec![42; 8192];
        for sparse in [true, false] {
            let mut out = Vec::new();
            let manifest = build_firmware_bundle(
                &mut out,
                &key(),
                &BuildParams {
                    version: "2.0".into(),
                    generation: 7,
                    min_slot_size: None,
                    kernel_sha256: [1; 32],
                    sparse,
                },
                &mut Cursor::new(root.as_slice()),
                &mut [
                    Cursor::new(bank_a.as_slice()),
                    Cursor::new(bank_b.as_slice()),
                ],
            )
            .unwrap();
            assert_eq!(manifest.layout, FIRMWARE_LAYOUT);
            let mut decoded = [Vec::new(), Vec::new(), Vec::new()];
            VerifiedBundle::open(out.as_slice(), &key().verifying_key())
                .unwrap()
                .stream(|part, offset, bytes| {
                    let dest = &mut decoded[match part {
                        ImagePart::Root => 0,
                        ImagePart::Firmware(Slot::A) => 1,
                        ImagePart::Firmware(Slot::B) => 2,
                    }];
                    assert_eq!(offset, dest.len() as u64);
                    dest.extend_from_slice(bytes);
                    Ok(())
                })
                .unwrap();
            assert_eq!(decoded, [root.clone(), bank_a.clone(), bank_b.clone()]);
            assert_eq!(
                bundle_error(decode(&out[..out.len() - 1])),
                BundleError::Truncated
            );
            out.push(0);
            assert_eq!(bundle_error(decode(&out)), BundleError::TrailingData);
            out.pop();
            *out.last_mut().unwrap() ^= 1;
            assert_eq!(bundle_error(decode(&out)), BundleError::DigestMismatch);

            if !sparse {
                let bank_len = bank_a.len();
                let offset = out.len() - 2 * bank_len;
                out[offset..].rotate_left(bank_len);
                assert_eq!(bundle_error(decode(&out)), BundleError::DigestMismatch);
            }
        }
    }

    #[test]
    fn sparse_handles_a_partial_final_block_of_zeros() {
        let mut image = sample_image(4096 * 3 + 100);
        let len = image.len();
        image[len - 100..].fill(0);
        assert_eq!(decode(&bundle(&image, true)).unwrap(), image);
    }

    #[test]
    fn truncated_bundles_are_rejected_at_every_stage() {
        let b = bundle(&sample_image(16 * 1024), true);
        for cut in [0, 5, 12, 40, 100, b.len() - 1] {
            let e = bundle_error(decode(&b[..cut]));
            assert_eq!(e, BundleError::Truncated, "cut at {cut}");
        }
    }

    #[test]
    fn truncated_raw_body_is_rejected() {
        let b = bundle(&sample_image(16 * 1024), false);
        assert_eq!(
            bundle_error(decode(&b[..b.len() - 10])),
            BundleError::Truncated
        );
    }

    #[test]
    fn bad_magic_and_oversized_manifest() {
        let mut b = bundle(&sample_image(8192), false);
        b[0] = b'X';
        assert_eq!(bundle_error(decode(&b)), BundleError::BadMagic);
        let mut b = bundle(&sample_image(8192), false);
        b[9..13].copy_from_slice(&(MAX_MANIFEST + 1).to_le_bytes());
        assert!(matches!(
            bundle_error(decode(&b)),
            BundleError::ManifestTooLarge(_)
        ));
    }

    #[test]
    fn bad_signature_is_rejected() {
        let b = bundle(&sample_image(8192), false);
        let other = SigningKey::from_bytes(&[8_u8; 32]).verifying_key();
        let err = VerifiedBundle::open(Cursor::new(&b), &other).err();
        assert_eq!(err, Some(BundleError::BadSignature));
        // A flipped manifest byte also fails the signature.
        let mut tampered = b.clone();
        tampered[20] ^= 1;
        assert_eq!(bundle_error(decode(&tampered)), BundleError::BadSignature);
    }

    fn signed_with(edit: impl FnOnce(&mut Manifest), image: &[u8]) -> Vec<u8> {
        let good = bundle(image, false);
        let mlen = u32::from_le_bytes(good[9..13].try_into().unwrap()) as usize;
        let mut manifest: Manifest = serde_json::from_slice(&good[13..13 + mlen]).unwrap();
        edit(&mut manifest);
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let mut out = MAGIC.to_vec();
        out.extend((bytes.len() as u32).to_le_bytes());
        out.extend(&bytes);
        out.extend(key().sign(&bytes).to_bytes());
        out.extend(&good[13 + mlen + 64..]);
        out
    }

    #[test]
    fn wrong_board_layout_and_encoding_are_rejected() {
        let image = sample_image(8192);
        let b = signed_with(|m| m.board = "rpi4".into(), &image);
        assert_eq!(
            bundle_error(decode(&b)),
            BundleError::WrongBoard("rpi4".into())
        );
        let b = signed_with(|m| m.layout = "single".into(), &image);
        assert_eq!(
            bundle_error(decode(&b)),
            BundleError::WrongLayout("single".into())
        );
        let b = signed_with(|m| m.layout = UEFI_LAYOUT.into(), &image);
        assert_eq!(
            bundle_error(decode(&b)),
            BundleError::WrongBoard(BOARD.into())
        );
        let b = signed_with(|m| m.board = X86_BOARD.into(), &image);
        assert_eq!(
            bundle_error(decode(&b)),
            BundleError::WrongBoard(X86_BOARD.into())
        );
        let b = signed_with(|m| m.encoding = "zstd".into(), &image);
        assert_eq!(
            bundle_error(decode(&b)),
            BundleError::UnsupportedEncoding("zstd".into())
        );
    }

    #[test]
    fn invalid_manifest_fields_are_rejected() {
        let image = sample_image(8192);
        for edit in [
            (|m: &mut Manifest| m.slot_image_sha256 = "zz".into()) as fn(&mut Manifest),
            |m| m.kernel_sha256 = "00".into(),
            |m| m.version = String::new(),
            |m| m.slot_image_len = 10,
            |m| m.min_slot_size = 1,
        ] {
            let b = signed_with(edit, &image);
            assert!(matches!(
                bundle_error(decode(&b)),
                BundleError::ManifestInvalid(_)
            ));
        }
    }

    #[test]
    fn digest_and_length_mismatch_are_rejected() {
        let image = sample_image(8192);
        let b = signed_with(|m| m.slot_image_sha256 = "00".repeat(32), &image);
        assert_eq!(bundle_error(decode(&b)), BundleError::DigestMismatch);
        // Declared longer than the body: the stream ends early.
        let b = signed_with(
            |m| {
                m.slot_image_len += 4096;
                m.min_slot_size += 4096;
            },
            &image,
        );
        assert_eq!(bundle_error(decode(&b)), BundleError::Truncated);
        // Declared shorter than the body: bytes are left over.
        let b = signed_with(|m| m.slot_image_len -= 4096, &image);
        assert_eq!(bundle_error(decode(&b)), BundleError::TrailingData);
    }

    #[test]
    fn corrupted_body_fails_the_digest() {
        let mut b = bundle(&sample_image(16 * 1024), false);
        let last = b.len() - 1;
        b[last] ^= 0xff;
        assert_eq!(bundle_error(decode(&b)), BundleError::DigestMismatch);
    }

    #[test]
    fn trailing_data_is_rejected() {
        let mut b = bundle(&sample_image(8192), false);
        b.push(0);
        assert_eq!(bundle_error(decode(&b)), BundleError::TrailingData);
    }

    #[test]
    fn malformed_sparse_chunks_are_rejected() {
        let image = sample_image(8192);
        let good = bundle(&image, true);
        let mlen = u32::from_le_bytes(good[9..13].try_into().unwrap()) as usize;
        let body = 13 + mlen + 64;
        let mut unknown = good.clone();
        unknown[body] = 9;
        assert!(matches!(
            bundle_error(decode(&unknown)),
            BundleError::BadChunk(_)
        ));
        let mut zero_len = good.clone();
        zero_len[body] = TAG_ZERO;
        zero_len[body + 1..body + 9].fill(0);
        assert!(matches!(
            bundle_error(decode(&zero_len)),
            BundleError::BadChunk(_)
        ));
        let mut huge = good;
        huge[body] = TAG_DATA;
        huge[body + 1..body + 5].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            bundle_error(decode(&huge)),
            BundleError::BadChunk(_)
        ));
    }

    #[test]
    fn key_parsing() {
        let k = key();
        let public = hex::encode(&k.verifying_key().to_bytes());
        assert_eq!(
            parse_public_key(&format!("{public}\n")).unwrap(),
            k.verifying_key()
        );
        assert!(parse_public_key("abcd").is_err());
        let seed = hex::encode(&k.to_bytes());
        assert_eq!(parse_signing_key(&seed).unwrap().to_bytes(), k.to_bytes());
        assert!(parse_signing_key("nothex").is_err());
    }
}
