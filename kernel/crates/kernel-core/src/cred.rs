//! POSIX process credentials (`uid`/`gid`/`euid`/`egid`/`suid`/`sgid`), capabilities, and DAC checks.

use crate::abi::errno;

/// Capability bit: bypass file ownership change restrictions (`CAP_CHOWN`).
pub const CAP_CHOWN: u64 = 1 << 0;
/// Capability bit: bypass file read/write/execute DAC checks (`CAP_DAC_OVERRIDE`).
pub const CAP_DAC_OVERRIDE: u64 = 1 << 1;
/// Capability bit: bypass file owner checks.
pub const CAP_FOWNER: u64 = 1 << 3;
/// Capability bit: bypass signal sender permission checks (`CAP_KILL`).
pub const CAP_KILL: u64 = 1 << 5;
/// Capability bit: `setgid` / supplementary GID manipulation (`CAP_SETGID`).
pub const CAP_SETGID: u64 = 1 << 6;
/// Capability bit: `setuid` / UID manipulation (`CAP_SETUID`).
pub const CAP_SETUID: u64 = 1 << 7;
/// Capability bit: configure network interfaces (`CAP_NET_ADMIN`).
pub const CAP_NET_ADMIN: u64 = 1 << 12;
/// Capability bit: mount/system administration (`CAP_SYS_ADMIN`).
pub const CAP_SYS_ADMIN: u64 = 1 << 21;
/// Capability bit: reboot/halt the system (`CAP_SYS_BOOT`).
pub const CAP_SYS_BOOT: u64 = 1 << 22;
/// Capability bit: alter process priority/nice and scheduling policies (`CAP_SYS_NICE`).
pub const CAP_SYS_NICE: u64 = 1 << 23;
/// Capability bit: override or raise hard resource limits (`CAP_SYS_RESOURCE`).
pub const CAP_SYS_RESOURCE: u64 = 1 << 24;
/// Highest Linux capability number defined by HATOS (`CAP_CHECKPOINT_RESTORE`).
pub const CAP_LAST_CAP: u32 = 40;
/// Full capability mask granted to root (`UID = 0`).
pub const ALL_CAPS: u64 = (1u64 << (CAP_LAST_CAP + 1)) - 1;
/// `prctl(2)` option: test whether a capability is in the calling thread's bounding set.
pub const PR_CAPBSET_READ: u64 = 23;
/// Sentinel passed to `setre*`/`setres*`/`setfs*` when leaving an ID unchanged (`(u32)-1`).
pub const ID_UNCHANGED: u32 = u32::MAX;
/// Maximum number of supplementary groups per task (`NGROUPS_MAX`).
pub const NGROUPS_MAX: usize = 64;
/// Linux filesystem capabilities cleared when `fsuid` leaves `UID 0` and restored when returning.
const CAP_FS_MASK: u64 = CAP_CHOWN | CAP_DAC_OVERRIDE | (1 << 2) | CAP_FOWNER | (1 << 4);

/// Per-process POSIX credentials and Linux capability masks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Credentials {
    pub uid: u32,
    pub euid: u32,
    pub suid: u32,
    pub fsuid: u32,
    pub gid: u32,
    pub egid: u32,
    pub sgid: u32,
    pub fsgid: u32,
    pub caps_effective: u64,
    pub caps_permitted: u64,
    groups: [u32; NGROUPS_MAX],
    ngroups: u8,
}

impl Default for Credentials {
    fn default() -> Self {
        Self::root()
    }
}

impl Credentials {
    /// Initial privileged root (`UID = 0`, `GID = 0`) credentials assigned to PID 1.
    #[must_use]
    pub const fn root() -> Self {
        Self {
            uid: 0,
            euid: 0,
            suid: 0,
            fsuid: 0,
            gid: 0,
            egid: 0,
            sgid: 0,
            fsgid: 0,
            caps_effective: ALL_CAPS,
            caps_permitted: ALL_CAPS,
            groups: [0; NGROUPS_MAX],
            ngroups: 0,
        }
    }

    /// Return `true` when `cap` is currently set in the effective capability mask.
    #[must_use]
    pub const fn is_privileged(&self, cap: u64) -> bool {
        (self.caps_effective & cap) == cap
    }

    /// Check whether this process may change an inode mode.
    #[must_use]
    pub const fn may_chmod(&self, owner: u32) -> bool {
        self.fsuid == owner || self.is_privileged(CAP_FOWNER)
    }

