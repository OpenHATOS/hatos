//! CRC-32C (Castagnoli), the checksum behind ext4 `metadata_csum` and jbd2 v2/v3.

const POLY: u32 = 0x82f6_3b78;

const fn table() -> [u32; 256] {
    let mut t = [0_u32; 256];
    let mut i = 0;
    while i < 256 {
        #[expect(clippy::cast_possible_truncation, reason = "i < 256")]
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ POLY } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}

static TABLE: [u32; 256] = table();

/// CRC-32C of `bytes`, continuing from `seed` (library convention: the
/// standard check value is `crc32c(0, b"123456789") == 0xE306_9283`).
///
/// Linux's raw `crc32c_le(seed, ...)`, which ext4 and jbd2 call with
/// `!0`, equals `!crc32c(!seed, ...)`, so ext4's `ext4_chksum(~0, ...)` is
/// `!crc32c(0, ...)`.
#[must_use]
pub fn crc32c(seed: u32, bytes: &[u8]) -> u32 {
    let mut c = !seed;
    for &b in bytes {
        c = TABLE[usize::from(c.to_le_bytes()[0] ^ b)] ^ (c >> 8);
    }
    !c
}

/// Linux's raw `crc32c_le`: no input or output inversion.
#[must_use]
pub fn crc32c_raw(seed: u32, bytes: &[u8]) -> u32 {
    !crc32c(!seed, bytes)
}
