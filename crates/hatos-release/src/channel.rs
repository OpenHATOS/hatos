//! Signed repository metadata for operator-triggered network updates.

use crate::{Error, SigningKey, VerifyingKey, bundle::Platform, hex, signed_json};
use serde::{Deserialize, Serialize};

impl Platform {
    /// Repository path selected by the installed image, never the signed document.
    #[must_use]
    pub const fn channel_path(self) -> &'static str {
        match self {
            Self::Pi => "/channels/demo/rpi3b/ab1.json",
            Self::Nvme => "/channels/demo/x86-64/nvme-ab1.json",
        }
    }

    const fn channel_context(self) -> &'static [u8] {
        match self {
            Self::Pi => b"HATOS-OTA-DEMO-RPI3B-AB1-v1\0",
            Self::Nvme => b"HATOS-OTA-DEMO-X86-64-NVME-AB1-v1\0",
        }
    }
}

/// Limit on the complete signed metadata document.
pub const MAX_METADATA: u64 = signed_json::MAX_METADATA;
/// Upper bound on the encoded download, including framing, for a 4 GiB slot.
pub const MAX_BUNDLE: u64 = 5 * 1024 * 1024 * 1024;

/// The signed description of an immutable release object.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    pub version: String,
    pub generation: u64,
    pub bundle_len: u64,
    pub bundle_sha256: String,
    pub expires_unix: u64,
}

impl Channel {
    fn validate(&self, now: u64) -> Result<(), Error> {
        if self.version.is_empty() || self.version.len() > 128 || self.generation == 0 {
            return Err(Error::Refused(
                "invalid version or generation in channel".into(),
            ));
        }
        if self.bundle_len == 0 || self.bundle_len > MAX_BUNDLE || self.digest().is_none() {
            return Err(Error::Refused(
                "invalid bundle size or digest in channel".into(),
            ));
        }
        if self.expires_unix <= now {
            return Err(Error::Refused("update channel has expired".into()));
        }
        Ok(())
    }

    /// Decode the signed digest of the encoded bundle.
    #[must_use]
    pub fn digest(&self) -> Option<[u8; 32]> {
        let digest = hex::decode_array(&self.bundle_sha256)?;
        (hex::encode(&digest) == self.bundle_sha256).then_some(digest)
    }

    /// Object path derived from signed metadata and the fixed board and layout.
    #[must_use]
    pub fn object_path(&self, platform: Platform) -> String {
        let (board, layout) = platform.labels();
        format!(
            "/releases/{board}/{layout}/{}/{}.hrel",
            self.generation, self.bundle_sha256
        )
    }

    /// Encode a signed channel pointer.
    ///
    /// # Errors
    /// The metadata is invalid or serialization fails.
    pub fn sign(&self, key: &SigningKey, now: u64, platform: Platform) -> Result<Vec<u8>, Error> {
        self.validate(now)?;
        signed_json::sign(platform.channel_context(), self, key)
    }

    /// Verify the envelope with the provisioned release key before using the metadata.
    ///
    /// # Errors
    /// The metadata is oversized, invalid, expired, or has an invalid signature.
    pub fn verify(
        document: &[u8],
        key: &VerifyingKey,
        now: u64,
        platform: Platform,
    ) -> Result<Self, Error> {
        let channel: Self = signed_json::verify(platform.channel_context(), document, key)?;
        channel.validate(now)?;
        Ok(channel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_verifies_payload_signer_and_expiration() {
        let key = SigningKey::from_bytes(&[1; 32]);
        let other = SigningKey::from_bytes(&[2; 32]);
        let channel = Channel {
            version: "demo-2".into(),
            generation: 2,
            bundle_len: 123,
            bundle_sha256: hex::encode(&[3; 32]),
            expires_unix: 1_000,
        };
        for (platform, wrong) in [
            (Platform::Pi, Platform::Nvme),
            (Platform::Nvme, Platform::Pi),
        ] {
            let document = channel.sign(&key, 990, platform).unwrap();
            let verify = |bytes: &[u8], target, time| {
                Channel::verify(bytes, &key.verifying_key(), time, target)
            };
            let verified = verify(&document, platform, 990).unwrap();
            assert_eq!(
                verified.object_path(platform),
                channel.object_path(platform)
            );
            assert!(verify(&document, wrong, 990).is_err());
            assert!(Channel::verify(&document, &other.verifying_key(), 990, platform).is_err());
            assert!(verify(&document, platform, 1_000).is_err());
            let changed = String::from_utf8(document)
                .unwrap()
                .replace("demo-2", "demo-3");
            assert!(verify(changed.as_bytes(), platform, 990).is_err());
        }
    }
}