    /// Check whether this process may change an inode's owner or group.
    #[must_use]
    pub fn may_chown(&self, owner: u32, group: u32, uid: u32, gid: u32) -> bool {
        self.is_privileged(CAP_CHOWN)
            || (self.fsuid == owner
                && (uid == ID_UNCHANGED || uid == owner)
                && (gid == ID_UNCHANGED || gid == group || self.in_group(gid)))
    }

    /// Return the sorted slice of supplementary group IDs for this task.
    #[must_use]
    pub fn groups(&self) -> &[u32] {
        &self.groups[..usize::from(self.ngroups)]
    }

    /// Replace the supplementary group list (requires `CAP_SETGID` or `euid == 0`).
    ///
    /// # Errors
    /// Returns `-EPERM` if unprivileged or `-EINVAL` if `list.len() > NGROUPS_MAX`.
    pub fn setgroups(&mut self, list: &[u32]) -> Result<(), i64> {
        if !self.is_privileged(CAP_SETGID) && self.euid != 0 {
            return Err(-errno::EPERM);
        }
        if list.len() > NGROUPS_MAX {
            return Err(-errno::EINVAL);
        }
        let Ok(count) = u8::try_from(list.len()) else {
            return Err(-errno::EINVAL);
        };
        self.groups[..list.len()].copy_from_slice(list);
        self.groups[..list.len()].sort_unstable();
        self.ngroups = count;
        Ok(())
    }

    /// Return `true` when `gid` matches `fsgid` or any supplementary group.
    #[must_use]
    pub const fn in_group(&self, gid: u32) -> bool {
        if self.fsgid == gid {
            return true;
        }
        let len = self.ngroups as usize;
        let mut idx = 0;
        while idx < len {
            if self.groups[idx] == gid {
                return true;
            }
            idx += 1;
        }
        false
    }

    const fn apply_uid_caps(&mut self, prev_effective: u32) {
        if self.uid != 0 && self.euid != 0 && self.suid != 0 {
            self.caps_effective = 0;
            self.caps_permitted = 0;
        } else if prev_effective == 0 && self.euid != 0 {
            self.caps_effective = 0;
        } else if prev_effective != 0 && self.euid == 0 {
            self.caps_effective = self.caps_permitted;
        }
    }

    /// Apply POSIX `setuid(uid)` rules, dropping capabilities when leaving `UID 0`.
    ///
    /// # Errors
    /// Returns `-EPERM` if an unprivileged caller requests an unauthorized UID.
    pub fn setuid(&mut self, new_uid: u32) -> Result<(), i64> {
        let prev_effective = self.euid;
        if self.is_privileged(CAP_SETUID) || self.euid == 0 {
            self.uid = new_uid;
            self.euid = new_uid;
            self.suid = new_uid;
            self.fsuid = new_uid;
            self.apply_uid_caps(prev_effective);
            return Ok(());
        }
        if new_uid == self.uid || new_uid == self.suid {
            self.euid = new_uid;
            self.fsuid = new_uid;
            self.apply_uid_caps(prev_effective);
            Ok(())
        } else {
            Err(-errno::EPERM)
        }
    }

    /// Apply POSIX `setgid(gid)` rules.
    ///
    /// # Errors
    /// Returns `-EPERM` if an unprivileged caller requests an unauthorized GID.
    pub fn setgid(&mut self, new_gid: u32) -> Result<(), i64> {
        if self.is_privileged(CAP_SETGID) || self.euid == 0 {
            self.gid = new_gid;
            self.egid = new_gid;
            self.sgid = new_gid;
            self.fsgid = new_gid;
            return Ok(());
        }
        if new_gid == self.gid || new_gid == self.sgid {
            self.egid = new_gid;
            self.fsgid = new_gid;
            Ok(())
        } else {
            Err(-errno::EPERM)
        }
    }

