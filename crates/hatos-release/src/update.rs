//! The `hatosctl update` operations, written against a [`Host`] so every step
//! runs against fake devices in tests.
//!
//! Safety order for `stage`: verify the manifest and signature, take the
//! lock, check the target slot and size, clear any trial request from the boot
//! environment, invalidate the inactive slot's first 4 KiB, stream everything
//! after that first block, verify the SHA-256 of the stream, only then write
//! the first block, flush, read the slot back and compare, and finally record
//! the staged digest. The confirmed slot is never opened for writing, and a
//! failure at any step leaves the previous release bootable.

use std::any::Any;
use std::fmt::Write as _;
use std::io::{self, Read};

use ed25519_dalek::VerifyingKey;
use sha2::{Digest, Sha256};

use crate::bootenv::BootEnv;
use crate::bundle::{ImagePart, LAYOUT, Manifest, VerifiedBundle, has_firmware_banks};
use crate::device::{RawDevice, read_exact_at, write_all_at};
use crate::error::{BundleError, Error};
use crate::hex;
use crate::state::{self, Slot, Trial, View};

/// Bytes at the start of a slot that are written last (holds the ext4
/// superblock at offset 1024, so a torn stage cannot look like a filesystem).
pub const HEAD_LEN: usize = 4096;
/// Offset of the ext4 magic (`0xEF53`, little endian).
pub const EXT4_MAGIC_OFFSET: u64 = 1024 + 56;

/// Everything the operations need from the machine.
pub trait Host {
    /// The slot the system booted from.
    ///
    /// # Errors
    /// The kernel command line has no usable `hatos.root=`.
    fn running_slot(&mut self) -> Result<Slot, Error>;
    /// The update layout of the running installation.
    /// # Errors
    /// The layout cannot be determined.
    fn layout(&mut self) -> Result<&'static str, Error> {
        Ok(LAYOUT)
    }
    /// Open a slot's FAT bank. Legacy media have no updateable firmware banks.
    /// # Errors
    /// The bank cannot be opened for the requested access.
    fn open_firmware(&mut self, _slot: Slot, _write: bool) -> io::Result<Box<dyn RawDevice>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "no firmware banks",
        ))
    }
    /// Open a slot's partition, for writing if `write`.
    ///
    /// # Errors
    /// The open failed (the kernel refuses the mounted slot with `EBUSY`).
    fn open_slot(&mut self, slot: Slot, write: bool) -> io::Result<Box<dyn RawDevice>>;
    /// Open `/dev/hatos-bootenv`.
    ///
    /// # Errors
    /// The open failed.
    fn open_bootenv(&mut self) -> io::Result<Box<dyn RawDevice>>;
    /// Take the single-writer lock; it is released when the value is dropped.
    ///
    /// # Errors
    /// Another update is running, or the lock file cannot be used.
    fn lock(&mut self) -> io::Result<Box<dyn Any>>;
    /// Recheck the release key under the update lock before writing a slot.
    ///
    /// # Errors
    /// The release key has rotated, expired or been revoked.
    fn recheck_release_key(&mut self, _expected: &VerifyingKey) -> Result<(), Error> {
        Ok(())
    }
    /// Recheck the key recorded for the staged slot before trial or confirmation.
    ///
    /// # Errors
    /// The staged release is no longer authorized.
    fn recheck_staged_key(&mut self, _expected: Option<&str>) -> Result<(), Error> {
        Ok(())
    }
    /// Required units that have not reached the active state.
    ///
    /// # Errors
    /// The service manager could not be queried.
    fn unready_units(&mut self) -> Result<Vec<String>, Error>;
    /// Write `V` to the watchdog.
    ///
    /// # Errors
    /// The watchdog node could not be written.
    fn disarm_watchdog(&mut self) -> io::Result<()>;
    /// Reboot the machine.
    ///
    /// # Errors
    /// The reboot request failed.
    fn reboot(&mut self) -> Result<(), Error>;
}

fn load_env(host: &mut dyn Host) -> Result<(BootEnv, Box<dyn RawDevice>), Error> {
    let mut dev = host.open_bootenv()?;
    let env = BootEnv::load(&mut *dev)?;
    Ok((env, dev))
}

/// Whether a slot's first sectors hold an ext4 superblock.
fn slot_has_ext4(host: &mut dyn Host, slot: Slot) -> bool {
    let Ok(mut dev) = host.open_slot(slot, false) else {
        return false;
    };
    let mut magic = [0_u8; 2];
    read_exact_at(&mut *dev, EXT4_MAGIC_OFFSET, &mut magic).is_ok() && magic == [0x53, 0xef]
}

fn has_fat32_header(head: &[u8]) -> bool {
    head.get(82..90) == Some(b"FAT32   ") && head.get(510..512) == Some(&[0x55, 0xaa])
}

fn bank_has_fat32(host: &mut dyn Host, slot: Slot) -> bool {
    let mut sector = [0; 512];
    host.open_firmware(slot, false).is_ok_and(|mut bank| {
        read_exact_at(&mut *bank, 0, &mut sector).is_ok() && has_fat32_header(&sector)
    })
}

struct StagingImage {
    device: Box<dyn RawDevice>,
    head: Vec<u8>,
}

impl StagingImage {
    fn new(device: Box<dyn RawDevice>) -> Self {
        Self {
            device,
            head: vec![0; HEAD_LEN],
        }
    }

