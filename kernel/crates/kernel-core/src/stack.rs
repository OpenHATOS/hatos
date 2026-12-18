//! Growth of the x86-64 main-thread stack (contract K5), as address-range decisions.
//!
//! The stack sits at the top of the user window. Its committed part is `[lowest, top)`, and a
//! `PROT_NONE` reservation of [`RESERVE`] bytes lies below it, followed by a guard gap of
//! [`GUARD_GAP`] bytes. A fault in the reservation commits the pages from its page up to `lowest`,
//! when the stack would then span no more than the soft `RLIMIT_STACK`. A fault in the guard gap,
//! or past the soft limit, is refused, and the process gets SIGSEGV.
//!
//! The guard gap is the Linux `stack_guard_gap` default (256 pages). Nothing is mapped inside the
//! reservation, so `mmap` never places a region within the gap.

use crate::vmspace::PAGE_SIZE;

/// Committed bytes of the stack at `execve`. The rest grows on fault.
pub const INITIAL_COMMIT: u64 = 64 * 1024;
/// Soft `RLIMIT_STACK` of a new process (8 MiB, as Linux).
pub const DEFAULT_SOFT: u64 = 8 * 1024 * 1024;
/// Most bytes the stack may ever span: the size of the `PROT_NONE` reservation below it.
/// A soft limit above this is clamped to it.
pub const RESERVE: u64 = 1 << 30;
/// Unmapped bytes kept below the reservation, which `mmap` never uses (Linux `stack_guard_gap`).
pub const GUARD_GAP: u64 = 256 * PAGE_SIZE;

/// Bytes the stack may span under a soft limit of `soft`: the limit rounded down to a page, and at
/// most [`RESERVE`]. `RLIM_INFINITY` gives [`RESERVE`].
#[must_use]
pub const fn span_limit(soft: u64) -> u64 {
    let bytes = if soft > RESERVE { RESERVE } else { soft };
    bytes & !(PAGE_SIZE - 1)
}

/// Lowest address of the reservation below a stack that ends at `top`, guard gap included.
#[must_use]
pub const fn reservation_floor(top: u64) -> u64 {
    top.saturating_sub(RESERVE + GUARD_GAP)
}

/// The page to commit when a fault at `fault` grows a stack that ends at `top` and whose committed
/// part starts at `lowest`. `None` when the fault is not in the growable reservation: it is at or
/// above `lowest`, it is in the guard gap, or the stack would span more than the soft limit allows.
#[must_use]
pub const fn growth_start(fault: u64, lowest: u64, top: u64, soft: u64) -> Option<u64> {
    if fault >= lowest {
        return None;
    }
    let page = fault & !(PAGE_SIZE - 1);
    // The stack would span `top - page` bytes. A page in the guard gap spans more than RESERVE,
    // so the reservation's limit refuses it as well.
    if top.saturating_sub(page) > span_limit(soft) {
        return None;
    }
    Some(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::rlimit::RLIM_INFINITY;

    const MIB: u64 = 1 << 20;
    /// A stack top that is page-aligned and far enough from zero for every offset used below.
    const TOP: u64 = 0x0000_0120_0000_0000;

    #[test]
    fn default_soft_limit_spans_eight_mib() {
        assert_eq!(span_limit(DEFAULT_SOFT), 8 * MIB);
    }

    #[test]
    fn unlimited_soft_limit_is_clamped_to_the_reservation() {
        assert_eq!(span_limit(RLIM_INFINITY), RESERVE);
        assert_eq!(span_limit(RESERVE + MIB), RESERVE);
    }

    #[test]
    fn soft_limit_is_rounded_down_to_a_page_and_zero_spans_nothing() {
        assert_eq!(span_limit(MIB + 100), MIB);
        assert_eq!(span_limit(0), 0);
    }

    #[test]
    fn reservation_floor_sits_one_guard_gap_below_the_reserve() {
        assert_eq!(reservation_floor(TOP), TOP - RESERVE - GUARD_GAP);
    }

    #[test]
    fn guard_gap_is_256_pages() {
        assert_eq!(GUARD_GAP, 256 * 4096);
    }

    #[test]
    fn fault_just_below_the_committed_stack_commits_its_page() {
        let lowest = TOP - INITIAL_COMMIT;
        assert_eq!(
            growth_start(lowest - 1, lowest, TOP, DEFAULT_SOFT),
            Some(lowest - PAGE_SIZE)
        );
    }

    #[test]
    fn fault_at_or_above_the_committed_stack_does_not_grow() {
        let lowest = TOP - INITIAL_COMMIT;
        assert_eq!(growth_start(lowest, lowest, TOP, DEFAULT_SOFT), None);
        assert_eq!(growth_start(TOP - 8, lowest, TOP, DEFAULT_SOFT), None);
    }

    #[test]
    fn growth_reaches_the_soft_limit_and_no_further() {
        let lowest = TOP - INITIAL_COMMIT;
        assert_eq!(
            growth_start(TOP - 8 * MIB, lowest, TOP, DEFAULT_SOFT),
            Some(TOP - 8 * MIB)
        );
        // The page below the limit spans 8 MiB plus one page.
        assert_eq!(
            growth_start(TOP - 8 * MIB - 1, lowest, TOP, DEFAULT_SOFT),
            None
        );
    }

    #[test]
    fn lowering_the_soft_limit_refuses_growth_past_it() {
        let lowest = TOP - INITIAL_COMMIT;
        assert_eq!(growth_start(TOP - 2 * MIB, lowest, TOP, MIB), None);
        assert_eq!(growth_start(TOP - MIB, lowest, TOP, MIB), Some(TOP - MIB));
    }

    #[test]
    fn unlimited_soft_limit_grows_up_to_the_reserve() {
        let lowest = TOP - INITIAL_COMMIT;
        assert_eq!(
            growth_start(TOP - RESERVE, lowest, TOP, RLIM_INFINITY),
            Some(TOP - RESERVE)
        );
    }

    #[test]
    fn a_fault_in_the_guard_gap_is_refused_even_with_an_unlimited_soft_limit() {
        let lowest = TOP - INITIAL_COMMIT;
        let guard_top = TOP - RESERVE;
        for fault in [
            guard_top - 1,
            guard_top - GUARD_GAP / 2,
            reservation_floor(TOP),
        ] {
            assert_eq!(
                growth_start(fault, lowest, TOP, RLIM_INFINITY),
                None,
                "fault {fault:#x}"
            );
        }
    }

    #[test]
    fn a_fault_below_the_guard_gap_is_refused() {
        let lowest = TOP - INITIAL_COMMIT;
        assert_eq!(
            growth_start(reservation_floor(TOP) - MIB, lowest, TOP, RLIM_INFINITY),
            None
        );
    }
}
