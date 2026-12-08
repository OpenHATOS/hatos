//! BCM2837 clock-manager divider math.
//!
//! The clock manager divides a source clock by `integer + fraction/4096`
//! (`CM_*DIV` is `integer << 12 | fraction`). Computing the dividers here, in
//! one tested place, keeps the VPU C code from hard-coding magic numbers.

/// Nominal crystal (XOSC) frequency on the BCM2837.
pub const XOSC_HZ: u32 = 19_200_000;

/// Number of fractional bits in a clock-manager divider.
pub const FRACTION_BITS: u32 = 12;

/// Mask of the fractional bits.
pub const FRACTION_MASK: u32 = (1 << FRACTION_BITS) - 1;

/// Target frequency of the BCM2837 system timer.
pub const TIMER_HZ: u32 = 1_000_000;

/// Target frequency of the PL011 UART clock used for 115200 8N1.
pub const UART_HZ: u32 = 3_000_000;

/// A clock-manager divider: `integer + fraction/4096`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Divider {
    /// Integer part (the `CM_*DIV` bits 12 and up).
    pub integer: u32,
    /// Fractional part (`CM_*DIV` bits 0..11).
    pub fraction: u32,
}

impl Divider {
    /// Compute the divider that turns `source_hz` into (approximately)
    /// `target_hz`, rounding the fraction to nearest.
    ///
    /// # Panics
    ///
    /// Panics if `target_hz` is zero.
    #[must_use]
    pub fn from_hz(source_hz: u32, target_hz: u32) -> Self {
        assert!(target_hz > 0, "target frequency must be non-zero");
        let scaled = ((u64::from(source_hz) << FRACTION_BITS) + u64::from(target_hz) / 2)
            / u64::from(target_hz);
        let integer = u32::try_from(scaled >> FRACTION_BITS).unwrap_or(u32::MAX);
        let fraction = u32::try_from(scaled & u64::from(FRACTION_MASK)).unwrap_or(0);
        Self { integer, fraction }
    }

    /// The `CM_*DIV` register value: `integer << 12 | fraction`.
    #[must_use]
    pub fn value(self) -> u32 {
        (self.integer << FRACTION_BITS) | (self.fraction & FRACTION_MASK)
    }
}

/// The system-timer divider: `XOSC / 1 MHz`.
#[must_use]
pub fn timer_divider() -> Divider {
    Divider::from_hz(XOSC_HZ, TIMER_HZ)
}

/// The UART clock divider: `XOSC / 3 MHz`.
#[must_use]
pub fn uart_divider() -> Divider {
    Divider::from_hz(XOSC_HZ, UART_HZ)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_divider_matches_the_crystal_math() {
        // 19.2 MHz / (19 + 819/4096) = 1.000 MHz.
        let d = timer_divider();
        assert_eq!(
            d,
            Divider {
                integer: 19,
                fraction: 819
            }
        );
        assert_eq!(d.value(), 0x0001_3333);
    }

    #[test]
    fn uart_divider_matches_the_crystal_math() {
        // 19.2 MHz / (6 + 1638/4096) = 3.000 MHz.
        let d = uart_divider();
        assert_eq!(
            d,
            Divider {
                integer: 6,
                fraction: 1638
            }
        );
        assert_eq!(d.value(), 0x0000_6666);
    }

    #[test]
    fn divider_value_reassembles_integer_and_fraction() {
        let d = Divider {
            integer: 0xabc,
            fraction: 0x123,
        };
        assert_eq!(d.value(), 0x00ab_c123);
    }
}
