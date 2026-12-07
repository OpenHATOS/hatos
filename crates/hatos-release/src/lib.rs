//! HATOS A/B release format, boot environment codec and update operations.
//!
//! Shared by the host (`hatos-image release keygen|build`) and the guest
//! (`hatosctl update ...`). Pure Rust, no C: ed25519 from `ed25519-dalek` and
//! SHA-256 from `sha2`. Device access goes through [`device::RawDevice`] so
//! every operation runs against fake devices in tests. See
//! `docs/system-updates.md` for the design and what has been tested.

#![cfg_attr(test, allow(clippy::cast_possible_truncation))]

pub mod bootenv;
pub mod bundle;
pub mod channel;
pub mod device;
pub mod env;
pub mod error;
pub mod hex;
mod signed_json;
pub mod state;
pub mod system;
pub mod trust;
pub mod update;

pub use ed25519_dalek::{SigningKey, VerifyingKey};
pub use error::{BundleError, Error};
pub use state::Slot;
