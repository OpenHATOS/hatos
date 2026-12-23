//! Signal mask and pending-set rules for the x86-64 Rust kernel (contracts K2 and K18).
//!
//! A signal set is a `u64` with signal `n` in bit `n - 1`, as in the Linux `sigset_t`. The
//! kernel keeps each thread's pending set and mask in `hatos-kernel/src/x86_64/user.rs`, and
//! calls these rules where they change:
//!
//! - `rt_sigprocmask` applies `apply_how`, and `rt_sigsuspend` installs its set with `sanitize`.
//! - A signal frame records `restore_mask`, the mask `rt_sigreturn` puts back.
//! - A thread waiting in `rt_sigsuspend` wakes for `deliverable` signals only. `discardable`
//!   names the ignored signals that are dropped instead, as Linux drops them when they are sent.

use crate::abi::errno;

/// `SIG_BLOCK`: add the set to the mask.
pub const SIG_BLOCK: i32 = 0;
/// `SIG_UNBLOCK`: remove the set from the mask.
pub const SIG_UNBLOCK: i32 = 1;
/// `SIG_SETMASK`: replace the mask with the set.
pub const SIG_SETMASK: i32 = 2;

/// `si_code` for a signal sent by `kill(2)`.
pub const SI_USER: i32 = 0;
/// `si_code` for a signal sent by `tkill(2)` or `tgkill(2)`.
pub const SI_TKILL: i32 = -6;
/// `si_code` for a kernel-generated signal (such as terminal interrupt or timer).
pub const SI_KERNEL: i32 = 128;

/// SIGKILL (9) and SIGSTOP (19). A mask never blocks them.
pub const UNBLOCKABLE: u64 = (1 << 8) | (1 << 18);

/// The bit of `signal` in a set, or `None` when the number is outside `1..=64`.
#[must_use]
pub const fn bit(signal: u32) -> Option<u64> {
    if matches!(signal, 1..=64) {
        Some(1 << (signal - 1))
    } else {
        None
    }
}

/// A mask with the unblockable signals removed.
#[must_use]
pub const fn sanitize(mask: u64) -> u64 {
    mask & !UNBLOCKABLE
}

/// The mask after `rt_sigprocmask` changes it with `how` and `set`.
///
/// # Errors
/// Returns `-EINVAL` when `how` is not `SIG_BLOCK`, `SIG_UNBLOCK` or `SIG_SETMASK`.
pub const fn apply_how(how: i32, current: u64, set: u64) -> Result<u64, i64> {
    let next = match how {
        SIG_BLOCK => current | set,
        SIG_UNBLOCK => current & !set,
        SIG_SETMASK => set,
        _ => return Err(-errno::EINVAL),
    };
    Ok(sanitize(next))
}

/// The mask a signal frame records for `rt_sigreturn` to restore. A thread waiting in
/// `rt_sigsuspend` holds the mask it had before the wait in `suspended`, and that mask is the
/// one to restore, not the temporary mask the wait ran with.
#[must_use]
pub const fn restore_mask(suspended: Option<u64>, current: u64) -> u64 {
    match suspended {
        Some(mask) => mask,
        None => current,
    }
}

/// The pending signals that may be taken now: pending, not blocked, and not ignored.
#[must_use]
pub const fn deliverable(pending: u64, mask: u64, ignored: u64) -> u64 {
    pending & !mask & !ignored
}

/// The pending signals to drop: ignored and not blocked. A blocked signal stays pending, even when
/// its disposition is to ignore it, until the mask allows it.
#[must_use]
pub const fn discardable(pending: u64, mask: u64, ignored: u64) -> u64 {
    pending & !mask & ignored
}

/// Whether a signal sent to global init (`tgid == 1`) is ignored by Linux's `SIGNAL_UNKILLABLE`
/// rule (see Linux `sig_task_ignored` / `sig_ignored`).
///
/// - `SIGKILL` (9) and `SIGSTOP` (19) are always ignored for PID 1.
/// - Any other signal with `SIG_DFL` (`handler == 0`) or `SIG_IGN` (`handler == 1`) is ignored
///   unless it is currently blocked, in which case it stays pending (for `signalfd`, or until a
///   handler is installed and the signal is unblocked).
/// - A signal with an installed user handler (`handler > 1`) is delivered normally.
#[must_use]
pub const fn init_ignores_send(signal: u8, handler: u64, blocked: u64) -> bool {
    if matches!(signal, 9 | 19) {
        return true;
    }
    let Some(mask) = bit(signal as u32) else {
        return false;
    };
    if blocked & mask != 0 {
        return false;
    }
    handler <= 1
}

