//! Iced 0.14 desktop wizard frontend for HATOS Imager.
//!
//! Follows the Elm architecture (`state::ImagerApp` + `state::Message` +
//! `view::view`) and never runs with root privileges. Physical media writes are
//! delegated through [`elevation`] to an elevated `hatos-imager
//! internal-write-helper` child process communicating via NDJSON.

pub mod elevation;
pub mod state;
pub mod view;
pub mod worker;
