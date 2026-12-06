//! `HBT1` framed CRC32 UART recovery upload protocol (`loadhbt`).
//!
//! Wire-compatible with `hatos-uartboot`'s `L` (load) command:
//! - Sync magic: `b"HBT1"`
//! - Load header (16 bytes): `[addr: u64 LE][len: u32 LE][expected_crc32: u32 LE]`
//! - Chunks of up to `4096` bytes, acknowledging each chunk with `b'K'`, then
//!   verifying IEEE CRC32 against `expected_crc32`.

use crate::{env::crc32_ieee, fs::is_valid_load_range};

/// 4-byte sync magic sent by the host uploader (`scripts/deploy-pi3.py`).
pub const SYNC_MAGIC: [u8; 4] = *b"HBT1";
/// Maximum bytes per acknowledged chunk.
pub const CHUNK_SIZE: usize = 4096;
/// Minimum allowed load address (512 KiB, protecting spin tables).
pub const MIN_LOAD_ADDR: u64 = 0x0008_0000;

/// Parsed `HBT1` load-command header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HbtLoadHeader {
    /// Destination physical RAM address.
    pub addr: u64,
    /// Payload length in bytes.
    pub len: u32,
    /// Expected IEEE CRC32 over the payload.
    pub expected_crc: u32,
}

impl HbtLoadHeader {
    /// Decode a 16-byte little-endian `HBT1` load header.
    #[must_use]
    pub fn from_le_bytes(raw: &[u8; 16]) -> Self {
        let addr = u64::from_le_bytes([
            raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
        ]);
        let len = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
        let expected_crc = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]);
        Self {
            addr,
            len,
            expected_crc,
        }
    }

    /// Return whether `[addr, addr + len)` is a valid non-empty RAM range outside `hatos-boot`.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        self.len != 0
            && self.addr >= MIN_LOAD_ADDR
            && is_valid_load_range(self.addr, self.len as u64)
    }
}

/// Verify received payload bytes against `header.expected_crc`, returning `(ok, actual_crc)`.
#[must_use]
pub fn verify_payload(header: HbtLoadHeader, payload: &[u8]) -> (bool, u32) {
    let actual = crc32_ieee(payload);
    (
        actual == header.expected_crc && payload.len() == header.len as usize,
        actual,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_validates_and_verifies_hbt1_load_header() {
        let payload = b"HATOS-UART-RECOVERY-PAYLOAD";
        let crc = crc32_ieee(payload);
        let mut raw = [0u8; 16];
        raw[0..8].copy_from_slice(&0x0008_0000u64.to_le_bytes());
        raw[8..12].copy_from_slice(&(u32::try_from(payload.len()).expect("len")).to_le_bytes());
        raw[12..16].copy_from_slice(&crc.to_le_bytes());

        let hdr = HbtLoadHeader::from_le_bytes(&raw);
        assert!(hdr.is_valid());
        assert_eq!(verify_payload(hdr, payload), (true, crc));

        // Corrupt 1 byte -> CRC mismatch.
        let mut bad = *payload;
        bad[0] ^= 0xff;
        assert!(!verify_payload(hdr, &bad).0);

        // Reject loading onto hatos-boot at 0x0400_0000 or below 0x80000.
        let bad_boot = HbtLoadHeader {
            addr: 0x0400_0000,
            len: 64,
            expected_crc: 0,
        };
        assert!(!bad_boot.is_valid());
        let bad_low = HbtLoadHeader {
            addr: 0x1000,
            len: 64,
            expected_crc: 0,
        };
        assert!(!bad_low.is_valid());
    }
}