/// Whether delivering an unblocked signal with disposition `handler` terminates the process.
///
/// On Linux, global init (`is_init`) ignores `SIG_DFL` (`handler == 0`) signals delivered through
/// the signal queue instead of terminating. Non-init processes terminate on `SIG_DFL` except for
/// `SIGCHLD` (17), whose default action is ignore.
#[must_use]
pub const fn default_terminates(is_init: bool, signal: u8, handler: u64) -> bool {
    !is_init && handler == 0 && signal != 17
}

/// Whether a signal sent to a task should be discarded at send time, matching Linux `sig_ignored`.
///
/// - For PID 1 (`is_init`), follows [`init_ignores_send`].
/// - For non-init tasks, `SIGKILL` (9) and `SIGSTOP` (19) are never ignored; a blocked signal
///   stays pending (even if `SIG_IGN`) so `rt_sigpending`, `rt_sigtimedwait`, and `signalfd`
///   can observe it; an unblocked signal with `SIG_IGN` (`handler == 1`) or `SIGCHLD` (17) with
///   `SIG_DFL` (`handler == 0`) is dropped immediately instead of waking a waiting syscall.
#[must_use]
pub const fn send_ignored(is_init: bool, signal: u8, handler: u64, blocked: u64) -> bool {
    if is_init {
        return init_ignores_send(signal, handler, blocked);
    }
    if matches!(signal, 9 | 19) {
        return false;
    }
    let Some(mask) = bit(signal as u32) else {
        return false;
    };
    if blocked & mask != 0 {
        return false;
    }
    handler == 1 || (handler == 0 && signal == 17)
}

/// Lowest-numbered pending signal present in `watched` for `rt_sigtimedwait(2)`.
///
/// `SIGKILL` and `SIGSTOP` are stripped from `watched` via [`sanitize`], matching Linux.
#[must_use]
pub const fn next_matching_signal(pending: u64, watched: u64) -> Option<u8> {
    let matched = pending & sanitize(watched);
    if matched == 0 {
        None
    } else {
        // `trailing_zeros()` is in `0..=63`, so `+ 1` is in `1..=64` and fits in `u8`.
        #[allow(clippy::cast_possible_truncation)]
        Some(matched.trailing_zeros() as u8 + 1)
    }
}

