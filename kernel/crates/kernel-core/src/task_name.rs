//! Thread names and anonymous mapping names set by `prctl` (contract K21).
//!
//! `PR_SET_NAME` stores the thread's `comm`, which is at most 15 bytes and a NUL, and
//! `PR_GET_NAME` returns the 16 bytes. `PR_SET_VMA` with `PR_SET_VMA_ANON_NAME` names a range of
//! anonymous memory. HATOS keeps no names for mappings, so only the argument rules live here.
//! The kernel reads the user strings and checks that the range is mapped.

use crate::abi::errno;

/// `TASK_COMM_LEN`: the length of `comm` on Linux, including the terminating NUL.
pub const TASK_COMM_LEN: usize = 16;

/// `PR_SET_NAME` and `PR_GET_NAME`, the `prctl` options that name the calling thread.
pub const PR_SET_NAME: u64 = 15;
pub const PR_GET_NAME: u64 = 16;

/// `PR_SET_VMA`, the `prctl` option that names mappings (0x53564d41, "SVMA").
pub const PR_SET_VMA: u64 = 0x5356_4d41;
/// The only `PR_SET_VMA` operation: name anonymous memory.
pub const PR_SET_VMA_ANON_NAME: u64 = 0;

/// The longest anonymous mapping name, in bytes, without the NUL (`ANON_VMA_NAME_MAX_LEN`).
pub const VMA_NAME_MAX: usize = 80;

const PAGE_SIZE: u64 = 4096;

/// The `comm` a thread takes from the string `PR_SET_NAME` points at.
///
/// `name` holds the bytes read up to the first NUL, and at most `TASK_COMM_LEN` of them. The
/// copy keeps at most 15 bytes and ends with a NUL, and the rest of the array is zero.
#[must_use]
pub fn comm_from_name(name: &[u8]) -> [u8; TASK_COMM_LEN] {
    let end = name
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(name.len());
    let length = end.min(TASK_COMM_LEN - 1);
    let mut comm = [0_u8; TASK_COMM_LEN];
    comm[..length].copy_from_slice(&name[..length]);
    comm
}

/// The arguments of `PR_SET_VMA` that do not need the mapping table.
///
/// `operation` is the second argument, which must be `PR_SET_VMA_ANON_NAME`. Otherwise the call
/// returns `-EINVAL`, as does an address that is not page aligned.
///
/// # Errors
/// Returns `-EINVAL` for another operation or an unaligned address.
pub const fn vma_name_arguments(operation: u64, address: u64) -> Result<(), i64> {
    if operation != PR_SET_VMA_ANON_NAME || !address.is_multiple_of(PAGE_SIZE) {
        return Err(-errno::EINVAL);
    }
    Ok(())
}

/// Checks the length of the name that `PR_SET_VMA` copies from user memory.
///
/// `length` is the number of bytes before the first NUL, counted up to `VMA_NAME_MAX + 1`, so a
/// name with no NUL in that span reports one byte more than the limit. A longer name returns
/// `-EINVAL`, as `strndup_user` does on Linux.
///
/// # Errors
/// Returns `-EINVAL` when the name is longer than `VMA_NAME_MAX` bytes.
pub const fn vma_name_length(length: usize) -> Result<(), i64> {
    if length > VMA_NAME_MAX {
        return Err(-errno::EINVAL);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_name_keeps_fifteen_bytes_and_a_nul() {
        let comm = comm_from_name(b"hatos-test-name-long");
        assert_eq!(&comm, b"hatos-test-name\0");
    }

    #[test]
    fn a_short_name_is_zero_padded() {
        let comm = comm_from_name(b"fx");
        let mut expected = [0_u8; TASK_COMM_LEN];
        expected[..2].copy_from_slice(b"fx");
        assert_eq!(comm, expected);
    }

    #[test]
    fn a_fifteen_byte_name_keeps_all_of_it() {
        let name = b"fifteen-chars-x";
        assert_eq!(name.len(), 15);
        let comm = comm_from_name(name);
        assert_eq!(&comm[..15], name);
        assert_eq!(comm[15], 0);
    }

    #[test]
    fn an_empty_name_clears_the_comm() {
        assert_eq!(comm_from_name(b""), [0_u8; TASK_COMM_LEN]);
    }

    #[test]
    fn the_name_ends_at_an_embedded_nul() {
        let comm = comm_from_name(b"ab\0cd");
        assert_eq!(&comm[..3], b"ab\0");
        assert!(comm[2..].iter().all(|&byte| byte == 0));
    }

    #[test]
    fn prctl_option_numbers_match_linux() {
        assert_eq!(PR_SET_NAME, 15);
        assert_eq!(PR_GET_NAME, 16);
        assert_eq!(PR_SET_VMA, 1_398_164_801);
    }

    #[test]
    fn vma_name_needs_the_anon_operation_and_an_aligned_address() {
        assert_eq!(
            vma_name_arguments(PR_SET_VMA_ANON_NAME, 0x7000_0000),
            Ok(())
        );
        assert_eq!(vma_name_arguments(1, 0x7000_0000), Err(-errno::EINVAL));
        assert_eq!(
            vma_name_arguments(PR_SET_VMA_ANON_NAME, 0x7000_0001),
            Err(-errno::EINVAL)
        );
    }

    #[test]
    fn vma_name_length_limit_is_eighty_bytes() {
        assert_eq!(vma_name_length(VMA_NAME_MAX), Ok(()));
        assert_eq!(vma_name_length(VMA_NAME_MAX + 1), Err(-errno::EINVAL));
    }
}
