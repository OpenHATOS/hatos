//! Domain-separated signed JSON envelopes.

use crate::{Error, SigningKey, VerifyingKey, hex};
use ed25519_dalek::{Signature, Signer};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

pub(crate) const MAX_METADATA: u64 = 16 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    payload: String,
    signature: String,
}

fn message(context: &[u8], payload: &str) -> Vec<u8> {
    [context, payload.as_bytes()].concat()
}

pub(crate) fn sign(
    context: &[u8],
    document: &impl Serialize,
    key: &SigningKey,
) -> Result<Vec<u8>, Error> {
    let payload = serde_json::to_string(document).map_err(std::io::Error::other)?;
    let signature = hex::encode(&key.sign(&message(context, &payload)).to_bytes());
    serde_json::to_vec(&Envelope { payload, signature })
        .map_err(std::io::Error::other)
        .map_err(Error::from)
}

pub(crate) fn verify<T: DeserializeOwned>(
    context: &[u8],
    document: &[u8],
    key: &VerifyingKey,
) -> Result<T, Error> {
    if document.len() as u64 > MAX_METADATA {
        return Err(Error::Refused("signed metadata is too large".into()));
    }
    let envelope: Envelope = serde_json::from_slice(document).map_err(std::io::Error::other)?;
    let signature = hex::decode_array::<64>(&envelope.signature)
        .ok_or_else(|| Error::Refused("invalid metadata signature encoding".into()))?;
    key.verify_strict(
        &message(context, &envelope.payload),
        &Signature::from_bytes(&signature),
    )
    .map_err(|_| Error::Refused("invalid metadata signature".into()))?;
    serde_json::from_str(&envelope.payload)
        .map_err(std::io::Error::other)
        .map_err(Error::from)
}