    fn invalidate(&mut self) -> Result<(), Error> {
        write_all_at(&mut *self.device, 0, &[0; HEAD_LEN])?;
        self.device.sync()?;
        Ok(())
    }

    fn write(&mut self, offset: u64, mut bytes: &[u8]) -> Result<(), Error> {
        let mut at = offset;
        if at < HEAD_LEN as u64 {
            let start = usize::try_from(at).unwrap_or(0);
            let count = bytes.len().min(HEAD_LEN - start);
            self.head[start..start + count].copy_from_slice(&bytes[..count]);
            at += count as u64;
            bytes = &bytes[count..];
        }
        write_all_at(&mut *self.device, at, bytes)?;
        Ok(())
    }

    fn finish(mut self, len: u64, expected: Option<[u8; 32]>) -> Result<(), Error> {
        self.device.sync()?;
        write_all_at(&mut *self.device, 0, &self.head)?;
        self.device.sync()?;

        let mut hasher = Sha256::new();
        let mut buf = vec![0_u8; 64 * 1024];
        let mut at = 0;
        while at < len {
            let n = usize::try_from((len - at).min(buf.len() as u64)).unwrap_or(buf.len());
            read_exact_at(&mut *self.device, at, &mut buf[..n])?;
            hasher.update(&buf[..n]);
            at += n as u64;
        }
        let digest: [u8; 32] = hasher.finalize().into();
        if Some(digest) != expected {
            self.invalidate()?;
            return Err(Error::Refused(
                "read-back of the staged image does not match the signed digest".into(),
            ));
        }
        Ok(())
    }
}

/// Describe the update state.
///
/// # Errors
/// The boot environment cannot be read.
pub fn status(host: &mut dyn Host) -> Result<String, Error> {
    let running = host.running_slot()?;
    let (boot, _) = load_env(host)?;
    let view = View::read(&boot.env, running);
    let trial = match view.trial_state() {
        Trial::None => "none".to_owned(),
        Trial::Pending(s) => format!("{s} (pending, next boot)"),
        Trial::Running(s) => format!("{s} (running, unconfirmed)"),
        Trial::Failed(s) => format!("{s} (failed: never confirmed, fell back)"),
    };
    let mut out = String::new();
    let _ = writeln!(out, "running:    {}", view.running);
    let _ = writeln!(out, "confirmed:  {}", view.confirmed);
    let _ = writeln!(
        out,
        "generation: {}",
        state::confirmed_generation(&boot.env)
    );
    let _ = writeln!(out, "trial:      {trial}");
    let _ = writeln!(
        out,
        "staged:     {}",
        view.staged.as_deref().unwrap_or("none")
    );
    let _ = write!(out, "last trial: {}", view.last_trial);
    Ok(out)
}

/// Check only the signature, board, layout, length and digest of a seekable
/// bundle, without touching any device. `stage FILE` runs this first so that a
/// bad file is rejected before any slot write.
///
/// # Errors
/// The bundle is rejected.
pub fn verify_bundle(input: impl Read, trusted: &VerifyingKey) -> Result<Manifest, Error> {
    let bundle = VerifiedBundle::open(input, trusted)?;
    let manifest = bundle.manifest().clone();
    bundle.stream(|_, _, _| Ok(()))?;
    Ok(manifest)
}

/// What a successful stage did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Staged {
    /// The slot written.
    pub slot: Slot,
    /// The release manifest.
    pub manifest: Manifest,
}

/// Return the confirmed generation and the highest previously confirmed generation.
///
/// # Errors
/// The boot environment cannot be read.
pub fn generations(host: &mut dyn Host) -> Result<(u64, u64), Error> {
    let (boot, _) = load_env(host)?;
    Ok((
        state::confirmed_generation(&boot.env),
        state::generation_floor(&boot.env),
    ))
}

/// Stage a fully verified network bundle, requiring a strictly newer generation.
///
/// # Errors
/// The bundle does not match the signed channel, is stale, or cannot be staged.
pub fn stage_network(
    host: &mut dyn Host,
    trusted: &VerifyingKey,
    input: impl Read,
    channel: &crate::channel::Channel,
) -> Result<Staged, Error> {
    stage_inner(host, trusted, input, Some(channel))
}

/// Stage a release into the inactive slot.
///
/// # Errors
/// See the module documentation; any error leaves the old release bootable.
pub fn stage(
    host: &mut dyn Host,
    trusted: &VerifyingKey,
    input: impl Read,
) -> Result<Staged, Error> {
    stage_inner(host, trusted, input, None)
}

