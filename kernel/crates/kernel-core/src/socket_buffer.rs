//! Send and receive buffer sizes of `AF_UNIX` sockets, as Linux reports them (contract K25).
//!
//! `setsockopt(SO_SNDBUF)` and `setsockopt(SO_RCVBUF)` store twice the value asked for, as
//! Linux does: the request is first capped at the system limit, then doubled, and never set
//! below the minimum. `getsockopt` returns the stored value. A new socket starts at the default.
//! Pure logic, so it is host-tested by `just check-kernel`.

/// The send and receive buffer of a new `AF_UNIX` socket (`wmem_default` and `rmem_default`).
pub const DEFAULT_SIZE: u32 = 212_992;
/// The largest request that is stored doubled (`wmem_max` and `rmem_max`).
pub const LIMIT_SIZE: u32 = 212_992;
/// The smallest stored size (`SOCK_MIN_SNDBUF` on 64-bit Linux).
pub const MINIMUM_SIZE: u32 = 4_608;

/// The size that a `SO_SNDBUF` or `SO_RCVBUF` request stores. The option is an `int`, so a
/// negative request arrives as its unsigned bit pattern, which is above the limit and is capped.
#[must_use]
pub fn stored_size(requested: u32) -> u32 {
    let capped = requested.min(LIMIT_SIZE);
    (capped * 2).max(MINIMUM_SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_socket_reports_the_linux_default() {
        assert_eq!(DEFAULT_SIZE, 212_992);
    }

    #[test]
    fn a_requested_size_is_stored_doubled() {
        assert_eq!(stored_size(4096), 8192);
    }

    #[test]
    fn a_requested_size_below_the_minimum_is_raised_to_the_minimum() {
        assert_eq!(stored_size(1), MINIMUM_SIZE);
        assert_eq!(stored_size(0), MINIMUM_SIZE);
    }

    #[test]
    fn a_requested_size_above_the_limit_is_capped_before_doubling() {
        assert_eq!(stored_size(0x7fff_ffff), 2 * LIMIT_SIZE);
        assert_eq!(stored_size(LIMIT_SIZE + 1), 2 * LIMIT_SIZE);
    }

    #[test]
    fn a_negative_request_is_treated_as_an_unsigned_value_and_capped() {
        // Linux takes the option as an int and compares it as u32, so -1 is above the limit.
        assert_eq!(stored_size(u32::MAX), 2 * LIMIT_SIZE);
    }

    #[test]
    fn the_limit_itself_is_stored_doubled() {
        assert_eq!(stored_size(LIMIT_SIZE), 2 * LIMIT_SIZE);
    }
}
