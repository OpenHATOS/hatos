//! Two-slot A/B boot state machine with durable trial consumption and watchdog policy.
//!
//! Implements the HATOS update-and-rollback contract (`docs/system-updates.md`):
//! - Two system slots. The boot media layout determines their partition numbers.
//! - One confirmed default slot and an optional pending trial slot.
//! - Before handing off to a trial slot, the bootloader records trial consumption
//!   durably in the redundant MMC environment and arms the BCM2837 watchdog.
//! - A load error falls back immediately to the confirmed slot; an unconfirmed
//!   reset after handoff finds the trial already consumed and boots the confirmed slot.

use crate::env::{EnvError, EnvStore};

/// Environment variable storing the confirmed slot (`"a"` or `"b"`).
pub const ENV_CONFIRMED_SLOT: &str = "hatos_confirmed_slot";
/// Environment variable storing a staged trial slot (`"a"` or `"b"`), if any.
pub const ENV_TRIAL_SLOT: &str = "hatos_trial_slot";
/// Environment variable storing remaining trial boot attempts (`"0"` or `"1"`).
pub const ENV_TRIAL_LEFT: &str = "hatos_trial_left";
/// Default BCM2837 watchdog timeout in milliseconds for trial boots.
pub const DEFAULT_TRIAL_WDT_MS: u32 = 9_000;

/// System slot on HATOS A/B media.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootSlot {
    /// Slot A, `hatos-root-a`.
    A,
    /// Slot B, `hatos-root-b`.
    B,
}

impl BootSlot {
    /// Parse `"a"` / `"b"` (case-insensitive).
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "a" | "A" => Some(Self::A),
            "b" | "B" => Some(Self::B),
            _ => None,
        }
    }

    /// Canonical lowercase environment representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
        }
    }

    /// Root partition on an `ab1` card or firmware bank on an `ab2` card.
    #[must_use]
    pub const fn mbr_partition(self) -> u8 {
        match self {
            Self::A => 2,
            Self::B => 3,
        }
    }
}

/// Read the persistent confirmed slot, defaulting to the provisioning slot A.
#[must_use]
pub fn confirmed_slot(env: &EnvStore) -> BootSlot {
    env.get(ENV_CONFIRMED_SLOT)
        .and_then(BootSlot::parse)
        .unwrap_or(BootSlot::A)
}

/// Admit an `ab2` bank after the bootstrap has routed firmware to it.
///
/// The bootstrap saves a consumed trial before the firmware reset. A cold
/// boot always returns to the bootstrap, which selects the confirmed bank
/// when the trial is consumed. The caller must identify the running bank
/// before allowing the root kernel to run.
#[must_use]
pub fn enter_firmware_bank(env: &EnvStore, bank: BootSlot) -> Option<BootDecision> {
    let confirmed = confirmed_slot(env);
    let is_trial = bank != confirmed;
    if is_trial
        && (env.get(ENV_TRIAL_SLOT).and_then(BootSlot::parse) != Some(bank)
            || env.get(ENV_TRIAL_LEFT) != Some("0"))
    {
        return None;
    }
    Some(BootDecision {
        target: bank,
        fallback: is_trial.then_some(confirmed),
        is_trial,
        watchdog_ms: is_trial.then_some(DEFAULT_TRIAL_WDT_MS),
    })
}

/// Decision produced by the A/B boot selector for the current boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootDecision {
    /// Slot to load and boot first.
    pub target: BootSlot,
    /// Fallback slot to boot if `target` fails to load (or `None` when already booting confirmed).
    pub fallback: Option<BootSlot>,
    /// Whether this boot is consuming a trial attempt and must persist env before handoff.
    pub is_trial: bool,
    /// Hardware watchdog timeout in milliseconds to arm before handoff (`None` if not required).
    pub watchdog_ms: Option<u32>,
}

/// Evaluate the current environment and transition state for a trial boot if pending.
///
/// If a trial slot is staged with `hatos_trial_left >= 1`, this decrements
/// `hatos_trial_left` to `"0"` in `env` so the caller can persist the updated
/// environment to the redundant MMC copy **before** jumping to the candidate kernel.
///
/// # Errors
///
/// Returns [`EnvError`] if updating `env` fails.
pub fn select_boot_slot(env: &mut EnvStore) -> Result<BootDecision, EnvError> {
    let confirmed = confirmed_slot(env);

    let trial_slot = env.get(ENV_TRIAL_SLOT).and_then(BootSlot::parse);
    let trial_left = env
        .get(ENV_TRIAL_LEFT)
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);

    if let Some(trial) = trial_slot
        && trial != confirmed
        && trial_left > 0
    {
        env.set(ENV_TRIAL_LEFT, "0")?;
        return Ok(BootDecision {
            target: trial,
            fallback: Some(confirmed),
            is_trial: true,
            watchdog_ms: Some(DEFAULT_TRIAL_WDT_MS),
        });
    }

    Ok(BootDecision {
        target: confirmed,
        fallback: None,
        is_trial: false,
        watchdog_ms: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_slot_a_when_env_is_empty() {
        let mut env = EnvStore::new();
        let d = select_boot_slot(&mut env).expect("select");
        assert_eq!(d.target, BootSlot::A);
        assert_eq!(d.fallback, None);
        assert!(!d.is_trial);
        assert_eq!(d.watchdog_ms, None);
        assert_eq!(d.target.mbr_partition(), 2);
    }

    #[test]
    fn firmware_trial_is_admitted_only_after_bootstrap_consumes_it() {
        let mut env = EnvStore::new();
        assert!(enter_firmware_bank(&env, BootSlot::B).is_none());
        env.set(ENV_TRIAL_SLOT, "b").unwrap();
        env.set(ENV_TRIAL_LEFT, "1").unwrap();
        assert!(enter_firmware_bank(&env, BootSlot::B).is_none());

        let route = select_boot_slot(&mut env).unwrap();
        let handoff = enter_firmware_bank(&env, BootSlot::B).unwrap();
        assert_eq!(handoff, route);
        assert_eq!(select_boot_slot(&mut env).unwrap().target, BootSlot::A);

        env.set(ENV_CONFIRMED_SLOT, "b").unwrap();
        let confirmed = enter_firmware_bank(&env, BootSlot::B).unwrap();
        assert_eq!(confirmed.fallback, None);
        assert_eq!(confirmed.watchdog_ms, None);
        assert!(enter_firmware_bank(&env, BootSlot::A).is_none());
    }

    #[test]
    fn consumes_trial_once_then_falls_back_to_confirmed_on_next_boot() {
        let mut env = EnvStore::new();
        env.set(ENV_CONFIRMED_SLOT, "a").expect("set confirmed");
        env.set(ENV_TRIAL_SLOT, "b").expect("set trial");
        env.set(ENV_TRIAL_LEFT, "1").expect("set left");

        // First boot consumes the trial and requests watchdog arming.
        let first = select_boot_slot(&mut env).expect("first select");
        assert_eq!(first.target, BootSlot::B);
        assert_eq!(first.fallback, Some(BootSlot::A));
        assert!(first.is_trial);
        assert_eq!(first.watchdog_ms, Some(DEFAULT_TRIAL_WDT_MS));
        assert_eq!(env.get(ENV_TRIAL_LEFT), Some("0"));

        // Second boot (after an unconfirmed watchdog reset) returns to confirmed slot A.
        let second = select_boot_slot(&mut env).expect("second select");
        assert_eq!(second.target, BootSlot::A);
        assert_eq!(second.fallback, None);
        assert!(!second.is_trial);
        assert_eq!(second.watchdog_ms, None);
    }
}
