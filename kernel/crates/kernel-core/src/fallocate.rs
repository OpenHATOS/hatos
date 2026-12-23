//! Argument checks for `fallocate(2)` (contract K28, #540).
//!
//! Mode 0, `FALLOC_FL_KEEP_SIZE`, and `FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE` are accepted.
//! On ext4, mode 0 and `KEEP_SIZE` reserve unwritten extents (growing `st_blocks` and failing with
//! `ENOSPC` when free space is exhausted), and `PUNCH_HOLE | KEEP_SIZE` zeroes partial edge blocks
//! and frees full interior blocks without changing file size. `FALLOC_FL_PUNCH_HOLE` without
//! `KEEP_SIZE`, `ZERO_RANGE`, and other mode bits are `EOPNOTSUPP`. The checks run in the order
//! Linux runs them (`vfs_fallocate`), so the errno for a bad call is the one Linux gives.

use crate::abi::errno;

/// `FALLOC_FL_KEEP_SIZE`: the file size does not change.
pub const FALLOC_FL_KEEP_SIZE: u32 = 0x01;
/// `FALLOC_FL_PUNCH_HOLE`: deallocate a range (must be combined with `FALLOC_FL_KEEP_SIZE`).
pub const FALLOC_FL_PUNCH_HOLE: u32 = 0x02;

/// The largest file the HATOS ext4 volume holds: 2^32 blocks of 4096 bytes. The ext4 truncate
/// refuses a larger size with `EFBIG`, and the check here gives the same errno before any change.
pub const MAX_FILE_BYTES: i64 = 1 << 44;

/// What kind of object the descriptor names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A regular file: the only kind that can be allocated.
    Regular,
    /// A pipe, a FIFO: `ESPIPE`.
    Fifo,
    /// A directory: `EISDIR`.
    Directory,
    /// Any other object (a socket, a terminal, a device): `ENODEV`.
    Other,
}

/// A call that passed every check.
///
/// When `punch_hole` is false, blocks covering `[offset, end)` are reserved and the file is
/// extended to `end` when `keep_size` is false and `end` is past its size. When `punch_hole` is
/// true (`keep_size` is always true), `[offset, end)` is zeroed and full interior blocks are
/// deallocated without changing the file size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Allocation {
    pub offset: i64,
    pub end: i64,
    pub keep_size: bool,
    pub punch_hole: bool,
}

