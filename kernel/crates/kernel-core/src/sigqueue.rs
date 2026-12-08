//! Bounded, allocation-free POSIX signal queue for standard coalescing and
//! FIFO real-time (`SIGRTMIN..=SIGRTMAX`) signal delivery.

use crate::{
    abi::{SigInfo, errno, signal},
    jobctl,
};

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

    /// Cancel all pending bits and queued `siginfo_t` records matching `mask`.
    pub fn cancel_mask(&mut self, pending_mask: &mut u64, mask: u64) {
        *pending_mask &= !mask;
        let mut write = 0;
        let mut read = 0;
        while read < self.len {
            let keep = u32::try_from(self.entries[read].si_signo)
                .ok()
                .filter(|&s| (1..=64).contains(&s))
                .is_none_or(|s| (mask & (1u64 << (s - 1))) == 0);
            if keep {
                self.entries[write] = self.entries[read];
                write += 1;
            }
            read += 1;
        }
        self.len = write;
    }

    fn remaining_after_cancel(&self, cancel_mask: u64) -> usize {
        if cancel_mask == 0 {
            return self.len;
        }
        let mut count = 0;
        let mut i = 0;
        while i < self.len {
            let cancelled = u32::try_from(self.entries[i].si_signo)
                .ok()
                .filter(|&s| (1..=64).contains(&s))
                .is_some_and(|s| (cancel_mask & (1u64 << (s - 1))) != 0);
            if !cancelled {
                count += 1;
            }
            i += 1;
        }
        count
    }

    /// Enqueue a signal into `pending_mask` and this queue.
    ///
    /// Standard signals (`1..SIGRTMIN`) coalesce if already pending. Real-time
    /// signals (`SIGRTMIN..=SIGRTMAX`) queue in FIFO order without merging.
    /// Returns `-EAGAIN` before mutating `pending_mask` if the queue is at
    /// [`SIGNAL_QUEUE_CAPACITY`].
    ///
    /// # Errors
    /// Returns `-EINVAL` if `sig` is outside `1..=64` or `-EAGAIN` if the
    /// queue is full.
    pub fn enqueue(&mut self, pending_mask: &mut u64, info: SigInfo) -> Result<(), i64> {
        let Ok(sig) = u32::try_from(info.si_signo) else {
            return Err(-errno::EINVAL);
        };
        if !(1..=64).contains(&sig) {
            return Err(-errno::EINVAL);
        }
        let bit = 1u64 << (sig - 1);
        let cancel_bits = stop_continue_cancel_mask(sig);

        if sig < signal::SIGRTMIN && (*pending_mask & bit) != 0 {
            if cancel_bits != 0 {
                self.cancel_mask(pending_mask, cancel_bits);
            }
            return Ok(());
        }
        if self.remaining_after_cancel(cancel_bits) >= SIGNAL_QUEUE_CAPACITY {
            return Err(-errno::EAGAIN);
        }

        if cancel_bits != 0 {
            self.cancel_mask(pending_mask, cancel_bits);
        }
        self.entries[self.len] = info;
        self.len += 1;
        *pending_mask |= bit;
        Ok(())
    }

    /// Enqueue a kernel- or `kill(2)`-generated signal without failing when full.
    ///
    /// Still records `info` whenever capacity allows and always applies POSIX
    /// stop/continue mutual cancellation and sets the pending bit.
    pub fn enqueue_best_effort(&mut self, pending_mask: &mut u64, info: SigInfo) {
        let Ok(sig) = u32::try_from(info.si_signo) else {
            return;
        };
        if !(1..=64).contains(&sig) {
            return;
        }
        let bit = 1u64 << (sig - 1);
        let cancel_bits = stop_continue_cancel_mask(sig);
        if cancel_bits != 0 {
            self.cancel_mask(pending_mask, cancel_bits);
        }
        if sig < signal::SIGRTMIN && (*pending_mask & bit) != 0 {
            return;
        }
        *pending_mask |= bit;
        if self.len < SIGNAL_QUEUE_CAPACITY {
            self.entries[self.len] = info;
            self.len += 1;
        }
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

const fn stop_continue_cancel_mask(sig: u32) -> u64 {
    if sig == signal::SIGCONT {
        jobctl::STOP_SIGNAL_MASK
    } else if jobctl::is_stop_signal(sig) {
        1u64 << (signal::SIGCONT - 1)
    } else {
        0
    }
}

/// Process-wide pending signal bitmask and queue shared across a thread group.
#[derive(Debug, Clone)]
pub struct SharedSignalQueue {
    pending_mask: u64,
    queue: SignalQueue,
    sigchld_fallback: Option<SigInfo>,
}

impl Default for SharedSignalQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedSignalQueue {
    /// Create an empty process-level signal queue.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending_mask: 0,
            queue: SignalQueue::new(),
            sigchld_fallback: None,
        }
    }

    /// Return the current pending signal bitmask.
    #[must_use]
    pub const fn pending_mask(&self) -> u64 {
        self.pending_mask
    }

    /// Enqueue a process-directed signal with `SigInfo`.
    ///
    /// # Errors
    /// Returns `-EINVAL` or `-EAGAIN` from [`SignalQueue::enqueue`].
    pub fn enqueue(&mut self, info: SigInfo) -> Result<(), i64> {
        self.queue.enqueue(&mut self.pending_mask, info)
    }

    /// Enqueue a best-effort process-directed signal (e.g., `SIGCHLD`).
    pub fn enqueue_best_effort(&mut self, info: SigInfo) {
        let sigchld_bit = 1u64 << (signal::SIGCHLD - 1);
        if info.si_signo == signal::SIGCHLD.cast_signed()
            && (self.pending_mask & sigchld_bit) == 0
            && self.queue.len() >= SIGNAL_QUEUE_CAPACITY
        {
            self.pending_mask |= sigchld_bit;
            self.sigchld_fallback = Some(info);
            return;
        }
        self.queue.enqueue_best_effort(&mut self.pending_mask, info);
    }

    /// Dequeue the highest-priority pending signal matching `deliverable_mask`.
    pub fn dequeue(&mut self, deliverable_mask: u64) -> Option<SigInfo> {
        let ready = self.pending_mask & deliverable_mask;
        if ready == 0 {
            return None;
        }
        let sig = ready.trailing_zeros() + 1;
        if sig == signal::SIGCHLD
            && let Some(fallback) = self.sigchld_fallback.take()
        {
            self.pending_mask &= !(1u64 << (signal::SIGCHLD - 1));
            return Some(fallback);
        }
        self.queue.dequeue(&mut self.pending_mask, deliverable_mask)
    }

    /// Cancel all pending bits and queued records matching `mask`.
    pub fn cancel_mask(&mut self, mask: u64) {
        if (mask & (1u64 << (signal::SIGCHLD - 1))) != 0 {
            self.sigchld_fallback = None;
        }
        self.queue.cancel_mask(&mut self.pending_mask, mask);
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

    #[test]
    fn cancel_mask_clears_queued_records_and_prevents_exhaustion() {
        let mut q = SignalQueue::new();
        let mut pending = 0u64;
        let tstp = signal::SIGTSTP.cast_signed();
        let cont = signal::SIGCONT.cast_signed();

        for i in 0..(SIGNAL_QUEUE_CAPACITY * 2) {
            q.enqueue(
                &mut pending,
                SigInfo::new(tstp, signal::SI_QUEUE, 1, 0, i as u64),
            )
            .unwrap();
            q.enqueue(
                &mut pending,
                SigInfo::new(cont, signal::SI_QUEUE, 1, 0, i as u64),
            )
            .unwrap();
            assert_eq!(q.len(), 1);
            let got = q.dequeue(&mut pending, u64::MAX).unwrap();
            assert_eq!(got.si_signo, cont);
            assert!(q.is_empty());
        }

        // Stop signal cancels pending SIGCONT as well.
        q.enqueue(&mut pending, SigInfo::new(cont, signal::SI_QUEUE, 1, 0, 5))
            .unwrap();
        q.enqueue(&mut pending, SigInfo::new(tstp, signal::SI_QUEUE, 1, 0, 9))
            .unwrap();
        assert_eq!(q.len(), 1);
        let got = q.dequeue(&mut pending, u64::MAX).unwrap();
        assert_eq!(got.si_signo, tstp);
        assert_eq!(got.si_value, 9);
        assert_eq!(pending, 0);
    }

    #[test]
    fn standard_signal_returns_eagain_without_mutating_pending_when_full() {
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
        let before = pending;
        assert_eq!(
            q.enqueue(&mut pending, SigInfo::new(10, signal::SI_QUEUE, 1, 0, 42)),
            Err(-errno::EAGAIN)
        );
        assert_eq!(pending, before);

        // Best-effort enqueue still sets the pending bit even when full.
        q.enqueue_best_effort(&mut pending, SigInfo::new(10, signal::SI_USER, 2, 0, 0));
        assert_ne!(pending & (1u64 << (10 - 1)), 0);
    }

    #[test]
    fn shared_signal_queue_enqueues_cancels_and_dequeues() {
        let mut shared = SharedSignalQueue::new();
        shared.enqueue_best_effort(SigInfo::child(signal::CLD_EXITED, 55, 1000, 7));
        assert_ne!(shared.pending_mask() & (1u64 << (signal::SIGCHLD - 1)), 0);
        let got = shared.dequeue(u64::MAX).unwrap();
        assert_eq!(got.si_signo, signal::SIGCHLD.cast_signed());
        assert_eq!(got.si_code, signal::CLD_EXITED);
        assert_eq!(got.si_pid, 55);
        assert_eq!(got.si_uid, 1000);
        assert_eq!(got.si_value, 7);
        assert_eq!(shared.pending_mask(), 0);
    }

    #[test]
    fn shared_signal_queue_preserves_sigchld_when_rt_queue_is_full() {
        let mut shared = SharedSignalQueue::new();
        let rt = signal::SIGRTMIN.cast_signed();
        for i in 0..SIGNAL_QUEUE_CAPACITY {
            shared
                .enqueue(SigInfo::new(rt, signal::SI_QUEUE, 1, 0, i as u64))
                .unwrap();
        }
        shared.enqueue_best_effort(SigInfo::child(signal::CLD_EXITED, 88, 1000, 7));
        let chld_mask = 1u64 << (signal::SIGCHLD - 1);
        assert_ne!(shared.pending_mask() & chld_mask, 0);

        let got = shared.dequeue(chld_mask).unwrap();
        assert_eq!(got.si_signo, signal::SIGCHLD.cast_signed());
        assert_eq!(got.si_code, signal::CLD_EXITED);
        assert_eq!(got.si_pid, 88);
        assert_eq!(got.si_uid, 1000);
        assert_eq!(got.si_value, 7);
        assert_eq!(shared.pending_mask() & chld_mask, 0);
        assert_ne!(shared.pending_mask(), 0);
    }
}
