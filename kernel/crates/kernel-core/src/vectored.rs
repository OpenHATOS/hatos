//! Argument rules for `pwritev2` in the x86-64 Rust kernel (contract K19,
//! specs/001-firefox-on-hatos/contracts/kernel-abi.md).
//!
//! `hatos-kernel/src/x86_64/user.rs` calls `pwritev2_request` before it gathers the iovecs.
//! On x86-64 Linux the position is the `pos_l` argument alone (`pos_h` is ignored), and a
//! position of -1 means "write at the file's current position and advance it".

use crate::abi::errno;

/// Where a `pwritev2` writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteAt {
    /// Position -1: the file's current position, which the write advances.
    CurrentPosition,
    /// A byte offset. The write does not change the file's position.
    Offset(usize),
}

/// Checks the arguments of `pwritev2`: the position and the flags.
///
/// Flags are checked first, as Linux checks them. HATOS accepts no flags, so any nonzero flag
/// word returns EOPNOTSUPP (Linux's `RWF_*` hints are not implemented; see K19). A position that
/// is negative as an `i64` and is not -1 returns EINVAL.
///
/// # Errors
///
/// Returns `-EOPNOTSUPP` when `flags` is nonzero, and `-EINVAL` for a negative position other
/// than -1.
pub fn pwritev2_request(position: u64, flags: u64) -> Result<WriteAt, i64> {
    if flags != 0 {
        return Err(-errno::EOPNOTSUPP);
    }
    if position == u64::MAX {
        return Ok(WriteAt::CurrentPosition);
    }
    let signed = i64::from_ne_bytes(position.to_ne_bytes());
    usize::try_from(signed)
        .map(WriteAt::Offset)
        .map_err(|_| -errno::EINVAL)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The register value of a signed syscall argument, as the kernel receives it.
    fn raw(value: i64) -> u64 {
        u64::from_ne_bytes(value.to_ne_bytes())
    }

    #[test]
    fn minus_one_is_the_current_position() {
        assert_eq!(pwritev2_request(u64::MAX, 0), Ok(WriteAt::CurrentPosition));
    }

    #[test]
    fn a_non_negative_position_is_an_offset_and_zero_is_valid() {
        assert_eq!(pwritev2_request(0, 0), Ok(WriteAt::Offset(0)));
        assert_eq!(pwritev2_request(4096, 0), Ok(WriteAt::Offset(4096)));
        assert_eq!(
            pwritev2_request(raw(i64::MAX), 0),
            Ok(WriteAt::Offset(usize::try_from(i64::MAX).unwrap()))
        );
    }

    #[test]
    fn a_negative_position_other_than_minus_one_is_einval() {
        assert_eq!(pwritev2_request(raw(-2), 0), Err(-22));
        assert_eq!(pwritev2_request(1 << 63, 0), Err(-22));
    }

    #[test]
    fn any_flag_is_eopnotsupp_and_is_checked_before_the_position() {
        assert_eq!(pwritev2_request(0, 0x1), Err(-95)); // RWF_HIPRI
        assert_eq!(pwritev2_request(0, 0x10), Err(-95)); // RWF_APPEND
        assert_eq!(pwritev2_request(u64::MAX, 0x8), Err(-95)); // RWF_NOWAIT, position -1
        assert_eq!(pwritev2_request(raw(-2), 0x2), Err(-95)); // RWF_DSYNC beats EINVAL
    }
}
