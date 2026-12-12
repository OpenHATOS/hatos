//! Slot-state transitions over the boot environment (pure, no I/O).
//!
//! Keys (see `docs/system-updates.md` and the boot selector in
//! `kernel/crates/hatos-boot/src/boot.rs`):
//! `hatos_confirmed_slot`, `hatos_trial_slot`, `hatos_trial_left` (the selector
//! sets it to `0` before handing off to the trial), `hatos_staged_digest` and
//! `hatos_last_trial` (`ok:<slot>`, `failed:<slot>`, `rolledback:<slot>` or
//! `none`).

use crate::env::{EnvError, EnvStore};
use crate::error::Error;

/// Confirmed slot key.
pub const KEY_CONFIRMED: &str = "hatos_confirmed_slot";
/// Trial slot key.
pub const KEY_TRIAL_SLOT: &str = "hatos_trial_slot";
/// Remaining trial boot attempts.
pub const KEY_TRIAL_LEFT: &str = "hatos_trial_left";
/// Hex SHA-256 of the staged slot image.
pub const KEY_STAGED: &str = "hatos_staged_digest";
/// Signing key that verified the staged slot, encoded in lowercase hex.
pub const KEY_STAGED_KEY: &str = "hatos_staged_key";
/// Result of the last trial.
pub const KEY_LAST_TRIAL: &str = "hatos_last_trial";

/// One of the two system slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// Partition 2, label `hatos-root-a`.
    A,
    /// Partition 3, label `hatos-root-b`.
    B,
}

impl Slot {
    /// Parse `a` or `b` (lower case, as written to the environment).
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "a" => Some(Self::A),
            "b" => Some(Self::B),
            _ => None,
        }
    }

    /// Environment spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
        }
    }

    /// The other slot.
    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }

    /// Block device node of the slot's root partition.
    #[must_use]
    pub const fn device_path(self) -> &'static str {
        match self {
            Self::A => "/dev/mmcblk0p2",
            Self::B => "/dev/mmcblk0p3",
        }
    }
}

impl std::fmt::Display for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Find the running slot in a kernel command line
/// (`hatos.root=LABEL=hatos-root-<a|b>`).
#[must_use]
pub fn running_slot_from_cmdline(cmdline: &str) -> Option<Slot> {
    cmdline
        .split_whitespace()
        .find_map(|word| word.strip_prefix("hatos.root=LABEL=hatos-root-"))
        .and_then(Slot::parse)
}

/// The update state as recorded in the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    /// Slot the system booted from.
    pub running: Slot,
    /// Slot the selector boots by default.
    pub confirmed: Slot,
    /// Slot of a pending or consumed trial.
    pub trial: Option<Slot>,
    /// Remaining trial attempts.
    pub trial_left: u32,
    /// Digest of the staged image, if any.
    pub staged: Option<String>,
    /// Last trial result text.
    pub last_trial: String,
}

/// Where a trial stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trial {
    /// No trial recorded.
    None,
    /// A trial boot is requested and has not happened yet.
    Pending(Slot),
    /// The trial slot is running and unconfirmed.
    Running(Slot),
    /// The trial was consumed but the confirmed slot is running: it failed.
    Failed(Slot),
}

impl View {
    /// Read the state. A missing confirmed slot defaults to `a`, as in the selector.
    #[must_use]
    pub fn read(env: &EnvStore, running: Slot) -> Self {
        Self {
            running,
            confirmed: env
                .get(KEY_CONFIRMED)
                .and_then(Slot::parse)
                .unwrap_or(Slot::A),
            trial: env.get(KEY_TRIAL_SLOT).and_then(Slot::parse),
            trial_left: env
                .get(KEY_TRIAL_LEFT)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            staged: env.get(KEY_STAGED).map(str::to_owned),
            last_trial: env.get(KEY_LAST_TRIAL).unwrap_or("none").to_owned(),
        }
    }

