//! The real device paths and the small system helpers behind them.
//!
//! Every path is a field of [`Paths`] so tests (and `hatosctl` tests) point
//! them at temporary files. None of these helpers is called by the host-side
//! `hatos-image release` commands.

use std::any::Any;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use ed25519_dalek::VerifyingKey;

use crate::bundle::parse_public_key;
use crate::device::{FileDevice, RawDevice};
use crate::error::Error;
use crate::state::{Slot, running_slot_from_cmdline};

/// Removes the lock file when the update ends.
struct LockGuard(PathBuf);

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Whether the process that wrote `lock` still exists. An unreadable or
/// unparsable lock counts as alive, so a half-written lock is never stolen.
fn lock_owner_alive(lock: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(lock) else {
        return true;
    };
    match text.trim().parse::<u32>() {
        Ok(pid) => Path::new(&format!("/proc/{pid}")).exists(),
        Err(_) => !text.trim().is_empty(),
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
    /// Lock file on the data partition.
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
            lock: "/data/.hatos-update.lock".into(),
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
    /// HATOS: the lock is a file created with `O_EXCL` that records the owner's
    /// process ID, not `flock(2)`, because the Rust kernel does not implement
    /// `flock`. A lock whose owner no longer exists is taken over.
    ///
    /// # Errors
    /// The lock file cannot be created, or another update holds the lock.
    pub fn lock(&self) -> io::Result<Box<dyn Any>> {
        for _ in 0..2 {
            match OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&self.lock)
            {
                Ok(mut file) => {
                    file.write_all(std::process::id().to_string().as_bytes())?;
                    return Ok(Box::new(LockGuard(self.lock.clone())));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    if !lock_owner_alive(&self.lock) {
                        // Stale: its owner died without releasing it.
                        let _ = std::fs::remove_file(&self.lock);
                        continue;
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "another update is in progress",
                    ));
                }
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "another update is in progress",
        ))
    }

    /// Disarm the watchdog by writing `V`.
    ///
    /// # Errors
    /// The node cannot be opened or written.
    pub fn disarm_watchdog(&self) -> io::Result<()> {
        let mut file: File = OpenOptions::new().write(true).open(&self.watchdog)?;
        file.write_all(b"V")
    }

    /// Read the trusted public key.
    ///
    /// # Errors
    /// The file is missing or not a valid key.
    pub fn trusted_key(&self) -> Result<VerifyingKey, Error> {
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
