//! Redundant boot environment on `/dev/hatos-bootenv`.
//!
//! The node exposes the two 16 KiB copies back to back: copy 0 (raw SD offset
//! `0x20000`) at 0..16384 and copy 1 (raw SD offset `0x80000`) at
//! 16384..32768. This mirrors `kernel/crates/hatos-boot/src/mmc_env.rs`: a
//! save writes only the *inactive* copy with an incremented generation and a
//! fresh CRC, then flushes, so a torn write leaves the previous copy intact.

use crate::device::{RawDevice, read_exact_at, write_all_at};
use crate::env::{ActiveCopy, EnvStore};
use crate::error::Error;

/// Size of one environment copy.
pub const ENV_SIZE: usize = 16 * 1024;
/// Offset of the primary copy within the bootenv node.
pub const PRIMARY_OFFSET: u64 = 0;
/// Offset of the redundant copy within the bootenv node.
pub const REDUNDANT_OFFSET: u64 = ENV_SIZE as u64;

/// A loaded environment and the copy it came from.
#[derive(Debug, Clone)]
pub struct BootEnv {
    /// The variables.
    pub env: EnvStore,
    active: ActiveCopy,
}

impl BootEnv {
    /// Load the authoritative copy.
    ///
    /// # Errors
    /// Device I/O failure, or neither copy has a valid CRC (the updater never
    /// invents a boot state).
    pub fn load(dev: &mut dyn RawDevice) -> Result<Self, Error> {
        let mut primary = vec![0_u8; ENV_SIZE];
        let mut redundant = vec![0_u8; ENV_SIZE];
        read_exact_at(dev, PRIMARY_OFFSET, &mut primary)?;
        read_exact_at(dev, REDUNDANT_OFFSET, &mut redundant)?;
        let (env, active) = EnvStore::load_redundant(&primary, &redundant)?;
        Ok(Self { env, active })
    }

    /// Which copy is currently authoritative.
    #[must_use]
    pub const fn active(&self) -> ActiveCopy {
        self.active
    }

    /// Persist to the inactive copy, flush, and read it back.
    ///
    /// # Errors
    /// Encoding, device I/O, or a read-back mismatch. On error the previously
    /// active copy is untouched and still authoritative.
    pub fn save(&mut self, dev: &mut dyn RawDevice) -> Result<(), Error> {
        let (target, offset) = match self.active {
            ActiveCopy::Primary => (ActiveCopy::Redundant, REDUNDANT_OFFSET),
            ActiveCopy::Redundant => (ActiveCopy::Primary, PRIMARY_OFFSET),
        };
        let mut next = self.env.clone();
        let mut block = vec![0_u8; ENV_SIZE];
        next.encode(&mut block, true)?;
        write_all_at(dev, offset, &block)?;
        dev.sync()?;
        let mut back = vec![0_u8; ENV_SIZE];
        read_exact_at(dev, offset, &mut back)?;
        if back != block {
            return Err(Error::Refused(
                "boot environment read-back differs from what was written".into(),
            ));
        }
        self.env = next;
        self.active = target;
        Ok(())
    }
}

/// Build a fresh two-copy image of a bootenv node (host tooling and tests).
///
/// # Errors
/// The environment does not fit a block.
pub fn initial_image(env: &EnvStore) -> Result<Vec<u8>, Error> {
    let mut first = env.clone();
    let mut a = vec![0_u8; ENV_SIZE];
    first.encode(&mut a, true)?;
    let mut second = first.clone();
    let mut b = vec![0_u8; ENV_SIZE];
    second.encode(&mut b, true)?;
    a.extend(b);
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::MemDevice;

    fn device(slot: &str) -> MemDevice {
        let mut env = EnvStore::new();
        env.set("hatos_confirmed_slot", slot).unwrap();
        MemDevice {
            data: initial_image(&env).unwrap(),
            ..MemDevice::default()
        }
    }

    #[test]
    fn load_prefers_the_newer_copy_and_save_alternates() {
        let mut dev = device("a");
        let mut boot = BootEnv::load(&mut dev).unwrap();
        assert_eq!(boot.active(), ActiveCopy::Redundant);
        assert_eq!(boot.env.flags(), 2);
        boot.env.set("hatos_confirmed_slot", "b").unwrap();
        boot.save(&mut dev).unwrap();
        assert_eq!(boot.active(), ActiveCopy::Primary);
        assert!(dev.syncs >= 1);
        let again = BootEnv::load(&mut dev).unwrap();
        assert_eq!(again.env.get("hatos_confirmed_slot"), Some("b"));
        assert_eq!(again.env.flags(), 3);
    }

    #[test]
    fn torn_write_leaves_the_previous_copy_authoritative() {
        let mut dev = device("a");
        let mut boot = BootEnv::load(&mut dev).unwrap();
        boot.env.set("hatos_confirmed_slot", "b").unwrap();
        // Tear inside the header: the new CRC is only partly written.
        dev.fail_after = Some(dev.written + 3);
        assert!(boot.save(&mut dev).is_err());
        dev.fail_after = None;
        let after = BootEnv::load(&mut dev).unwrap();
        assert_eq!(after.env.get("hatos_confirmed_slot"), Some("a"));
        assert_eq!(
            boot.env.get("hatos_confirmed_slot"),
            Some("b"),
            "memory kept"
        );
        assert_eq!(
            boot.active(),
            ActiveCopy::Redundant,
            "active copy unchanged"
        );
    }

    #[test]
    fn a_corrupt_copy_falls_back_and_two_corrupt_copies_fail() {
        let mut dev = device("a");
        dev.data[REDUNDANT_OFFSET as usize + 20] ^= 0xff;
        let boot = BootEnv::load(&mut dev).unwrap();
        assert_eq!(boot.active(), ActiveCopy::Primary);
        assert_eq!(boot.env.get("hatos_confirmed_slot"), Some("a"));
        dev.data[20] ^= 0xff;
        assert!(matches!(BootEnv::load(&mut dev), Err(Error::Env(_))));
    }

    #[test]
    fn short_device_and_short_write_fail() {
        assert!(BootEnv::load(&mut MemDevice::zeroed(100)).is_err());
        let mut dev = device("a");
        let mut boot = BootEnv::load(&mut dev).unwrap();
        dev.max_write = Some(4096);
        assert!(boot.save(&mut dev).is_err());
    }
}
