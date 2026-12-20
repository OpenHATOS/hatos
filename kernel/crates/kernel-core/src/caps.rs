//! `capget(2)` and `capset(2)` header rules (contract K28, syscalls 125 and 126 on x86-64).
//!
//! HATOS has no capability sets. A process holds none: `capget` reports empty sets, and `capset`
//! accepts only empty sets. Programs such as glycin (the image loader in gdk-pixbuf 2.44, used by
//! Firefox) read their capabilities to choose a sandbox, and treat `ENOSYS` as a hard error (#600).

/// `_LINUX_CAPABILITY_VERSION_1`: one 32-bit word per set.
pub const VERSION_1: u32 = 0x1998_0330;
/// `_LINUX_CAPABILITY_VERSION_2`: two words per set. Deprecated, same layout as version 3.
pub const VERSION_2: u32 = 0x2007_1026;
/// `_LINUX_CAPABILITY_VERSION_3`: two words per set. The version Linux prefers.
pub const VERSION_3: u32 = 0x2008_0522;
/// Bytes in one `__user_cap_data_struct` (effective, permitted, inheritable).
pub const DATA_BYTES: usize = 12;

/// The number of data structures for a header `version`, or `None` for a version that Linux does
/// not know (the caller then writes [`VERSION_3`] back into the header and fails with `EINVAL`).
#[must_use]
pub const fn data_words(version: u32) -> Option<usize> {
    match version {
        VERSION_1 => Some(1),
        VERSION_2 | VERSION_3 => Some(2),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{VERSION_1, VERSION_2, VERSION_3, data_words};

    #[test]
    fn known_versions_give_their_word_counts() {
        assert_eq!(data_words(VERSION_1), Some(1));
        assert_eq!(data_words(VERSION_2), Some(2));
        assert_eq!(data_words(VERSION_3), Some(2));
    }

    #[test]
    fn an_unknown_version_gives_none() {
        assert_eq!(data_words(0), None);
        assert_eq!(data_words(VERSION_3 + 1), None);
    }
}