fn stage_inner(
    host: &mut dyn Host,
    trusted: &VerifyingKey,
    input: impl Read,
    channel: Option<&crate::channel::Channel>,
) -> Result<Staged, Error> {
    let bundle = VerifiedBundle::open(input, trusted)?;
    let manifest = bundle.manifest().clone();
    let _lock = host.lock()?;
    host.recheck_release_key(trusted)?;
    let layout = host.layout()?;
    if manifest.layout != layout {
        return Err(BundleError::WrongLayout(manifest.layout).into());
    }
    let running = host.running_slot()?;
    let (mut boot, mut env_dev) = load_env(host)?;

    let mut planned = boot.env.clone();
    state::check_not_downgrade(&planned, manifest.generation)?;
    if let Some(channel) = channel {
        if manifest.layout != channel.layout
            || manifest.generation != channel.generation
            || manifest.version != channel.version
        {
            return Err(Error::Refused(
                "bundle does not match channel metadata".into(),
            ));
        }
        if manifest.generation <= state::generation_floor(&planned) {
            return Err(Error::Refused(
                "network release is not newer than the confirmed generation floor".into(),
            ));
        }
    }
    let target = state::begin_stage(&mut planned, running)?;
    if target == running {
        return Err(Error::Refused("refusing to write the running slot".into()));
    }
    let mut root = StagingImage::new(host.open_slot(target, true)?);
    let available = root.device.size()?;
    let needed = manifest.min_slot_size.max(manifest.slot_image_len);
    if needed > available {
        return Err(BundleError::Oversized { needed, available }.into());
    }
    let bank_meta = manifest.firmware.as_ref().map(|banks| match target {
        Slot::A => &banks[0],
        Slot::B => &banks[1],
    });
    let mut bank = if let Some(meta) = bank_meta {
        let mut bank = StagingImage::new(host.open_firmware(target, true)?);
        if bank.device.size()? != meta.len {
            return Err(Error::Refused(format!(
                "firmware image must fill the target FAT bank ({} bytes supplied)",
                meta.len
            )));
        }
        Some(bank)
    } else {
        None
    };

    // Durably retire any old trial and rollback target before changing either image.
    boot.env = planned;
    boot.save(&mut *env_dev)?;
    root.invalidate()?;
    if let Some(bank) = &mut bank {
        bank.invalidate()?;
    }

    bundle.stream(|part, offset, bytes| match part {
        ImagePart::Root => root.write(offset, bytes),
        ImagePart::Firmware(slot) if target == slot => {
            let bank = bank
                .as_mut()
                .ok_or_else(|| Error::Refused("missing firmware target".into()))?;
            bank.write(offset, bytes)
        }
        ImagePart::Firmware(_) => Ok(()),
    })?;
    if let (Some(bank), Some(meta)) = (bank, bank_meta) {
        if !has_fat32_header(&bank.head) {
            return Err(Error::Refused(
                "firmware image has no FAT32 boot sector".into(),
            ));
        }
        bank.finish(meta.len, meta.digest())?;
    }
    root.finish(manifest.slot_image_len, manifest.image_digest())?;

    boot.env
        .set(state::KEY_STAGED_KEY, &hex::encode(&trusted.to_bytes()))?;
    state::finish_stage(&mut boot.env, &manifest.slot_image_sha256)?;
    state::record_generation(&mut boot.env, target, manifest.generation)?;
    boot.save(&mut *env_dev)?;
    Ok(Staged {
        slot: target,
        manifest,
    })
}

/// Request one trial boot of the staged slot and reboot.
///
/// # Errors
/// No staged release, wrong slot, or a failed environment write.
pub fn trial(host: &mut dyn Host) -> Result<Slot, Error> {
    let _lock = host.lock()?;
    let running = host.running_slot()?;
    let (mut boot, mut env_dev) = load_env(host)?;
    host.recheck_staged_key(boot.env.get(state::KEY_STAGED_KEY))?;
    let mut planned = boot.env.clone();
    let target = state::begin_trial(&mut planned, running)?;
    if !slot_has_ext4(host, target) {
        return Err(Error::Refused(format!(
            "slot {target} holds no valid ext4 filesystem; stage a release again"
        )));
    }
    if has_firmware_banks(host.layout()?) && !bank_has_fat32(host, target) {
        return Err(Error::Refused(format!(
            "slot {target} holds no usable FAT32 bank; stage a release again"
        )));
    }
    boot.env = planned;
    boot.save(&mut *env_dev)?;
    host.reboot()?;
    Ok(target)
}

/// Confirm the running trial slot and disarm the watchdog.
///
/// # Errors
/// Wrong slot, a failed required unit, or a failed environment write. The
/// watchdog is only disarmed after the confirmation is on disk.
pub fn confirm(host: &mut dyn Host) -> Result<Slot, Error> {
    let _lock = host.lock()?;
    let running = host.running_slot()?;
    let (mut boot, mut env_dev) = load_env(host)?;
    host.recheck_staged_key(boot.env.get(state::KEY_STAGED_KEY))?;
    let mut planned = boot.env.clone();
    state::confirm(&mut planned, running)?;
    let unready = host.unready_units()?;
    if !unready.is_empty() {
        return Err(Error::Refused(format!(
            "required units are not active: {}",
            unready.join(", ")
        )));
    }
    boot.env = planned;
    boot.save(&mut *env_dev)?;
    host.disarm_watchdog()?;
    Ok(running)
}

/// Roll back and reboot. Returns the slot the next boot uses.
///
/// # Errors
/// Nothing valid to roll back to, or a failed environment write.
pub fn rollback(host: &mut dyn Host) -> Result<Slot, Error> {
    let _lock = host.lock()?;
    let running = host.running_slot()?;
    let (mut boot, mut env_dev) = load_env(host)?;
    let layout = host.layout()?;
    let other = running.other();
    let other_valid =
        slot_has_ext4(host, other) && (!has_firmware_banks(layout) || bank_has_fat32(host, other));
    let mut planned = boot.env.clone();
    let next = state::rollback(&mut planned, running, other_valid)?;
    boot.env = planned;
    boot.save(&mut *env_dev)?;
    host.reboot()?;
    Ok(next)
}

