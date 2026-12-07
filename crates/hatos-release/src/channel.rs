//! Signed repository metadata for operator-triggered network updates.

use crate::{Error, SigningKey, VerifyingKey, hex};
use ed25519_dalek::{Signature, Signer};
use serde::{Deserialize, Serialize};

/// Canonical board and layout path for the first OTA channel.
pub const CHANNEL_PATH: &str = "/channels/demo/rpi3b/ab1.json";
/// Limit on the complete signed metadata document.
pub const MAX_METADATA: u64 = 16 * 1024;
/// Upper bound on the encoded download, including framing, for a 4 GiB slot.
pub const MAX_BUNDLE: u64 = 5 * 1024 * 1024 * 1024;
const CONTEXT: &[u8] = b"HATOS-OTA-DEMO-RPI3B-AB1-v1\0";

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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    payload: String,
    signature: String,
}

fn message(payload: &str) -> Vec<u8> {
    [CONTEXT, payload.as_bytes()].concat()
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
    pub fn object_path(&self) -> String {
        format!(
            "/releases/rpi3b/ab1/{}/{}.hrel",
            self.generation, self.bundle_sha256
        )
    }

    /// Encode a signed channel pointer.
    ///
    /// # Errors
    /// The metadata is invalid or serialization fails.
    pub fn sign(&self, key: &SigningKey, now: u64) -> Result<Vec<u8>, Error> {
        self.validate(now)?;
        let payload = serde_json::to_string(self).map_err(std::io::Error::other)?;
        let signature = hex::encode(&key.sign(&message(&payload)).to_bytes());
        serde_json::to_vec(&Envelope { payload, signature })
            .map_err(std::io::Error::other)
            .map_err(Error::from)
    }

    /// Verify the envelope with the provisioned release key before using the metadata.
    ///
    /// # Errors
    /// The metadata is oversized, invalid, expired, or has an invalid signature.
    pub fn verify(document: &[u8], key: &VerifyingKey, now: u64) -> Result<Self, Error> {
        if document.len() as u64 > MAX_METADATA {
            return Err(Error::Refused(
                "update channel metadata is too large".into(),
            ));
        }
        let envelope: Envelope = serde_json::from_slice(document).map_err(std::io::Error::other)?;
        let signature = hex::decode_array::<64>(&envelope.signature)
            .ok_or_else(|| Error::Refused("invalid channel signature encoding".into()))?;
        key.verify_strict(
            &message(&envelope.payload),
            &Signature::from_bytes(&signature),
        )
        .map_err(|_| Error::Refused("invalid update channel signature".into()))?;
        let channel: Self =
            serde_json::from_str(&envelope.payload).map_err(std::io::Error::other)?;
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
        let document = channel.sign(&key, 990).unwrap();
        assert_eq!(
            Channel::verify(&document, &key.verifying_key(), 990)
                .unwrap()
                .object_path(),
            channel.object_path()
        );
        assert!(Channel::verify(&document, &other.verifying_key(), 990).is_err());
        assert!(Channel::verify(&document, &key.verifying_key(), 1_000).is_err());
        let changed = String::from_utf8(document)
            .unwrap()
            .replace("demo-2", "demo-3");
        assert!(Channel::verify(changed.as_bytes(), &key.verifying_key(), 990).is_err());
    }
}
