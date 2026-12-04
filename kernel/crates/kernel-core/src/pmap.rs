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

/// Normalize user data permissions to what `AArch64` can represent.
#[must_use]
pub const fn normalize_permissions(read: bool, write: bool) -> (bool, bool) {
    (read || write, write)
}

/// Whether a user write may be retried after resolving a permission fault.
#[must_use]
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "models independent PTE permission bits"
)]
pub const fn user_write_permitted(user: bool, read: bool, write: bool, cow: bool) -> bool {
    user && read && write && !cow
}

/// Shared owned frames must remain read-only in hardware until privatized.
#[must_use]
pub const fn needs_cow(owned: bool, shared: bool, cow: bool) -> bool {
    owned && (shared || cow)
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
    fn write_normalization_and_retry_require_effective_access() {
        assert_eq!(normalize_permissions(false, true), (true, true));
        assert_eq!(normalize_permissions(false, false), (false, false));
        assert!(user_write_permitted(true, true, true, false));
        assert!(!user_write_permitted(true, false, true, false));
        assert!(!user_write_permitted(true, true, false, false));
        assert!(!user_write_permitted(true, true, true, true));
        assert!(!user_write_permitted(false, true, true, false));
    }

    #[test]
    fn shared_owned_pages_stay_cow() {
        assert!(needs_cow(true, true, false));
        assert!(needs_cow(true, false, true));
        assert!(!needs_cow(true, false, false));
        assert!(!needs_cow(false, true, false));
    }

    #[test]
    fn empty_table_ignores_invalid_descriptors() {
        assert!(table_is_empty(&[0, 2, 0]));
        assert!(!table_is_empty(&[0, 3, 0]));
        assert!(!table_is_empty(&[1]));
    }
}