#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use crate::bootenv::initial_image;
    use crate::bundle::FIRMWARE_LAYOUT;
    use crate::device::MemDevice;
    use crate::env::EnvStore;
    use std::cell::RefCell;
    use std::rc::Rc;

    pub type Shared = Rc<RefCell<MemDevice>>;

    struct Handle(Shared);

    impl RawDevice for Handle {
        fn size(&mut self) -> io::Result<u64> {
            self.0.borrow_mut().size()
        }
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            self.0.borrow_mut().read_at(offset, buf)
        }
        fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().write_at(offset, buf)
        }
        fn sync(&mut self) -> io::Result<()> {
            self.0.borrow_mut().sync()
        }
    }

    pub struct FakeHost {
        pub running: Slot,
        pub slots: [Shared; 2],
        pub banks: Option<[Shared; 2]>,
        pub bootenv: Shared,
        pub failed: Vec<String>,
        pub reboots: usize,
        pub disarms: usize,
        pub opened_for_write: Vec<Slot>,
        pub busy: bool,
    }

    impl FakeHost {
        pub fn new(running: Slot, confirmed: &str, slot_len: usize) -> Self {
            let mut env = EnvStore::new();
            env.set(state::KEY_CONFIRMED, confirmed).unwrap();
            let mut slots = [MemDevice::zeroed(slot_len), MemDevice::zeroed(slot_len)];
            // The confirmed slot holds a recognisable filesystem.
            for s in &mut slots {
                s.data[..HEAD_LEN].fill(0x11);
                s.data[EXT4_MAGIC_OFFSET as usize..][..2].copy_from_slice(&[0x53, 0xef]);
            }
            Self {
                running,
                slots: slots.map(|s| Rc::new(RefCell::new(s))),
                banks: None,
                bootenv: Rc::new(RefCell::new(MemDevice {
                    data: initial_image(&env).unwrap(),
                    ..MemDevice::default()
                })),
                failed: Vec::new(),
                reboots: 0,
                disarms: 0,
                opened_for_write: Vec::new(),
                busy: false,
            }
        }

        pub fn slot(&self, slot: Slot) -> Shared {
            Rc::clone(&self.slots[usize::from(slot == Slot::B)])
        }

        pub fn with_banks(mut self, len: usize) -> Self {
            self.banks = Some(std::array::from_fn(|_| {
                Rc::new(RefCell::new(MemDevice::zeroed(len)))
            }));
            self
        }

        pub fn bank(&self, slot: Slot) -> Shared {
            Rc::clone(&self.banks.as_ref().unwrap()[usize::from(slot == Slot::B)])
        }

        pub fn env(&self) -> BootEnv {
            BootEnv::load(&mut Handle(Rc::clone(&self.bootenv))).unwrap()
        }
    }

    impl Host for FakeHost {
        fn running_slot(&mut self) -> Result<Slot, Error> {
            Ok(self.running)
        }
        fn layout(&mut self) -> Result<&'static str, Error> {
            Ok(if self.banks.is_some() {
                FIRMWARE_LAYOUT
            } else {
                LAYOUT
            })
        }
        fn open_firmware(&mut self, slot: Slot, write: bool) -> io::Result<Box<dyn RawDevice>> {
            if self.banks.is_none() || (write && self.running == slot) {
                return Err(io::Error::other("firmware bank unavailable for access"));
            }
            Ok(Box::new(Handle(self.bank(slot))))
        }
        fn open_slot(&mut self, slot: Slot, write: bool) -> io::Result<Box<dyn RawDevice>> {
            if write {
                if slot == self.running {
                    return Err(io::Error::from_raw_os_error(16)); // EBUSY
                }
                self.opened_for_write.push(slot);
            }
            Ok(Box::new(Handle(self.slot(slot))))
        }
        fn open_bootenv(&mut self) -> io::Result<Box<dyn RawDevice>> {
            Ok(Box::new(Handle(Rc::clone(&self.bootenv))))
        }
        fn lock(&mut self) -> io::Result<Box<dyn Any>> {
            if self.busy {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "update in progress",
                ));
            }
            Ok(Box::new(()))
        }
        fn unready_units(&mut self) -> Result<Vec<String>, Error> {
            Ok(self.failed.clone())
        }
        fn disarm_watchdog(&mut self) -> io::Result<()> {
            self.disarms += 1;
            Ok(())
        }
        fn reboot(&mut self) -> Result<(), Error> {
            self.reboots += 1;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeHost;
    use super::*;
    use crate::bundle::{BuildParams, build_bundle, build_firmware_bundle};
    use ed25519_dalek::SigningKey;
    use std::io::Cursor;

    const SLOT_LEN: usize = 256 * 1024;

    fn key() -> SigningKey {
        SigningKey::from_bytes(&[3_u8; 32])
    }

    fn image(len: usize, seed: u8) -> Vec<u8> {
        let mut v = vec![0_u8; len];
        for (i, b) in v.iter_mut().enumerate() {
            if i % 7 < 4 && (i / 4096) % 3 != 1 {
                *b = (i as u8).wrapping_mul(seed) | 1;
            }
        }
        v[EXT4_MAGIC_OFFSET as usize..][..2].copy_from_slice(&[0x53, 0xef]);
        v
    }

    fn bundle_of(img: &[u8], sparse: bool, edit: impl FnOnce(&mut BuildParams)) -> Vec<u8> {
        let mut params = BuildParams {
            version: "2.0".into(),
            generation: 9,
            min_slot_size: None,
            kernel_sha256: [1; 32],
            sparse,
        };
        edit(&mut params);
        let mut out = Vec::new();
        build_bundle(&mut out, &key(), &params, &mut Cursor::new(img)).unwrap();
        out
    }

    fn trusted() -> VerifyingKey {
        key().verifying_key()
    }

    fn snapshot(host: &FakeHost, slot: Slot) -> Vec<u8> {
        host.slot(slot).borrow().data.clone()
    }

    #[test]
    fn stage_writes_the_inactive_slot_and_records_the_digest() {
        for sparse in [false, true] {
            let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
            let a_before = snapshot(&host, Slot::A);
            let img = image(200 * 1024, 5);
            let staged = stage(
                &mut host,
                &trusted(),
                Cursor::new(bundle_of(&img, sparse, |_| {})),
            )
            .unwrap();
            assert_eq!(staged.slot, Slot::B);
            assert_eq!(&snapshot(&host, Slot::B)[..img.len()], &img[..]);
            assert_eq!(
                snapshot(&host, Slot::A),
                a_before,
                "confirmed slot untouched"
            );
            assert_eq!(host.opened_for_write, [Slot::B]);
            let env = host.env().env;
            assert_eq!(
                env.get(state::KEY_STAGED),
                Some(hex::encode(&Sha256::digest(&img)).as_str())
            );
            assert_eq!(env.get(state::KEY_CONFIRMED), Some("a"));
            assert!(host.slot(Slot::B).borrow().syncs >= 2);
        }
    }

    fn firmware_image(len: usize, fill: u8) -> Vec<u8> {
        let mut image = vec![fill; len];
        image[82..90].copy_from_slice(b"FAT32   ");
        image[510..512].copy_from_slice(&[0x55, 0xaa]);
        image
    }

    fn paired_bundle(root: &[u8], a: &[u8], b: &[u8]) -> Vec<u8> {
        let mut bundle = Vec::new();
        build_firmware_bundle(
            &mut bundle,
            &key(),
            &BuildParams {
                version: "2.1".into(),
                generation: 9,
                min_slot_size: None,
                kernel_sha256: [1; 32],
                sparse: true,
            },
            &mut Cursor::new(root),
            &mut [Cursor::new(a), Cursor::new(b)],
        )
        .unwrap();
        bundle
    }

    #[test]
    fn paired_update_stages_the_matching_bank_then_confirms_and_rolls_back_the_pair() {
        let root = image(64 * 1024, 5);
        let a = firmware_image(16 * 1024, 11);
        let b = firmware_image(16 * 1024, 22);
        let bundle = paired_bundle(&root, &a, &b);
        let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN).with_banks(a.len());
        let old_a = firmware_image(a.len(), 44);
        host.bank(Slot::A).borrow_mut().data.clone_from(&old_a);
        assert_eq!(
            stage(&mut host, &trusted(), bundle.as_slice())
                .unwrap()
                .slot,
            Slot::B
        );
        assert_eq!(&snapshot(&host, Slot::B)[..root.len()], &root);
        assert_eq!(host.bank(Slot::A).borrow().data, old_a);
        assert_eq!(host.bank(Slot::B).borrow().data, b);
        assert_eq!(host.env().env.get(state::KEY_CONFIRMED), Some("a"));
        assert_eq!(trial(&mut host).unwrap(), Slot::B);

        let mut boot = host.env();
        boot.env.set(state::KEY_TRIAL_LEFT, "0").unwrap();
        boot.save(&mut *host.open_bootenv().unwrap()).unwrap();
        host.running = Slot::B;
        assert_eq!(confirm(&mut host).unwrap(), Slot::B);
        assert_eq!(host.env().env.get(state::KEY_CONFIRMED), Some("b"));
        assert_eq!(rollback(&mut host).unwrap(), Slot::A);
        assert_eq!(host.env().env.get(state::KEY_CONFIRMED), Some("a"));
    }

    #[test]
    fn paired_stage_leaves_confirmed_images_and_trial_state_safe_on_bank_write_failure() {
        let root = image(64 * 1024, 5);
        let a = firmware_image(16 * 1024, 11);
        let b = firmware_image(16 * 1024, 22);
        let bundle = paired_bundle(&root, &a, &b);
        let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN).with_banks(a.len());
        host.bank(Slot::A).borrow_mut().data.clone_from(&a);
        let confirmed_root = snapshot(&host, Slot::A);
        // Lose the device halfway into the first firmware data write.
        host.bank(Slot::B).borrow_mut().fail_after = Some((HEAD_LEN + 512) as u64);
        assert!(stage(&mut host, &trusted(), bundle.as_slice()).is_err());
        assert_eq!(host.bank(Slot::A).borrow().data, a);
        assert_eq!(snapshot(&host, Slot::A), confirmed_root);
        assert_eq!(host.env().env.get(state::KEY_CONFIRMED), Some("a"));
        assert!(host.env().env.get(state::KEY_STAGED).is_none());
        assert!(trial(&mut host).is_err());
        assert!(!has_fat32_header(&host.bank(Slot::B).borrow().data));
    }

    #[test]
    fn stage_refuses_a_release_older_than_the_confirmed_one() {
        let img = image(200 * 1024, 3);
        for (installed, offered, allowed) in [(10, 9, false), (9, 9, true), (9, 10, true)] {
            let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
            {
                let mut boot = host.env();
                boot.env
                    .set("hatos_release_gen_a", &installed.to_string())
                    .unwrap();
                let mut dev = host.open_bootenv().unwrap();
                boot.save(&mut *dev).unwrap();
            }
            let b_before = snapshot(&host, Slot::B);
            let result = stage(
                &mut host,
                &trusted(),
                Cursor::new(bundle_of(&img, false, |p| p.generation = offered)),
            );
            if allowed {
                result.unwrap();
                let env = host.env().env;
                assert_eq!(
                    env.get("hatos_release_gen_b"),
                    Some(offered.to_string().as_str())
                );
            } else {
                let err = result.unwrap_err();
                assert!(
                    matches!(err, Error::Refused(ref m) if m.contains("older")),
                    "{err}"
                );
                assert_eq!(snapshot(&host, Slot::B), b_before, "slot untouched");
                assert!(host.opened_for_write.is_empty(), "no slot was opened");
            }
        }
    }

    #[test]
    fn stage_from_slot_b_writes_slot_a() {
        let mut host = FakeHost::new(Slot::B, "b", SLOT_LEN);
        let img = image(64 * 1024, 9);
        let staged = stage(
            &mut host,
            &trusted(),
            Cursor::new(bundle_of(&img, true, |_| {})),
        )
        .unwrap();
        assert_eq!(staged.slot, Slot::A);
        assert_eq!(host.opened_for_write, [Slot::A]);
    }

    #[test]
    fn running_slot_is_never_written_even_if_the_env_disagrees() {
        // Environment says the confirmed slot is b while a is running: stage
        // refuses rather than pick a slot.
        let mut host = FakeHost::new(Slot::A, "b", SLOT_LEN);
        let before = (snapshot(&host, Slot::A), snapshot(&host, Slot::B));
        let b = bundle_of(&image(64 * 1024, 2), false, |_| {});
        let err = stage(&mut host, &trusted(), Cursor::new(b)).unwrap_err();
        assert!(matches!(err, Error::Refused(_)), "{err}");
        assert_eq!(host.opened_for_write, []);
        assert_eq!((snapshot(&host, Slot::A), snapshot(&host, Slot::B)), before);
    }

    #[test]
    fn the_host_refuses_a_direct_open_of_the_running_slot() {
        let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
        let err = host.open_slot(Slot::A, true).err().unwrap();
        assert_eq!(err.raw_os_error(), Some(16));
    }

    #[test]
    fn bad_bundles_are_rejected_before_any_write() {
        let img = image(64 * 1024, 4);
        let good = bundle_of(&img, false, |_| {});
        let other = SigningKey::from_bytes(&[4_u8; 32]).verifying_key();
        let mut truncated = good.clone();
        truncated.truncate(40);
        let mut bad_magic = good.clone();
        bad_magic[0] = 0;
        for (name, bytes, key) in [
            ("signature", good.clone(), other),
            ("truncated", truncated, trusted()),
            ("magic", bad_magic, trusted()),
        ] {
            let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
            let env_before = host.bootenv.borrow().data.clone();
            let err = stage(&mut host, &key, Cursor::new(bytes)).unwrap_err();
            assert!(matches!(err, Error::Bundle(_)), "{name}: {err}");
            assert!(host.opened_for_write.is_empty(), "{name}");
            assert_eq!(host.bootenv.borrow().data, env_before, "{name}");
        }
    }

    #[test]
    fn oversized_image_is_rejected_without_changing_state() {
        let mut host = FakeHost::new(Slot::A, "a", 64 * 1024);
        let env_before = host.bootenv.borrow().data.clone();
        let b = bundle_of(&image(128 * 1024, 3), false, |_| {});
        let err = stage(&mut host, &trusted(), Cursor::new(b)).unwrap_err();
        assert!(
            matches!(err, Error::Bundle(BundleError::Oversized { .. })),
            "{err}"
        );
        assert_eq!(host.bootenv.borrow().data, env_before);
        assert_eq!(host.slot(Slot::B).borrow().written, 0);
        // min_slot_size also gates the write.
        let b = bundle_of(&image(32 * 1024, 3), false, |p| {
            p.min_slot_size = Some(128 * 1024);
        });
        assert!(matches!(
            stage(&mut host, &trusted(), Cursor::new(b)).unwrap_err(),
            Error::Bundle(BundleError::Oversized { .. })
        ));
    }

    #[test]
    fn digest_mismatch_in_the_stream_leaves_the_slot_invalid() {
        let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
        let mut b = bundle_of(&image(64 * 1024, 6), false, |_| {});
        let n = b.len();
        b[n - 100] ^= 0xff;
        let err = stage(&mut host, &trusted(), Cursor::new(b)).unwrap_err();
        assert!(
            matches!(err, Error::Bundle(BundleError::DigestMismatch)),
            "{err}"
        );
        assert_eq!(host.env().env.get(state::KEY_STAGED), None);
        let slot_b = snapshot(&host, Slot::B);
        assert_eq!(
            &slot_b[..HEAD_LEN],
            &[0_u8; HEAD_LEN][..],
            "head stays invalidated"
        );
        assert_ne!(&slot_b[EXT4_MAGIC_OFFSET as usize..][..2], &[0x53, 0xef]);
    }

    #[test]
    fn interrupted_stage_leaves_the_old_slot_bootable() {
        let img = image(200 * 1024, 7);
        let good = bundle_of(&img, false, |_| {});
        let header_len = 13 + u32::from_le_bytes(good[9..13].try_into().unwrap()) as usize + 64;
        // Cut the transfer at several points, and also fail the device mid-write.
        for cut in [60, 200, 5000, 100 * 1024, good.len() - 1] {
            let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
            // Pretend a trial was already requested for the (now overwritten) slot.
            {
                let mut boot = host.env();
                boot.env.set(state::KEY_STAGED, "stale").unwrap();
                boot.env.set(state::KEY_TRIAL_SLOT, "b").unwrap();
                boot.env.set(state::KEY_TRIAL_LEFT, "1").unwrap();
                let mut dev = host.open_bootenv().unwrap();
                boot.save(&mut *dev).unwrap();
            }
            let a_before = snapshot(&host, Slot::A);
            let b_before = snapshot(&host, Slot::B);
            let err = stage(&mut host, &trusted(), Cursor::new(good[..cut].to_vec())).unwrap_err();
            assert!(
                matches!(err, Error::Bundle(BundleError::Truncated)),
                "cut {cut}: {err}"
            );
            let env = host.env().env;
            assert_eq!(env.get(state::KEY_CONFIRMED), Some("a"), "cut {cut}");
            if cut < header_len {
                // Rejected before anything happened: the state is exactly as it was.
                assert_eq!(env.get(state::KEY_STAGED), Some("stale"), "cut {cut}");
                assert_eq!(snapshot(&host, Slot::B), b_before, "cut {cut}");
            } else {
                assert_eq!(env.get(state::KEY_TRIAL_SLOT), None, "cut {cut}");
                assert_eq!(env.get(state::KEY_STAGED), None, "cut {cut}");
            }
            assert_eq!(snapshot(&host, Slot::A), a_before, "cut {cut}");
            if cut >= header_len {
                let b = snapshot(&host, Slot::B);
                assert_ne!(
                    &b[EXT4_MAGIC_OFFSET as usize..][..2],
                    &[0x53, 0xef],
                    "cut {cut}"
                );
            }
        }
        let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
        host.slot(Slot::B).borrow_mut().fail_after = Some(50 * 1024);
        let a_before = snapshot(&host, Slot::A);
        assert!(stage(&mut host, &trusted(), Cursor::new(good)).is_err());
        assert_eq!(snapshot(&host, Slot::A), a_before);
        assert_eq!(host.env().env.get(state::KEY_STAGED), None);
    }

    #[test]
    fn short_writes_to_the_slot_are_rejected() {
        let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
        host.slot(Slot::B).borrow_mut().max_write = Some(1000);
        let b = bundle_of(&image(64 * 1024, 8), false, |_| {});
        let err = stage(&mut host, &trusted(), Cursor::new(b)).unwrap_err();
        assert!(
            matches!(&err, Error::Io(e) if e.kind() == io::ErrorKind::WriteZero),
            "{err}"
        );
        assert_eq!(host.env().env.get(state::KEY_STAGED), None);
    }

    #[test]
    fn concurrent_update_is_refused() {
        let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
        host.busy = true;
        let b = bundle_of(&image(64 * 1024, 8), false, |_| {});
        assert!(matches!(
            stage(&mut host, &trusted(), Cursor::new(b)).unwrap_err(),
            Error::Io(_)
        ));
        assert!(trial(&mut host).is_err());
        assert!(confirm(&mut host).is_err());
        assert!(rollback(&mut host).is_err());
    }

    #[test]
    fn full_cycle_stage_trial_confirm() {
        let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
        let img = image(64 * 1024, 1);
        stage(
            &mut host,
            &trusted(),
            Cursor::new(bundle_of(&img, true, |_| {})),
        )
        .unwrap();
        assert_eq!(trial(&mut host).unwrap(), Slot::B);
        assert_eq!(host.reboots, 1);
        let env = host.env().env;
        assert_eq!(env.get(state::KEY_TRIAL_SLOT), Some("b"));
        assert_eq!(env.get(state::KEY_TRIAL_LEFT), Some("1"));

        // The selector consumes the trial and boots slot b.
        {
            let mut boot = host.env();
            boot.env.set(state::KEY_TRIAL_LEFT, "0").unwrap();
            let mut dev = host.open_bootenv().unwrap();
            boot.save(&mut *dev).unwrap();
        }
        host.running = Slot::B;
        assert!(
            status(&mut host)
                .unwrap()
                .contains("b (running, unconfirmed)")
        );
        assert_eq!(confirm(&mut host).unwrap(), Slot::B);
        assert_eq!(host.disarms, 1);
        let env = host.env().env;
        assert_eq!(env.get(state::KEY_CONFIRMED), Some("b"));
        assert_eq!(env.get(state::KEY_TRIAL_SLOT), None);
        assert!(status(&mut host).unwrap().contains("last trial: ok:b"));
    }

    #[test]
    fn confirm_from_the_wrong_slot_is_refused_and_does_not_disarm() {
        let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
        stage(
            &mut host,
            &trusted(),
            Cursor::new(bundle_of(&image(64 * 1024, 1), false, |_| {})),
        )
        .unwrap();
        trial(&mut host).unwrap();
        // The trial failed and the selector fell back to a.
        {
            let mut boot = host.env();
            boot.env.set(state::KEY_TRIAL_LEFT, "0").unwrap();
            let mut dev = host.open_bootenv().unwrap();
            boot.save(&mut *dev).unwrap();
        }
        let env_before = host.bootenv.borrow().data.clone();
        assert!(matches!(confirm(&mut host), Err(Error::Refused(_))));
        assert_eq!(host.disarms, 0);
        assert_eq!(host.bootenv.borrow().data, env_before);
        assert!(status(&mut host).unwrap().contains("failed"));
    }

    #[test]
    fn confirm_refuses_with_a_failed_required_unit() {
        let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
        stage(
            &mut host,
            &trusted(),
            Cursor::new(bundle_of(&image(64 * 1024, 1), false, |_| {})),
        )
        .unwrap();
        trial(&mut host).unwrap();
        {
            let mut boot = host.env();
            boot.env.set(state::KEY_TRIAL_LEFT, "0").unwrap();
            let mut dev = host.open_bootenv().unwrap();
            boot.save(&mut *dev).unwrap();
        }
        host.running = Slot::B;
        host.failed = vec!["sshd.service".into()];
        let err = confirm(&mut host).unwrap_err();
        assert!(err.to_string().contains("sshd.service"), "{err}");
        assert_eq!(host.disarms, 0);
        assert_eq!(host.env().env.get(state::KEY_CONFIRMED), Some("a"));
    }

    #[test]
    fn trial_needs_a_staged_release_and_a_valid_slot() {
        let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
        assert!(matches!(trial(&mut host), Err(Error::Refused(_))));
        assert_eq!(host.reboots, 0);
        // A torn stage leaves no digest, so trial is refused; and even with a
        // digest, an invalid target slot is refused.
        let mut boot = host.env();
        boot.env.set(state::KEY_STAGED, "ff").unwrap();
        let mut dev = host.open_bootenv().unwrap();
        boot.save(&mut *dev).unwrap();
        host.slot(Slot::B).borrow_mut().data[..HEAD_LEN].fill(0);
        let err = trial(&mut host).unwrap_err();
        assert!(err.to_string().contains("no valid ext4"), "{err}");
        assert_eq!(host.reboots, 0);
    }

    #[test]
    fn rollback_from_confirmed_switches_and_from_trial_abandons() {
        let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
        assert!(rollback(&mut host).is_err());
        let mut boot = host.env();
        boot.env.set("hatos_previous_confirmed", "b").unwrap();
        boot.save(&mut *host.open_bootenv().unwrap()).unwrap();
        assert_eq!(rollback(&mut host).unwrap(), Slot::B);
        assert_eq!(host.env().env.get(state::KEY_CONFIRMED), Some("b"));
        assert_eq!(host.reboots, 1);

        // Unconfirmed trial running on b: rollback keeps a confirmed.
        let mut host = FakeHost::new(Slot::B, "a", SLOT_LEN);
        {
            let mut boot = host.env();
            boot.env.set(state::KEY_TRIAL_SLOT, "b").unwrap();
            boot.env.set(state::KEY_TRIAL_LEFT, "0").unwrap();
            let mut dev = host.open_bootenv().unwrap();
            boot.save(&mut *dev).unwrap();
        }
        assert_eq!(rollback(&mut host).unwrap(), Slot::A);
        let env = host.env().env;
        assert_eq!(env.get(state::KEY_CONFIRMED), Some("a"));
        assert_eq!(env.get(state::KEY_TRIAL_SLOT), None);
    }

    #[test]
    fn rollback_refuses_an_invalid_other_slot() {
        let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
        let mut boot = host.env();
        boot.env.set("hatos_previous_confirmed", "b").unwrap();
        boot.save(&mut *host.open_bootenv().unwrap()).unwrap();
        host.slot(Slot::B).borrow_mut().data[..HEAD_LEN].fill(0);
        assert!(matches!(rollback(&mut host), Err(Error::Refused(_))));
        assert_eq!(host.reboots, 0);
        assert_eq!(host.env().env.get(state::KEY_CONFIRMED), Some("a"));
    }

    #[test]
    fn verify_bundle_checks_without_a_host() {
        let img = image(64 * 1024, 4);
        let good = bundle_of(&img, true, |_| {});
        assert_eq!(
            verify_bundle(Cursor::new(&good), &trusted())
                .unwrap()
                .version,
            "2.0"
        );
        let mut bad = good;
        let n = bad.len();
        bad[n - 50] ^= 1;
        assert!(verify_bundle(Cursor::new(bad), &trusted()).is_err());
    }

    #[test]
    fn status_reports_a_fresh_card() {
        let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
        let text = status(&mut host).unwrap();
        assert!(text.contains("running:    a"), "{text}");
        assert!(text.contains("trial:      none"), "{text}");
        assert!(text.contains("staged:     none"), "{text}");
    }

    #[test]
    fn a_torn_boot_environment_does_not_break_staging() {
        // One env copy is corrupt: the other is used and staging proceeds.
        let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
        host.bootenv.borrow_mut().data[crate::bootenv::REDUNDANT_OFFSET as usize + 30] ^= 0xff;
        let b = bundle_of(&image(64 * 1024, 8), false, |_| {});
        stage(&mut host, &trusted(), Cursor::new(b)).unwrap();
        assert!(host.env().env.get(state::KEY_STAGED).is_some());
        // Both copies corrupt: refuse everything instead of guessing.
        let mut host = FakeHost::new(Slot::A, "a", SLOT_LEN);
        host.bootenv.borrow_mut().data[30] ^= 0xff;
        host.bootenv.borrow_mut().data[crate::bootenv::REDUNDANT_OFFSET as usize + 30] ^= 0xff;
        assert!(matches!(status(&mut host), Err(Error::Env(_))));
    }
}