    /// Apply POSIX/Linux `setreuid(ruid, euid)` (`ID_UNCHANGED` leaves field unchanged).
    ///
    /// # Errors
    /// Returns `-EPERM` for unauthorized changes.
    pub fn setreuid(&mut self, ruid: u32, euid: u32) -> Result<(), i64> {
        let priv_ok = self.is_privileged(CAP_SETUID) || self.euid == 0;
        let check_r = |v: u32| -> Result<Option<u32>, i64> {
            if v == ID_UNCHANGED {
                return Ok(None);
            }
            if priv_ok || v == self.uid || v == self.euid {
                Ok(Some(v))
            } else {
                Err(-errno::EPERM)
            }
        };
        let check_e = |v: u32| -> Result<Option<u32>, i64> {
            if v == ID_UNCHANGED {
                return Ok(None);
            }
            if priv_ok || v == self.uid || v == self.euid || v == self.suid {
                Ok(Some(v))
            } else {
                Err(-errno::EPERM)
            }
        };
        let nr = check_r(ruid)?;
        let ne = check_e(euid)?;
        let prev_real = self.uid;
        let prev_effective = self.euid;
        if let Some(u) = nr {
            self.uid = u;
        }
        if let Some(u) = ne {
            self.euid = u;
        }
        if nr.is_some() || ne.is_some_and(|u| u != prev_real) {
            self.suid = self.euid;
        }
        self.fsuid = self.euid;
        self.apply_uid_caps(prev_effective);
        Ok(())
    }

    /// Apply POSIX/Linux `setregid(rgid, egid)` (`ID_UNCHANGED` leaves field unchanged).
    ///
    /// # Errors
    /// Returns `-EPERM` for unauthorized changes.
    pub fn setregid(&mut self, rgid: u32, egid: u32) -> Result<(), i64> {
        let priv_ok = self.is_privileged(CAP_SETGID) || self.euid == 0;
        let check_r = |v: u32| -> Result<Option<u32>, i64> {
            if v == ID_UNCHANGED {
                return Ok(None);
            }
            if priv_ok || v == self.gid || v == self.egid {
                Ok(Some(v))
            } else {
                Err(-errno::EPERM)
            }
        };
        let check_e = |v: u32| -> Result<Option<u32>, i64> {
            if v == ID_UNCHANGED {
                return Ok(None);
            }
            if priv_ok || v == self.gid || v == self.egid || v == self.sgid {
                Ok(Some(v))
            } else {
                Err(-errno::EPERM)
            }
        };
        let nr = check_r(rgid)?;
        let ne = check_e(egid)?;
        let old_rgid = self.gid;
        if let Some(g) = nr {
            self.gid = g;
        }
        if let Some(g) = ne {
            self.egid = g;
        }
        if nr.is_some() || ne.is_some_and(|g| g != old_rgid) {
            self.sgid = self.egid;
        }
        self.fsgid = self.egid;
        Ok(())
    }

    /// Apply Linux `setfsuid(fsuid)`, always returning the previous filesystem UID.
    pub fn setfsuid(&mut self, fsuid: u32) -> u32 {
        let prev = self.fsuid;
        if fsuid != ID_UNCHANGED
            && (self.is_privileged(CAP_SETUID)
                || self.euid == 0
                || fsuid == self.uid
                || fsuid == self.euid
                || fsuid == self.suid
                || fsuid == self.fsuid)
        {
            self.fsuid = fsuid;
            if prev == 0 && self.fsuid != 0 {
                self.caps_effective &= !CAP_FS_MASK;
            } else if prev != 0 && self.fsuid == 0 {
                self.caps_effective |= self.caps_permitted & CAP_FS_MASK;
            }
        }
        prev
    }

    /// Apply Linux `setfsgid(fsgid)`, always returning the previous filesystem GID.
    pub fn setfsgid(&mut self, fsgid: u32) -> u32 {
        let prev = self.fsgid;
        if fsgid != ID_UNCHANGED
            && (self.is_privileged(CAP_SETGID)
                || self.euid == 0
                || fsgid == self.gid
                || fsgid == self.egid
                || fsgid == self.sgid
                || fsgid == self.fsgid)
        {
            self.fsgid = fsgid;
        }
        prev
    }

