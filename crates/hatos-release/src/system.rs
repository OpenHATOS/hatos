//! The real device paths and the small system helpers behind them.
//!
//! Every path is a field of [`Paths`] so tests (and `hatosctl` tests) point
//! them at temporary files. None of these helpers is called by the host-side
//! `hatos-image release` commands.

use std::any::Any;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use ed25519_dalek::VerifyingKey;

use crate::bundle::parse_public_key;
use crate::device::{FileDevice, RawDevice};
use crate::error::Error;
use crate::state::{Slot, running_slot_from_cmdline};
use crate::trust::{MAX_POLICY, Policy, now_unix};

/// Removes the lock file when the update ends.
struct LockGuard(PathBuf);

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn busy_lock() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "another update is in progress")
}

fn create_lock(lock: &Path) -> io::Result<LockGuard> {
    symlink(std::process::id().to_string(), lock).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            busy_lock()
        } else {
            error
        }
    })?;
    Ok(LockGuard(lock.to_owned()))
}

/// Unreadable or incomplete owner records must stay locked.
fn lock_owner_alive(lock: &Path) -> bool {
    match std::fs::read_link(lock) {
        Ok(target) => target
            .to_str()
            .and_then(|text| text.parse::<u32>().ok())
            .is_none_or(|pid| Path::new(&format!("/proc/{pid}")).exists()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        // Accept older PID files as well as atomically created symlinks.
        Err(_) => std::fs::read_to_string(lock)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
            .is_none_or(|pid| Path::new(&format!("/proc/{pid}")).exists()),
    }
}

/// Locations of the update-related device nodes and files.
#[derive(Debug, Clone)]
pub struct Paths {
    /// Kernel command line.
    pub cmdline: PathBuf,
    /// Boot environment node (two 16 KiB copies back to back).
    pub bootenv: PathBuf,
    /// Slot A partition.
    pub slot_a: PathBuf,
    /// Slot B partition.
    pub slot_b: PathBuf,
    /// Watchdog node.
    pub watchdog: PathBuf,
    /// Single-writer lock in the current boot’s runtime directory.
    pub lock: PathBuf,
    /// Trusted ed25519 public key (hex).
    pub trusted_key: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Self {
            cmdline: "/proc/cmdline".into(),
            bootenv: "/dev/hatos-bootenv".into(),
            slot_a: Slot::A.device_path().into(),
            slot_b: Slot::B.device_path().into(),
            watchdog: "/dev/watchdog".into(),
            lock: "/run/hatos-update.lock".into(),
            trusted_key: "/etc/local/update/trusted.pub".into(),
        }
    }
}

impl Paths {
    /// The partition node for a slot.
    #[must_use]
    pub fn slot(&self, slot: Slot) -> &Path {
        match slot {
            Slot::A => &self.slot_a,
            Slot::B => &self.slot_b,
        }
    }

    /// Read the running slot from the command line.
    ///
    /// # Errors
    /// The command line is unreadable or names no slot.
    pub fn running_slot(&self) -> Result<Slot, Error> {
        let text = std::fs::read_to_string(&self.cmdline)?;
        running_slot_from_cmdline(&text).ok_or_else(|| {
            Error::Refused("kernel command line has no hatos.root=LABEL=hatos-root-<a|b>".into())
        })
    }

    /// Open a node for raw access. Never creates or truncates.
    ///
    /// # Errors
    /// The open failed.
    pub fn open_device(path: &Path, write: bool) -> io::Result<Box<dyn RawDevice>> {
        let file = OpenOptions::new().read(true).write(write).open(path)?;
        Ok(Box::new(FileDevice::new(file)))
    }

