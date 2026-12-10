//! BCM2837 hardware watchdog (`PM_WDOG` / `PM_RSTC`) math and command parsing.

/// BCM2837 power-management password required in upper 8 bits of PM writes.
pub const PM_PASSWORD: u32 = 0x5a00_0000;
/// `PM_RSTC` register offset from `PM_BASE` (`0x3f10_0000`).
pub const PM_RSTC: usize = 0x1c;
/// `PM_RSTS` register offset from `PM_BASE` (`0x3f10_0000`).
pub const PM_RSTS: usize = 0x20;
/// Bits in `PM_RSTS` that the Pi firmware uses as a six-bit partition number.
const PM_RSTS_BOOT_PARTITION: u32 = 0x0555;

/// Encode the Pi firmware's next boot partition while preserving reset status.
/// Partition zero requests the default firmware bootstrap.
#[must_use]
pub fn encode_boot_partition(current_rsts: u32, partition: u8) -> u32 {
    let partition = u32::from(partition);
    let encoded = (0..6).fold(0, |value, bit| value | ((partition & (1 << bit)) << bit));
    PM_PASSWORD | (current_rsts & (0x00ff_ffff & !PM_RSTS_BOOT_PARTITION)) | encoded
}

/// `PM_WDOG` register offset from `PM_BASE` (`0x3f10_0000`).
pub const PM_WDOG: usize = 0x24;
/// Mask for the 20-bit watchdog tick counter.
pub const PM_WDOG_TIME_SET: u32 = 0x000f_ffff;
/// Mask for `PM_RSTC` watchdog reset configuration bits.
pub const PM_RSTC_WRCFG_CLR: u32 = 0xffff_ffcf;
/// `PM_RSTC` full-reset configuration bit.
pub const PM_RSTC_WRCFG_FULL_RESET: u32 = 0x0000_0020;
/// `PM_RSTC` value that disarms the watchdog.
pub const PM_RSTC_RESET: u32 = 0x0000_0102;
/// BCM2837 watchdog clock frequency in ticks per second (`65,536 Hz`).
pub const PM_WDOG_TICKS_PER_SEC: u64 = 65_536;
/// Maximum supported timeout in milliseconds (fits safely in the 20-bit counter).
pub const MAX_TIMEOUT_MS: u32 = 15_000;

/// Errors returned while parsing or encoding watchdog commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WdtError {
    /// Missing or unrecognized `wdt` subcommand.
    InvalidUsage,
    /// Timeout is `0`, non-numeric, or exceeds [`MAX_TIMEOUT_MS`].
    InvalidTimeout,
}

/// Parsed `wdt` CLI action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WdtAction {
    /// Arm the hardware watchdog for `ms` milliseconds (`ticks` at 65,536 Hz).
    Start {
        /// Requested timeout in milliseconds.
        ms: u32,
        /// Encoded 20-bit BCM2837 watchdog tick count.
        ticks: u32,
    },
    /// Disarm the hardware watchdog.
    Stop,
    /// Trigger an immediate hardware watchdog reset.
    Expire,
}

/// Convert a timeout in milliseconds to 20-bit BCM2837 watchdog ticks (rounded up).
///
/// # Errors
///
/// Returns [`WdtError::InvalidTimeout`] if `ms == 0` or `ms > MAX_TIMEOUT_MS`.
pub fn ticks_for_ms(ms: u32) -> Result<u32, WdtError> {
    if ms == 0 || ms > MAX_TIMEOUT_MS {
        return Err(WdtError::InvalidTimeout);
    }
    let numerator = u64::from(ms) * PM_WDOG_TICKS_PER_SEC + 999;
    let ticks = u32::try_from(numerator / 1_000).map_err(|_| WdtError::InvalidTimeout)?;
    if ticks == 0 || ticks > PM_WDOG_TIME_SET {
        return Err(WdtError::InvalidTimeout);
    }
    Ok(ticks)
}