    /// Apply Linux `setresuid(ruid, euid, suid)` (`ID_UNCHANGED` leaves field unchanged).
    ///
    /// # Errors
    /// Returns `-EPERM` on unauthorized changes.
    pub fn setresuid(&mut self, ruid: u32, euid: u32, suid: u32) -> Result<(), i64> {
        let priv_ok = self.is_privileged(CAP_SETUID) || self.euid == 0;
        let check = |v: u32| -> Result<Option<u32>, i64> {
            if v == ID_UNCHANGED {
                return Ok(None);
            }
            if priv_ok || v == self.uid || v == self.euid || v == self.suid {
                Ok(Some(v))
            } else {
                Err(-errno::EPERM)
            }
        };
        let nr = check(ruid)?;
        let ne = check(euid)?;
        let ns = check(suid)?;
        let prev_effective = self.euid;
        if let Some(u) = nr {
            self.uid = u;
        }
        if let Some(u) = ne {
            self.euid = u;
        }
        if let Some(u) = ns {
            self.suid = u;
        }
        self.fsuid = self.euid;
        self.apply_uid_caps(prev_effective);
        Ok(())
    }

    /// Apply Linux `setresgid(rgid, egid, sgid)` (`ID_UNCHANGED` leaves field unchanged).
    ///
    /// # Errors
    /// Returns `-EPERM` on unauthorized changes.
    pub fn setresgid(&mut self, rgid: u32, egid: u32, sgid: u32) -> Result<(), i64> {
        let priv_ok = self.is_privileged(CAP_SETGID) || self.euid == 0;
        let check = |v: u32| -> Result<Option<u32>, i64> {
            if v == ID_UNCHANGED {
                return Ok(None);
            }
            if priv_ok || v == self.gid || v == self.egid || v == self.sgid {
                Ok(Some(v))
            } else {
                Err(-errno::EPERM)
            }
        };
        let nr = check(rgid)?;
        let ne = check(egid)?;
        let ns = check(sgid)?;
        if let Some(g) = nr {
            self.gid = g;
        }
        if let Some(g) = ne {
            self.egid = g;
        }
        if let Some(g) = ns {
            self.sgid = g;
        }
        self.fsgid = self.egid;
        Ok(())
    }

    /// Check classic UNIX `rwx` DAC permission bits for a file with `(owner_uid, group_gid, mode)`.
    #[must_use]
    pub const fn can_access(
        &self,
        owner_uid: u32,
        group_gid: u32,
        mode: u32,
        want_read: bool,
        want_write: bool,
        want_exec: bool,
    ) -> bool {
        if self.is_privileged(CAP_DAC_OVERRIDE) {
            if !want_exec || (mode & 0o111) != 0 {
                return true;
            }
            return true;
        }
        let shift = if self.fsuid == owner_uid {
            6
        } else if self.in_group(group_gid) {
            3
        } else {
            0
        };
        let bits = (mode >> shift) & 0o7;
        (!want_read || (bits & 0o4) != 0)
            && (!want_write || (bits & 0o2) != 0)
            && (!want_exec || (bits & 0o1) != 0)
    }

    /// Check whether this process is permitted to deliver a signal to `target`.
    #[must_use]
    pub const fn can_signal(&self, target: &Self) -> bool {
        if self.is_privileged(CAP_KILL) || self.euid == 0 {
            return true;
        }
        self.uid == target.uid
            || self.uid == target.suid
            || self.euid == target.uid
            || self.euid == target.suid
    }
}

/// `AT_SYMLINK_NOFOLLOW`: `fchownat` changes a symbolic link itself, not its target.
pub const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
/// `AT_EMPTY_PATH`: an empty name names the object the directory descriptor refers to.
pub const AT_EMPTY_PATH: u64 = 0x1000;

/// Checks `prctl(PR_CAPBSET_READ, cap)` against HATOS's full bounding set (`0..=CAP_LAST_CAP`).
///
/// Linux validates `arg2` as an `unsigned long` (`cap_valid(arg2)`), returning `1` for every
/// capability in `0..=CAP_LAST_CAP` and `-EINVAL` for any value above `CAP_LAST_CAP` (including
/// negative signed values converted to `u64` or values with non-zero upper 32 bits).
///
/// # Errors
///
/// Returns `-EINVAL` when `cap > u64::from(CAP_LAST_CAP)`.
pub const fn capbset_read(cap: u64) -> Result<i64, i64> {
    if cap <= CAP_LAST_CAP as u64 {
        Ok(1)
    } else {
        Err(-errno::EINVAL)
    }
}

/// Checks the flags of `fchownat` (contract K28). Returns whether the call follows a final
/// symbolic link, and whether an empty name is allowed.
///
/// # Errors
///
/// `EINVAL` for any bit other than `AT_SYMLINK_NOFOLLOW` and `AT_EMPTY_PATH`.
pub fn fchownat_flags(flags: u64) -> Result<(bool, bool), i64> {
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return Err(-errno::EINVAL);
    }
    Ok((flags & AT_SYMLINK_NOFOLLOW == 0, flags & AT_EMPTY_PATH != 0))
}

