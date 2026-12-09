//! Pure decision logic for A/B system updates (issue #93, track K).
//!
//! Everything here is hardware-independent so the host test suite covers it:
//! the watchdog confirmation window, the partition-write refusal rules for the
//! two root slots, write bounds, and the mapping from the `/dev/hatos-bootenv`
//! node to the two raw environment copies.

use crate::abi::errno;

/// Default confirmation window in seconds when the command line sets none.
pub const DEFAULT_CONFIRM_WINDOW_SECS: u32 = 120;
/// Largest accepted confirmation window in seconds.
pub const MAX_CONFIRM_WINDOW_SECS: u32 = 600;
/// Hardware watchdog timeout used while the kernel keeps feeding it.
pub const HW_TIMEOUT_MS: u64 = 10_000;
/// Smallest interval between two hardware feeds from the timer tick.
pub const FEED_INTERVAL_MS: u64 = 1_000;

/// Parse `hatos.confirm_window=SECS`. Missing, zero or unparsable values give
/// the default; values above [`MAX_CONFIRM_WINDOW_SECS`] are clamped.
#[must_use]
pub fn confirm_window_secs(cmdline: &str) -> u32 {
    cmdline
        .split_whitespace()
        .find_map(|arg| arg.strip_prefix("hatos.confirm_window="))
        .map_or(DEFAULT_CONFIRM_WINDOW_SECS, |value| {
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return DEFAULT_CONFIRM_WINDOW_SECS;
            }
            // All digits: an overflowing value is certainly above the maximum.
            match value.parse::<u32>() {
                Ok(0) => DEFAULT_CONFIRM_WINDOW_SECS,
                Ok(secs) => secs.min(MAX_CONFIRM_WINDOW_SECS),
                Err(_) => MAX_CONFIRM_WINDOW_SECS,
            }
        })
}

/// Deadline in milliseconds for a window of `secs` starting at `now_ms`.
#[must_use]
pub fn window_deadline_ms(now_ms: u64, secs: u32) -> u64 {
    now_ms.saturating_add(u64::from(secs) * 1_000)
}

/// Milliseconds left before `deadline_ms`, zero once it has passed.
#[must_use]
pub fn remaining_ms(now_ms: u64, deadline_ms: u64) -> u64 {
    deadline_ms.saturating_sub(now_ms)
}

/// What the timer tick must do for an armed confirmation window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedAction {
    /// Too soon since the last feed; do nothing.
    Wait,
    /// Re-arm the hardware watchdog for `timeout_ms`.
    Feed {
        /// New hardware timeout in milliseconds (never past the deadline).
        timeout_ms: u64,
    },
    /// The window ended; stop feeding and let the hardware reset the board.
    Expired,
}

/// Decide the tick action. A feed never lets the hardware outlive the deadline.
#[must_use]
pub fn feed_action(now_ms: u64, deadline_ms: u64, last_feed_ms: Option<u64>) -> FeedAction {
    let remaining = remaining_ms(now_ms, deadline_ms);
    if remaining == 0 {
        return FeedAction::Expired;
    }
    if let Some(last) = last_feed_ms
        && now_ms.saturating_sub(last) < FEED_INTERVAL_MS
    {
        return FeedAction::Wait;
    }
    FeedAction::Feed {
        timeout_ms: remaining.min(HW_TIMEOUT_MS),
    }
}

/// BCM2837 watchdog counter ticks for `ms` milliseconds (65,536 Hz, rounded up,
/// at least one tick and at most the 20-bit counter maximum).
#[must_use]
pub fn wdog_ticks(ms: u64) -> u32 {
    let ticks = ms.saturating_mul(65_536).div_ceil(1_000);
    u32::try_from(ticks.clamp(1, 0x000f_ffff)).unwrap_or(0x000f_ffff)
}

/// True when the `PM_RSTC` value shows a running full-reset watchdog.
#[must_use]
pub const fn watchdog_running(rstc: u32) -> bool {
    rstc & 0x20 != 0
}

/// Outcome of one write to `/dev/watchdog`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchdogWrite {
    /// Keep alive and extend the window.
    KeepAlive,
    /// Disarm (the confirm path).
    Disarm,
}

/// Classify a `/dev/watchdog` write: exactly `V` or `V\n` disarms, any other
/// non-empty write keeps the watchdog alive.
#[must_use]
pub fn classify_watchdog_write(data: &[u8]) -> Option<WatchdogWrite> {
    match data {
        [] => None,
        b"V" | b"V\n" => Some(WatchdogWrite::Disarm),
        _ => Some(WatchdogWrite::KeepAlive),
    }
}

/// One of the two root slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// Slot A, `mmcblk0p2`, label `hatos-root-a`.
    A,
    /// Slot B, `mmcblk0p3`, label `hatos-root-b`.
    B,
}