/// Validates a relative `timespec` passed to `rt_sigtimedwait(2)` and converts it to nanoseconds.
///
/// # Errors
///
/// Returns `-EINVAL` when `seconds < 0` or `nanos` is outside `0..1_000_000_000`.
pub const fn validate_sigtimedwait_timeout(seconds: i64, nanos: i64) -> Result<i128, i64> {
    if seconds < 0 || nanos < 0 || nanos >= 1_000_000_000 {
        return Err(-errno::EINVAL);
    }
    Ok((seconds as i128) * 1_000_000_000 + (nanos as i128))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIGUSR1: u32 = 10;
    const SIGUSR2: u32 = 12;
    const SIGTERM: u32 = 15;

    #[test]
    fn bit_maps_signals_one_to_sixty_four_and_rejects_the_rest() {
        assert_eq!(bit(1), Some(1));
        assert_eq!(bit(SIGUSR1), Some(1 << 9));
        assert_eq!(bit(64), Some(1 << 63));
        assert_eq!(bit(0), None);
        assert_eq!(bit(65), None);
    }

    #[test]
    fn sanitize_never_keeps_sigkill_or_sigstop() {
        assert_eq!(UNBLOCKABLE, bit(9).unwrap() | bit(19).unwrap());
        assert_eq!(sanitize(u64::MAX), !UNBLOCKABLE);
        assert_eq!(sanitize(0), 0);
        assert_eq!(sanitize(bit(SIGUSR1).unwrap()), bit(SIGUSR1).unwrap());
    }

    #[test]
    fn apply_how_block_unblock_and_setmask_follow_linux() {
        let usr1 = bit(SIGUSR1).unwrap();
        let usr2 = bit(SIGUSR2).unwrap();
        assert_eq!(apply_how(SIG_BLOCK, usr1, usr2), Ok(usr1 | usr2));
        assert_eq!(apply_how(SIG_UNBLOCK, usr1 | usr2, usr1), Ok(usr2));
        assert_eq!(apply_how(SIG_SETMASK, usr1, usr2), Ok(usr2));
    }

    #[test]
    fn apply_how_never_blocks_sigkill_or_sigstop() {
        assert_eq!(apply_how(SIG_SETMASK, 0, u64::MAX), Ok(sanitize(u64::MAX)));
        assert_eq!(apply_how(SIG_BLOCK, 0, UNBLOCKABLE), Ok(0));
    }

    #[test]
    fn apply_how_rejects_an_unknown_how() {
        assert_eq!(apply_how(3, 0, 0), Err(-errno::EINVAL));
        assert_eq!(apply_how(-1, 0, 0), Err(-errno::EINVAL));
    }

    #[test]
    fn restore_mask_is_the_suspended_mask_while_waiting_and_the_current_one_otherwise() {
        let original = bit(SIGUSR2).unwrap();
        let temporary = 0;
        assert_eq!(restore_mask(Some(original), temporary), original);
        assert_eq!(restore_mask(None, original), original);
        assert_eq!(restore_mask(None, temporary), temporary);
    }

    #[test]
    fn a_blocked_signal_stays_pending_and_is_taken_once_unblocked() {
        let pending = bit(SIGUSR1).unwrap();
        // While blocked, nothing is taken; the pending bit is left for the unblock.
        assert_eq!(deliverable(pending, bit(SIGUSR1).unwrap(), 0), 0);
        // Once the mask allows it, the same pending bit is taken.
        assert_eq!(deliverable(pending, 0, 0), pending);
    }

    #[test]
    fn an_ignored_unblocked_signal_is_discarded_not_delivered() {
        let pending = bit(SIGUSR1).unwrap() | bit(SIGUSR2).unwrap();
        let ignored = bit(SIGUSR1).unwrap();
        assert_eq!(deliverable(pending, 0, ignored), bit(SIGUSR2).unwrap());
        assert_eq!(discardable(pending, 0, ignored), bit(SIGUSR1).unwrap());
    }

    #[test]
    fn a_blocked_ignored_signal_is_kept_pending_for_later() {
        let pending = bit(SIGUSR1).unwrap();
        assert_eq!(
            discardable(pending, bit(SIGUSR1).unwrap(), bit(SIGUSR1).unwrap()),
            0
        );
        assert_eq!(
            deliverable(pending, bit(SIGUSR1).unwrap(), bit(SIGUSR1).unwrap()),
            0
        );
    }

    #[test]
    fn deliverable_and_discardable_partition_the_unblocked_pending_set() {
        let pending = bit(SIGUSR1).unwrap() | bit(SIGTERM).unwrap() | bit(SIGUSR2).unwrap();
        let mask = bit(SIGTERM).unwrap();
        let ignored = bit(SIGUSR2).unwrap();
        let taken = deliverable(pending, mask, ignored);
        let dropped = discardable(pending, mask, ignored);
        assert_eq!(taken, bit(SIGUSR1).unwrap());
        assert_eq!(dropped, bit(SIGUSR2).unwrap());
        assert_eq!(taken & dropped, 0);
        // The blocked SIGTERM is neither taken nor dropped: it stays pending.
        assert_eq!(pending & !(taken | dropped), bit(SIGTERM).unwrap());
    }

    #[test]
    fn pid_one_ignores_default_and_unkillable_signals_but_delivers_handled_ones() {
        let handler = 0x0040_1000;
        let usr1_mask = bit(SIGUSR1).unwrap();

        // SIGKILL and SIGSTOP are always ignored for PID 1, even if a mask bit is set.
        assert!(init_ignores_send(9, 0, 0));
        assert!(init_ignores_send(9, handler, u64::MAX));
        assert!(init_ignores_send(19, 0, 0));

        // Unblocked SIG_DFL and SIG_IGN are ignored for PID 1.
        assert!(init_ignores_send(10, 0, 0));
        assert!(init_ignores_send(10, 1, 0));
        assert!(init_ignores_send(15, 0, 0));

        // Installed handlers are delivered to PID 1.
        assert!(!init_ignores_send(10, handler, 0));
        assert!(!init_ignores_send(15, handler, usr1_mask));

        // Blocked SIG_DFL/SIG_IGN stays pending for signalfd or later handler install.
        assert!(!init_ignores_send(10, 0, usr1_mask));
        assert!(!init_ignores_send(10, 1, usr1_mask));

        // Out-of-range signals return false.
        assert!(!init_ignores_send(0, 0, 0));
        assert!(!init_ignores_send(65, 0, 0));
    }

    #[test]
    fn default_terminates_protects_pid_one_and_sigchld() {
        // PID 1 never terminates on default-action queued signals.
        assert!(!default_terminates(true, 10, 0));
        assert!(!default_terminates(true, 15, 0));
        assert!(!default_terminates(true, 9, 0));
        assert!(!default_terminates(true, 17, 0));

        // Non-init terminates on SIG_DFL except SIGCHLD.
        assert!(default_terminates(false, 10, 0));
        assert!(default_terminates(false, 15, 0));
        assert!(default_terminates(false, 9, 0));
        assert!(!default_terminates(false, 17, 0));
        assert!(!default_terminates(false, 10, 1));
        assert!(!default_terminates(false, 10, 0x0040_1000));
    }

    #[test]
    fn send_ignored_drops_unblocked_ignored_signals_and_keeps_blocked_ones() {
        let handler = 0x0040_1000;
        let usr1_mask = bit(SIGUSR1).unwrap();

        // Non-init: unblocked SIG_IGN and default SIGCHLD are dropped at send time.
        assert!(send_ignored(false, 10, 1, 0));
        assert!(send_ignored(false, 17, 0, 0));
        // Non-init: blocked SIG_IGN stays pending; SIG_DFL non-SIGCHLD and handlers are kept.
        assert!(!send_ignored(false, 10, 1, usr1_mask));
        assert!(!send_ignored(false, 10, 0, 0));
        assert!(!send_ignored(false, 10, handler, 0));
        // SIGKILL, SIGSTOP, and out-of-range numbers are never ignored for non-init.
        assert!(!send_ignored(false, 9, 1, 0));
        assert!(!send_ignored(false, 19, 1, 0));
        assert!(!send_ignored(false, 0, 1, 0));
        assert!(!send_ignored(false, 65, 1, 0));
        // PID 1 delegates to init_ignores_send.
        assert!(send_ignored(true, 10, 0, 0));
        assert!(!send_ignored(true, 10, handler, 0));
    }

    #[test]
    fn next_matching_signal_picks_lowest_watched_and_strips_unblockable() {
        let usr1 = bit(SIGUSR1).unwrap();
        let usr2 = bit(SIGUSR2).unwrap();
        let kill = bit(9).unwrap();
        assert_eq!(next_matching_signal(0, usr1 | usr2), None);
        assert_eq!(next_matching_signal(usr2, usr1), None);
        assert_eq!(next_matching_signal(usr1 | usr2, usr1 | usr2), Some(10));
        assert_eq!(next_matching_signal(usr2, usr1 | usr2), Some(12));
        // SIGKILL and SIGSTOP cannot be waited on with rt_sigtimedwait.
        assert_eq!(next_matching_signal(kill, u64::MAX), None);
    }

    #[test]
    fn validate_sigtimedwait_timeout_checks_bounds_and_converts_to_nanos() {
        assert_eq!(validate_sigtimedwait_timeout(0, 0), Ok(0));
        assert_eq!(
            validate_sigtimedwait_timeout(2, 500_000_000),
            Ok(2_500_000_000)
        );
        assert_eq!(validate_sigtimedwait_timeout(-1, 0), Err(-errno::EINVAL));
        assert_eq!(validate_sigtimedwait_timeout(0, -1), Err(-errno::EINVAL));
        assert_eq!(
            validate_sigtimedwait_timeout(0, 1_000_000_000),
            Err(-errno::EINVAL)
        );
    }
}