#[cfg(test)]
mod fchownat_tests {
    use super::*;

    #[test]
    fn no_flags_follow_and_refuse_an_empty_name() {
        assert_eq!(fchownat_flags(0), Ok((true, false)));
    }

    #[test]
    fn nofollow_and_empty_path_are_each_recorded() {
        assert_eq!(fchownat_flags(AT_SYMLINK_NOFOLLOW), Ok((false, false)));
        assert_eq!(fchownat_flags(AT_EMPTY_PATH), Ok((true, true)));
        assert_eq!(
            fchownat_flags(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH),
            Ok((false, true))
        );
    }

    #[test]
    fn an_unknown_flag_is_einval() {
        assert_eq!(fchownat_flags(0x800), Err(-errno::EINVAL));
        assert_eq!(fchownat_flags(0x400), Err(-errno::EINVAL));
    }

    #[test]
    fn capbset_read_accepts_every_defined_capability_and_rejects_others() {
        for cap in 0..=u64::from(CAP_LAST_CAP) {
            assert_eq!(capbset_read(cap), Ok(1), "cap {cap}");
            assert_ne!(ALL_CAPS & (1u64 << cap), 0, "ALL_CAPS bit {cap}");
        }
        for invalid in [
            u64::from(CAP_LAST_CAP) + 1,
            63,
            64,
            u64::from(u32::MAX),
            1u64 << 32,
            (-1_i64).cast_unsigned(),
            i64::MIN.cast_unsigned(),
        ] {
            assert_eq!(
                capbset_read(invalid),
                Err(-errno::EINVAL),
                "invalid cap {invalid:#x}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_and_non_root_dac_checks_follow_unix_rules() {
        let root = Credentials::root();
        assert!(root.can_access(1000, 1000, 0o000, true, true, true));

        let mut user = root;
        user.setgid(1000).expect("setgid");
        user.setuid(1000).expect("setuid");
        assert_eq!(user.caps_effective, 0);
        // Dropping privileges is irreversible via setuid(0).
        assert_eq!(user.setuid(0), Err(-errno::EPERM));

        // Owner RW, group R, other none (0640)
        assert!(user.can_access(1000, 1000, 0o640, true, true, false));
        assert!(!user.can_access(1000, 1000, 0o640, false, false, true));
        assert!(user.can_access(2000, 1000, 0o640, true, false, false));
        assert!(!user.can_access(2000, 1000, 0o640, false, true, false));
        assert!(!user.can_access(2000, 2000, 0o640, true, false, false));
    }

    #[test]
    fn setresuid_and_signal_isolation_enforce_uid_boundaries() {
        let root = Credentials::root();
        let mut a = root;
        a.setresuid(1000, 1000, 1000).expect("drop a");
        let mut b = root;
        b.setresuid(1001, 1001, 1001).expect("drop b");

        assert!(root.can_signal(&a));
        assert!(a.can_signal(&a));
        assert!(!a.can_signal(&b));
        assert!(!a.can_signal(&root));
        assert_eq!(
            a.setresuid(0, ID_UNCHANGED, ID_UNCHANGED),
            Err(-errno::EPERM)
        );
    }
}

#[cfg(test)]
mod chmod_tests {
    use super::*;

    #[test]
    fn owner_or_effective_capability_can_chmod() {
        let mut cred = Credentials::root();
        cred.euid = 1000;
        cred.fsuid = 1000;
        cred.caps_effective = 0;
        assert!(cred.may_chmod(1000));
        assert!(!cred.may_chmod(1001));
        cred.fsuid = 1001;
        assert!(cred.may_chmod(1001));
        cred.fsuid = 1000;
        cred.caps_permitted = CAP_FOWNER;
        assert!(!cred.may_chmod(1001));
        cred.caps_effective = CAP_FOWNER;
        assert!(cred.may_chmod(1001));
    }

    #[test]
    fn supplementary_groups_and_dac_checks() {
        let mut root = Credentials::root();
        assert_eq!(root.groups(), &[]);
        root.setgroups(&[42, 10, 42, 200]).expect("setgroups");
        assert_eq!(root.groups(), &[10, 42, 42, 200]);

        let too_many = [1u32; NGROUPS_MAX + 1];
        assert_eq!(root.setgroups(&too_many), Err(-errno::EINVAL));

        let mut user = root;
        user.setgid(1000).expect("setgid");
        user.setuid(1000).expect("setuid");
        // Preserves supplementary groups across privilege drop & copy (fork/execve).
        let mut forked = user;
        assert_eq!(forked.groups(), &[10, 42, 42, 200]);
        assert_eq!(forked.setgroups(&[1]), Err(-errno::EPERM));

        // DAC group check honors supplementary groups.
        assert!(forked.can_access(2000, 42, 0o640, true, false, false));
        assert!(!forked.can_access(2000, 42, 0o640, false, true, false));
        assert!(!forked.can_access(2000, 999, 0o640, true, false, false));

        root.setgroups(&[]).expect("clear groups");
        assert_eq!(root.groups(), &[]);
    }

    #[test]
    fn setreuid_setregid_and_fsuid_fsgid_follow_linux_rules() {
        let mut cred = Credentials::root();
        // High unsigned 32-bit IDs (above i32::MAX, != u32::MAX) are valid.
        cred.setreuid(ID_UNCHANGED, 0x8000_0000).expect("high euid");
        assert_eq!(cred.euid, 0x8000_0000);
        // Temporary drop preserves caps_permitted and restores caps_effective on return to 0.
        assert_eq!(cred.caps_effective, 0);
        assert_ne!(cred.caps_permitted, 0);
        cred.setreuid(ID_UNCHANGED, 0).expect("restore root euid");
        assert_eq!(cred.caps_effective, cred.caps_permitted);

        cred.setregid(ID_UNCHANGED, 0xffff_fffe).expect("high egid");
        assert_eq!(cred.egid, 0xffff_fffe);

        // setfsuid(1000) clears filesystem caps while retaining other caps; setfsuid(0) restores.
        assert_eq!(cred.setfsuid(1000), 0);
        assert_eq!(cred.fsuid, 1000);
        assert!(!cred.may_chmod(2000));
        assert!(!cred.can_access(2000, 2000, 0o600, true, false, false));
        assert_eq!(cred.setfsuid(0), 1000);
        assert!(cred.may_chmod(2000));

        // Unprivileged swap of real/effective/saved IDs permanently clears caps.
        cred.setresgid(100, 200, 300).expect("setresgid");
        cred.setresuid(1000, 2000, 3000).expect("setresuid");
        assert_eq!(cred.caps_effective, 0);
        assert_eq!(cred.caps_permitted, 0);

        // Unprivileged setreuid/setregid rejects unauthorized targets.
        assert_eq!(cred.setreuid(4000, ID_UNCHANGED), Err(-errno::EPERM));
        assert_eq!(cred.setreuid(ID_UNCHANGED, 4000), Err(-errno::EPERM));
        assert_eq!(cred.setregid(400, ID_UNCHANGED), Err(-errno::EPERM));
        assert_eq!(cred.setregid(ID_UNCHANGED, 400), Err(-errno::EPERM));

        // Setting euid to suid != old ruid updates suid as well.
        cred.setreuid(ID_UNCHANGED, 3000).expect("euid=suid");
        assert_eq!(
            (cred.uid, cred.euid, cred.suid, cred.fsuid),
            (1000, 3000, 3000, 3000)
        );
        cred.setreuid(3000, 1000).expect("swap ruid/euid");
        assert_eq!(
            (cred.uid, cred.euid, cred.suid, cred.fsuid),
            (3000, 1000, 1000, 1000)
        );

        // setfsuid/setfsgid always return previous value, even on invalid/unprivileged input.
        assert_eq!(cred.setfsuid(4000), 1000);
        assert_eq!(cred.fsuid, 1000);
        assert_eq!(cred.setfsuid(3000), 1000);
        assert_eq!(cred.fsuid, 3000);
        assert!(cred.can_access(3000, 999, 0o600, true, true, false));

        assert_eq!(cred.setfsgid(999), 200);
        assert_eq!(cred.fsgid, 200);
        assert_eq!(cred.setfsgid(300), 200);
        assert_eq!(cred.fsgid, 300);
        assert!(cred.can_access(9999, 300, 0o640, true, false, false));
    }
}