    /// Classify the trial.
    #[must_use]
    pub fn trial_state(&self) -> Trial {
        match self.trial {
            None => Trial::None,
            Some(t) if t == self.confirmed => Trial::None,
            Some(t) if self.trial_left > 0 => Trial::Pending(t),
            Some(t) if t == self.running => Trial::Running(t),
            Some(t) => Trial::Failed(t),
        }
    }
}

const KEY_PREVIOUS_CONFIRMED: &str = "hatos_previous_confirmed";

fn clear_trial(env: &mut EnvStore) {
    env.unset(KEY_TRIAL_SLOT);
    env.unset(KEY_TRIAL_LEFT);
}

fn set(env: &mut EnvStore, key: &str, val: &str) -> Result<(), EnvError> {
    env.set(key, val)
}

/// Choose and prepare the slot to stage into. Clears any pending or failed
/// trial and the old staged digest, so an interrupted stage can never be
/// booted by a leftover trial request. The caller saves the environment
/// before touching the slot.
///
/// # Errors
/// Refused when the running slot is not the confirmed slot (an unconfirmed
/// trial is running: the only other slot is the confirmed release), or when
/// the environment cannot hold the keys.
pub fn begin_stage(env: &mut EnvStore, running: Slot) -> Result<Slot, Error> {
    let view = View::read(env, running);
    if view.running != view.confirmed {
        return Err(Error::Refused(format!(
            "running slot {} is not the confirmed slot {}; confirm or roll back first so the \
             confirmed release is not overwritten",
            view.running, view.confirmed
        )));
    }
    let target = view.running.other();
    if target == view.running || target == view.confirmed {
        return Err(Error::Refused("refusing to write the running slot".into()));
    }
    if let Trial::Failed(slot) = view.trial_state() {
        set(env, KEY_LAST_TRIAL, &format!("failed:{slot}"))?;
    }
    clear_trial(env);
    env.unset(KEY_STAGED);
    env.unset(KEY_STAGED_KEY);
    env.unset(KEY_PREVIOUS_CONFIRMED);
    Ok(target)
}

/// Environment key holding the release generation installed in `slot`.
pub(crate) const fn generation_key(slot: Slot) -> &'static str {
    match slot {
        Slot::A => "hatos_release_gen_a",
        Slot::B => "hatos_release_gen_b",
    }
}