impl Slot {
    /// MMC minor (partition number) of the slot.
    #[must_use]
    pub const fn minor(self) -> u8 {
        match self {
            Self::A => 2,
            Self::B => 3,
        }
    }
}

/// Derive the running slot from `hatos.root=LABEL=hatos-root-<a|b>`.
#[must_use]
pub fn running_slot(cmdline: &str) -> Option<Slot> {
    cmdline
        .split_whitespace()
        .find_map(|arg| arg.strip_prefix("hatos.root=LABEL=hatos-root-"))
        .and_then(|slot| match slot {
            "a" => Some(Slot::A),
            "b" => Some(Slot::B),
            _ => None,
        })
}

/// Decide whether a writable open of MMC `minor` is allowed.
///
/// `claimed` is true when a filesystem, swap area or another writer owns it.
///
/// # Errors
/// Returns a negative errno: `-EACCES` for non-root or a node that is never
/// writable (p1, p4, the whole disk), `-EBUSY` for the running or claimed slot
/// or when the running slot is unknown.
pub fn slot_write_decision(
    minor: u8,
    euid: u32,
    running: Option<Slot>,
    claimed: bool,
) -> Result<(), i64> {
    if euid != 0 || !matches!(minor, 2 | 3) {
        return Err(-errno::EACCES);
    }
    if running.is_none_or(|slot| slot.minor() == minor) || claimed {
        return Err(-errno::EBUSY);
    }
    Ok(())
}

/// Check write access to a firmware bank or root partition on verified `ab2` media.
///
/// While a trial is running, both pairs are protected so the confirmed fallback
/// survives until the new release is confirmed.
/// # Errors
/// Returns `-EACCES` for non-root or a partition outside the pairs. Returns
/// `-EBUSY` for a running or claimed partition, or if no confirmed root is running.
pub fn ab2_slot_write_decision(
    minor: u8,
    euid: u32,
    running_confirmed: Option<Slot>,
    claimed: bool,
) -> Result<(), i64> {
    let slot = match minor {
        2 | 5 => Slot::A,
        3 | 6 => Slot::B,
        _ => return Err(-errno::EACCES),
    };
    if euid != 0 {
        return Err(-errno::EACCES);
    }
    if running_confirmed.is_none_or(|running| running == slot) || claimed {
        return Err(-errno::EBUSY);
    }
    Ok(())
}

/// Check that `len` bytes at `offset` fit in a device of `size` bytes.
///
/// # Errors
/// Returns `-ENOSPC` when the write would cross the end (nothing is written:
/// no short writes) and `-EINVAL` on offset overflow.
pub fn check_write_bounds(offset: u64, len: usize, size: u64) -> Result<(), i64> {
    let end = offset.checked_add(len as u64).ok_or(-errno::EINVAL)?;
    if end > size {
        return Err(-errno::ENOSPC);
    }
    Ok(())
}

/// Length of one raw environment copy.
pub const ENV_COPY_LEN: usize = 16 * 1024;
/// Byte offsets of the two environment copies on the card.
pub const ENV_COPY_OFFSETS: [u64; 2] = [0x20000, 0x80000];
/// Size of the `/dev/hatos-bootenv` node (both copies back to back).
pub const BOOTENV_SIZE: usize = ENV_COPY_LEN * 2;

/// One contiguous piece of a bootenv request mapped onto the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvSegment {
    /// Start of this piece inside the caller's buffer.
    pub buf_start: usize,
    /// Absolute byte offset on the card.
    pub disk_offset: u64,
    /// Length of the piece in bytes.
    pub len: usize,
}

/// Map `len` bytes at node `offset` onto the env copies. With `clamp` the
/// request is cut at the node end (reads); without it overflow is an error.
///
/// # Errors
/// Returns `-ENOSPC` when `clamp` is false and the range passes the node end.
/// Pieces come back in order, in the first slots of the array.
pub fn bootenv_segments(
    offset: usize,
    len: usize,
    clamp: bool,
) -> Result<[Option<EnvSegment>; 2], i64> {
    let mut len = len;
    if offset > BOOTENV_SIZE || len > BOOTENV_SIZE - offset {
        if !clamp {
            return Err(-errno::ENOSPC);
        }
        len = BOOTENV_SIZE.saturating_sub(offset);
    }
    let mut out = [None, None];
    let mut slot = 0;
    let mut done = 0;
    while done < len {
        let position = offset + done;
        let copy = position / ENV_COPY_LEN;
        let within = position % ENV_COPY_LEN;
        let piece = (ENV_COPY_LEN - within).min(len - done);
        out[slot] = Some(EnvSegment {
            buf_start: done,
            disk_offset: ENV_COPY_OFFSETS[copy] + within as u64,
            len: piece,
        });
        slot += 1;
        done += piece;
    }
    Ok(out)
}

