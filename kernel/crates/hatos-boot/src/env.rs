//! U-Boot-compatible CRC32 environment store with redundant A/B slot selection.
//!
//! Matches U-Boot's binary MMC environment layout:
//! - Standard block: `[crc32: u32 LE][k=v\0...\0\0]`
//! - Redundant block: `[crc32: u32 LE][flags: u8][k=v\0...\0\0]`
//!
//! Redundant slot selection follows U-Boot's `env_check_redund()` modular
//! counter comparison so a torn write to one copy always leaves the previous
//! valid copy intact.

/// Maximum number of environment variables held in memory.
pub const MAX_ENV_ENTRIES: usize = 48;
/// Maximum key length in bytes.
pub const MAX_KEY_LEN: usize = 32;
/// Maximum value length in bytes.
pub const MAX_VAL_LEN: usize = 192;

/// Errors returned by environment operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvError {
    /// Block is too small to hold the header and terminator.
    BlockTooSmall,
    /// IEEE CRC32 over the payload does not match the stored header checksum.
    BadCrc {
        /// CRC stored in the block header.
        stored: u32,
        /// CRC computed from the payload bytes.
        computed: u32,
    },
    /// Key is empty, too long, or contains `=` or NUL.
    InvalidKey,
    /// Value is too long or contains NUL.
    InvalidValue,
    /// Environment table reached [`MAX_ENV_ENTRIES`].
    TableFull,
    /// Serialized payload does not fit into the target block.
    BufferTooSmall,
}

/// Which redundant environment copy won selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveCopy {
    /// Primary environment copy (for example, MMC offset 128 KiB).
    Primary,
    /// Redundant environment copy (for example, MMC offset 512 KiB).
    Redundant,
}

/// Fixed-capacity `no_std` key-value entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    key: [u8; MAX_KEY_LEN],
    key_len: usize,
    val: [u8; MAX_VAL_LEN],
    val_len: usize,
}

impl Entry {
    const fn empty() -> Self {
        Self {
            key: [0; MAX_KEY_LEN],
            key_len: 0,
            val: [0; MAX_VAL_LEN],
            val_len: 0,
        }
    }

    fn key_str(&self) -> &str {
        core::str::from_utf8(&self.key[..self.key_len]).unwrap_or("")
    }

    fn val_str(&self) -> &str {
        core::str::from_utf8(&self.val[..self.val_len]).unwrap_or("")
    }
}

/// Fixed-capacity in-memory U-Boot environment table.
#[derive(Debug, Clone)]
pub struct EnvStore {
    entries: [Entry; MAX_ENV_ENTRIES],
    count: usize,
    flags: u8,
}

impl Default for EnvStore {
    fn default() -> Self {
        Self::new()
    }
}