    /// Take the exclusive update lock; it is released when the value drops.
    ///
    /// A symlink records its owner PID atomically. A separate claim serializes
    /// stale-lock recovery so two writers cannot unlink each other's locks.
    /// The runtime filesystem clears abandoned recovery claims on reboot.
    ///
    /// # Errors
    /// The lock cannot be created or another update holds it.
    pub fn lock(&self) -> io::Result<Box<dyn Any>> {
        match create_lock(&self.lock) {
            Ok(guard) => return Ok(Box::new(guard)),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
        if lock_owner_alive(&self.lock) {
            return Err(busy_lock());
        }
        let reclaim = self.lock.with_extension("reclaim");
        let _claim = create_lock(&reclaim)?;
        if lock_owner_alive(&self.lock) {
            return Err(busy_lock());
        }
        match std::fs::remove_file(&self.lock) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        Ok(Box::new(create_lock(&self.lock)?))
    }

    /// Disarm the watchdog by writing `V`.
    ///
    /// # Errors
    /// The node cannot be opened or written.
    pub fn disarm_watchdog(&self) -> io::Result<()> {
        let mut file: File = OpenOptions::new().write(true).open(&self.watchdog)?;
        file.write_all(b"V")
    }

    fn trust_dir(&self) -> &Path {
        self.trusted_key
            .parent()
            .expect("trusted key resides in the update directory")
    }

    fn offline_root(&self) -> Result<Option<VerifyingKey>, Error> {
        let path = self.trust_dir().join("root.pub");
        match std::fs::read_to_string(&path) {
            Ok(root) => parse_public_key(&root).map(Some),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                for managed in [&path, &self.trust_dir().join("trust.json")] {
                    match std::fs::symlink_metadata(managed) {
                        Ok(_) => {
                            return Err(Error::Refused(
                                "managed update root public key is missing".into(),
                            ));
                        }
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error.into()),
                    }
                }
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    fn saved_policy(&self, root: &VerifyingKey) -> Result<Option<Policy>, Error> {
        let file = match File::open(self.trust_dir().join("trust.json")) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut document = Vec::new();
        file.take(MAX_POLICY + 1).read_to_end(&mut document)?;
        Policy::verify(&document, root).map(Some)
    }

    /// Apply a root-signed policy while excluding concurrent update writers.
    ///
    /// # Errors
    /// The root is not provisioned, the policy is invalid or stale, or the
    /// file could not be saved durably.
    pub fn install_policy(&self, document: &[u8]) -> Result<Policy, Error> {
        let _lock = self.lock()?;
        let root = self.offline_root()?.ok_or_else(|| {
            Error::Refused(
                "provision the offline root public key at /etc/local/update/root.pub".into(),
            )
        })?;
        let next = Policy::verify(document, &root)?;
        let previous = self.saved_policy(&root)?;
        next.check_replacement(previous.as_ref(), now_unix()?)?;
        let directory = File::open(self.trust_dir())?;
        if previous.as_ref() == Some(&next) {
            directory.sync_all()?;
            return Ok(next);
        }
        let mut file = tempfile::NamedTempFile::new_in(self.trust_dir())?;
        file.write_all(document)?;
        file.as_file().sync_all()?;
        file.persist(self.trust_dir().join("trust.json"))
            .map_err(|error| error.error)?;
        directory.sync_all()?;
        Ok(next)
    }

    /// Return the delegated signing key if an offline root is provisioned.
    ///
    /// # Errors
    /// A provisioned root or its policy cannot be read, or the policy is invalid,
    /// expired or revoked.
    pub fn managed_key(&self) -> Result<Option<VerifyingKey>, Error> {
        let Some(root) = self.offline_root()? else {
            return Ok(None);
        };
        self.saved_policy(&root)?
            .ok_or_else(|| Error::Refused("install the offline-root signing policy first".into()))?
            .key(now_unix()?)
            .map(Some)
    }

    /// Read the trusted public key.
    ///
    /// # Errors
    /// The file is missing or not a valid key.
    pub fn trusted_key(&self) -> Result<VerifyingKey, Error> {
        if let Some(key) = self.managed_key()? {
            return Ok(key);
        }
        let text = std::fs::read_to_string(&self.trusted_key).map_err(|e| {
            Error::Refused(format!(
                "cannot read trusted key {}: {e}",
                self.trusted_key.display()
            ))
        })?;
        parse_public_key(&text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(dir: &Path) -> Paths {
        Paths {
            cmdline: dir.join("cmdline"),
            bootenv: dir.join("bootenv"),
            slot_a: dir.join("a"),
            slot_b: dir.join("b"),
            watchdog: dir.join("watchdog"),
            lock: dir.join("lock"),
            trusted_key: dir.join("trusted.pub"),
        }
    }

    #[test]
    fn running_slot_comes_from_the_command_line() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(dir.path());
        assert!(p.running_slot().is_err());
        std::fs::write(&p.cmdline, "quiet hatos.root=LABEL=hatos-root-b\n").unwrap();
        assert_eq!(p.running_slot().unwrap(), Slot::B);
        std::fs::write(&p.cmdline, "quiet\n").unwrap();
        assert!(matches!(p.running_slot(), Err(Error::Refused(_))));
    }

    #[test]
    fn lock_is_exclusive_and_released_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(dir.path());
        let held = p.lock().unwrap();
        let err = p.lock().err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        drop(held);
        assert!(p.lock().is_ok());
    }

    #[test]
    fn a_lock_left_by_a_dead_process_is_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(dir.path());
        std::fs::write(&p.lock, u32::MAX.to_string()).unwrap();
        assert!(p.lock().is_ok());
        // A lock owned by a live process (this one) is respected.
        std::fs::write(&p.lock, std::process::id().to_string()).unwrap();
        assert_eq!(p.lock().err().unwrap().kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn stale_recovery_is_serialized_and_incomplete_records_are_held() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(dir.path());
        std::fs::write(&p.lock, "").unwrap();
        assert_eq!(p.lock().err().unwrap().kind(), io::ErrorKind::WouldBlock);
        std::fs::write(&p.lock, u32::MAX.to_string()).unwrap();
        let recovery = create_lock(&p.lock.with_extension("reclaim")).unwrap();
        assert_eq!(p.lock().err().unwrap().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(
            std::fs::read_to_string(&p.lock).unwrap(),
            u32::MAX.to_string()
        );
        drop(recovery);
        let owner = p.lock().unwrap();
        assert_eq!(
            std::fs::read_link(&p.lock).unwrap(),
            PathBuf::from(std::process::id().to_string())
        );
        assert_eq!(p.lock().err().unwrap().kind(), io::ErrorKind::WouldBlock);
        drop(owner);
        assert!(std::fs::symlink_metadata(&p.lock).is_err());
    }

    #[test]
    fn watchdog_gets_a_v_and_a_missing_node_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(dir.path());
        assert!(p.disarm_watchdog().is_err());
        std::fs::write(&p.watchdog, "").unwrap();
        p.disarm_watchdog().unwrap();
        assert_eq!(std::fs::read(&p.watchdog).unwrap(), b"V");
    }

    #[test]
    fn open_device_never_creates() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Paths::open_device(&dir.path().join("none"), true).is_err());
    }

