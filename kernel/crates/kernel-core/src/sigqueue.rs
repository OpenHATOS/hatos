//! Bounded, allocation-free POSIX signal queue for standard coalescing and
//! FIFO real-time (`SIGRTMIN..=SIGRTMAX`) signal delivery.

use crate::abi::{SigInfo, errno, signal};

/// Maximum number of queued `siginfo_t` entries per thread/task.
pub const SIGNAL_QUEUE_CAPACITY: usize = 64;

/// Fixed-capacity signal queue supporting standard coalescing (`1..SIGRTMIN`)
/// and ordered real-time queueing (`SIGRTMIN..=SIGRTMAX`).
#[derive(Debug, Clone)]
pub struct SignalQueue {
    entries: [SigInfo; SIGNAL_QUEUE_CAPACITY],
    len: usize,
}

impl Default for SignalQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl SignalQueue {
    /// Create an empty signal queue.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: [SigInfo {
                si_signo: 0,
                si_errno: 0,
                si_code: 0,
                pad0: 0,
                si_pid: 0,
                si_uid: 0,
                si_value: 0,
                pad: [0; 96],
            }; SIGNAL_QUEUE_CAPACITY],
            len: 0,
        }
    }

    /// Number of queued `siginfo_t` records.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether the queue has no entries.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Clear all queued entries.
    pub const fn clear(&mut self) {
        self.len = 0;
    }

    /// Enqueue a signal into `pending_mask` and this queue.
    ///
    /// Standard signals (`1..SIGRTMIN`) coalesce if already pending. Real-time
    /// signals (`SIGRTMIN..=SIGRTMAX`) queue in FIFO order without merging and
    /// return `-EAGAIN` when the queue reaches [`SIGNAL_QUEUE_CAPACITY`].
    ///
    /// # Errors
    /// Returns `-EINVAL` if `sig` is outside `1..=64` or `-EAGAIN` if the
    /// real-time queue is full.
    pub fn enqueue(&mut self, pending_mask: &mut u64, info: SigInfo) -> Result<(), i64> {
        let Ok(sig) = u32::try_from(info.si_signo) else {
            return Err(-errno::EINVAL);
        };
        if !(1..=64).contains(&sig) {
            return Err(-errno::EINVAL);
        }
        let bit = 1u64 << (sig - 1);
        if sig < signal::SIGRTMIN {
            if (*pending_mask & bit) != 0 {
                return Ok(());
            }
            *pending_mask |= bit;
            if self.len < SIGNAL_QUEUE_CAPACITY {
                self.entries[self.len] = info;
                self.len += 1;
            }
            return Ok(());
        }

        if self.len >= SIGNAL_QUEUE_CAPACITY {
            return Err(-errno::EAGAIN);
        }
        self.entries[self.len] = info;
        self.len += 1;
        *pending_mask |= bit;
        Ok(())
    }

    /// Dequeue the highest-priority (lowest signal number, FIFO within a signal)
    /// pending signal matching `deliverable_mask`, updating `pending_mask`.
    pub fn dequeue(&mut self, pending_mask: &mut u64, deliverable_mask: u64) -> Option<SigInfo> {
        let ready = *pending_mask & deliverable_mask;
        if ready == 0 {
            return None;
        }
        let sig = ready.trailing_zeros() + 1;
        let bit = 1u64 << (sig - 1);
        let sig_i32 = sig.cast_signed();

        let mut found_idx = None;
        let mut i = 0;
        while i < self.len {
            if self.entries[i].si_signo == sig_i32 {
                found_idx = Some(i);
                break;
            }
            i += 1;
        }

        let info = if let Some(idx) = found_idx {
            let item = self.entries[idx];
            self.remove_at(idx);
            item
        } else {
            *pending_mask &= !bit;
            return Some(SigInfo::new(sig_i32, signal::SI_USER, 0, 0, 0));
        };

        let still_queued = self.entries[..self.len]
            .iter()
            .any(|e| e.si_signo == sig_i32);
        if !still_queued {
            *pending_mask &= !bit;
        }
        Some(info)
    }

    fn remove_at(&mut self, idx: usize) {
        let mut i = idx;
        while i + 1 < self.len {
            self.entries[i] = self.entries[i + 1];
            i += 1;
        }
        self.len -= 1;
    }
}

