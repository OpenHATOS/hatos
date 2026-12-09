//! Unix98 pseudo-terminal registry and synchronization for the `AArch64` kernel.

use crate::sync::IrqSpinLock;
use alloc::{collections::BTreeMap, sync::Arc, vec::Vec};
pub use kernel_core::pty::PtyPair;
use kernel_core::{abi::errno, pty::PTY_COUNT_MAX};

struct PtyRegistry {
    next_index: u32,
    pairs: BTreeMap<u32, Arc<IrqSpinLock<PtyPair>>>,
}

static PTY_TABLE: IrqSpinLock<PtyRegistry> = IrqSpinLock::new(PtyRegistry {
    next_index: 0,
    pairs: BTreeMap::new(),
});

/// Allocate a new Unix98 PTY pair when opening `/dev/ptmx`.
///
/// # Errors
/// Returns `-ENOSPC` when the PTY quota is exhausted, or `-ENOMEM` on ring allocation failure.
pub fn alloc_pty() -> Result<Arc<IrqSpinLock<PtyPair>>, i64> {
    let mut table = PTY_TABLE.lock();
    if table.pairs.len() >= PTY_COUNT_MAX {
        return Err(-errno::ENOSPC);
    }
    let mut idx = table.next_index;
    while table.pairs.contains_key(&idx) {
        idx = idx.wrapping_add(1);
    }
    let pair = Arc::new(IrqSpinLock::new(PtyPair::try_new(idx)?));
    table.next_index = idx.wrapping_add(1);
    table.pairs.insert(idx, pair.clone());
    Ok(pair)
}

/// Open the slave end `/dev/pts/<index>` if it exists and has been unlocked (`TIOCSPTLCK`).
///
/// # Errors
/// Returns `-ENOENT` or `-EIO`.
pub fn open_slave(index: u32) -> Result<Arc<IrqSpinLock<PtyPair>>, i64> {
    let pair = PTY_TABLE
        .lock()
        .pairs
        .get(&index)
        .cloned()
        .ok_or(-errno::ENOENT)?;
    {
        let mut guard = pair.lock();
        if !guard.master_open || guard.locked {
            return Err(-errno::EIO);
        }
        guard.slave_opens += 1;
        guard.slave_ever_opened = true;
    }
    Ok(pair)
}

/// Remove a PTY index once both master and all slave references are closed.
pub fn cleanup_if_dead(index: u32) {
    let mut table = PTY_TABLE.lock();
    let remove = table.pairs.get(&index).is_some_and(|p| {
        let g = p.lock();
        !g.master_open && g.slave_opens == 0
    });
    if remove {
        table.pairs.remove(&index);
    }
}

/// Return active PTY indices for `/dev/pts` directory listing.
#[must_use]
pub fn active_indices() -> Vec<u32> {
    PTY_TABLE.lock().pairs.keys().copied().collect()
}

/// Return whether `/dev/pts/<index>` currently exists.
#[must_use]
pub fn exists(index: u32) -> bool {
    PTY_TABLE.lock().pairs.contains_key(&index)
}
