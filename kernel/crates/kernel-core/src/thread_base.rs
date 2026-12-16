//! Per-thread GS base for `arch_prctl(2)` on x86-64 (contract K15 in
//! `specs/001-firefox-on-hatos/contracts/kernel-abi.md`, ADR 0007).
//!
//! This module is pure logic: the codes that HATOS implements and the limit that a requested GS
//! base must meet. The x86-64 glue in `hatos-kernel/src/x86_64/gs_base.rs` reads and writes
//! `IA32_GS_BASE` and copies the answer to the caller.

/// `ARCH_SET_GS`: sets the calling thread's GS base to the second argument.
pub const ARCH_SET_GS: u64 = 0x1001;
/// `ARCH_GET_GS`: writes the calling thread's GS base to the user word at the second argument.
pub const ARCH_GET_GS: u64 = 0x1004;

/// Linux `TASK_SIZE_MAX` for four-level paging. A base at or above this value is refused with
/// `EPERM`, as Linux refuses it. Every lower value is a canonical address, so the MSR accepts it.
pub const TASK_SIZE_MAX: u64 = 0x0000_7fff_ffff_f000;

/// Whether `base` may be installed as a GS base: it must lie below [`TASK_SIZE_MAX`].
#[must_use]
pub const fn gs_base_is_user(base: u64) -> bool {
    base < TASK_SIZE_MAX
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_match_linux() {
        assert_eq!(ARCH_SET_GS, 0x1001);
        assert_eq!(ARCH_GET_GS, 0x1004);
    }

    #[test]
    fn limit_is_exclusive_and_refuses_non_canonical_addresses() {
        assert!(gs_base_is_user(0));
        assert!(gs_base_is_user(TASK_SIZE_MAX - 1));
        assert!(!gs_base_is_user(TASK_SIZE_MAX));
        assert!(!gs_base_is_user(0x0000_8000_0000_0000));
        assert!(!gs_base_is_user(0xffff_8000_0000_0000));
        assert!(!gs_base_is_user(u64::MAX));
    }
}