/// Checks an `fallocate` call. `writable` says whether the descriptor was opened for writing.
///
/// Returns the validated range and operation flags.
///
/// # Errors
///
/// `EOPNOTSUPP` for an unknown mode bit or for `PUNCH_HOLE` without `KEEP_SIZE`; `EBADF` for a
/// descriptor not open for writing; `ESPIPE`, `EISDIR` or `ENODEV` for a pipe, a directory or
/// another object; `EINVAL` for a negative offset or a length of zero or less; `EFBIG` when
/// `offset + length` passes `MAX_FILE_BYTES`.
pub fn check(
    mode: u32,
    offset: i64,
    length: i64,
    target: Target,
    writable: bool,
) -> Result<Allocation, i64> {
    let keep_size = mode & FALLOC_FL_KEEP_SIZE != 0;
    let punch_hole = mode & FALLOC_FL_PUNCH_HOLE != 0;
    // A mode bit HATOS does not know, and PUNCH_HOLE without KEEP_SIZE, are refused before the
    // descriptor is looked at.
    if mode & !(FALLOC_FL_KEEP_SIZE | FALLOC_FL_PUNCH_HOLE) != 0 || (punch_hole && !keep_size) {
        return Err(-errno::EOPNOTSUPP);
    }
    if !writable {
        return Err(-errno::EBADF);
    }
    match target {
        Target::Regular => {}
        Target::Fifo => return Err(-errno::ESPIPE),
        Target::Directory => return Err(-errno::EISDIR),
        Target::Other => return Err(-errno::ENODEV),
    }
    if offset < 0 || length <= 0 {
        return Err(-errno::EINVAL);
    }
    let end = offset
        .checked_add(length)
        .filter(|end| *end <= MAX_FILE_BYTES)
        .ok_or(-errno::EFBIG)?;
    Ok(Allocation {
        offset,
        end,
        keep_size,
        punch_hole,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_zero_allocates_to_the_end_of_the_range() {
        assert_eq!(
            check(0, 0, 8192, Target::Regular, true),
            Ok(Allocation {
                offset: 0,
                end: 8192,
                keep_size: false,
                punch_hole: false,
            })
        );
    }

    #[test]
    fn keep_size_is_recorded_for_the_caller() {
        assert_eq!(
            check(FALLOC_FL_KEEP_SIZE, 4096, 4096, Target::Regular, true),
            Ok(Allocation {
                offset: 4096,
                end: 8192,
                keep_size: true,
                punch_hole: false,
            })
        );
    }

    #[test]
    fn punch_hole_requires_keep_size_and_succeeds_with_it() {
        assert_eq!(
            check(FALLOC_FL_PUNCH_HOLE, 0, 10, Target::Regular, true),
            Err(-errno::EOPNOTSUPP)
        );
        assert_eq!(
            check(
                FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE,
                4096,
                8192,
                Target::Regular,
                true
            ),
            Ok(Allocation {
                offset: 4096,
                end: 12288,
                keep_size: true,
                punch_hole: true,
            })
        );
    }

    #[test]
    fn unknown_mode_bits_are_eopnotsupp_before_the_descriptor_is_checked() {
        assert_eq!(
            check(0x4, 0, 10, Target::Regular, false),
            Err(-errno::EOPNOTSUPP)
        );
        assert_eq!(
            check(0x10, 0, 10, Target::Regular, true),
            Err(-errno::EOPNOTSUPP)
        );
        assert_eq!(
            check(0x80, 0, 10, Target::Regular, true),
            Err(-errno::EOPNOTSUPP)
        );
    }

    #[test]
    fn a_read_only_descriptor_is_ebadf_before_the_range_is_checked() {
        assert_eq!(check(0, 0, 10, Target::Regular, false), Err(-errno::EBADF));
        assert_eq!(check(0, -1, 10, Target::Regular, false), Err(-errno::EBADF));
        assert_eq!(
            check(
                FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE,
                0,
                10,
                Target::Regular,
                false
            ),
            Err(-errno::EBADF)
        );
    }

    #[test]
    fn pipes_directories_and_other_objects_have_their_own_errnos() {
        assert_eq!(check(0, 0, 10, Target::Fifo, true), Err(-errno::ESPIPE));
        assert_eq!(
            check(0, 0, 10, Target::Directory, true),
            Err(-errno::EISDIR)
        );
        assert_eq!(check(0, 0, 10, Target::Other, true), Err(-errno::ENODEV));
    }

    #[test]
    fn a_negative_offset_or_a_length_of_zero_or_less_is_einval() {
        assert_eq!(check(0, -1, 10, Target::Regular, true), Err(-errno::EINVAL));
        assert_eq!(check(0, 0, 0, Target::Regular, true), Err(-errno::EINVAL));
        assert_eq!(check(0, 0, -5, Target::Regular, true), Err(-errno::EINVAL));
    }

    #[test]
    fn an_offset_and_length_past_the_largest_file_are_efbig() {
        assert_eq!(
            check(0, i64::MAX - 10, 100, Target::Regular, true),
            Err(-errno::EFBIG)
        );
        assert_eq!(
            check(0, MAX_FILE_BYTES - 1, 2, Target::Regular, true),
            Err(-errno::EFBIG)
        );
        assert_eq!(
            check(0, MAX_FILE_BYTES - 2, 2, Target::Regular, true),
            Ok(Allocation {
                offset: MAX_FILE_BYTES - 2,
                end: MAX_FILE_BYTES,
                keep_size: false,
                punch_hole: false,
            })
        );
    }
}
