//! U-Boot-compatible CRC32 environment codec.
//!
//! A byte-exact userspace reimplementation of
//! `kernel/crates/hatos-boot/src/env.rs` (HATOS boot selector). The kernel
//! version is `no_std` with fixed tables; this one owns its strings. Layout,
//! limits, CRC and redundant-copy arbitration are identical, and
//! `tests/env_compat.rs` compiles the kernel source next to this module and
//! compares encodings and decodes byte for byte.
//!
//! Redundant block: `[crc32 LE u32][flags u8][k=v\0 ... \0]`, the CRC covering
//! everything after the flags byte (the full zero-padded payload).

/// Maximum number of variables.
pub const MAX_ENV_ENTRIES: usize = 48;
/// Maximum key length in bytes.
pub const MAX_KEY_LEN: usize = 32;
/// Maximum value length in bytes.
pub const MAX_VAL_LEN: usize = 192;

/// Errors from environment decoding and encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvError {
    /// Block too small for a header and terminator.
    BlockTooSmall,
    /// IEEE CRC32 mismatch.
    BadCrc {
        /// CRC stored in the block.
        stored: u32,
        /// CRC computed over the payload.
        computed: u32,
    },
    /// Key empty, too long, or containing `=` or NUL.
    InvalidKey,
    /// Value too long or containing NUL.
    InvalidValue,
    /// More than [`MAX_ENV_ENTRIES`] variables.
    TableFull,
    /// Serialized payload does not fit the block.
    BufferTooSmall,
}

impl std::fmt::Display for EnvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BlockTooSmall => f.write_str("environment block too small"),
            Self::BadCrc { stored, computed } => write!(
                f,
                "bad environment CRC (stored {stored:08x}, computed {computed:08x})"
            ),
            Self::InvalidKey => f.write_str("invalid environment key"),
            Self::InvalidValue => f.write_str("invalid environment value"),
            Self::TableFull => f.write_str("environment table full"),
            Self::BufferTooSmall => f.write_str("environment does not fit its block"),
        }
    }
}

impl std::error::Error for EnvError {}

/// Which redundant copy won arbitration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveCopy {
    /// First copy (raw SD offset `0x20000`, bootenv node offset 0).
    Primary,
    /// Second copy (raw SD offset `0x80000`, bootenv node offset 16384).
    Redundant,
}

/// In-memory environment in insertion order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvStore {
    entries: Vec<(String, String)>,
    flags: u8,
}

impl EnvStore {
    /// Empty environment, generation 0.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Generation counter.
    #[must_use]
    pub const fn flags(&self) -> u8 {
        self.flags
    }

    /// Number of variables.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are no variables.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Look up a value.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Insert or update a variable.
    ///
    /// # Errors
    /// [`EnvError::InvalidKey`], [`EnvError::InvalidValue`] or [`EnvError::TableFull`].
    pub fn set(&mut self, key: &str, val: &str) -> Result<(), EnvError> {
        let kb = key.as_bytes();
        let vb = val.as_bytes();
        if kb.is_empty() || kb.len() > MAX_KEY_LEN || kb.contains(&b'=') || kb.contains(&0) {
            return Err(EnvError::InvalidKey);
        }
        if vb.len() > MAX_VAL_LEN || vb.contains(&0) {
            return Err(EnvError::InvalidValue);
        }
        if let Some(entry) = self.entries.iter_mut().find(|(k, _)| k == key) {
            val.clone_into(&mut entry.1);
            return Ok(());
        }
        if self.entries.len() >= MAX_ENV_ENTRIES {
            return Err(EnvError::TableFull);
        }
        self.entries.push((key.to_owned(), val.to_owned()));
        Ok(())
    }