/// Encode `(PM_WDOG, PM_RSTC)` register values for arming the watchdog.
#[must_use]
pub const fn encode_start_regs(current_rstc: u32, ticks: u32) -> (u32, u32) {
    let wdog = PM_PASSWORD | (ticks & PM_WDOG_TIME_SET);
    let rstc = PM_PASSWORD | (current_rstc & PM_RSTC_WRCFG_CLR) | PM_RSTC_WRCFG_FULL_RESET;
    (wdog, rstc)
}

/// Encode the `PM_RSTC` register value for stopping/disarming the watchdog.
#[must_use]
pub const fn encode_stop_rstc(_current_rstc: u32) -> u32 {
    PM_PASSWORD | PM_RSTC_RESET
}

/// Parse `wdt <start <ms> | stop | expire>` CLI arguments (excluding `"wdt"`).
///
/// # Errors
///
/// Returns [`WdtError::InvalidUsage`] or [`WdtError::InvalidTimeout`].
pub fn parse_wdt_args(args: &[&str]) -> Result<WdtAction, WdtError> {
    match args {
        ["start", ms_str] => {
            let ms = ms_str
                .parse::<u32>()
                .map_err(|_| WdtError::InvalidTimeout)?;
            let ticks = ticks_for_ms(ms)?;
            Ok(WdtAction::Start { ms, ticks })
        }
        ["stop"] => Ok(WdtAction::Stop),
        ["expire"] => Ok(WdtAction::Expire),
        _ => Err(WdtError::InvalidUsage),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_only_boot_partition_bits_and_write_password() {
        assert_eq!(encode_boot_partition(0xff00_0577, 0), PM_PASSWORD | 0x22);
        assert_eq!(encode_boot_partition(0, 2), PM_PASSWORD | 4);
        assert_eq!(encode_boot_partition(0, 3), PM_PASSWORD | 5);
    }

    #[test]
    fn converts_milliseconds_to_65536hz_ticks_and_rejects_out_of_range() {
        assert_eq!(ticks_for_ms(0), Err(WdtError::InvalidTimeout));
        assert_eq!(
            ticks_for_ms(MAX_TIMEOUT_MS + 1),
            Err(WdtError::InvalidTimeout)
        );
        // 1 ms -> ceil(65536 / 1000) = 66 ticks.
        assert_eq!(ticks_for_ms(1), Ok(66));
        // 1000 ms -> exact 65536 ticks.
        assert_eq!(ticks_for_ms(1_000), Ok(65_536));
        // 9000 ms -> 589_824 ticks (used in physical Pi 3 B verification).
        assert_eq!(ticks_for_ms(9_000), Ok(589_824));
        // 15000 ms -> 983_040 ticks (fits in 20-bit PM_WDOG_TIME_SET = 0xf_ffff = 1_048_575).
        let max_ticks = ticks_for_ms(MAX_TIMEOUT_MS).expect("max timeout fits");
        assert_eq!(max_ticks, 983_040);
        assert!(max_ticks <= PM_WDOG_TIME_SET);
    }

    #[test]
    fn encodes_pm_registers_with_password_and_preserves_unrelated_rstc_bits() {
        let (wdog, rstc) = encode_start_regs(0x0000_000f, 0x0009_0000);
        assert_eq!(wdog, PM_PASSWORD | 0x0009_0000);
        assert_eq!(rstc, PM_PASSWORD | 0x0000_000f | PM_RSTC_WRCFG_FULL_RESET);

        let stopped = encode_stop_rstc(0x0000_002f);
        assert_eq!(stopped, PM_PASSWORD | PM_RSTC_RESET);
    }

    #[test]
    fn parses_wdt_cli_subcommands() {
        assert_eq!(
            parse_wdt_args(&["start", "9000"]),
            Ok(WdtAction::Start {
                ms: 9_000,
                ticks: 589_824,
            })
        );
        assert_eq!(parse_wdt_args(&["stop"]), Ok(WdtAction::Stop));
        assert_eq!(parse_wdt_args(&["expire"]), Ok(WdtAction::Expire));
        assert_eq!(parse_wdt_args(&[]), Err(WdtError::InvalidUsage));
        assert_eq!(parse_wdt_args(&["start"]), Err(WdtError::InvalidUsage));
        assert_eq!(
            parse_wdt_args(&["start", "20000"]),
            Err(WdtError::InvalidTimeout)
        );
    }
}
