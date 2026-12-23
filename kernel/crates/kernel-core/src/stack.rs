//! Growth of the x86-64 main-thread stack (contract K5, #545), as address-range decisions.
//!
//! The stack sits at the top of the user window. Its committed part is `[lowest, top)`. A fault in
//! unmapped space below `lowest` grows the stack downward from its page up to `lowest`, provided:
//! - the resulting stack span `top - page` does not exceed the soft `RLIMIT_STACK` (rounded down to
//!   a page, with no fixed 1 GiB ceiling); and
//! - `page` stays at least [`GUARD_GAP`] (256 pages, Linux's `stack_guard_gap` default) above the
//!   highest mapping below the stack (`floor_below`, or the window base if none exists).
//!
//! A fault past the soft limit or inside the guard gap is refused, and the process gets SIGSEGV.

use crate::vmspace::PAGE_SIZE;

/// Committed bytes of the stack at `execve`. The rest grows on fault.
pub const INITIAL_COMMIT: u64 = 64 * 1024;
/// Soft `RLIMIT_STACK` of a new process (8 MiB, as Linux).
pub const DEFAULT_SOFT: u64 = 8 * 1024 * 1024;
/// Unmapped bytes kept between the stack and the next mapping below it (Linux `stack_guard_gap`).
pub const GUARD_GAP: u64 = 256 * PAGE_SIZE;
/// Maximum stack headroom reserved against advisory (`Placement::Any`) mappings (1 GiB).
/// Explicit fixed placements remain unrestricted, and stack growth itself follows `RLIMIT_STACK`.
pub const MAX_ADVISORY_RESERVE: u64 = 1 << 30;

/// Bytes the stack may span under a soft limit of `soft`: the limit rounded down to a page.
/// `RLIM_INFINITY` leaves growth bounded only by the guard gap above lower mappings and the
/// process commit limit (#545).
#[must_use]
pub const fn span_limit(soft: u64) -> u64 {
    soft & !(PAGE_SIZE - 1)
}

/// Highest exclusive end address an advisory (`Placement::Any`) mapping may reach below a
/// main-thread stack `[lowest, top)` with soft limit `soft`.
///
/// Keeps at least [`GUARD_GAP`] below `lowest` and reserves at least
/// `clamp(span_limit(soft), DEFAULT_SOFT, MAX_ADVISORY_RESERVE) + GUARD_GAP` below `top`, so a
/// near-stack advisory hint is placed elsewhere and cannot block normal stack growth (#545).
#[must_use]
pub const fn advisory_ceiling(lowest: u64, top: u64, soft: u64) -> u64 {
    let span = span_limit(soft);
    let reserve = if span < DEFAULT_SOFT {
        DEFAULT_SOFT
    } else if span > MAX_ADVISORY_RESERVE {
        MAX_ADVISORY_RESERVE
    } else {
        span
    };
    let by_soft = top.saturating_sub(reserve.saturating_add(GUARD_GAP));
    let by_current = lowest.saturating_sub(GUARD_GAP);
    if by_soft < by_current {
        by_soft
    } else {
        by_current
    }
}

