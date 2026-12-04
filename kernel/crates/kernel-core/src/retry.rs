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

/// Linux getrandom flag validation.
#[must_use]
pub const fn valid_random_flags(flags: u64) -> bool {
    flags & !7 == 0 && flags & 6 != 6
}

/// Decision after a failed entropy fill.
#[must_use]
pub const fn random_retry(flags: u64, signal: bool) -> RandomRetry {
    if flags & 1 != 0 {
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
        assert!(valid_random_flags(4));
        assert!(!valid_random_flags(6));
        assert!(!valid_random_flags(8));
        assert_eq!(random_retry(1, true), RandomRetry::Again);
        assert_eq!(random_retry(0, true), RandomRetry::Interrupted);
        assert_eq!(random_retry(4, false), RandomRetry::Wait);
    }
}
