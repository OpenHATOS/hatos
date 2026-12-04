//! Signal-frame bookkeeping and `rt_sigreturn` context validation.
//!
//! The kernel pushes a `UserSignalFrame` onto the EL0 stack when delivering a signal. That memory
//! is writable by EL0, so `rt_sigreturn` must never trust it blindly: the frame address must
//! match a frame the kernel created (consumed exactly once), and the restored `PSTATE`, `ELR` and
//! `SP` must describe a plain EL0 `AArch64` context inside the user address space.

extern crate alloc;

use alloc::vec::Vec;

/// Maximum nested outstanding signal frames per task.
pub const MAX_SIGNAL_FRAMES: usize = 64;

/// The only `SPSR_EL1` bits EL0 may carry back: `NZCV` (bits 31:28). Everything else (mode `M`,
/// `nRW`, DAIF, `SS`, `IL`, `PAN`, `UAO`, ...) must be zero, i.e. `EL0t` with interrupts unmasked.
const SPSR_USER_FLAGS: u64 = 0xF000_0000;

/// Why a restored context was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigFrameError {
    /// Frame address was not created by the kernel (or was already consumed).
    NotOutstanding,
    /// `SPSR` selects another exception level / mode, or sets reserved/privileged bits.
    BadPstate,
    /// `ELR` or `SP` is outside the user address space or misaligned.
    BadAddress,
}

/// Stack of user addresses of signal frames the kernel has pushed and not yet consumed.
#[derive(Debug, Clone, Default)]
pub struct SigFrameStack {
    frames: Vec<u64>,
}

impl SigFrameStack {
    /// Empty stack.
    #[must_use]
    pub const fn new() -> Self {
        Self { frames: Vec::new() }
    }

    /// Record a newly pushed frame, replacing any authorization at the same address.
    /// Returns false when a distinct frame would exceed the limit or allocation fails.
    pub fn push(&mut self, sp: u64) -> bool {
        if let Some(pos) = self.frames.iter().position(|&frame| frame == sp) {
            self.frames.remove(pos);
        } else if self.frames.len() >= MAX_SIGNAL_FRAMES || self.frames.try_reserve(1).is_err() {
            return false;
        }
        self.frames.push(sp);
        true
    }

    /// Consume the frame at `sp` (and any more-deeply nested frames abandoned by a `longjmp`).
    ///
    /// # Errors
    /// [`SigFrameError::NotOutstanding`] if `sp` is not an outstanding kernel-created frame.
    pub fn consume(&mut self, sp: u64) -> Result<(), SigFrameError> {
        let pos = self
            .frames
            .iter()
            .rposition(|&f| f == sp)
            .ok_or(SigFrameError::NotOutstanding)?;
        self.frames.truncate(pos);
        Ok(())
    }

    /// Invalidate all frames when replacing the task address space.
    pub fn clear(&mut self) {
        self.frames.clear();
    }

    /// Number of outstanding frames.
    #[must_use]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// True when no frames are outstanding.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
}

/// Validate a context about to be installed for `ERET` to EL0.
///
/// # Errors
/// [`SigFrameError::BadPstate`] unless `spsr` is `EL0t` with only `NZCV` set;
/// [`SigFrameError::BadAddress`] unless `elr` and `sp` are below `user_va_limit` (and `elr` is
/// 4-byte aligned).
pub const fn validate_user_context(
    spsr: u64,
    elr: u64,
    sp: u64,
    user_va_limit: u64,
) -> Result<(), SigFrameError> {
    if spsr & !SPSR_USER_FLAGS != 0 {
        return Err(SigFrameError::BadPstate);
    }
    if elr >= user_va_limit || sp >= user_va_limit || elr & 3 != 0 {
        return Err(SigFrameError::BadAddress);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const LIM: u64 = 0x0000_0080_0000_0000;

    #[test]
    fn el1_pstate_rejected() {
        for spsr in [0b0101, 1 << 7, 1 << 4, 1 << 21] {
            assert_eq!(
                validate_user_context(spsr, 0x1000, 0x2000, LIM),
                Err(SigFrameError::BadPstate)
            );
        }
    }

    #[test]
    fn kernel_addresses_rejected() {
        assert_eq!(
            validate_user_context(0, 0xffff_0000_0000_0000, 0x2000, LIM),
            Err(SigFrameError::BadAddress)
        );
        assert_eq!(
            validate_user_context(0, 0x1000, LIM, LIM),
            Err(SigFrameError::BadAddress)
        );
        assert_eq!(
            validate_user_context(0, 0x1001, 0x2000, LIM),
            Err(SigFrameError::BadAddress)
        );
    }

    #[test]
    fn plain_el0_accepted() {
        assert_eq!(
            validate_user_context(0x6000_0000, 0x1000, 0x2000, LIM),
            Ok(())
        );
    }

    #[test]
    fn frame_consumed_once() {
        let mut s = SigFrameStack::new();
        assert!(s.push(0x100));
        assert!(s.push(0x80));
        assert_eq!(s.consume(0x999), Err(SigFrameError::NotOutstanding));
        assert_eq!(s.consume(0x80), Ok(()));
        assert_eq!(s.consume(0x80), Err(SigFrameError::NotOutstanding));
        assert_eq!(s.consume(0x100), Ok(()));
        assert!(s.is_empty());
    }

    #[test]
    fn longjmp_abandons_inner_frames() {
        let mut s = SigFrameStack::new();
        s.push(0x100);
        s.push(0x80);
        assert_eq!(s.consume(0x100), Ok(()));
        assert!(s.is_empty());
    }

    #[test]
    fn clearing_invalidates_frames_from_old_address_space() {
        let mut s = SigFrameStack::new();
        assert!(s.push(0x100));
        s.clear();
        assert_eq!(s.consume(0x100), Err(SigFrameError::NotOutstanding));
    }

    #[test]
    fn reused_frame_address_is_authorized_once() {
        let mut s = SigFrameStack::new();
        assert!(s.push(0x100));
        assert!(s.push(0x100));
        assert_eq!(s.consume(0x100), Ok(()));
        assert_eq!(s.consume(0x100), Err(SigFrameError::NotOutstanding));
    }

    #[test]
    fn nested_returns_work_in_both_address_orders() {
        for (outer, inner) in [(0x100, 0x200), (0x200, 0x100)] {
            let mut s = SigFrameStack::new();
            assert!(s.push(outer));
            assert!(s.push(inner));
            assert_eq!(s.consume(inner), Ok(()));
            assert_eq!(s.consume(outer), Ok(()));
        }
    }

    #[test]
    fn abandoned_distinct_frames_preserve_outer_until_capacity() {
        let mut s = SigFrameStack::new();
        assert!(s.push(0x10000));
        for i in 0..(MAX_SIGNAL_FRAMES - 1) {
            assert!(s.push(0x800 + i as u64 * 16));
        }
        assert!(!s.push(0x100));
        assert_eq!(s.consume(0x10000), Ok(()));
        assert!(s.is_empty());
    }

    #[test]
    fn depth_bounded() {
        let mut s = SigFrameStack::new();
        for i in 0..MAX_SIGNAL_FRAMES as u64 {
            assert!(s.push(1000 - i));
        }
        assert!(!s.push(1));
        assert_eq!(s.len(), MAX_SIGNAL_FRAMES);
        assert!(s.push(1000));
        assert_eq!(s.len(), MAX_SIGNAL_FRAMES);
        assert_eq!(s.consume(1000), Ok(()));
        for i in (1..MAX_SIGNAL_FRAMES as u64).rev() {
            assert_eq!(s.consume(1000 - i), Ok(()));
        }
    }
}
