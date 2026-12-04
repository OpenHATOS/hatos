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

/// Whether the installed leaf permits an EL0 access.
#[must_use]
pub const fn leaf_permits_access(leaf: u64, write: bool, execute: bool) -> bool {
    let ap = (leaf >> 6) & 3;
    leaf & 3 == 3
        && if execute {
            leaf & (1 << 54) == 0
        } else {
            ap == 1 || (ap == 3 && !write)
        }
}

/// Translation and permission aborts can race a leaf replacement.
#[must_use]
pub const fn retryable_abort(status: u64, address: u64, user_limit: u64) -> bool {
    address < user_limit && ((status >= 4 && status <= 7) || (status >= 12 && status <= 15))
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
    fn retry_checks_access_and_fault_type() {
        let rw = 3 | (1 << 6);
        let ro = 3 | (3 << 6);
        assert!(leaf_permits_access(rw, true, false));
        assert!(leaf_permits_access(ro, false, false));
        assert!(!leaf_permits_access(ro, true, false));
        assert!(!leaf_permits_access(rw | (1 << 54), false, true));
        assert!(leaf_permits_access(ro, false, true));
        let execute_only = 3 | (2 << 6);
        assert!(leaf_permits_access(execute_only, false, true));
        assert!(!leaf_permits_access(execute_only, false, false));
        assert!(!leaf_permits_access(execute_only | (1 << 54), false, true));
        assert!(!leaf_permits_access(0, false, false));
        assert!(!leaf_permits_access(3, false, false));
        assert!(retryable_abort(4, 1, 100));
        assert!(retryable_abort(15, 1, 100));
        assert!(!retryable_abort(8, 1, 100));
        assert!(!retryable_abort(4, 100, 100));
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

/// Return the end of an extent that fits within the address limit.
#[must_use]
pub fn extent_end(start: u64, len: u64, limit: u64) -> Option<u64> {
    start.checked_add(len).filter(|&end| end <= limit)
}

/// Find the first vacant page-aligned extent at or after `start` in sorted page keys.
#[must_use]
pub fn find_vacant_range(
    start: u64,
    len: u64,
    page_size: u64,
    limit: u64,
    pages: impl Iterator<Item = u64>,
) -> Option<u64> {
    let mut base = start;
    for page in pages {
        if page < base {
            continue;
        }
        let end = base.checked_add(len)?;
        if end > limit {
            return None;
        }
        if page >= end {
            return Some(base);
        }
        base = page.checked_add(page_size)?;
    }
    (base.checked_add(len)? <= limit).then_some(base)
}

#[cfg(test)]
mod vacant_tests {
    use super::{extent_end, find_vacant_range};

    #[test]
    fn extent_end_checks_limit_and_overflow() {
        assert_eq!(extent_end(0x7000, 0x1000, 0x8000), Some(0x8000));
        assert_eq!(extent_end(0x7000, 0x2000, 0x8000), None);
        assert_eq!(extent_end(u64::MAX, 1, u64::MAX), None);
    }

    #[test]
    fn vacancy_search_accepts_only_keys_at_or_above_start() {
        let pages = [0x1000, 0x4000, 0x5000];
        let start = 0x4000;
        let keys = pages.into_iter().filter(|&page| page >= start);
        assert_eq!(
            find_vacant_range(start, 0x1000, 0x1000, 0x8000, keys),
            Some(0x6000)
        );
    }
    #[test]
    fn skips_occupied_pages_and_obeys_limit() {
        let pages = [0x1000, 0x3000, 0x4000];
        assert_eq!(
            find_vacant_range(0x1000, 0x2000, 0x1000, 0x8000, pages.into_iter()),
            Some(0x5000)
        );
        assert_eq!(
            find_vacant_range(0x1000, 0x2000, 0x1000, 0x6000, pages.into_iter()),
            None
        );
        assert_eq!(
            find_vacant_range(0x6000, 0x2000, 0x1000, 0x8000, pages.into_iter()),
            Some(0x6000)
        );
        assert_eq!(
            find_vacant_range(u64::MAX - 1, 4, 1, u64::MAX, [].into_iter()),
            None
        );
    }
}
