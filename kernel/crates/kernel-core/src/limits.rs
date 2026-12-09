//! Bounded resource accounting for untrusted input.

use crate::abi::errno;

/// Maximum queued `SCM_RIGHTS` file descriptors per stream direction.
pub const SCM_RIGHTS_MAX_FDS: usize = 256;

/// Check whether an append fits within a resource limit without overflow.
#[must_use]
pub const fn fits(current: usize, added: usize, limit: usize) -> bool {
    current <= limit && added <= limit - current
}

/// Validate `SCM_RIGHTS` ancillary queue capacity for an incoming send.
///
/// # Errors
/// Returns `-ENOBUFS` if a single message exceeds `max_fds` (cannot succeed by waiting),
/// or `-EAGAIN` if the queue is transiently saturated so blocking callers can wait and
/// nonblocking callers receive `EAGAIN`.
pub const fn check_scm_rights_queue(
    queued: usize,
    incoming: usize,
    max_fds: usize,
) -> Result<(), i64> {
    if incoming > max_fds {
        return Err(-errno::ENOBUFS);
    }
    if !fits(queued, incoming, max_fds) {
        return Err(-errno::EAGAIN);
    }
    Ok(())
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

    #[test]
    fn scm_rights_queue_distinguishes_oversized_and_saturated() {
        assert_eq!(check_scm_rights_queue(200, 56, SCM_RIGHTS_MAX_FDS), Ok(()));
        assert_eq!(
            check_scm_rights_queue(201, 56, SCM_RIGHTS_MAX_FDS),
            Err(-errno::EAGAIN)
        );
        assert_eq!(
            check_scm_rights_queue(0, SCM_RIGHTS_MAX_FDS + 1, SCM_RIGHTS_MAX_FDS),
            Err(-errno::ENOBUFS)
        );
        assert_eq!(
            check_scm_rights_queue(usize::MAX, 1, SCM_RIGHTS_MAX_FDS),
            Err(-errno::EAGAIN)
        );
    }
}