    #[test]
    fn managed_key_never_falls_back_after_provisioning_or_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        let root = ed25519_dalek::SigningKey::from_bytes(&[1; 32]);
        let release = ed25519_dalek::SigningKey::from_bytes(&[2; 32]).verifying_key();
        let release_hex = crate::hex::encode(&release.to_bytes());
        std::fs::write(&paths.trusted_key, &release_hex).unwrap();
        assert_eq!(paths.trusted_key().unwrap(), release);
        std::fs::write(
            dir.path().join("root.pub"),
            crate::hex::encode(&root.verifying_key().to_bytes()),
        )
        .unwrap();
        assert!(paths.trusted_key().is_err());

        let policy = Policy {
            epoch: 1,
            expires_unix: u64::MAX,
            release_key: Some(release_hex),
        };
        let first = policy.sign(&root, 0).unwrap();
        paths.install_policy(&first).unwrap();
        paths.install_policy(&first).unwrap();
        assert_eq!(paths.trusted_key().unwrap(), release);

        let revoked = Policy {
            epoch: 2,
            release_key: None,
            ..policy
        };
        paths
            .install_policy(&revoked.sign(&root, 0).unwrap())
            .unwrap();
        assert!(paths.trusted_key().is_err());
        assert!(paths.install_policy(&first).is_err());
        assert!(paths.trusted_key().is_err());
        std::fs::remove_file(dir.path().join("root.pub")).unwrap();
        assert!(
            paths
                .trusted_key()
                .unwrap_err()
                .to_string()
                .contains("root public key is missing")
        );
    }

    #[test]
    fn trusted_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = paths(dir.path());
        assert!(p.trusted_key().is_err());
        let key = ed25519_dalek::SigningKey::from_bytes(&[1; 32]).verifying_key();
        std::fs::write(
            &p.trusted_key,
            format!("{}\n", crate::hex::encode(&key.to_bytes())),
        )
        .unwrap();
        assert_eq!(p.trusted_key().unwrap(), key);
    }
}
