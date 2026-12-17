//! Kernel build ID, written into the image after linking.
//!
//! [`BUILD_ID`] is a 24-byte slot: the 16-byte [`MAGIC`] and 8 ID bytes that
//! are zero in a fresh build. `scripts/kernel_build_id.py stamp` finds the
//! magic in the linked image and sets the ID bytes to the first 8 bytes of
//! the SHA-256 of the image (with the ID bytes zeroed). Panic records carry
//! the ID as a `build=<16 hex digits>` body line, so a record can be matched
//! to the symbol file of the build that wrote it. An image that was not
//! stamped reports `build=0000000000000000`.
//!
//! The magic must occur exactly once in the image, so nothing else in the
//! kernel may hold it: read the ID only through [`build_id`].

/// Marker the stamping script searches for.
pub const MAGIC: [u8; 16] = *b"HATOS_BUILD_ID_1";
/// Size of the slot: magic plus 8 ID bytes.
pub const SLOT_LEN: usize = MAGIC.len() + 8;

const fn unstamped() -> [u8; SLOT_LEN] {
    let mut slot = [0u8; SLOT_LEN];
    let mut i = 0;
    while i < MAGIC.len() {
        slot[i] = MAGIC[i];
        i += 1;
    }
    slot
}

/// The build-ID slot in the kernel image. Patched in the image file, never
/// written at run time.
#[used]
pub static BUILD_ID: [u8; SLOT_LEN] = unstamped();

/// The ID bytes of `slot` as a big-endian number (the order they are printed in).
#[must_use]
pub fn id_of(slot: &[u8; SLOT_LEN]) -> u64 {
    let mut id = [0u8; 8];
    id.copy_from_slice(&slot[MAGIC.len()..]);
    u64::from_be_bytes(id)
}

/// The build ID of the running image, 0 when it was not stamped.
#[must_use]
pub fn build_id() -> u64 {
    // The compiler sees an all-zero ID in the static; `black_box` hides the
    // value so the bytes patched into the image file are read instead, and
    // reading the whole slot keeps the magic next to them.
    id_of(core::hint::black_box(&BUILD_ID))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unstamped_slot_holds_magic_and_zero_id() {
        assert_eq!(&BUILD_ID[..16], b"HATOS_BUILD_ID_1");
        assert_eq!(build_id(), 0);
    }

    #[test]
    fn id_is_read_big_endian_after_the_magic() {
        let mut slot = unstamped();
        slot[16..].copy_from_slice(&[0x00, 0x11, 0x22, 0x33, 0xaa, 0xbb, 0xcc, 0xdd]);
        assert_eq!(id_of(&slot), 0x0011_2233_aabb_ccdd);
    }
}
