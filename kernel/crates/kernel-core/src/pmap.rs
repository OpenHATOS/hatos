//! Pure page-table permission and empty-table decisions.

/// `AArch64` AP field for user or kernel mappings. A mapping without read
/// permission grants no EL0 data access, including for write-only requests.
#[must_use]
pub const fn access_permissions(user: bool, read: bool, write: bool) -> u64 {
    match (user && read, write) {
        (true, true) => 0b01,
        (true, false) => 0b11,
        (false, true) => 0b00,
        (false, false) => 0b10,
    }
}

/// Whether a table contains no valid descriptors.
#[must_use]
pub fn table_is_empty(entries: &[u64]) -> bool {
    entries.iter().all(|entry| entry & 1 == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_respect_user_read_and_write() {
        assert_eq!(access_permissions(true, false, false), 0b10);
        assert_eq!(access_permissions(true, false, true), 0b00);
        assert_eq!(access_permissions(true, true, false), 0b11);
        assert_eq!(access_permissions(true, true, true), 0b01);
        assert_eq!(access_permissions(false, true, false), 0b10);
        assert_eq!(access_permissions(false, true, true), 0b00);
    }

    #[test]
    fn empty_table_ignores_invalid_descriptors() {
        assert!(table_is_empty(&[0, 2, 0]));
        assert!(!table_is_empty(&[0, 3, 0]));
        assert!(!table_is_empty(&[1]));
    }
}