/// Validate `rt_sigqueueinfo` / `rt_tgsigqueueinfo` `si_code` rules matching Linux.
///
/// Cross-process callers may not spoof kernel-generated (`si_code >= 0`) or
/// `SI_TKILL` signals (`-EPERM`).
///
/// # Errors
/// Returns `-EPERM` when an unallowed `si_code` is passed across processes.
pub const fn validate_sigqueueinfo(si_code: i32, same_tgid: bool) -> Result<(), i64> {
    if !same_tgid && (si_code >= 0 || si_code == signal::SI_TKILL) {
        return Err(-errno::EPERM);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_signals_coalesce_and_preserve_first_siginfo() {
        let mut q = SignalQueue::new();
        let mut pending = 0u64;
        q.enqueue(&mut pending, SigInfo::new(10, signal::SI_QUEUE, 42, 0, 1))
            .unwrap();
        q.enqueue(&mut pending, SigInfo::new(10, signal::SI_QUEUE, 42, 0, 2))
            .unwrap();
        assert_eq!(q.len(), 1);
        let first = q.dequeue(&mut pending, u64::MAX).unwrap();
        assert_eq!(first.si_signo, 10);
        assert_eq!(first.si_value, 1);
        assert_eq!(pending, 0);
        assert!(q.is_empty());
    }

    #[test]
    fn realtime_signals_queue_in_fifo_order_and_keep_pending_bit_until_drained() {
        let mut q = SignalQueue::new();
        let mut pending = 0u64;
        let rt1 = signal::SIGRTMIN.cast_signed();
        let rt2 = (signal::SIGRTMIN + 2).cast_signed();

        q.enqueue(
            &mut pending,
            SigInfo::new(rt2, signal::SI_QUEUE, 7, 1000, 99),
        )
        .unwrap();
        q.enqueue(
            &mut pending,
            SigInfo::new(rt1, signal::SI_QUEUE, 7, 1000, 11),
        )
        .unwrap();
        q.enqueue(
            &mut pending,
            SigInfo::new(rt1, signal::SI_QUEUE, 7, 1000, 22),
        )
        .unwrap();
        assert_eq!(q.len(), 3);

        // Lowest signal number (`rt1`) is delivered first, in FIFO order.
        let d1 = q.dequeue(&mut pending, u64::MAX).unwrap();
        assert_eq!(d1.si_signo, rt1);
        assert_eq!(d1.si_value, 11);
        assert_ne!(pending & (1u64 << (signal::SIGRTMIN - 1)), 0);

        let d2 = q.dequeue(&mut pending, u64::MAX).unwrap();
        assert_eq!(d2.si_signo, rt1);
        assert_eq!(d2.si_value, 22);
        assert_eq!(pending & (1u64 << (signal::SIGRTMIN - 1)), 0);

        let d3 = q.dequeue(&mut pending, u64::MAX).unwrap();
        assert_eq!(d3.si_signo, rt2);
        assert_eq!(d3.si_value, 99);
        assert_eq!(pending, 0);
        assert!(q.is_empty());
    }

    #[test]
    fn realtime_queue_returns_eagain_when_full() {
        let mut q = SignalQueue::new();
        let mut pending = 0u64;
        let rt = signal::SIGRTMIN.cast_signed();
        for i in 0..SIGNAL_QUEUE_CAPACITY {
            q.enqueue(
                &mut pending,
                SigInfo::new(rt, signal::SI_QUEUE, 1, 0, i as u64),
            )
            .unwrap();
        }
        assert_eq!(
            q.enqueue(&mut pending, SigInfo::new(rt, signal::SI_QUEUE, 1, 0, 999)),
            Err(-errno::EAGAIN)
        );
    }

    #[test]
    fn dequeue_respects_mask_and_synthesizes_untracked_bits() {
        let mut q = SignalQueue::new();
        let mut pending = 1u64 << (17 - 1); // SIGCHLD set directly in bitmask
        let rt = (signal::SIGRTMIN + 1).cast_signed();
        q.enqueue(&mut pending, SigInfo::new(rt, signal::SI_QUEUE, 5, 0, 77))
            .unwrap();

        let only_rt = 1u64 << signal::SIGRTMIN;
        let got_rt = q.dequeue(&mut pending, only_rt).unwrap();
        assert_eq!(got_rt.si_signo, rt);
        assert_eq!(got_rt.si_value, 77);
        assert_eq!(pending, 1u64 << (17 - 1));

        let got_chld = q.dequeue(&mut pending, u64::MAX).unwrap();
        assert_eq!(got_chld.si_signo, 17);
        assert_eq!(pending, 0);
    }

    #[test]
    fn sigqueueinfo_validation_rejects_spoofed_cross_process_codes() {
        assert_eq!(validate_sigqueueinfo(signal::SI_QUEUE, false), Ok(()));
        assert_eq!(validate_sigqueueinfo(signal::SI_USER, true), Ok(()));
        assert_eq!(
            validate_sigqueueinfo(signal::SI_USER, false),
            Err(-errno::EPERM)
        );
        assert_eq!(
            validate_sigqueueinfo(signal::SI_TKILL, false),
            Err(-errno::EPERM)
        );
    }
}