/// Return the recorded generation of the current confirmed release.
#[must_use]
pub fn confirmed_generation(env: &EnvStore) -> u64 {
    let slot = env
        .get(KEY_CONFIRMED)
        .and_then(Slot::parse)
        .unwrap_or(Slot::A);
    env.get(generation_key(slot))
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

/// Return the highest confirmed generation, including explicit rollbacks.
#[must_use]
pub fn generation_floor(env: &EnvStore) -> u64 {
    let highest: u64 = env
        .get("hatos_confirmed_generation")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    highest.max(confirmed_generation(env))
}

/// An interrupted download may be retried, but a failed trial must not be
/// rearmed automatically on every boot.
pub(crate) fn check_nvme_stage(env: &mut EnvStore, running: Slot, next: u64) -> Result<(), Error> {
    const FAILED: &str = "hatos_nvme_failed_generation";
    let attempted = match View::read(env, running).trial_state() {
        Trial::Failed(slot) => {
            let generation = env
                .get(generation_key(slot))
                .and_then(|value| value.parse::<u64>().ok())
                .ok_or_else(|| Error::Refused("missing failed generation".into()))?;
            // begin_stage clears the trial before the first slot write.
            env.set(FAILED, &generation.to_string())?;
            generation
        }
        Trial::Pending(_) => return Err(Error::Refused("trial already pending".into())),
        _ => env
            .get(FAILED)
            .unwrap_or("0")
            .parse()
            .map_err(|_| Error::Refused("invalid failed generation".into()))?,
    };
    if next <= generation_floor(env).max(attempted) {
        return Err(Error::NotNewer);
    }
    Ok(())
}

/// Refuse a release below the highest previously confirmed generation.
///
/// # Errors
/// The release is older than the recorded generation.
pub fn check_not_downgrade(env: &EnvStore, generation: u64) -> Result<(), Error> {
    let floor = generation_floor(env);
    if generation < floor {
        return Err(Error::Refused(format!(
            "release generation {generation} is older than confirmed generation {floor}; downgrades are refused"
        )));
    }
    Ok(())
}

fn remember_generation(env: &mut EnvStore, floor: u64) -> Result<(), EnvError> {
    let highest = generation_floor(env).max(floor);
    set(env, "hatos_confirmed_generation", &highest.to_string())
}

/// Record the generation installed in `slot`.
///
/// # Errors
/// The environment cannot hold the key.
pub fn record_generation(env: &mut EnvStore, slot: Slot, generation: u64) -> Result<(), Error> {
    Ok(set(env, generation_key(slot), &generation.to_string())?)
}

/// Record a verified staged image.
///
/// # Errors
/// The environment cannot hold the key.
pub fn finish_stage(env: &mut EnvStore, digest_hex: &str) -> Result<(), Error> {
    Ok(set(env, KEY_STAGED, digest_hex)?)
}

/// Request one trial boot of the staged slot.
///
/// # Errors
/// Refused when nothing is staged or the running slot is not the confirmed one.
pub fn begin_trial(env: &mut EnvStore, running: Slot) -> Result<Slot, Error> {
    let view = View::read(env, running);
    if view.running != view.confirmed {
        return Err(Error::Refused(format!(
            "running slot {} is not the confirmed slot {}",
            view.running, view.confirmed
        )));
    }
    if view.staged.is_none() {
        return Err(Error::Refused(
            "no staged release; run `update stage` first".into(),
        ));
    }
    let target = view.confirmed.other();
    if let Trial::Failed(slot) = view.trial_state() {
        set(env, KEY_LAST_TRIAL, &format!("failed:{slot}"))?;
    }
    set(env, KEY_TRIAL_SLOT, target.as_str())?;
    set(env, KEY_TRIAL_LEFT, "1")?;
    Ok(target)
}

/// Make the running trial slot the confirmed slot.
///
/// # Errors
/// Refused unless the running slot is the unconfirmed trial slot.
pub fn confirm(env: &mut EnvStore, running: Slot) -> Result<(), Error> {
    let view = View::read(env, running);
    match view.trial_state() {
        Trial::Running(slot) if slot == running => {}
        _ if view.trial.is_none() && view.running == view.confirmed => {
            return Err(Error::Refused(format!(
                "slot {running} is already confirmed; nothing to confirm"
            )));
        }
        _ => {
            return Err(Error::Refused(format!(
                "slot {running} is not the trial slot (trial: {}, confirmed: {})",
                view.trial.map_or("none", Slot::as_str),
                view.confirmed
            )));
        }
    }
    let floor = generation_floor(env);
    set(env, KEY_PREVIOUS_CONFIRMED, view.confirmed.as_str())?;
    set(env, KEY_CONFIRMED, running.as_str())?;
    remember_generation(env, floor)?;
    clear_trial(env);
    env.unset(KEY_STAGED);
    env.unset(KEY_STAGED_KEY);
    set(env, KEY_LAST_TRIAL, &format!("ok:{running}"))?;
    Ok(())
}

/// Roll back. From the unconfirmed trial slot this abandons the trial and
/// keeps the confirmed slot. From the confirmed slot it makes the other slot
/// the confirmed one, if `other_valid` says it holds a filesystem. Returns the
/// slot the next boot uses.
///
/// # Errors
/// Refused when the other slot holds no valid filesystem.
pub fn rollback(env: &mut EnvStore, running: Slot, other_valid: bool) -> Result<Slot, Error> {
    let view = View::read(env, running);
    let next = if view.running == view.confirmed {
        let other = view.confirmed.other();
        if env.get(KEY_PREVIOUS_CONFIRMED) != Some(other.as_str()) {
            return Err(Error::Refused(
                "no previous confirmed release in the other slot".into(),
            ));
        }
        if !other_valid {
            return Err(Error::Refused(format!(
                "slot {other} holds no valid ext4 filesystem; nothing to roll back to"
            )));
        }
        remember_generation(env, generation_floor(env))?;
        set(env, KEY_PREVIOUS_CONFIRMED, running.as_str())?;
        set(env, KEY_CONFIRMED, other.as_str())?;
        other
    } else {
        view.confirmed
    };
    clear_trial(env);
    env.unset(KEY_STAGED);
    env.unset(KEY_STAGED_KEY);
    set(env, KEY_LAST_TRIAL, &format!("rolledback:{}", view.running))?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Slot::{A, B};

    fn env(confirmed: &str) -> EnvStore {
        let mut e = EnvStore::new();
        e.set(KEY_CONFIRMED, confirmed).unwrap();
        e
    }

    fn refused<T: std::fmt::Debug>(r: Result<T, Error>) -> String {
        match r {
            Err(Error::Refused(why)) => why,
            other => panic!("expected refusal, got {other:?}"),
        }
    }

    #[test]
    fn cmdline_parsing() {
        let c = "console=ttyAMA0 hatos.root=LABEL=hatos-root-b quiet";
        assert_eq!(running_slot_from_cmdline(c), Some(B));
        assert_eq!(
            running_slot_from_cmdline("hatos.root=LABEL=hatos-root-c"),
            None
        );
        assert_eq!(running_slot_from_cmdline("root=/dev/mmcblk0p2"), None);
    }

    #[test]
    fn stage_targets_the_inactive_slot_and_clears_trial_state() {
        let mut e = env("a");
        e.set(KEY_TRIAL_SLOT, "b").unwrap();
        e.set(KEY_TRIAL_LEFT, "1").unwrap();
        e.set(KEY_STAGED, "old").unwrap();
        assert_eq!(begin_stage(&mut e, A).unwrap(), B);
        assert_eq!(e.get(KEY_TRIAL_SLOT), None);
        assert_eq!(e.get(KEY_TRIAL_LEFT), None);
        assert_eq!(e.get(KEY_STAGED), None);
        finish_stage(&mut e, "ff").unwrap();
        assert_eq!(e.get(KEY_STAGED), Some("ff"));
    }

    #[test]
    fn stage_never_targets_the_running_or_confirmed_slot() {
        // Booted into the unconfirmed trial slot b: the only other slot is the
        // confirmed a, which must not be overwritten.
        let mut e = env("a");
        e.set(KEY_TRIAL_SLOT, "b").unwrap();
        e.set(KEY_TRIAL_LEFT, "0").unwrap();
        assert!(refused(begin_stage(&mut e, B)).contains("confirmed"));
        for running in [A, B] {
            let mut e = env(running.as_str());
            let target = begin_stage(&mut e, running).unwrap();
            assert_ne!(target, running);
        }
    }

    #[test]
    fn a_failed_trial_is_recorded_when_the_next_stage_starts() {
        let mut e = env("a");
        e.set(KEY_TRIAL_SLOT, "b").unwrap();
        e.set(KEY_TRIAL_LEFT, "0").unwrap();
        begin_stage(&mut e, A).unwrap();
        assert_eq!(e.get(KEY_LAST_TRIAL), Some("failed:b"));
    }

    #[test]
    fn trial_needs_a_staged_release_and_the_confirmed_slot() {
        let mut e = env("a");
        assert!(refused(begin_trial(&mut e, A)).contains("no staged"));
        finish_stage(&mut e, "ff").unwrap();
        assert!(refused(begin_trial(&mut e, B)).contains("not the confirmed"));
        assert_eq!(begin_trial(&mut e, A).unwrap(), B);
        assert_eq!(e.get(KEY_TRIAL_SLOT), Some("b"));
        assert_eq!(e.get(KEY_TRIAL_LEFT), Some("1"));
        assert_eq!(View::read(&e, A).trial_state(), Trial::Pending(B));
    }

    #[test]
    fn confirm_succeeds_only_from_the_consumed_trial_slot() {
        let mut e = env("a");
        e.set(KEY_TRIAL_SLOT, "b").unwrap();
        e.set(KEY_TRIAL_LEFT, "0").unwrap();
        e.set(KEY_STAGED, "ff").unwrap();
        record_generation(&mut e, A, 1).unwrap();
        record_generation(&mut e, B, 2).unwrap();
        // Wrong slot: the old confirmed slot is running (trial fell back).
        assert!(refused(confirm(&mut e.clone(), A)).contains("not the trial slot"));
        confirm(&mut e, B).unwrap();
        assert_eq!(e.get(KEY_CONFIRMED), Some("b"));
        assert_eq!(e.get(KEY_TRIAL_SLOT), None);
        assert_eq!(e.get(KEY_TRIAL_LEFT), None);
        assert_eq!(e.get(KEY_STAGED), None);
        assert_eq!(e.get(KEY_LAST_TRIAL), Some("ok:b"));
        assert_eq!(e.get(KEY_PREVIOUS_CONFIRMED), Some("a"));
        assert_eq!(confirmed_generation(&e), 2);
        let mut rolled_back = e.clone();
        rollback(&mut rolled_back, B, true).unwrap();
        assert_eq!(confirmed_generation(&rolled_back), 1);
        assert_eq!(generation_floor(&rolled_back), 2);
        // A second confirm has nothing to do.
        assert!(refused(confirm(&mut e, B)).contains("already confirmed"));
    }

    #[test]
    fn confirm_refuses_without_any_trial() {
        let mut e = env("a");
        assert!(refused(confirm(&mut e, A)).contains("already confirmed"));
        assert!(refused(confirm(&mut e, B)).contains("not the trial slot"));
    }

    #[test]
    fn rollback_switches_confirmed_or_abandons_the_trial() {
        let mut e = env("a");
        e.set(KEY_STAGED, "ff").unwrap();
        assert!(refused(rollback(&mut e.clone(), A, true)).contains("no previous confirmed"));
        e.set(KEY_PREVIOUS_CONFIRMED, "b").unwrap();
        assert!(refused(rollback(&mut e.clone(), A, false)).contains("no valid ext4"));
        assert_eq!(rollback(&mut e, A, true).unwrap(), B);
        assert_eq!(e.get(KEY_CONFIRMED), Some("b"));
        assert_eq!(e.get(KEY_STAGED), None);

        let mut t = env("a");
        t.set(KEY_TRIAL_SLOT, "b").unwrap();
        t.set(KEY_TRIAL_LEFT, "0").unwrap();
        assert_eq!(rollback(&mut t, B, false).unwrap(), A);
        assert_eq!(t.get(KEY_CONFIRMED), Some("a"));
        assert_eq!(t.get(KEY_TRIAL_SLOT), None);
        assert_eq!(t.get(KEY_LAST_TRIAL), Some("rolledback:b"));
    }

    #[test]
    fn trial_state_classification() {
        let mut e = env("a");
        assert_eq!(View::read(&e, A).trial_state(), Trial::None);
        e.set(KEY_TRIAL_SLOT, "b").unwrap();
        e.set(KEY_TRIAL_LEFT, "0").unwrap();
        assert_eq!(View::read(&e, B).trial_state(), Trial::Running(B));
        assert_eq!(View::read(&e, A).trial_state(), Trial::Failed(B));
        e.set(KEY_TRIAL_SLOT, "a").unwrap();
        assert_eq!(View::read(&e, A).trial_state(), Trial::None);
    }

    #[test]
    fn slot_helpers() {
        assert_eq!(A.other(), B);
        assert_eq!(B.device_path(), "/dev/mmcblk0p3");
        assert_eq!(Slot::parse("a"), Some(A));
        assert_eq!(Slot::parse("A"), None);
        assert_eq!(B.to_string(), "b");
    }
}