impl EnvStore {
    /// Create an empty environment store with generation `0`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: [Entry::empty(); MAX_ENV_ENTRIES],
            count: 0,
            flags: 0,
        }
    }

    /// Current redundant-environment generation byte.
    #[must_use]
    pub const fn flags(&self) -> u8 {
        self.flags
    }

    /// Number of variables currently stored.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.count
    }

    /// Whether the environment has no variables.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Look up a variable value by key.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        for entry in &self.entries[..self.count] {
            if entry.key_str() == key {
                return Some(entry.val_str());
            }
        }
        None
    }

    /// Insert or update a variable.
    ///
    /// # Errors
    ///
    /// Returns [`EnvError::InvalidKey`], [`EnvError::InvalidValue`], or [`EnvError::TableFull`].
    pub fn set(&mut self, key: &str, val: &str) -> Result<(), EnvError> {
        let kb = key.as_bytes();
        let vb = val.as_bytes();
        if kb.is_empty() || kb.len() > MAX_KEY_LEN || kb.contains(&b'=') || kb.contains(&0) {
            return Err(EnvError::InvalidKey);
        }
        if vb.len() > MAX_VAL_LEN || vb.contains(&0) {
            return Err(EnvError::InvalidValue);
        }

        for entry in &mut self.entries[..self.count] {
            if entry.key_str() == key {
                entry.val[..vb.len()].copy_from_slice(vb);
                entry.val_len = vb.len();
                return Ok(());
            }
        }

        if self.count >= MAX_ENV_ENTRIES {
            return Err(EnvError::TableFull);
        }
        let slot = &mut self.entries[self.count];
        slot.key[..kb.len()].copy_from_slice(kb);
        slot.key_len = kb.len();
        slot.val[..vb.len()].copy_from_slice(vb);
        slot.val_len = vb.len();
        self.count += 1;
        Ok(())
    }

    /// Remove a variable if present. Returns `true` if it existed.
    pub fn unset(&mut self, key: &str) -> bool {
        for idx in 0..self.count {
            if self.entries[idx].key_str() == key {
                for shift in idx..self.count - 1 {
                    self.entries[shift] = self.entries[shift + 1];
                }
                self.count -= 1;
                return true;
            }
        }
        false
    }

    /// Iterate over all `(key, value)` pairs in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries[..self.count]
            .iter()
            .map(|e| (e.key_str(), e.val_str()))
    }

    /// Decode a U-Boot environment block (single or redundant).
    ///
    /// When `redundant` is `true`, byte `4` holds the generation counter and the
    /// CRC32 covers `block[5..]`. Otherwise the CRC32 covers `block[4..]`.
    ///
    /// # Errors
    ///
    /// Returns [`EnvError::BlockTooSmall`], [`EnvError::BadCrc`], or key/value errors.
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
            if let Ok(line) = core::str::from_utf8(&payload[pos..end])
                && let Some((k, v)) = line.split_once('=')
            {
                env.set(k, v)?;
            }
            pos = end + 1;
        }

        Ok(env)
    }

    /// Encode this environment into a U-Boot-compatible block, updating its CRC32.
    ///
    /// When `redundant` is `true`, increments the generation counter (`wrapping_add(1)`)
    /// and writes it at byte `4`. Unused tail bytes are zero-filled before computing CRC32.
    ///
    /// # Errors
    ///
    /// Returns [`EnvError::BufferTooSmall`] if the serialized data exceeds `out.len()`.
    pub fn encode(&mut self, out: &mut [u8], redundant: bool) -> Result<(), EnvError> {
        let header_len = if redundant { 5 } else { 4 };
        if out.len() < header_len + 2 {
            return Err(EnvError::BufferTooSmall);
        }

        out.fill(0);
        let payload = &mut out[header_len..];
        let mut pos = 0;
        for (k, v) in self.iter() {
            let needed = k.len() + 1 + v.len() + 1;
            // Reserve 1 extra byte for the trailing double-NUL terminator.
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

    /// Select the authoritative environment from two redundant copies.
    ///
    /// Mirrors U-Boot's redundant environment arbitration:
    /// - If only one copy passes CRC32, select it.
    /// - If both pass CRC32, pick the newer `flags` counter (handling `0xff -> 0x00`
    ///   wrap-around via modular difference).
    /// - If both fail CRC32, return the primary error.
    ///
    /// # Errors
    ///
    /// Returns the primary [`EnvError`] when neither copy has a valid CRC32.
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

/// Return `true` if `candidate` is strictly newer than `current` under U-Boot's
/// 8-bit serial counter wrap-around rules (`0xff -> 0x00`).
#[must_use]
pub const fn is_newer_flag(candidate: u8, current: u8) -> bool {
    let diff = candidate.wrapping_sub(current);
    diff != 0 && diff < 128
}

/// Standard IEEE 802.3 CRC32 (polynomial `0xedb8_8320`, matches U-Boot `crc32()`).
#[must_use]
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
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
    fn crc32_matches_standard_check_value() {
        assert_eq!(crc32_ieee(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn round_trips_single_and_redundant_env_blocks() {
        let mut env = EnvStore::new();
        env.set("bootcmd", "run hatos_boot").expect("set bootcmd");
        env.set("hatos_slot", "a").expect("set slot");
        assert_eq!(env.get("hatos_slot"), Some("a"));

        let mut block = [0u8; 256];
        env.encode(&mut block, true).expect("encode");
        assert_eq!(env.flags(), 1);

        let decoded = EnvStore::decode(&block, true).expect("decode");
        assert_eq!(decoded.flags(), 1);
        assert_eq!(decoded.get("bootcmd"), Some("run hatos_boot"));
        assert_eq!(decoded.get("hatos_slot"), Some("a"));
        assert_eq!(decoded.len(), 2);

        // Corrupt one byte and verify CRC rejection.
        block[12] ^= 0x01;
        assert!(matches!(
            EnvStore::decode(&block, true),
            Err(EnvError::BadCrc { .. })
        ));
    }

    #[test]
    fn selects_newer_redundant_copy_including_wraparound() {
        let mut primary_env = EnvStore::new();
        primary_env.flags = 0xfe;
        primary_env.set("slot", "a").expect("set");
        let mut primary = [0u8; 128];
        primary_env
            .encode(&mut primary, true)
            .expect("encode primary"); // flags = 0xff

        let mut redund_env = primary_env.clone();
        redund_env.set("slot", "b").expect("set");
        let mut redundant = [0u8; 128];
        redund_env
            .encode(&mut redundant, true)
            .expect("encode redundant"); // flags = 0x00

        let (selected, which) =
            EnvStore::load_redundant(&primary, &redundant).expect("load redundant");
        assert_eq!(which, ActiveCopy::Redundant);
        assert_eq!(selected.get("slot"), Some("b"));

        // Corrupt redundant copy -> must fall back to valid primary copy.
        redundant[20] ^= 0xff;
        let (fallback, which_fb) =
            EnvStore::load_redundant(&primary, &redundant).expect("fallback to primary");
        assert_eq!(which_fb, ActiveCopy::Primary);
        assert_eq!(fallback.get("slot"), Some("a"));
    }

    #[test]
    fn unset_and_validation_work() {
        let mut env = EnvStore::new();
        assert_eq!(env.set("", "x"), Err(EnvError::InvalidKey));
        assert_eq!(env.set("a=b", "x"), Err(EnvError::InvalidKey));
        env.set("foo", "1").expect("set");
        env.set("bar", "2").expect("set");
        assert!(env.unset("foo"));
        assert!(!env.unset("foo"));
        assert_eq!(env.get("foo"), None);
        assert_eq!(env.get("bar"), Some("2"));
    }
}
