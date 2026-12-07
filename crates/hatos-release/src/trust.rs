//! Offline-root policies for delegated release signing keys.

use crate::{Error, SigningKey, VerifyingKey, bundle::parse_public_key, signed_json};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

const CONTEXT: &[u8] = b"HATOS-OTA-TRUST-RPI3B-AB1-v1\0";
const MIN_CLOCK_UNIX: u64 = 1_577_836_800; // Same minimum as hatos.clock_unix.
/// Maximum encoded trust policy size.
pub const MAX_POLICY: u64 = signed_json::MAX_METADATA;

/// The currently authorized release key, as delegated by the offline root.
/// A revoked policy suspends new staging, trial and confirmation.
#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// Increment this for each replacement, renewal, or revocation.
    pub epoch: u64,
    /// Unix time after which the delegated release key cannot be used.
    pub expires_unix: u64,
    /// Lowercase or uppercase hex Ed25519 public key, or null for revocation.
    pub release_key: Option<String>,
}

/// Read UTC in seconds for validating certificate and release metadata times.
///
/// # Errors
/// The system clock has not been set to a plausible UTC time.
pub fn now_unix() -> Result<u64, Error> {
    checked_unix_time(SystemTime::now())
}

fn checked_unix_time(clock: SystemTime) -> Result<u64, Error> {
    let seconds = clock
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_secs())
        .filter(|seconds| *seconds >= MIN_CLOCK_UNIX)
        .ok_or_else(|| {
            Error::Refused("set the current UTC clock before using a release trust policy".into())
        })?;
    Ok(seconds)
}

impl Policy {
    fn validate(&self) -> Result<(), Error> {
        if self.epoch == 0 || self.expires_unix == 0 {
            return Err(Error::Refused("invalid trust epoch or expiration".into()));
        }
        if let Some(key) = &self.release_key {
            parse_public_key(key)?;
        }
        Ok(())
    }

    /// Sign a delegation or revocation with the offline root.
    ///
    /// # Errors
    /// The policy is malformed or expired, or encoding fails.
    pub fn sign(&self, root: &SigningKey, now: u64) -> Result<Vec<u8>, Error> {
        self.validate()?;
        self.require_fresh(now)?;
        signed_json::sign(CONTEXT, self, root)
    }

    /// Authenticate a saved policy, including expired policies used as an epoch floor.
    ///
    /// # Errors
    /// The document is malformed, oversized, or incorrectly signed.
    pub fn verify(document: &[u8], root: &VerifyingKey) -> Result<Self, Error> {
        let policy: Self = signed_json::verify(CONTEXT, document, root)?;
        policy.validate()?;
        Ok(policy)
    }

    /// Verify a prospective policy is current and advances the durable epoch.
    ///
    /// # Errors
    /// The prospective policy expired or reuses an epoch for different contents.
    pub fn check_replacement(&self, previous: Option<&Self>, now: u64) -> Result<(), Error> {
        self.require_fresh(now)?;
        if let Some(previous) = previous
            && self != previous
            && self.epoch <= previous.epoch
        {
            return Err(Error::Refused(format!(
                "trust epoch {} must be higher than {}",
                self.epoch, previous.epoch
            )));
        }
        Ok(())
    }

    fn require_fresh(&self, now: u64) -> Result<(), Error> {
        if self.expires_unix <= now {
            return Err(Error::Refused("release signing policy has expired".into()));
        }
        Ok(())
    }

    /// Return the current delegated key.
    ///
    /// # Errors
    /// The delegation is expired, revoked, or invalid.
    pub fn key(&self, now: u64) -> Result<VerifyingKey, Error> {
        self.require_fresh(now)?;
        parse_public_key(self.release_key.as_deref().ok_or_else(|| {
            Error::Refused("release signing is revoked by the current trust policy".into())
        })?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hex;
    use std::time::Duration;

    #[test]
    fn trust_requires_the_clock_to_be_set_after_boot() {
        assert!(checked_unix_time(UNIX_EPOCH + Duration::from_secs(60)).is_err());
        assert!(checked_unix_time(UNIX_EPOCH - Duration::from_secs(1)).is_err());
        let initialized = UNIX_EPOCH + Duration::from_secs(MIN_CLOCK_UNIX);
        assert_eq!(checked_unix_time(initialized).unwrap(), MIN_CLOCK_UNIX);
    }

    #[test]
    fn root_delegates_rotates_and_revokes_with_monotonic_epochs() {
        let root = SigningKey::from_bytes(&[1; 32]);
        let first = SigningKey::from_bytes(&[2; 32]);
        let second = SigningKey::from_bytes(&[3; 32]);
        let initial = Policy {
            epoch: 1,
            expires_unix: 100,
            release_key: Some(hex::encode(&first.verifying_key().to_bytes())),
        };
        let encoded = initial.sign(&root, 1).unwrap();
        let policy = Policy::verify(&encoded, &root.verifying_key()).unwrap();
        assert_eq!(policy.key(99).unwrap(), first.verifying_key());
        assert!(policy.key(100).is_err());
        assert!(Policy::verify(&encoded, &first.verifying_key()).is_err());
        let rotated = Policy {
            epoch: 2,
            expires_unix: 200,
            release_key: Some(hex::encode(&second.verifying_key().to_bytes())),
        };
        rotated.check_replacement(Some(&policy), 110).unwrap();
        assert_eq!(rotated.key(110).unwrap(), second.verifying_key());

        let revoked = Policy {
            epoch: 3,
            expires_unix: 300,
            release_key: None,
        };
        revoked.check_replacement(Some(&rotated), 150).unwrap();
        assert!(revoked.key(150).is_err());
        assert!(rotated.check_replacement(Some(&revoked), 150).is_err());
        let same_epoch = Policy {
            epoch: 3,
            ..rotated
        };
        assert!(same_epoch.check_replacement(Some(&revoked), 150).is_err());
        revoked.check_replacement(Some(&revoked), 150).unwrap();
    }
}
