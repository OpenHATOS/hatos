//! Power-fail-safe redundant U-Boot MMC environment persistence (`saveenv` / startup load).
//!
//! Stores two 16 KiB copies of the U-Boot binary environment at fixed raw MMC offsets
//! outside the MBR partitions:
//! - Primary copy: `0x20000` (128 KiB)
//! - Redundant copy: `0x80000` (512 KiB)
//!
//! Each `saveenv` writes **only to the inactive copy** with an incremented generation
//! counter and fresh IEEE CRC32, then flushes the block device. A torn write or power
//! cut leaves the previously active copy intact.

extern crate alloc;

use alloc::vec;
use kernel_core::block::{BlockDevice, read_bytes, write_bytes};

use crate::env::{ActiveCopy, EnvError, EnvStore};

/// Raw MMC byte offset of the primary environment copy (128 KiB).
pub const ENV_PRIMARY_OFFSET: u64 = 0x0002_0000;
/// Raw MMC byte offset of the redundant environment copy (512 KiB).
pub const ENV_REDUNDANT_OFFSET: u64 = 0x0008_0000;
/// Size of each environment copy in bytes (16 KiB).
pub const ENV_SIZE: usize = 16 * 1024;

/// Errors returned while loading or saving the MMC environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MmcEnvError {
    /// Underlying block device read/write/flush failed with negative errno.
    Io(i64),
    /// Environment decoding or encoding failed (CRC mismatch, buffer full, etc.).
    Env(EnvError),
}

/// Loaded environment together with which redundant MMC slot is currently active.
#[derive(Debug, Clone)]
pub struct MmcEnvState {
    /// Currently active copy on disk (`None` if loaded from defaults / neither copy valid).
    pub active: Option<ActiveCopy>,
    /// In-memory key-value environment table.
    pub env: EnvStore,
}

impl MmcEnvState {
    /// Create a fresh default state with no active on-disk copy yet.
    #[must_use]
    pub const fn new(env: EnvStore) -> Self {
        Self { active: None, env }
    }
}

/// Load the authoritative environment from the primary and redundant MMC copies.
///
/// # Errors
///
/// Returns [`MmcEnvError::Io`] on block I/O failure or [`MmcEnvError::Env`] when
/// neither copy has a valid CRC32.
pub fn load_from_mmc<D: BlockDevice>(dev: &mut D) -> Result<MmcEnvState, MmcEnvError> {
    let mut primary = vec![0u8; ENV_SIZE];
    let mut redundant = vec![0u8; ENV_SIZE];

    let n_primary = read_bytes(dev, ENV_PRIMARY_OFFSET, &mut primary).map_err(MmcEnvError::Io)?;
    if n_primary != ENV_SIZE {
        return Err(MmcEnvError::Io(-5));
    }
    let n_redund =
        read_bytes(dev, ENV_REDUNDANT_OFFSET, &mut redundant).map_err(MmcEnvError::Io)?;
    if n_redund != ENV_SIZE {
        return Err(MmcEnvError::Io(-5));
    }

    let (env, active) = EnvStore::load_redundant(&primary, &redundant).map_err(MmcEnvError::Env)?;
    Ok(MmcEnvState {
        active: Some(active),
        env,
    })
}

/// Persist `state.env` to the **inactive** redundant MMC copy and flush the device.
///
/// Updates `state.active` to the newly written copy on success.
///
/// # Errors
///
/// Returns [`MmcEnvError::Env`] if encoding fails or [`MmcEnvError::Io`] if writing/flushing fails.
pub fn save_to_mmc<D: BlockDevice>(
    dev: &mut D,
    state: &mut MmcEnvState,
) -> Result<ActiveCopy, MmcEnvError> {
    let target = match state.active {
        Some(ActiveCopy::Primary) => ActiveCopy::Redundant,
        Some(ActiveCopy::Redundant) | None => ActiveCopy::Primary,
    };
    let offset = match target {
        ActiveCopy::Primary => ENV_PRIMARY_OFFSET,
        ActiveCopy::Redundant => ENV_REDUNDANT_OFFSET,
    };

    let mut block = vec![0u8; ENV_SIZE];
    state
        .env
        .encode(&mut block, true)
        .map_err(MmcEnvError::Env)?;
    write_bytes(dev, offset, &block).map_err(MmcEnvError::Io)?;
    dev.flush().map_err(MmcEnvError::Io)?;
    state.active = Some(target);
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kernel_core::block::SECTOR_SIZE;

    struct MemDisk {
        data: alloc::vec::Vec<u8>,
        flushes: usize,
    }

    impl MemDisk {
        fn new(bytes: usize) -> Self {
            Self {
                data: vec![0; bytes],
                flushes: 0,
            }
        }
    }

    impl BlockDevice for MemDisk {
        fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
            let off = (lba as usize) * SECTOR_SIZE;
            if off + SECTOR_SIZE > self.data.len() {
                return Err(-5);
            }
            buf.copy_from_slice(&self.data[off..off + SECTOR_SIZE]);
            Ok(())
        }

        fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
            let off = (lba as usize) * SECTOR_SIZE;
            if off + SECTOR_SIZE > self.data.len() {
                return Err(-5);
            }
            self.data[off..off + SECTOR_SIZE].copy_from_slice(buf);
            Ok(())
        }

        fn flush(&mut self) -> Result<(), i64> {
            self.flushes += 1;
            Ok(())
        }

        fn sector_count(&self) -> u64 {
            (self.data.len() / SECTOR_SIZE) as u64
        }
    }

    #[test]
    fn saves_to_alternating_copies_and_survives_torn_write() {
        let mut disk = MemDisk::new(1024 * 1024); // 1 MiB
        assert!(matches!(
            load_from_mmc(&mut disk),
            Err(MmcEnvError::Env(EnvError::BadCrc { .. }))
        ));

        let mut env = EnvStore::new();
        env.set("hatos_confirmed_slot", "a").expect("set");
        let mut state = MmcEnvState::new(env);

        // First save writes to Primary copy (128 KiB).
        let copy1 = save_to_mmc(&mut disk, &mut state).expect("first save");
        assert_eq!(copy1, ActiveCopy::Primary);
        assert_eq!(disk.flushes, 1);

        // Second save writes to Redundant copy (512 KiB), leaving Primary intact.
        state.env.set("hatos_trial_slot", "b").expect("set trial");
        let copy2 = save_to_mmc(&mut disk, &mut state).expect("second save");
        assert_eq!(copy2, ActiveCopy::Redundant);
        assert_eq!(disk.flushes, 2);

        // Reload selects Redundant copy (newer generation).
        let loaded = load_from_mmc(&mut disk).expect("reload");
        assert_eq!(loaded.active, Some(ActiveCopy::Redundant));
        assert_eq!(loaded.env.get("hatos_trial_slot"), Some("b"));

        // Simulate a torn write on the Redundant copy -> must fall back to Primary.
        let redund_off = usize::try_from(ENV_REDUNDANT_OFFSET).expect("offset");
        disk.data[redund_off + 16] ^= 0xff;
        let recovered = load_from_mmc(&mut disk).expect("fallback to primary");
        assert_eq!(recovered.active, Some(ActiveCopy::Primary));
        assert_eq!(recovered.env.get("hatos_confirmed_slot"), Some("a"));
        assert_eq!(recovered.env.get("hatos_trial_slot"), None);
    }
}
