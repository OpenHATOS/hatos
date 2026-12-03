//! Small HATOS service model. Inspired by systemd, without configuration compatibility.
use serde::{Deserialize, Serialize};
use std::{io, os::unix::net::UnixDatagram};
mod unit;
pub use unit::{Kind, Restart, Service, Unit, load, validate};
/// Private runtime directory shared by PID 1 and local administration clients.
pub const RUNTIME: &str = "/run/hatos-init";
/// Notify PID 1 after the calling daemon has initialized its listening interfaces.
/// Outside a managed service this is a no-op.
/// # Errors
/// Returns an error if an explicitly configured notification socket cannot be reached.
pub fn ready() -> io::Result<()> {
    if let Some(path) = std::env::var_os("HATOS_NOTIFY_SOCKET") {
        UnixDatagram::unbound()?.send_to(b"READY=1", path)?;
    }
    Ok(())
}
/// Local management operation. State changes are queued; clients inspect status for completion.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub command: String,
    pub unit: Option<String>,
    #[serde(default)]
    pub cursor: u64,
}
/// Snapshot returned by PID 1.
#[derive(Debug, Serialize, Deserialize)]
pub struct Status {
    pub name: String,
    pub description: String,
    pub state: String,
    pub desired: bool,
    pub pid: Option<u32>,
    pub starts: u64,
    pub detail: String,
}
/// Response to one control datagram.
#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    pub message: String,
    pub units: Vec<Status>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub journal: Option<JournalPage>,
}

/// One entry in the current boot's service journal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalEntry {
    pub sequence: u64,
    pub unix_ms: u64,
    pub unit: String,
    pub pid: u32,
    pub stream: String,
    pub message: String,
    pub truncated: bool,
}

/// Bounded page of journal entries and its position in the boot's history.
#[derive(Debug, Serialize, Deserialize)]
pub struct JournalPage {
    pub entries: Vec<JournalEntry>,
    pub cursor: u64,
    pub latest: u64,
    pub skipped: bool,
}
