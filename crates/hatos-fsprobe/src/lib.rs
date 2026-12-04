//! Dependency-free, C-free filesystem probes for HATOS volumes.
//!
//! One implementation reads the ext4 primary superblock (label, UUID,
//! geometry, state, feature masks, `metadata_csum` checksum) and the first
//! journal superblock's incompat mask, plus the FAT32 and swap labels. The host
//! image builder (`hatos-image`) and the guest mounter (`hatos-mount`) share it,
//! so both agree on what a HATOS volume is.

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

mod crc32c;
mod ext4;
#[cfg(feature = "std")]
mod fat;
#[cfg(feature = "std")]
mod swap;

pub use crc32c::{crc32c, crc32c_raw};
pub use ext4::{Ext4Super, seal_superblock};
#[cfg(feature = "std")]
pub use ext4::{Jbd2Super, ext4_journal_incompat, ext4_journal_super, seal_journal_superblock};
#[cfg(feature = "std")]
pub use fat::fat_label;
#[cfg(feature = "std")]
pub use swap::swap_label;

use alloc::{borrow::ToOwned, string::String};
use core::fmt;
#[cfg(feature = "std")]
use std::{fs::File, io, os::unix::fs::FileExt};

/// Why a probe failed; each variant names the failed check.
#[derive(Debug)]
pub enum ProbeError {
    /// Reading the device failed.
    #[cfg(feature = "std")]
    Io(io::Error),
    /// A magic number or signature is missing.
    BadSignature(&'static str),
    /// A checksum does not match.
    Checksum(&'static str),
    /// A field has an impossible value.
    Corrupt(&'static str),
    /// The structure is valid but outside what the probe reads.
    Unsupported(&'static str),
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(feature = "std")]
            Self::Io(e) => write!(f, "read failed: {e}"),
            Self::BadSignature(m) | Self::Checksum(m) | Self::Corrupt(m) | Self::Unsupported(m) => {
                f.write_str(m)
            }
        }
    }
}

impl core::error::Error for ProbeError {}

#[cfg(feature = "std")]
impl From<io::Error> for ProbeError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Positioned reads, the only device access the probes need.
#[cfg(feature = "std")]
pub trait ReadAt {
    /// Fill `buf` from byte `offset`, or fail.
    ///
    /// # Errors
    /// Any I/O error, including a short read.
    fn read_exact_at_offset(&mut self, buf: &mut [u8], offset: u64) -> io::Result<()>;
}

#[cfg(feature = "std")]
impl ReadAt for File {
    fn read_exact_at_offset(&mut self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        self.read_exact_at(buf, offset)
    }
}

#[cfg(feature = "std")]
impl ReadAt for &File {
    fn read_exact_at_offset(&mut self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        self.read_exact_at(buf, offset)
    }
}

#[cfg(feature = "std")]
impl ReadAt for &[u8] {
    fn read_exact_at_offset(&mut self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        let start = usize::try_from(offset).map_err(|_| io::ErrorKind::UnexpectedEof)?;
        let end = start
            .checked_add(buf.len())
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(self.get(start..end).ok_or(io::ErrorKind::UnexpectedEof)?);
        Ok(())
    }
}

#[cfg(feature = "std")]
impl ReadAt for Vec<u8> {
    fn read_exact_at_offset(&mut self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        self.as_slice().read_exact_at_offset(buf, offset)
    }
}

/// Decode a NUL- or space-padded on-disk label.
pub(crate) fn label_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end])
        .trim_end_matches(' ')
        .to_owned()
}

pub(crate) fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

pub(crate) fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

#[cfg(feature = "std")]
pub(crate) fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

#[cfg(all(test, feature = "std"))]
mod tests;
