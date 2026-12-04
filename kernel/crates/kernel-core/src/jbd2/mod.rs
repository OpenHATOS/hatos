//! Recovery and checkpointing of ext4's internal JBD2 journal.

mod format;
mod recovery;
mod txn;

pub use format::BLOCK_SIZE;
pub use recovery::{Journal, Phase, RecoveryError, RecoveryReport};
pub use txn::{CommitPolicy, JournalWriter, Step};

/// Compare transaction IDs across a 32-bit wrap.
#[must_use]
pub const fn tid_gt(a: u32, b: u32) -> bool {
    a.wrapping_sub(b).cast_signed() > 0
}

/// Compare transaction IDs across a 32-bit wrap, including equality.
#[must_use]
pub const fn tid_geq(a: u32, b: u32) -> bool {
    a.wrapping_sub(b).cast_signed() >= 0
}

#[cfg(test)]
mod tests {
    use super::{tid_geq, tid_gt};

    #[test]
    fn transaction_order_wraps_at_u32_max() {
        assert!(tid_gt(0, u32::MAX));
        assert!(tid_gt(1, u32::MAX));
        assert!(!tid_gt(u32::MAX, 0));
        assert!(!tid_gt(0, 0));
        assert!(tid_geq(0, 0));
        assert!(!tid_geq(1 << 31, 0));
        assert!(tid_gt((1 << 31) - 1, 0));
    }
}
