//! `AArch64` EL0 signal-frame provenance tracking and `SPSR_EL1`/`ELR_EL1`/`SP_EL0` validation.

/// Permitted `SPSR_EL1` bits on return to `EL0t`: NZCV flags (`[31:28]`) only.
/// Mode `M[4:0]` (`[4:0]`) is zero (`EL0t`), DAIF interrupts remain unmasked, and
/// all privileged or reserved PSTATE bits are forbidden.
pub const EL0T_SPSR_ALLOWED_MASK: u64 = 0xf000_0000;

/// Maximum nested signal handler frames tracked per task.
pub const MAX_SIGFRAME_DEPTH: usize = 16;

/// Validation error raised when restoring or recording an EL0 signal frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigreturnError {
    /// No outstanding kernel-created signal frame exists for the calling task.
    NoActiveFrame,
    /// `rt_sigreturn` was invoked with an `SP_EL0` that does not match the top frame.
    StackPointerMismatch,
    /// Saved `SPSR_EL1` selects a privileged mode, masked interrupts, or reserved bits.
    InvalidSpsr,
    /// Saved `ELR_EL1` lies outside user VA space or is not 4-byte A64 aligned.
    InvalidElr,
    /// Saved `SP_EL0` lies outside user VA space.
    InvalidSp,
    /// Signal frame nesting exceeded [`MAX_SIGFRAME_DEPTH`].
    FrameStackOverflow,
}

/// Validates user-supplied EL0 exception-return registers before installing them into a `TrapFrame`.
///
/// # Errors
/// Returns [`SigreturnError::InvalidSpsr`], [`SigreturnError::InvalidElr`], or
/// [`SigreturnError::InvalidSp`] if any field attempts to escape `EL0t` or user address space.
pub const fn validate_el0_return_state(
    elr_el1: u64,
    sp_el0: u64,
    spsr_el1: u64,
    user_va_limit: u64,
) -> Result<u64, SigreturnError> {
    if (spsr_el1 & !EL0T_SPSR_ALLOWED_MASK) != 0 {
        return Err(SigreturnError::InvalidSpsr);
    }
    if elr_el1 >= user_va_limit || (elr_el1 & 3) != 0 {
        return Err(SigreturnError::InvalidElr);
    }
    if sp_el0 >= user_va_limit {
        return Err(SigreturnError::InvalidSp);
    }
    Ok(spsr_el1 & EL0T_SPSR_ALLOWED_MASK)
}

/// LIFO stack of active kernel-created signal-frame user stack pointers for one task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SigframeStack {
    frames: [u64; MAX_SIGFRAME_DEPTH],
    depth: usize,
}