    /// Remove a variable; `true` if it existed.
    pub fn unset(&mut self, key: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|(k, _)| k != key);
        before != self.entries.len()
    }

    /// Iterate `(key, value)` in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// Decode a single (`redundant == false`) or redundant block.
    ///
    /// # Errors
    /// [`EnvError::BlockTooSmall`], [`EnvError::BadCrc`] or key/value errors.
    pub fn decode(block: &[u8], redundant: bool) -> Result<Self, EnvError> {
        let header_len = if redundant { 5 } else { 4 };
        if block.len() < header_len + 2 {
            return Err(EnvError::BlockTooSmall);
        }
        let stored = u32::from_le_bytes([block[0], block[1], block[2], block[3]]);
        let flags = if redundant { block[4] } else { 0 };
        let payload = &block[header_len..];
        let computed = crc32_ieee(payload);
        if stored != computed {
            return Err(EnvError::BadCrc { stored, computed });
        }
        let mut env = Self::new();
        env.flags = flags;
        let mut pos = 0;
        while pos < payload.len() {
            if payload[pos] == 0 {
                break;
            }
            let end = payload[pos..]
                .iter()
                .position(|&b| b == 0)
                .map_or(payload.len(), |rel| pos + rel);
            if let Ok(line) = std::str::from_utf8(&payload[pos..end])
                && let Some((k, v)) = line.split_once('=')
            {
                env.set(k, v)?;
            }
            pos = end + 1;
        }
        Ok(env)
    }

    /// Encode into `out`, zero-filled, with a fresh CRC. A redundant encode
    /// increments the generation counter (wrapping) first.
    ///
    /// # Errors
    /// [`EnvError::BufferTooSmall`] if the data does not fit `out`.
    pub fn encode(&mut self, out: &mut [u8], redundant: bool) -> Result<(), EnvError> {
        let header_len = if redundant { 5 } else { 4 };
        if out.len() < header_len + 2 {
            return Err(EnvError::BufferTooSmall);
        }
        out.fill(0);
        let payload = &mut out[header_len..];
        let mut pos = 0;
        for (k, v) in self.entries.iter().map(|(k, v)| (k.as_str(), v.as_str())) {
            let needed = k.len() + 1 + v.len() + 1;
            if pos + needed + 1 > payload.len() {
                return Err(EnvError::BufferTooSmall);
            }
            payload[pos..pos + k.len()].copy_from_slice(k.as_bytes());
            pos += k.len();
            payload[pos] = b'=';
            pos += 1;
            payload[pos..pos + v.len()].copy_from_slice(v.as_bytes());
            pos += v.len();
            payload[pos] = 0;
            pos += 1;
        }
        payload[pos] = 0;
        let crc = crc32_ieee(payload);
        out[0..4].copy_from_slice(&crc.to_le_bytes());
        if redundant {
            self.flags = self.flags.wrapping_add(1);
            out[4] = self.flags;
        }
        Ok(())
    }

    /// Pick the authoritative copy of two redundant blocks (U-Boot rules: a
    /// single valid copy wins; of two valid copies the newer modular counter).
    ///
    /// # Errors
    /// The primary copy's error when neither copy is valid.
    pub fn load_redundant(
        primary: &[u8],
        redundant: &[u8],
    ) -> Result<(Self, ActiveCopy), EnvError> {
        match (Self::decode(primary, true), Self::decode(redundant, true)) {
            (Ok(p), Err(_)) => Ok((p, ActiveCopy::Primary)),
            (Err(_), Ok(r)) => Ok((r, ActiveCopy::Redundant)),
            (Err(e), Err(_)) => Err(e),
            (Ok(p), Ok(r)) => {
                if is_newer_flag(r.flags, p.flags) {
                    Ok((r, ActiveCopy::Redundant))
                } else {
                    Ok((p, ActiveCopy::Primary))
                }
            }
        }
    }
}

/// Whether `candidate` is strictly newer than `current` (8-bit wrap-around).
#[must_use]
pub const fn is_newer_flag(candidate: u8, current: u8) -> bool {
    let diff = candidate.wrapping_sub(current);
    diff != 0 && diff < 128
}

/// IEEE 802.3 CRC32 (polynomial `0xedb88320`), as U-Boot `crc32()`.
#[must_use]
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_check_value() {
        assert_eq!(crc32_ieee(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn round_trip_and_crc_rejection() {
        let mut env = EnvStore::new();
        env.set("a", "1").unwrap();
        env.set("b", "2").unwrap();
        let mut block = [0_u8; 256];
        env.encode(&mut block, true).unwrap();
        assert_eq!(env.flags(), 1);
        let back = EnvStore::decode(&block, true).unwrap();
        assert_eq!(back, env);
        block[12] ^= 1;
        assert!(matches!(
            EnvStore::decode(&block, true),
            Err(EnvError::BadCrc { .. })
        ));
    }

    #[test]
    fn validation_and_unset() {
        let mut env = EnvStore::new();
        assert_eq!(env.set("", "x"), Err(EnvError::InvalidKey));
        assert_eq!(env.set("a=b", "x"), Err(EnvError::InvalidKey));
        assert_eq!(env.set("k", &"v".repeat(193)), Err(EnvError::InvalidValue));
        env.set("foo", "1").unwrap();
        assert!(env.unset("foo"));
        assert!(!env.unset("foo"));
        for i in 0..MAX_ENV_ENTRIES {
            env.set(&format!("k{i}"), "v").unwrap();
        }
        assert_eq!(env.set("extra", "v"), Err(EnvError::TableFull));
    }

    #[test]
    fn newer_flag_wraps() {
        assert!(is_newer_flag(0, 0xff));
        assert!(!is_newer_flag(0xff, 0));
        assert!(!is_newer_flag(5, 5));
    }

    #[test]
    fn short_and_oversized_blocks() {
        assert_eq!(
            EnvStore::decode(&[0; 5], true),
            Err(EnvError::BlockTooSmall)
        );
        let mut env = EnvStore::new();
        assert_eq!(env.encode(&mut [0; 4], true), Err(EnvError::BufferTooSmall));
        env.set("key", "value").unwrap();
        assert_eq!(
            env.encode(&mut [0; 10], true),
            Err(EnvError::BufferTooSmall)
        );
    }
}
