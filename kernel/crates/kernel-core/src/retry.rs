//! Decisions shared by early boot and interruptible entropy retries.

/// Decide whether an absent network stack can be retried before its deadline.
#[must_use]
pub const fn net_retry(stack_present: bool, now: u64, deadline: u64) -> NetRetry {
    if stack_present {
        NetRetry::UseStack
    } else if now >= deadline {
        NetRetry::Timeout
    } else {
        NetRetry::Initialize
    }
}

/// Early network initialization action.
#[derive(Debug, PartialEq, Eq)]
pub enum NetRetry {
    UseStack,
    Timeout,
    Initialize,
}

/// Linux getrandom flags.
pub const GRND_NONBLOCK: u64 = 1;
/// Request random bytes from the random source.
pub const GRND_RANDOM: u64 = 2;
/// Permit an uninitialized source (HATOS still uses hardware entropy).
pub const GRND_INSECURE: u64 = 4;

/// Whether a pending signal interrupts a wait.
#[must_use]
pub const fn signal_interrupts(
    pending: bool,
    masked: bool,
    handler: u64,
    default_ignored: bool,
) -> bool {
    pending && !masked && handler != 1 && (handler != 0 || !default_ignored)
}

/// Wait until the deadline, preserving it across early, non-interrupting wakes.
/// Returns true if a signal interrupts the wait.
pub fn wait_until(
    deadline_ns: u64,
    mut now: impl FnMut() -> u64,
    mut interrupted: impl FnMut() -> bool,
    mut sleep: impl FnMut(u64),
) -> bool {
    loop {
        if interrupted() {
            return true;
        }
        let current = now();
        if current >= deadline_ns {
            return false;
        }
        sleep(deadline_ns - current);
    }
}

/// Retry a fill without publishing partial data. The caller publishes only on success.
///
/// # Errors
/// Returns the fill error for nonblocking exhaustion or interruption while waiting.
pub fn fill_with_retry<E>(
    buffer: &mut [u8],
    flags: u64,
    mut fill: impl FnMut(&mut [u8]) -> Result<(), E>,
    mut wait: impl FnMut() -> bool,
) -> Result<(), RandomFillError<E>> {
    loop {
        if let Err(error) = fill(buffer) {
            if flags & GRND_NONBLOCK != 0 {
                return Err(RandomFillError::Again(error));
            }
            if wait() {
                return Err(RandomFillError::Interrupted);
            }
        } else {
            return Ok(());
        }
    }
}

/// A failed entropy request.
#[derive(Debug, PartialEq, Eq)]
pub enum RandomFillError<E> {
    Again(E),
    Interrupted,
}

/// Linux getrandom flag validation.
#[must_use]
pub const fn valid_random_flags(flags: u64) -> bool {
    flags & !(GRND_NONBLOCK | GRND_RANDOM | GRND_INSECURE) == 0
        && flags & (GRND_RANDOM | GRND_INSECURE) != (GRND_RANDOM | GRND_INSECURE)
}

/// Decision after a failed entropy fill.
#[must_use]
pub const fn random_retry(flags: u64, signal: bool) -> RandomRetry {
    if flags & GRND_NONBLOCK != 0 {
        RandomRetry::Again
    } else if signal {
        RandomRetry::Interrupted
    } else {
        RandomRetry::Wait
    }
}

