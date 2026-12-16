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
}