impl SigframeStack {
    /// Returns an empty signal-frame stack.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            frames: [0; MAX_SIGFRAME_DEPTH],
            depth: 0,
        }
    }

    /// Returns the number of currently active kernel-created signal frames.
    #[must_use]
    pub const fn depth(&self) -> usize {
        self.depth
    }

    /// Clears all tracked frames (for example across `execve`).
    pub const fn clear(&mut self) {
        self.frames = [0; MAX_SIGFRAME_DEPTH];
        self.depth = 0;
    }

    /// Records the user stack pointer of a newly delivered `UserSignalFrame`.
    ///
    /// # Errors
    /// Returns [`SigreturnError::FrameStackOverflow`] when nesting exceeds [`MAX_SIGFRAME_DEPTH`].
    pub fn push(&mut self, sp: u64) -> Result<(), SigreturnError> {
        if self.depth >= MAX_SIGFRAME_DEPTH {
            return Err(SigreturnError::FrameStackOverflow);
        }
        self.frames[self.depth] = sp;
        self.depth += 1;
        Ok(())
    }

    /// Consumes the top signal frame if and only if `sp` matches the recorded user frame pointer.
    ///
    /// # Errors
    /// Returns [`SigreturnError::NoActiveFrame`] if no signal frame is pending, or
    /// [`SigreturnError::StackPointerMismatch`] if `sp` does not match the top frame.
    pub fn pop_matching(&mut self, sp: u64) -> Result<(), SigreturnError> {
        if self.depth == 0 {
            return Err(SigreturnError::NoActiveFrame);
        }
        let top = self.frames[self.depth - 1];
        if top != sp {
            return Err(SigreturnError::StackPointerMismatch);
        }
        self.depth -= 1;
        self.frames[self.depth] = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_USER_VA_LIMIT: u64 = 0x0000_0080_0000_0000;

    #[test]
    fn validate_accepts_el0t_zero_and_nzcv_flags() {
        assert_eq!(
            validate_el0_return_state(0x40_0000, 0x7f_ffff_0000, 0, TEST_USER_VA_LIMIT),
            Ok(0)
        );
        assert_eq!(
            validate_el0_return_state(0x40_0004, 0x7f_ffff_0000, 0xf000_0000, TEST_USER_VA_LIMIT),
            Ok(0xf000_0000)
        );
    }

    #[test]
    fn validate_rejects_privileged_and_masked_spsr() {
        for bad_spsr in [0x5, 0x4, 0x9, 0xd, 0x10, 0x3c0, 0x1 << 20] {
            assert_eq!(
                validate_el0_return_state(0x40_0000, 0x7f_ffff_0000, bad_spsr, TEST_USER_VA_LIMIT),
                Err(SigreturnError::InvalidSpsr)
            );
        }
    }

    #[test]
    fn validate_rejects_kernel_or_unaligned_elr_and_kernel_sp() {
        assert_eq!(
            validate_el0_return_state(0xffff_ff80_0008_0000, 0x7f_ffff_0000, 0, TEST_USER_VA_LIMIT,),
            Err(SigreturnError::InvalidElr)
        );
        assert_eq!(
            validate_el0_return_state(TEST_USER_VA_LIMIT, 0x7f_ffff_0000, 0, TEST_USER_VA_LIMIT),
            Err(SigreturnError::InvalidElr)
        );
        assert_eq!(
            validate_el0_return_state(0x40_0002, 0x7f_ffff_0000, 0, TEST_USER_VA_LIMIT),
            Err(SigreturnError::InvalidElr)
        );
        assert_eq!(
            validate_el0_return_state(0x40_0000, TEST_USER_VA_LIMIT, 0, TEST_USER_VA_LIMIT),
            Err(SigreturnError::InvalidSp)
        );
    }

    #[test]
    fn sigframe_stack_enforces_lifo_provenance_single_use_clear_and_bounds() {
        let mut stack = SigframeStack::new();
        assert_eq!(
            stack.pop_matching(0x1000),
            Err(SigreturnError::NoActiveFrame)
        );

        stack.push(0x2000).unwrap();
        stack.push(0x1800).unwrap();
        assert_eq!(stack.depth(), 2);

        assert_eq!(
            stack.pop_matching(0x2000),
            Err(SigreturnError::StackPointerMismatch)
        );
        assert_eq!(stack.depth(), 2);

        assert_eq!(stack.pop_matching(0x1800), Ok(()));
        assert_eq!(
            stack.pop_matching(0x1800),
            Err(SigreturnError::StackPointerMismatch)
        );
        assert_eq!(stack.pop_matching(0x2000), Ok(()));
        assert_eq!(
            stack.pop_matching(0x2000),
            Err(SigreturnError::NoActiveFrame)
        );

        for i in 0..MAX_SIGFRAME_DEPTH {
            assert_eq!(stack.push(0x10_0000 + (i as u64) * 0x100), Ok(()));
        }
        assert_eq!(
            stack.push(0x99_0000),
            Err(SigreturnError::FrameStackOverflow)
        );

        stack.clear();
        assert_eq!(stack.depth(), 0);
        assert_eq!(
            stack.pop_matching(0x10_0000),
            Err(SigreturnError::NoActiveFrame)
        );
    }
}