/// The page to commit when a fault at `fault` grows a stack that ends at `top` and whose committed
/// part starts at `lowest`, with the highest mapping below the stack ending at `floor_below` (or
/// the window base when no mapping lies below). `None` when the fault is at or above `lowest`,
/// would intrude into the 256-page guard gap above `floor_below`, or would exceed `soft`.
#[must_use]
pub const fn growth_start(
    fault: u64,
    lowest: u64,
    top: u64,
    soft: u64,
    floor_below: u64,
) -> Option<u64> {
    if fault >= lowest {
        return None;
    }
    let page = fault & !(PAGE_SIZE - 1);
    if top.saturating_sub(page) > span_limit(soft) {
        return None;
    }
    if page < floor_below.saturating_add(GUARD_GAP) {
        return None;
    }
    Some(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::rlimit::RLIM_INFINITY;

    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;
    /// A stack top and window base matching the x86-64 128 GiB user window.
    const BASE: u64 = 0x0000_0100_0000_0000;
    const TOP: u64 = 0x0000_0120_0000_0000;

    #[test]
    fn default_soft_limit_spans_eight_mib() {
        assert_eq!(span_limit(DEFAULT_SOFT), 8 * MIB);
    }

    #[test]
    fn soft_limit_above_one_gib_is_not_clamped() {
        assert_eq!(span_limit(2 * GIB), 2 * GIB);
        assert_eq!(span_limit(RLIM_INFINITY), RLIM_INFINITY & !(PAGE_SIZE - 1));
    }

    #[test]
    fn soft_limit_is_rounded_down_to_a_page_and_zero_spans_nothing() {
        assert_eq!(span_limit(MIB + 100), MIB);
        assert_eq!(span_limit(0), 0);
    }

    #[test]
    fn guard_gap_is_256_pages() {
        assert_eq!(GUARD_GAP, 256 * 4096);
    }

    #[test]
    fn fault_just_below_the_committed_stack_commits_its_page() {
        let lowest = TOP - INITIAL_COMMIT;
        assert_eq!(
            growth_start(lowest - 1, lowest, TOP, DEFAULT_SOFT, BASE),
            Some(lowest - PAGE_SIZE)
        );
    }

    #[test]
    fn fault_at_or_above_the_committed_stack_does_not_grow() {
        let lowest = TOP - INITIAL_COMMIT;
        assert_eq!(growth_start(lowest, lowest, TOP, DEFAULT_SOFT, BASE), None);
        assert_eq!(growth_start(TOP - 8, lowest, TOP, DEFAULT_SOFT, BASE), None);
    }

    #[test]
    fn growth_reaches_the_soft_limit_and_no_further() {
        let lowest = TOP - INITIAL_COMMIT;
        assert_eq!(
            growth_start(TOP - 8 * MIB, lowest, TOP, DEFAULT_SOFT, BASE),
            Some(TOP - 8 * MIB)
        );
        // The page below the limit spans 8 MiB plus one page.
        assert_eq!(
            growth_start(TOP - 8 * MIB - 1, lowest, TOP, DEFAULT_SOFT, BASE),
            None
        );
    }

    #[test]
    fn lowering_the_soft_limit_refuses_growth_past_it() {
        let lowest = TOP - INITIAL_COMMIT;
        assert_eq!(growth_start(TOP - 2 * MIB, lowest, TOP, MIB, BASE), None);
        assert_eq!(
            growth_start(TOP - MIB, lowest, TOP, MIB, BASE),
            Some(TOP - MIB)
        );
    }

    #[test]
    fn raised_and_unlimited_soft_limits_grow_past_one_gib() {
        let lowest = TOP - INITIAL_COMMIT;
        let beyond = TOP - (GIB + 64 * MIB);
        assert_eq!(
            growth_start(beyond, lowest, TOP, 2 * GIB, BASE),
            Some(beyond)
        );
        assert_eq!(
            growth_start(beyond, lowest, TOP, RLIM_INFINITY, BASE),
            Some(beyond)
        );
    }

    #[test]
    fn guard_gap_above_lower_mapping_is_enforced_even_when_unlimited() {
        let lowest = TOP - INITIAL_COMMIT;
        let mapping_end = TOP - 16 * MIB;
        let allowed = mapping_end + GUARD_GAP;
        assert_eq!(
            growth_start(allowed, lowest, TOP, RLIM_INFINITY, mapping_end),
            Some(allowed)
        );
        for fault in [
            allowed - 1,
            mapping_end + GUARD_GAP / 2,
            mapping_end,
            mapping_end - PAGE_SIZE,
        ] {
            assert_eq!(
                growth_start(fault, lowest, TOP, RLIM_INFINITY, mapping_end),
                None,
                "fault {fault:#x}"
            );
        }
    }

    #[test]
    fn advisory_ceiling_protects_default_raised_and_grown_stack_headroom() {
        let lowest = TOP - INITIAL_COMMIT;
        // Default 8 MiB soft limit reserves 8 MiB + 1 MiB guard gap below top.
        assert_eq!(
            advisory_ceiling(lowest, TOP, DEFAULT_SOFT),
            TOP - (DEFAULT_SOFT + GUARD_GAP)
        );
        // Lowered soft limit still protects the default 8 MiB + guard gap.
        assert_eq!(
            advisory_ceiling(lowest, TOP, MIB),
            TOP - (DEFAULT_SOFT + GUARD_GAP)
        );
        // Raised finite soft limit protects up to MAX_ADVISORY_RESERVE + guard gap.
        assert_eq!(
            advisory_ceiling(lowest, TOP, 64 * MIB),
            TOP - (64 * MIB + GUARD_GAP)
        );
        assert_eq!(
            advisory_ceiling(lowest, TOP, RLIM_INFINITY),
            TOP - (MAX_ADVISORY_RESERVE + GUARD_GAP)
        );
        // Once the stack has grown past MAX_ADVISORY_RESERVE, keep GUARD_GAP below current lowest.
        let deep_lowest = TOP - (GIB + 64 * MIB);
        assert_eq!(
            advisory_ceiling(deep_lowest, TOP, RLIM_INFINITY),
            deep_lowest - GUARD_GAP
        );
    }
}
