//! `capget(2)` and `capset(2)` header rules (contract K28, syscalls 125 and 126 on x86-64).
//!
//! `capget` reports the effective and permitted sets that the credentials hold (`cred.rs`). There
//! are no inheritable or ambient sets, so they read as zero. `capset` can only drop: the new
//! permitted set must be inside the old one, the new effective set inside the new permitted set, and
//! the inheritable set empty. Programs such as glycin (the image loader in gdk-pixbuf 2.44, used by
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

/// One 32-bit word of a capability set, `index` 0 for bits 0 to 31 and 1 for bits 32 to 63.
#[must_use]
// The low word is the low 32 bits of the set, and the high word is the next 32: both fit in a u32.
#[allow(clippy::cast_possible_truncation)]
pub const fn word(set: u64, index: usize) -> u32 {
    if index == 0 {
        set as u32
    } else {
        (set >> 32) as u32
    }
}

/// The set that `words` give, version 1 having only the low word.
#[must_use]
pub const fn set_from_words(low: u32, high: u32) -> u64 {
    low as u64 | (high as u64) << 32
}

/// Whether `capset` may change the sets: only a drop is allowed, and the inheritable set must be
/// empty (HATOS has none).
#[must_use]
pub const fn capset_allowed(
    old_permitted: u64,
    new_effective: u64,
    new_permitted: u64,
    new_inheritable: u64,
) -> bool {
    new_inheritable == 0
        && new_permitted & !old_permitted == 0
        && new_effective & !new_permitted == 0
}

#[cfg(test)]
mod tests {
    use super::{
        VERSION_1, VERSION_2, VERSION_3, capset_allowed, data_words, set_from_words, word,
    };

    #[test]
    fn words_round_trip() {
        let set = 0x0000_0123_8000_0001_u64;
        assert_eq!(set_from_words(word(set, 0), word(set, 1)), set);
    }

    #[test]
    fn capset_only_drops() {
        assert!(capset_allowed(0b111, 0b001, 0b011, 0));
        assert!(capset_allowed(0b111, 0, 0, 0));
        assert!(
            !capset_allowed(0b011, 0b001, 0b111, 0),
            "a new permitted bit"
        );
        assert!(
            !capset_allowed(0b111, 0b100, 0b011, 0),
            "effective outside permitted"
        );
        assert!(!capset_allowed(0b111, 0, 0b001, 1), "an inheritable bit");
    }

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
