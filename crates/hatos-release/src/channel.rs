//! Signed repository metadata for operator-triggered network updates.

use crate::{
    Error, SigningKey, VerifyingKey,
    bundle::{BOARD, FIRMWARE_LAYOUT, LAYOUT, UEFI_LAYOUT, layout_board},
    hex, signed_json,
};
use serde::{Deserialize, Serialize};

/// Limit on the complete signed metadata document.
pub const MAX_METADATA: u64 = signed_json::MAX_METADATA;
/// Upper bound on the encoded download, including framing, for a 4 GiB slot.
pub const MAX_BUNDLE: u64 = 5 * 1024 * 1024 * 1024;
const AB1_CONTEXT: &[u8] = b"HATOS-OTA-DEMO-RPI3B-AB1-v1\0";
const AB2_CONTEXT: &[u8] = b"HATOS-OTA-DEMO-RPI3B-AB2-v1\0";
const UEFI_CONTEXT: &[u8] = b"HATOS-OTA-DEMO-X86_64-UEFI-AB-v1\0";

fn legacy_layout() -> String {
    LAYOUT.to_owned()
}

fn is_legacy_layout(layout: &str) -> bool {
    layout == LAYOUT
}

fn context(layout: &str) -> Result<&'static [u8], Error> {
    match layout {
        LAYOUT => Ok(AB1_CONTEXT),
        FIRMWARE_LAYOUT => Ok(AB2_CONTEXT),
        UEFI_LAYOUT => Ok(UEFI_CONTEXT),
        _ => Err(Error::Refused(format!(
            "unsupported channel layout {layout}"
        ))),
    }
}

/// Canonical public channel path for a provisioned layout.
/// # Errors
/// The layout is unknown.
pub fn channel_path(layout: &str) -> Result<String, Error> {
    let board = layout_board(layout)
        .ok_or_else(|| Error::Refused(format!("unsupported channel layout {layout}")))?;
    Ok(format!("/channels/demo/{board}/{layout}.json"))
}

/// The signed description of an immutable release object.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    #[serde(default = "legacy_layout", skip_serializing_if = "is_legacy_layout")]
    pub layout: String,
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
    pub fn object_path(&self) -> String {
        let board = layout_board(&self.layout).unwrap_or(BOARD);
        format!(
            "/releases/{board}/{}/{}/{}.hrel",
            self.layout, self.generation, self.bundle_sha256
        )
    }

    /// Encode a signed channel pointer.
    ///
    /// # Errors
    /// The metadata is invalid or serialization fails.
    pub fn sign(&self, key: &SigningKey, now: u64) -> Result<Vec<u8>, Error> {
        self.validate(now)?;
        signed_json::sign(context(&self.layout)?, self, key)
    }

    /// Verify the envelope with the provisioned release key before using the metadata.
    ///
    /// # Errors
    /// The metadata is oversized, invalid, expired, or has an invalid signature.
    pub fn verify(
        document: &[u8],
        key: &VerifyingKey,
        now: u64,
        layout: &str,
    ) -> Result<Self, Error> {
        let channel: Self = signed_json::verify(context(layout)?, document, key)?;
        if channel.layout != layout {
            return Err(Error::Refused(
                "signed channel is for another layout".into(),
            ));
        }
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
            layout: LAYOUT.into(),
            version: "demo-2".into(),
            generation: 2,
            bundle_len: 123,
            bundle_sha256: hex::encode(&[3; 32]),
            expires_unix: 1_000,
        };
        let document = channel.sign(&key, 990).unwrap();
        assert_eq!(
            Channel::verify(&document, &key.verifying_key(), 990, LAYOUT)
                .unwrap()
                .object_path(),
            channel.object_path()
        );
        assert!(Channel::verify(&document, &other.verifying_key(), 990, LAYOUT).is_err());
        assert!(Channel::verify(&document, &key.verifying_key(), 1_000, LAYOUT).is_err());
        let changed = String::from_utf8(document)
            .unwrap()
            .replace("demo-2", "demo-3");
        assert!(Channel::verify(changed.as_bytes(), &key.verifying_key(), 990, LAYOUT).is_err());
    }
    #[test]
    fn each_layout_has_a_separate_signed_channel_and_object_path() {
        let key = SigningKey::from_bytes(&[1; 32]);
        let ab2 = Channel {
            layout: FIRMWARE_LAYOUT.into(),
            version: "demo-2".into(),
            generation: 2,
            bundle_len: 123,
            bundle_sha256: hex::encode(&[3; 32]),
            expires_unix: 1_000,
        };
        let document = ab2.sign(&key, 990).unwrap();
        assert_eq!(
            channel_path(FIRMWARE_LAYOUT).unwrap(),
            "/channels/demo/rpi3b/ab2.json"
        );
        assert!(ab2.object_path().starts_with("/releases/rpi3b/ab2/2/"));
        assert!(Channel::verify(&document, &key.verifying_key(), 990, LAYOUT).is_err());
        assert!(Channel::verify(&document, &key.verifying_key(), 990, FIRMWARE_LAYOUT).is_ok());
    }

    #[test]
    fn uefi_channel_cannot_be_used_for_pi() {
        let key = SigningKey::from_bytes(&[1; 32]);
        let channel = Channel {
            layout: UEFI_LAYOUT.into(),
            version: "demo-x86".into(),
            generation: 2,
            bundle_len: 123,
            bundle_sha256: hex::encode(&[3; 32]),
            expires_unix: 1_000,
        };
        let document = channel.sign(&key, 990).unwrap();
        assert_eq!(
            channel_path(UEFI_LAYOUT).unwrap(),
            "/channels/demo/x86_64/uefi-ab.json"
        );
        assert!(
            channel
                .object_path()
                .starts_with("/releases/x86_64/uefi-ab/2/")
        );
        assert!(Channel::verify(&document, &key.verifying_key(), 990, UEFI_LAYOUT).is_ok());
        assert!(Channel::verify(&document, &key.verifying_key(), 990, FIRMWARE_LAYOUT).is_err());
    }
}
