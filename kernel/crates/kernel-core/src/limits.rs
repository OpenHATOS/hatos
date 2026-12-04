//! Bounded resource accounting for untrusted input.

/// Check whether an append fits within a resource limit without overflow.
#[must_use]
pub const fn fits(current: usize, added: usize, limit: usize) -> bool {
    current <= limit && added <= limit - current
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn append_limit_handles_overflow_and_boundaries() {
        assert!(fits(3, 2, 5));
        assert!(!fits(3, 3, 5));
        assert!(!fits(usize::MAX, 1, 10));
        assert!(!fits(1, usize::MAX, usize::MAX));
    }
}
