//! Values for `gettimeofday(2)` (contract K28).
//!
//! The kernel reads the realtime clock in nanoseconds; `struct timeval` keeps microseconds. The
//! timezone is the zero value Linux returns when no timezone has been set: HATOS keeps none.

/// The `struct timeval` for a clock reading of `seconds` and `nanoseconds`. The microseconds
/// are the nanoseconds divided by 1000, so they stay below one million for a valid reading.
#[must_use]
pub fn timeval(seconds: i64, nanoseconds: i64) -> [i64; 2] {
    [seconds, nanoseconds / 1000]
}

/// The `struct timezone` that `gettimeofday` writes: `tz_minuteswest` and `tz_dsttime`, both zero.
pub const UTC_ZONE: [i32; 2] = [0, 0];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nanoseconds_become_microseconds() {
        assert_eq!(
            timeval(1_797_599_995, 595_329_000),
            [1_797_599_995, 595_329]
        );
        assert_eq!(timeval(7, 999_999_999), [7, 999_999]);
    }

    #[test]
    fn the_epoch_is_zero() {
        assert_eq!(timeval(0, 0), [0, 0]);
    }

    #[test]
    fn the_timezone_is_utc() {
        assert_eq!(UTC_ZONE, [0, 0]);
    }
}