/// True when both env copies lie below the first partition (`start_lba`).
#[must_use]
pub fn bootenv_below_partition(first_start_lba: u32) -> bool {
    let end = ENV_COPY_OFFSETS[1] + ENV_COPY_LEN as u64;
    u64::from(first_start_lba) * 512 >= end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_ab2_only_the_inactive_pair_is_writable_from_a_confirmed_root() {
        for minor in [0, 1, 4, 7, 8] {
            assert_eq!(
                ab2_slot_write_decision(minor, 0, Some(Slot::A), false),
                Err(-errno::EACCES)
            );
        }
        for (minor, slot, other) in [
            (2, Slot::A, Slot::B),
            (5, Slot::A, Slot::B),
            (3, Slot::B, Slot::A),
            (6, Slot::B, Slot::A),
        ] {
            assert_eq!(
                ab2_slot_write_decision(minor, 0, Some(other), false),
                Ok(())
            );
            assert_eq!(
                ab2_slot_write_decision(minor, 0, Some(slot), false),
                Err(-errno::EBUSY)
            );
            assert_eq!(
                ab2_slot_write_decision(minor, 0, None, false),
                Err(-errno::EBUSY)
            );
            assert_eq!(
                ab2_slot_write_decision(minor, 0, Some(other), true),
                Err(-errno::EBUSY)
            );
            assert_eq!(
                ab2_slot_write_decision(minor, 1000, Some(other), false),
                Err(-errno::EACCES)
            );
        }
    }

    #[test]
    fn window_defaults_clamps_and_rejects_garbage() {
        assert_eq!(confirm_window_secs("console=ttyAMA0"), 120);
        assert_eq!(confirm_window_secs("hatos.confirm_window=30"), 30);
        assert_eq!(confirm_window_secs("a hatos.confirm_window=600 b"), 600);
        assert_eq!(confirm_window_secs("hatos.confirm_window=601"), 600);
        assert_eq!(confirm_window_secs("hatos.confirm_window=99999999999"), 600);
        assert_eq!(confirm_window_secs("hatos.confirm_window=0"), 120);
        assert_eq!(confirm_window_secs("hatos.confirm_window=abc"), 120);
        assert_eq!(confirm_window_secs("hatos.confirm_window="), 120);
        assert_eq!(confirm_window_secs("x.hatos.confirm_window=30"), 120);
    }

    #[test]
    fn deadline_and_remaining_saturate() {
        assert_eq!(window_deadline_ms(5_000, 120), 125_000);
        assert_eq!(window_deadline_ms(u64::MAX - 1, 120), u64::MAX);
        assert_eq!(remaining_ms(1_000, 6_000), 5_000);
        assert_eq!(remaining_ms(6_000, 6_000), 0);
        assert_eq!(remaining_ms(7_000, 6_000), 0);
    }

    #[test]
    fn feed_waits_feeds_and_expires() {
        let deadline = 120_000;
        assert_eq!(
            feed_action(0, deadline, None),
            FeedAction::Feed {
                timeout_ms: HW_TIMEOUT_MS
            }
        );
        assert_eq!(feed_action(500, deadline, Some(0)), FeedAction::Wait);
        assert_eq!(
            feed_action(1_000, deadline, Some(0)),
            FeedAction::Feed {
                timeout_ms: HW_TIMEOUT_MS
            }
        );
        // The hardware must not outlive the window.
        assert_eq!(
            feed_action(115_000, deadline, Some(114_000)),
            FeedAction::Feed { timeout_ms: 5_000 }
        );
        assert_eq!(
            feed_action(119_500, deadline, Some(118_500)),
            FeedAction::Feed { timeout_ms: 500 }
        );
        assert_eq!(
            feed_action(120_000, deadline, Some(119_000)),
            FeedAction::Expired
        );
        assert_eq!(feed_action(200_000, deadline, None), FeedAction::Expired);
    }

    #[test]
    fn wdog_ticks_round_up_and_clamp() {
        assert_eq!(wdog_ticks(1_000), 65_536);
        assert_eq!(wdog_ticks(10_000), 655_360);
        assert_eq!(wdog_ticks(1), 66);
        assert_eq!(wdog_ticks(0), 1);
        assert_eq!(wdog_ticks(60_000), 0x000f_ffff);
    }

    #[test]
    fn running_bit_is_the_full_reset_config() {
        assert!(watchdog_running(0x0000_0020));
        assert!(watchdog_running(0x0000_0120));
        assert!(!watchdog_running(0));
        assert!(!watchdog_running(0x0000_0102));
        assert!(!watchdog_running(0x0000_0010));
    }

    #[test]
    fn only_a_bare_v_disarms() {
        assert_eq!(classify_watchdog_write(b"V"), Some(WatchdogWrite::Disarm));
        assert_eq!(classify_watchdog_write(b"V\n"), Some(WatchdogWrite::Disarm));
        assert_eq!(
            classify_watchdog_write(b"x"),
            Some(WatchdogWrite::KeepAlive)
        );
        assert_eq!(
            classify_watchdog_write(b"\0"),
            Some(WatchdogWrite::KeepAlive)
        );
        assert_eq!(
            classify_watchdog_write(b"VV"),
            Some(WatchdogWrite::KeepAlive)
        );
        assert_eq!(
            classify_watchdog_write(b"xV"),
            Some(WatchdogWrite::KeepAlive)
        );
        assert_eq!(classify_watchdog_write(b""), None);
    }

    #[test]
    fn running_slot_comes_only_from_the_exact_label_argument() {
        assert_eq!(
            running_slot("a hatos.root=LABEL=hatos-root-a b"),
            Some(Slot::A)
        );
        assert_eq!(running_slot("hatos.root=LABEL=hatos-root-b"), Some(Slot::B));
        assert_eq!(running_slot("hatos.root=LABEL=hatos-root-c"), None);
        assert_eq!(running_slot("hatos.root=LABEL=hatos-root-ab"), None);
        assert_eq!(running_slot("hatos.root=/dev/mmcblk0p2"), None);
        assert_eq!(running_slot("x.hatos.root=LABEL=hatos-root-a"), None);
        assert_eq!(running_slot(""), None);
        assert_eq!(Slot::A.minor(), 2);
        assert_eq!(Slot::B.minor(), 3);
    }

    #[test]
    fn slot_writes_need_root_an_idle_inactive_slot_and_never_other_nodes() {
        let a = Some(Slot::A);
        assert_eq!(slot_write_decision(3, 0, a, false), Ok(()));
        assert_eq!(slot_write_decision(2, 0, Some(Slot::B), false), Ok(()));
        assert_eq!(slot_write_decision(2, 0, a, false), Err(-errno::EBUSY));
        assert_eq!(slot_write_decision(3, 0, a, true), Err(-errno::EBUSY));
        assert_eq!(slot_write_decision(3, 0, None, false), Err(-errno::EBUSY));
        assert_eq!(slot_write_decision(3, 1000, a, false), Err(-errno::EACCES));
        for minor in [0, 1, 4, 5] {
            assert_eq!(slot_write_decision(minor, 0, a, false), Err(-errno::EACCES));
        }
    }

    #[test]
    fn writes_must_fit_entirely() {
        assert_eq!(check_write_bounds(0, 1024, 1024), Ok(()));
        assert_eq!(check_write_bounds(512, 512, 1024), Ok(()));
        assert_eq!(check_write_bounds(1024, 0, 1024), Ok(()));
        assert_eq!(check_write_bounds(512, 513, 1024), Err(-errno::ENOSPC));
        assert_eq!(check_write_bounds(1024, 1, 1024), Err(-errno::ENOSPC));
        assert_eq!(check_write_bounds(2048, 1, 1024), Err(-errno::ENOSPC));
        assert_eq!(check_write_bounds(u64::MAX, 2, 1024), Err(-errno::EINVAL));
    }

    #[test]
    fn bootenv_maps_the_two_copies_and_nothing_else() {
        let seg = |buf_start, disk_offset, len| {
            Some(EnvSegment {
                buf_start,
                disk_offset,
                len,
            })
        };
        assert_eq!(
            bootenv_segments(0, 100, false),
            Ok([seg(0, 0x20000, 100), None])
        );
        assert_eq!(
            bootenv_segments(16_384, 16_384, false),
            Ok([seg(0, 0x80000, 16_384), None])
        );
        assert_eq!(
            bootenv_segments(16_000, 1_000, false),
            Ok([seg(0, 0x20000 + 16_000, 384), seg(384, 0x80000, 616)])
        );
        assert_eq!(
            bootenv_segments(0, 32_768, false).unwrap()[1].unwrap().len,
            16_384
        );
        assert_eq!(bootenv_segments(32_768, 0, false), Ok([None, None]));
        assert_eq!(bootenv_segments(32_760, 9, false), Err(-errno::ENOSPC));
        assert_eq!(bootenv_segments(40_000, 1, false), Err(-errno::ENOSPC));
        assert_eq!(
            bootenv_segments(32_760, 100, true),
            Ok([seg(0, 0x80000 + 16_376, 8), None])
        );
        assert_eq!(bootenv_segments(40_000, 100, true), Ok([None, None]));
        assert_eq!(bootenv_segments(usize::MAX, 2, false), Err(-errno::ENOSPC));
    }

    #[test]
    fn bootenv_must_sit_below_the_first_partition() {
        assert!(bootenv_below_partition(2048));
        assert!(bootenv_below_partition(0x84000 / 512));
        assert!(!bootenv_below_partition(0x84000 / 512 - 1));
        assert!(!bootenv_below_partition(0));
    }
}