/// Entropy retry action.
#[derive(Debug, PartialEq, Eq)]
pub enum RandomRetry {
    Again,
    Interrupted,
    Wait,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn network_decisions() {
        assert_eq!(net_retry(false, 0, 2), NetRetry::Initialize);
        assert_eq!(net_retry(false, 1, 2), NetRetry::Initialize);
        assert_eq!(net_retry(true, 1, 2), NetRetry::UseStack);
        assert_eq!(net_retry(true, 2, 2), NetRetry::UseStack);
        assert_eq!(net_retry(false, 2, 2), NetRetry::Timeout);
    }
    #[test]
    fn entropy_decisions() {
        assert!(valid_random_flags(GRND_INSECURE));
        assert!(!valid_random_flags(GRND_RANDOM | GRND_INSECURE));
        assert!(!valid_random_flags(8));
        assert_eq!(random_retry(GRND_NONBLOCK, true), RandomRetry::Again);
        assert_eq!(random_retry(0, true), RandomRetry::Interrupted);
        assert_eq!(random_retry(GRND_INSECURE, false), RandomRetry::Wait);
    }
    #[test]
    fn interrupt_dispositions() {
        assert!(signal_interrupts(true, false, 2, false));
        assert!(!signal_interrupts(true, true, 2, false));
        assert!(!signal_interrupts(true, false, 1, false));
        assert!(!signal_interrupts(true, false, 0, true));
        assert!(signal_interrupts(true, false, 0, false));
    }
    #[test]
    fn ignored_signal_keeps_retry_paced_and_caught_signal_interrupts_wait() {
        use core::cell::Cell;

        for handler in [0, 1] {
            let clock = Cell::new(0);
            let attempts = Cell::new(0);
            let mut tmp = [0];
            let result = fill_with_retry(
                &mut tmp,
                0,
                |_| {
                    attempts.set(attempts.get() + 1);
                    if attempts.get() == 1 {
                        Err(())
                    } else {
                        assert_eq!(clock.get(), 2);
                        Ok(())
                    }
                },
                || {
                    let deadline = clock.get() + 2;
                    while clock.get() < deadline {
                        clock.set(clock.get() + 1);
                        if signal_interrupts(true, false, handler, true) {
                            return true;
                        }
                    }
                    false
                },
            );
            assert_eq!(result, Ok(()));
            assert_eq!(attempts.get(), 2);
        }

        let mut output = [9];
        let mut tmp = [0];
        let mut attempts = 0;
        let result = fill_with_retry(
            &mut tmp,
            0,
            |buf| {
                attempts += 1;
                buf[0] = 3;
                Err(())
            },
            || signal_interrupts(true, false, 2, false),
        );
        if result.is_ok() {
            output.copy_from_slice(&tmp);
        }
        assert_eq!(result, Err(RandomFillError::Interrupted));
        assert_eq!(attempts, 1);
        assert_eq!(output, [9]);
    }
    #[test]
    fn direct_wakes_preserve_deadline_and_allow_interruption() {
        use core::cell::Cell;

        let clock = Cell::new(0);
        let attempts = Cell::new(0);
        let sleeps = Cell::new(0);
        let mut buffer = [0];
        let result = fill_with_retry(
            &mut buffer,
            0,
            |_| {
                attempts.set(attempts.get() + 1);
                if attempts.get() == 1 {
                    Err(())
                } else {
                    assert_eq!(clock.get(), 4);
                    Ok(())
                }
            },
            || {
                wait_until(
                    4,
                    || clock.get(),
                    || false,
                    |remaining| {
                        assert_eq!(remaining, 4 - clock.get());
                        sleeps.set(sleeps.get() + 1);
                        clock.set(clock.get() + 1);
                    },
                )
            },
        );
        assert_eq!(result, Ok(()));
        assert_eq!(attempts.get(), 2);
        assert_eq!(sleeps.get(), 4);

        clock.set(0);
        assert!(wait_until(
            4,
            || clock.get(),
            || clock.get() == 1,
            |_| {
                clock.set(clock.get() + 1);
            }
        ));
        assert_eq!(clock.get(), 1);
        assert!(!wait_until(
            1,
            || clock.get(),
            || false,
            |_| {
                panic!("expired deadline must not sleep");
            }
        ));
    }
    #[test]
    fn retry_publishes_only_success() {
        let mut output = [9; 2];
        let mut tmp = [0; 2];
        let mut attempts = 0;
        let result = fill_with_retry(
            &mut tmp,
            0,
            |buf| {
                attempts += 1;
                buf[0] = 1;
                if attempts == 1 {
                    Err(())
                } else {
                    buf[1] = 2;
                    Ok(())
                }
            },
            || false,
        );
        if result.is_ok() {
            output.copy_from_slice(&tmp);
        }
        assert_eq!(output, [1, 2]);
        for flags in [GRND_NONBLOCK, 0] {
            output = [9; 2];
            let result = fill_with_retry(
                &mut tmp,
                flags,
                |buf| {
                    buf[0] = 3;
                    Err(())
                },
                || true,
            );
            if result.is_ok() {
                output.copy_from_slice(&tmp);
            }
            assert_eq!(output, [9; 2]);
            assert!(result.is_err());
        }
    }
}
