//! Signal-frame validation and `rt_sigreturn` ABI helpers.
//!
//! The kernel pushes a signal frame onto the user stack when delivering a signal. Because user
//! memory is writable by EL0 / ring 3, `rt_sigreturn` validates every frame pointer and restored
//! register context as untrusted input rather than tracking a bounded table of outstanding frames
//! (matching Linux `arch/arm64/kernel/signal.c` and `arch/x86/kernel/signal.c`, #46).

/// The only `SPSR_EL1` bits EL0 may carry back: `NZCV` (bits 31:28). Everything else (mode `M`,
/// `nRW`, DAIF, `SS`, `IL`, `PAN`, `UAO`, ...) must be zero, i.e. `EL0t` with interrupts unmasked.
const SPSR_USER_FLAGS: u64 = 0xF000_0000;

/// Why a restored context or frame pointer was rejected on `rt_sigreturn`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigFrameError {
    /// `SPSR` selects another exception level / mode, or sets reserved/privileged bits.
    BadPstate,
    /// Frame pointer, `ELR`, or `SP` is null, outside the user address space, or misaligned.
    BadAddress,
}

/// Validate the EL0 stack pointer passed to `AArch64` `rt_sigreturn`.
///
/// Mirrors Linux `arch/arm64/kernel/signal.c` (`SYSCALL_DEFINE0(rt_sigreturn)`): the frame must
/// be non-null, 16-byte aligned, and fit completely below `user_va_limit` without wrapping.
///
/// # Errors
/// [`SigFrameError::BadAddress`] if `sp` is null, not 16-byte aligned, or `[sp, sp + frame_size)`
/// overflows or reaches `user_va_limit`.
pub const fn validate_frame_pointer(
    sp: u64,
    frame_size: u64,
    user_va_limit: u64,
) -> Result<(), SigFrameError> {
    if sp == 0 || (sp & 0xf) != 0 || frame_size == 0 {
        return Err(SigFrameError::BadAddress);
    }
    let Some(end) = sp.checked_add(frame_size) else {
        return Err(SigFrameError::BadAddress);
    };
    if end > user_va_limit {
        return Err(SigFrameError::BadAddress);
    }
    Ok(())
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

/// The `AArch64` Linux signal frame: `rt_sigframe`, `ucontext_t`, `sigcontext` and
/// `fpsimd_context`, with the frame placement, handler entry and the record-list parse.
pub mod aarch64 {
    use crate::abi::{KernelSigAction, signal};
    use core::mem::{offset_of, size_of};

    /// `stack_t` has the same layout on both architectures.
    pub use super::x86_64::StackT;

    /// `FPSIMD_MAGIC`: the `fpsimd_context` record.
    pub const FPSIMD_MAGIC: u32 = 0x4650_8001;
    /// `ESR_MAGIC`: the `esr_context` record. It carries no state to restore.
    pub const ESR_MAGIC: u32 = 0x4553_5201;
    /// `sizeof(struct fpsimd_context)`, the size its record header carries.
    pub const FPSIMD_SIZE: u32 = 0x210;
    const _: () = assert!(size_of::<FpsimdContext>() == FPSIMD_SIZE as usize);
    /// Size of `sigcontext.__reserved`, which holds the record list.
    pub const RESERVED_SIZE: usize = 4096;
    /// `sizeof(struct rt_sigframe)`: the stack that one delivery reserves.
    pub const FRAME_SIZE: u64 =
        (MCONTEXT_OFFSET + RESERVED_OFFSET_IN_CONTEXT + RESERVED_SIZE) as u64;
    /// Byte offset of `uc` in `rt_sigframe`.
    pub const UCONTEXT_OFFSET: u64 = offset_of!(SigFrame, uc_flags) as u64;
    /// Byte offset of `uc.uc_mcontext` in `rt_sigframe`.
    pub const MCONTEXT_OFFSET: usize = offset_of!(SigFrame, uc_mcontext);
    /// Byte offset of `uc.uc_mcontext.__reserved` in `rt_sigframe`.
    pub const RESERVED_OFFSET: usize = MCONTEXT_OFFSET + RESERVED_OFFSET_IN_CONTEXT;
    const RESERVED_OFFSET_IN_CONTEXT: usize = offset_of!(SigContext, fpsimd);

    /// The `_aarch64_ctx` header of a record in `__reserved`.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct CtxHead {
        /// Record type.
        pub magic: u32,
        /// Record length in bytes, header included.
        pub size: u32,
    }

    /// The FP/NEON registers of a thread.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct FpState {
        /// `FPSR`.
        pub fpsr: u32,
        /// `FPCR`.
        pub fpcr: u32,
        /// `V0` to `V31`.
        pub vregs: [u128; 32],
    }

    /// `struct fpsimd_context`, 528 bytes.
    #[repr(C, align(16))]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct FpsimdContext {
        /// Record header: [`FPSIMD_MAGIC`] and this structure's size.
        pub head: CtxHead,
        /// `FPSR`.
        pub fpsr: u32,
        /// `FPCR`.
        pub fpcr: u32,
        /// `V0` to `V31`.
        pub vregs: [u128; 32],
    }

    impl FpsimdContext {
        /// The registers that this record restores.
        #[must_use]
        pub const fn state(&self) -> FpState {
            FpState {
                fpsr: self.fpsr,
                fpcr: self.fpcr,
                vregs: self.vregs,
            }
        }
    }

    /// The part of `struct sigcontext` before `__reserved`.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct CpuRegs {
        /// Faulting address for a fault signal, otherwise 0.
        pub fault_address: u64,
        /// `x0` to `x30`.
        pub regs: [u64; 31],
        /// `SP_EL0`.
        pub sp: u64,
        /// The interrupted program counter.
        pub pc: u64,
        /// `PSTATE`, as `SPSR_EL1` holds it.
        pub pstate: u64,
    }

    /// `struct sigcontext` up to the end of the records that HATOS writes. The rest of the
    /// 4096-byte `__reserved` area is reserved on the stack but not written.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct SigContext {
        /// The general-purpose registers.
        pub cpu: CpuRegs,
        /// Padding to the 16-byte alignment of `__reserved`; zero.
        pub pad0: u64,
        /// First record of `__reserved`.
        pub fpsimd: FpsimdContext,
        /// The null record that ends the list.
        pub terminator: CtxHead,
        /// Padding to the 16-byte structure alignment; zero.
        pub pad1: u64,
    }

    /// `struct rt_sigframe` (`siginfo_t` then `ucontext_t`), up to the last written record.
    /// Every padding byte is an explicit field, so a copy to user memory leaks nothing.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct SigFrame {
        /// `info`: the `siginfo_t`.
        pub info: [u8; 128],
        /// `uc.uc_flags`.
        pub uc_flags: u64,
        /// `uc.uc_link`.
        pub uc_link: u64,
        /// `uc.uc_stack`.
        pub uc_stack: StackT,
        /// `uc.uc_sigmask`: the mask to restore.
        pub uc_sigmask: u64,
        /// The rest of glibc's 1024-bit `sigset_t`; zero.
        pub unused: [u8; 120],
        /// Padding to the alignment of `uc_mcontext`; zero.
        pub pad: u64,
        /// `uc.uc_mcontext`: the interrupted machine state.
        pub uc_mcontext: SigContext,
    }

    /// The EL0 registers that a signal interrupts and a handler entry replaces.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Machine {
        /// `x0` to `x30`.
        pub regs: [u64; 31],
        /// `SP_EL0`.
        pub sp: u64,
        /// `ELR_EL1`.
        pub pc: u64,
        /// `SPSR_EL1`.
        pub pstate: u64,
    }

    /// Where the kernel places a signal frame on the user stack.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct FrameLayout {
        /// Address of the `rt_sigframe`, which is also the handler's `sp`.
        pub frame: u64,
        /// Address of the `{ x29, x30 }` frame record above it, for unwinders.
        pub record: u64,
    }

    /// Place a frame below `sp`, as `get_sigframe` in `arch/arm64/kernel/signal.c` does.
    /// `AAPCS64` has no red zone. Returns `None` when the stack has no room.
    #[must_use]
    pub const fn frame_layout(sp: u64) -> Option<FrameLayout> {
        let Some(top) = sp.checked_sub(16) else {
            return None;
        };
        let record = top & !15;
        match record.checked_sub(FRAME_SIZE) {
            Some(frame) if frame != 0 => Some(FrameLayout { frame, record }),
            _ => None,
        }
    }

    /// Build the frame for a handler. `sigmask` is the mask to restore after the handler.
    /// There is no alternate signal stack (#77), so `uc_stack` reports `SS_DISABLE`.
    #[must_use]
    pub const fn build_frame(
        info: [u8; 128],
        cpu: &Machine,
        fault_address: u64,
        sigmask: u64,
        fp: &FpState,
    ) -> SigFrame {
        SigFrame {
            info,
            uc_flags: 0,
            uc_link: 0,
            uc_stack: StackT {
                ss_sp: 0,
                ss_flags: signal::SS_DISABLE,
                pad: 0,
                ss_size: 0,
            },
            uc_sigmask: sigmask,
            unused: [0; 120],
            pad: 0,
            uc_mcontext: SigContext {
                cpu: CpuRegs {
                    fault_address,
                    regs: cpu.regs,
                    sp: cpu.sp,
                    pc: cpu.pc,
                    pstate: cpu.pstate,
                },
                pad0: 0,
                fpsimd: FpsimdContext {
                    head: CtxHead {
                        magic: FPSIMD_MAGIC,
                        size: FPSIMD_SIZE,
                    },
                    fpsr: fp.fpsr,
                    fpcr: fp.fpcr,
                    vregs: fp.vregs,
                },
                terminator: CtxHead { magic: 0, size: 0 },
                pad1: 0,
            },
        }
    }

    /// Redirect `cpu` to the handler of `action`. `x1` and `x2` receive the `siginfo_t` and
    /// `ucontext_t` pointers only with `SA_SIGINFO`, and the handler returns to `sa_restorer`
    /// only with `SA_RESTORER`, otherwise to `trampoline` (Linux `setup_return`).
    pub const fn enter_handler(
        cpu: &mut Machine,
        layout: FrameLayout,
        signal_number: u32,
        action: &KernelSigAction,
        trampoline: u64,
    ) {
        cpu.regs[0] = signal_number as u64;
        if action.flags & signal::SA_SIGINFO != 0 {
            cpu.regs[1] = layout.frame;
            cpu.regs[2] = layout.frame + UCONTEXT_OFFSET;
        }
        cpu.regs[29] = layout.record;
        cpu.regs[30] = if action.flags & signal::SA_RESTORER != 0 {
            action.restorer
        } else {
            trampoline
        };
        cpu.sp = layout.frame;
        cpu.pc = action.handler;
    }

    /// Why the record list of a frame was refused on `rt_sigreturn`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum RecordError {
        /// A record header could not be read from user memory.
        Unreadable,
        /// The list is malformed, or holds no `fpsimd_context`.
        Invalid,
    }

    /// Walk the record list of a user-supplied `__reserved` area, as `parse_user_sigframe`
    /// does, and return the offset of its `fpsimd_context`.
    ///
    /// `read_head` returns the header at an offset into `__reserved`. Records that HATOS
    /// never writes and cannot restore (`sve_context`, `extra_context`, ...) are refused.
    ///
    /// # Errors
    /// [`RecordError::Unreadable`] when `read_head` returns `None`, otherwise
    /// [`RecordError::Invalid`].
    pub fn find_fpsimd(
        mut read_head: impl FnMut(usize) -> Option<CtxHead>,
    ) -> Result<usize, RecordError> {
        let mut offset = 0;
        let mut fpsimd = None;
        // Every record advances `offset` by 16 bytes or more, so the walk ends.
        loop {
            let left = RESERVED_SIZE - offset;
            if left < size_of::<CtxHead>() || offset % 16 != 0 {
                return Err(RecordError::Invalid);
            }
            let head = read_head(offset).ok_or(RecordError::Unreadable)?;
            let size = head.size as usize;
            if size > left {
                return Err(RecordError::Invalid);
            }
            match head.magic {
                0 if size == 0 => return fpsimd.ok_or(RecordError::Invalid),
                FPSIMD_MAGIC if fpsimd.is_none() && size == size_of::<FpsimdContext>() => {
                    fpsimd = Some(offset);
                }
                ESR_MAGIC if size >= size_of::<CtxHead>() => {}
                _ => return Err(RecordError::Invalid),
            }
            offset += size;
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::abi::{KernelSigAction, SigInfo, signal};
        use core::mem::{offset_of, size_of};

        const TRAMPOLINE: u64 = 0x7f_fff8_0000;

        fn machine() -> Machine {
            let mut regs = [0u64; 31];
            for (index, slot) in regs.iter_mut().enumerate() {
                *slot = 0x100 + index as u64;
            }
            Machine {
                regs,
                sp: 0x7f_ff00_0010,
                pc: 0x40_0000,
                pstate: 0x6000_0000,
            }
        }

        fn action(flags: u64) -> KernelSigAction {
            KernelSigAction {
                handler: 0x41_0000,
                flags,
                restorer: 0x42_0000,
                mask: 0,
            }
        }

        fn fp() -> FpState {
            let mut vregs = [0u128; 32];
            for (index, slot) in vregs.iter_mut().enumerate() {
                *slot = (index as u128) << 64 | 0x55;
            }
            FpState {
                fpsr: 0x0800_0000,
                fpcr: 0x0040_0000,
                vregs,
            }
        }

        fn layout() -> FrameLayout {
            frame_layout(machine().sp).expect("room")
        }

        // Offsets below are those of `arch/arm64/include/uapi/asm/{sigcontext,ucontext}.h` and
        // `struct rt_sigframe { siginfo info; ucontext uc; }` in `arch/arm64/kernel/signal.c`.
        #[test]
        fn rt_sigframe_offsets_match_linux_arm64_uapi() {
            assert_eq!(FRAME_SIZE, 4688, "sizeof(struct rt_sigframe)");
            assert_eq!(offset_of!(SigFrame, info), 0);
            assert_eq!(offset_of!(SigFrame, uc_flags), 128);
            assert_eq!(offset_of!(SigFrame, uc_link), 128 + 8);
            assert_eq!(offset_of!(SigFrame, uc_stack), 128 + 16);
            assert_eq!(offset_of!(SigFrame, uc_sigmask), 128 + 40);
            assert_eq!(offset_of!(SigFrame, uc_mcontext), 128 + 176);
            assert_eq!(size_of::<StackT>(), 24);
        }

        #[test]
        fn sigcontext_offsets_match_linux_arm64_uapi() {
            assert_eq!(offset_of!(SigContext, cpu), 0);
            assert_eq!(offset_of!(CpuRegs, fault_address), 0);
            assert_eq!(offset_of!(CpuRegs, regs), 8);
            assert_eq!(offset_of!(CpuRegs, sp), 256);
            assert_eq!(offset_of!(CpuRegs, pc), 264);
            assert_eq!(offset_of!(CpuRegs, pstate), 272);
            // `__reserved` is 16-byte aligned and starts with the fpsimd record.
            assert_eq!(offset_of!(SigContext, fpsimd), 288);
            assert_eq!(offset_of!(SigContext, terminator), 288 + 528);
            assert_eq!(MCONTEXT_OFFSET, 304);
            assert_eq!(RESERVED_OFFSET, 304 + 288);
        }

        #[test]
        fn fpsimd_context_matches_linux_arm64_uapi() {
            assert_eq!(FPSIMD_MAGIC, 0x4650_8001);
            assert_eq!(size_of::<FpsimdContext>(), 0x210);
            assert_eq!(offset_of!(FpsimdContext, fpsr), 8);
            assert_eq!(offset_of!(FpsimdContext, fpcr), 12);
            assert_eq!(offset_of!(FpsimdContext, vregs), 16);
        }

        #[test]
        fn frame_has_no_implicit_padding_that_could_leak_kernel_bytes() {
            let context = size_of::<CpuRegs>() + 8 + size_of::<FpsimdContext>() + 8 + 8;
            assert_eq!(size_of::<SigContext>(), context);
            assert_eq!(
                size_of::<SigFrame>(),
                128 + 8 + 8 + 24 + 8 + 120 + 8 + context
            );
        }

        #[test]
        fn siginfo_offsets_match_linux() {
            assert_eq!(size_of::<SigInfo>(), 128);
            assert_eq!(offset_of!(SigInfo, si_signo), 0);
            assert_eq!(offset_of!(SigInfo, si_errno), 4);
            assert_eq!(offset_of!(SigInfo, si_code), 8);
            assert_eq!(offset_of!(SigInfo, si_pid), 16, "also si_addr");
            assert_eq!(offset_of!(SigInfo, si_uid), 20);
            assert_eq!(offset_of!(SigInfo, si_value), 24);
        }

        #[test]
        fn signal_constants_match_linux_uapi() {
            assert_eq!(signal::SA_SIGINFO, 4);
            assert_eq!(signal::SA_ONSTACK, 0x0800_0000);
            assert_eq!(signal::SA_RESTART, 0x1000_0000);
            assert_eq!(
                [
                    signal::SIGILL,
                    signal::SIGTRAP,
                    signal::SIGBUS,
                    signal::SIGFPE,
                    signal::SIGSEGV
                ],
                [4, 5, 7, 8, 11]
            );
            assert_eq!(signal::SS_DISABLE, 2);
        }

        #[test]
        fn frame_and_frame_record_sit_below_sp_aligned() {
            let layout = frame_layout(0x7f_ff00_0018).expect("room");
            assert_eq!(layout.record, 0x7f_ff00_0000);
            assert_eq!(layout.frame, 0x7f_ff00_0000 - 4688);
            assert_eq!(layout.frame % 16, 0);
        }

        #[test]
        fn frame_layout_refuses_a_stack_without_room() {
            assert_eq!(frame_layout(0), None);
            assert_eq!(frame_layout(4688), None);
        }

        #[test]
        fn a_built_frame_holds_the_interrupted_state() {
            let info = SigInfo::new(10, signal::SI_USER, 3, 4, 0).to_bytes();
            let frame = build_frame(info, &machine(), 0x1234, 0x5, &fp());
            assert_eq!(frame.info, info);
            assert_eq!(frame.uc_flags, 0);
            assert_eq!(frame.uc_link, 0);
            assert_eq!(frame.uc_stack.ss_flags, 2, "SS_DISABLE: no alternate stack");
            assert_eq!((frame.uc_stack.ss_sp, frame.uc_stack.ss_size), (0, 0));
            assert_eq!(frame.uc_sigmask, 0x5);
            let context = &frame.uc_mcontext;
            assert_eq!(context.cpu.fault_address, 0x1234);
            assert_eq!(context.cpu.regs, machine().regs);
            assert_eq!(context.cpu.sp, machine().sp);
            assert_eq!(context.cpu.pc, machine().pc);
            assert_eq!(context.cpu.pstate, machine().pstate);
            assert_eq!(context.fpsimd.head.magic, FPSIMD_MAGIC);
            assert_eq!(context.fpsimd.head.size, 0x210);
            assert_eq!(context.fpsimd.fpsr, fp().fpsr);
            assert_eq!(context.fpsimd.fpcr, fp().fpcr);
            assert_eq!(context.fpsimd.vregs, fp().vregs);
            assert_eq!(context.fpsimd.state(), fp());
            assert_eq!((context.terminator.magic, context.terminator.size), (0, 0));
        }

        #[test]
        fn sa_siginfo_handler_gets_siginfo_and_ucontext_pointers() {
            let mut cpu = machine();
            enter_handler(
                &mut cpu,
                layout(),
                10,
                &action(signal::SA_SIGINFO | signal::SA_RESTORER),
                TRAMPOLINE,
            );
            assert_eq!(cpu.regs[0], 10);
            assert_eq!(cpu.regs[1], layout().frame);
            assert_eq!(cpu.regs[2], layout().frame + 128);
            assert_eq!(cpu.regs[29], layout().record);
            assert_eq!(cpu.regs[30], 0x42_0000);
            assert_eq!(cpu.sp, layout().frame);
            assert_eq!(cpu.pc, 0x41_0000);
            assert_eq!(cpu.pstate, machine().pstate);
        }

        #[test]
        fn plain_handler_keeps_x1_x2_and_uses_the_trampoline_without_sa_restorer() {
            let mut cpu = machine();
            enter_handler(&mut cpu, layout(), 12, &action(0), TRAMPOLINE);
            assert_eq!(cpu.regs[0], 12);
            assert_eq!((cpu.regs[1], cpu.regs[2]), (0x101, 0x102));
            assert_eq!(cpu.regs[30], TRAMPOLINE);
        }

        /// A `__reserved` area given as `(offset, magic, size)` record headers.
        fn find(records: &[(usize, u32, u32)]) -> Result<usize, RecordError> {
            find_fpsimd(|offset| {
                records
                    .iter()
                    .find(|r| r.0 == offset)
                    .map(|r| CtxHead {
                        magic: r.1,
                        size: r.2,
                    })
                    .or(Some(CtxHead {
                        magic: 0xdead,
                        size: 16,
                    }))
            })
        }

        #[test]
        fn the_fpsimd_record_is_found_wherever_it_sits() {
            assert_eq!(find(&[(0, FPSIMD_MAGIC, 528), (528, 0, 0)]), Ok(0));
            assert_eq!(
                find(&[(0, ESR_MAGIC, 16), (16, FPSIMD_MAGIC, 528), (544, 0, 0)]),
                Ok(16)
            );
        }

        #[test]
        fn forged_record_lists_are_refused() {
            let cases: [&[(usize, u32, u32)]; 9] = [
                // No fpsimd record at all.
                &[(0, 0, 0)],
                // Unknown magic.
                &[(0, 0x1234_5678, 16)],
                // Terminator with a size.
                &[(0, FPSIMD_MAGIC, 528), (528, 0, 16)],
                // Wrong fpsimd size.
                &[(0, FPSIMD_MAGIC, 512), (512, 0, 0)],
                // Two fpsimd records.
                &[
                    (0, FPSIMD_MAGIC, 528),
                    (528, FPSIMD_MAGIC, 528),
                    (1056, 0, 0),
                ],
                // Zero size would not advance.
                &[(0, ESR_MAGIC, 0)],
                // Next record would be misaligned.
                &[(0, ESR_MAGIC, 24), (24, 0, 0)],
                // Larger than what is left of `__reserved`.
                &[(0, ESR_MAGIC, 0xffff_fff0)],
                // Runs off the end without a terminator.
                &[(0, ESR_MAGIC, 4096)],
            ];
            for records in cases {
                assert_eq!(find(records), Err(RecordError::Invalid), "{records:?}");
            }
        }

        #[test]
        fn an_unreadable_record_is_refused() {
            assert_eq!(find_fpsimd(|_| None), Err(RecordError::Unreadable));
        }
    }
}

/// The x86-64 Linux signal frame (contract K2): `rt_sigframe`, `ucontext_t`, `sigcontext`,
/// `siginfo_t` and `stack_t`, with the frame placement and the `rt_sigreturn` parse.
///
/// Every layout is the Linux UAPI value, pinned in `linux/` (see `docs/linux-abi-reference.md`):
/// - `arch/x86/include/uapi/asm/sigcontext.h`: `struct sigcontext`, 256 bytes.
/// - `include/uapi/asm-generic/ucontext.h`: `struct ucontext`, 304 bytes.
/// - `include/uapi/asm-generic/siginfo.h`: `siginfo_t`, `SI_MAX_SIZE` 128 bytes.
/// - `include/uapi/asm-generic/signal.h`: `stack_t`, 24 bytes.
/// - `arch/x86/include/asm/sigframe.h`: `struct rt_sigframe`, 440 bytes (`pretcode`, `uc`, `info`).
///
/// The Linux `gregs` order is the `sigcontext` field order, so `gregs[REG_*]` is the
/// 8-byte field at `8 * REG_*` (`REG_RIP` = 16 is `rip` at byte 128).
///
/// This module is pure. It does not write user memory: the glue in `hatos-kernel` copies
/// [`x86_64::RtSigFrame`] to the address [`x86_64::frame_layout`] returns, after checking it.
pub mod x86_64 {
    use crate::fault::Fault;
    use core::mem::size_of;

    /// Number of general-purpose register slots in `gregs` (`NGREG` in Linux).
    pub const NGREG: usize = 23;
    /// The general-purpose registers in Linux `gregs` order.
    pub type Gregs = [u64; NGREG];

    /// `REG_R8` (`r8`).
    pub const REG_R8: usize = 0;
    /// `REG_R15` (`r15`).
    pub const REG_R15: usize = 7;
    /// `REG_RDI` (`rdi`).
    pub const REG_RDI: usize = 8;
    /// `REG_RSI` (`rsi`).
    pub const REG_RSI: usize = 9;
    /// `REG_RBP` (`rbp`).
    pub const REG_RBP: usize = 10;
    /// `REG_RBX` (`rbx`).
    pub const REG_RBX: usize = 11;
    /// `REG_RDX` (`rdx`).
    pub const REG_RDX: usize = 12;
    /// `REG_RAX` (`rax`).
    pub const REG_RAX: usize = 13;
    /// `REG_RCX` (`rcx`).
    pub const REG_RCX: usize = 14;
    /// `REG_RSP` (`rsp`).
    pub const REG_RSP: usize = 15;
    /// `REG_RIP` (`rip`).
    pub const REG_RIP: usize = 16;
    /// `REG_EFL` (`eflags`).
    pub const REG_EFL: usize = 17;
    /// `REG_CSGSFS`: `cs`, `gs`, `fs` and `ss`, one 16-bit field each, from bit 0 up.
    pub const REG_CSGSFS: usize = 18;
    /// `REG_ERR` (`err`).
    pub const REG_ERR: usize = 19;
    /// `REG_TRAPNO` (`trapno`).
    pub const REG_TRAPNO: usize = 20;
    /// `REG_OLDMASK` (`oldmask`).
    pub const REG_OLDMASK: usize = 21;
    /// `REG_CR2` (`cr2`).
    pub const REG_CR2: usize = 22;

    /// The x86-64 red zone: the 128 bytes below `rsp` that a leaf function may use.
    pub const RED_ZONE: u64 = 128;
    /// Size of the FXSAVE area (`struct _fpstate_64`), which follows the frame when FP state is saved.
    pub const FXSAVE_SIZE: u64 = 512;
    /// `EFLAGS` bits a signal return may change (`FIX_EFLAGS` in `arch/x86/include/asm/sighandling.h`).
    pub const FIX_EFLAGS: u64 = 0x0005_0DD5;
    /// `EFLAGS.IF`. A restored context always keeps interrupts enabled.
    pub const EFLAGS_IF: u64 = 0x200;
    /// `EFLAGS` bit 1, which always reads as 1.
    pub const EFLAGS_RESERVED1: u64 = 0x2;
    /// `SIGKILL` and `SIGSTOP` cannot be blocked: their bits (signal number minus 1).
    const UNBLOCKABLE: u64 = (1 << 8) | (1 << 18);

    /// `stack_t`: the alternate signal stack.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct StackT {
        /// `ss_sp`: base address.
        pub ss_sp: u64,
        /// `ss_flags`: `SS_ONSTACK` or `SS_DISABLE`.
        pub ss_flags: i32,
        /// Padding to the 8-byte alignment of `ss_size`.
        pub pad: u32,
        /// `ss_size`: length in bytes.
        pub ss_size: u64,
    }

    /// `struct sigcontext`: the saved machine state, 256 bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct SigContext {
        /// The general-purpose registers in `gregs` order.
        pub gregs: Gregs,
        /// `fpstate`: address of the FP state, or 0 when none is saved.
        pub fpstate: u64,
        /// Reserved for future use; zero.
        pub reserved1: [u64; 8],
    }

    /// `struct ucontext` (`uc_mcontext` is a `sigcontext`), 304 bytes.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct UContext {
        /// `uc_flags`.
        pub uc_flags: u64,
        /// `uc_link`: the context to resume after this one, or 0.
        pub uc_link: u64,
        /// `uc_stack`: the interrupted thread's alternate stack.
        pub uc_stack: StackT,
        /// `uc_mcontext`: the interrupted machine state.
        pub uc_mcontext: SigContext,
        /// `uc_sigmask`: the signal mask to restore. Linux's `sigset_t` is 8 bytes here.
        pub uc_sigmask: u64,
    }

    /// `siginfo_t`, 128 bytes. `fields` is the 112-byte union that starts at byte 16. For a
    /// fault signal `fields[0]` is `_sigfault._addr`, which is `si_addr`.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct SigInfo {
        /// `si_signo`.
        pub si_signo: i32,
        /// `si_errno`.
        pub si_errno: i32,
        /// `si_code`.
        pub si_code: i32,
        /// Padding to the 8-byte alignment of the union.
        pub pad: u32,
        /// The union. Its first 8 bytes are `si_addr` for fault signals.
        pub fields: [u64; 14],
    }

    /// `struct rt_sigframe`: what the kernel pushes before a handler runs, 440 bytes.
    /// The FP state, when present, follows the struct at `fpstate` (see [`FrameLayout`]).
    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct RtSigFrame {
        /// `pretcode`: the restorer that calls `rt_sigreturn`, from `sa_restorer`.
        pub pretcode: u64,
        /// `uc`: the saved context.
        pub uc: UContext,
        /// `info`: the signal's `siginfo_t`.
        pub info: SigInfo,
    }

    /// Why a frame was refused on `rt_sigreturn`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum FrameError {
        /// `rip` or `rsp` is at or above the user address-space limit.
        BadAddress,
    }

    /// The state a verified frame restores.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Restored {
        /// Registers to load, with `eflags` and the segment selectors sanitised.
        pub gregs: Gregs,
        /// The signal mask to install, without `SIGKILL` and `SIGSTOP`.
        pub sigmask: u64,
    }

    /// Where the kernel places a frame and its FP state on the user stack.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct FrameLayout {
        /// Address of the [`RtSigFrame`]. It is 8 mod 16, so that `(rsp + 8)` is 16-byte
        /// aligned at handler entry (System V AMD64 ABI, section 3.2.2).
        pub frame: u64,
        /// Address of the 64-byte-aligned FP state. It is stored in `sigcontext.fpstate`.
        pub fpstate: u64,
    }

    impl SigInfo {
        /// The `siginfo_t` for a fault signal: `si_signo`, `si_code`, and `si_addr` when the
        /// fault carries an address. A fault without one leaves `si_addr` zero.
        #[must_use]
        pub fn from_fault(fault: &Fault) -> Self {
            let mut fields = [0u64; 14];
            fields[0] = fault.si_addr.unwrap_or(0);
            Self {
                si_signo: fault.signal.number(),
                si_errno: 0,
                si_code: fault.si_code,
                pad: 0,
                fields,
            }
        }
    }

    /// Build the `rt_sigframe` that the kernel pushes for a handler, from the interrupted state.
    ///
    /// `gregs` is the interrupted register state, `oldmask` the mask to restore after the
    /// handler, `restorer` the `sa_restorer` that calls `rt_sigreturn`, and `fpstate` the
    /// address of the saved FP state (0 when none is saved). The `eflags` and selectors are
    /// stored unchanged; [`parse_frame`] sanitises them on return.
    #[must_use]
    pub fn build_frame(
        info: &SigInfo,
        gregs: &Gregs,
        oldmask: u64,
        stack: StackT,
        restorer: u64,
        fpstate: u64,
    ) -> RtSigFrame {
        RtSigFrame {
            pretcode: restorer,
            uc: UContext {
                uc_flags: 0,
                uc_link: 0,
                uc_stack: stack,
                uc_mcontext: SigContext {
                    gregs: *gregs,
                    fpstate,
                    reserved1: [0; 8],
                },
                uc_sigmask: oldmask,
            },
            info: *info,
        }
    }

    /// Verify a frame that `rt_sigreturn` read from user memory and return the state to restore.
    ///
    /// The frame is user-writable, so every field is checked. `rip` and `rsp` must be below
    /// `user_va_limit`. `eflags` keeps only the bits a signal return may change and gets
    /// `IF` set. The `cs` and `ss` selectors are forced to RPL 3, as Linux's `COPY_SEG_CPL3`
    /// does. `gs` and `fs` are passed through, and Linux x86-64 does not load them either.
    /// `SIGKILL` and `SIGSTOP` are removed from the mask.
    ///
    /// # Errors
    /// [`FrameError::BadAddress`] when `rip` or `rsp` is at or above `user_va_limit`.
    pub fn parse_frame(frame: &RtSigFrame, user_va_limit: u64) -> Result<Restored, FrameError> {
        let mut gregs = frame.uc.uc_mcontext.gregs;
        if gregs[REG_RIP] >= user_va_limit || gregs[REG_RSP] >= user_va_limit {
            return Err(FrameError::BadAddress);
        }
        gregs[REG_EFL] = (gregs[REG_EFL] & FIX_EFLAGS) | EFLAGS_IF | EFLAGS_RESERVED1;

        let selectors = gregs[REG_CSGSFS];
        let cs = (selectors & 0xffff) | 3;
        let ss = ((selectors >> 48) & 0xffff) | 3;
        let gs_fs = selectors & 0x0000_ffff_ffff_0000;
        gregs[REG_CSGSFS] = cs | gs_fs | (ss << 48);

        Ok(Restored {
            gregs,
            sigmask: frame.uc.uc_sigmask & !UNBLOCKABLE,
        })
    }

    /// `SA_NODEFER`: the signal is not blocked while its own handler runs.
    pub const SA_NODEFER: u64 = 0x4000_0000;

    /// The signal mask in force while a handler for `signal` runs (`signal(7)`).
    ///
    /// The mask in force, the handler's `sa_mask` and the signal itself are blocked, except
    /// that `SA_NODEFER` leaves the signal itself unblocked. `SIGKILL` and `SIGSTOP` are
    /// never blocked. `signal` is a Linux number from 1 to 64.
    #[must_use]
    pub const fn delivery_mask(current: u64, signal: u64, action_mask: u64, flags: u64) -> u64 {
        let mut mask = current | action_mask;
        if flags & SA_NODEFER == 0 {
            mask |= 1 << (signal - 1);
        }
        mask & !UNBLOCKABLE
    }

    /// Whether `rt_sigaction` refuses `signal`: numbers outside 1 to 64, and `SIGKILL` and
    /// `SIGSTOP`, which take no handler.
    #[must_use]
    pub const fn sigaction_signal_refused(signal: u64) -> bool {
        !(signal >= 1 && signal <= 64) || signal == 9 || signal == 19
    }

    /// The `mxcsr` value a signal return may install. Bits the mask does not allow are
    /// cleared, as Linux does with the `mxcsr_mask` of the saved FP state. A zero mask
    /// means the architectural default, 0xffbf.
    #[must_use]
    pub const fn sanitize_mxcsr(value: u32, mask: u32) -> u32 {
        value & if mask == 0 { 0xffbf } else { mask }
    }

    /// Place a frame and its FP state below the user stack pointer `sp`.
    ///
    /// The FP state (`fpstate_len` bytes, for example [`FXSAVE_SIZE`]) sits at the top. It is
    /// 64-byte aligned, as XSAVE requires. The frame sits below it and is 8 mod 16, so that the
    /// handler's `(rsp + 8)` is 16-byte aligned on entry. `skip_red_zone` is `false` only when
    /// switching onto an unused alternate-stack top, and `true` whenever interrupting code on
    /// either the normal stack or an already-active alternate stack so live red-zone locals are
    /// preserved.
    ///
    /// Returns `None` when the stack has no room, or when a subtraction would wrap.
    #[must_use]
    pub fn frame_layout(sp: u64, fpstate_len: u64, skip_red_zone: bool) -> Option<FrameLayout> {
        let top = if skip_red_zone {
            sp.checked_sub(RED_ZONE)?
        } else {
            sp
        };
        let fpstate = top.checked_sub(fpstate_len)? & !63;
        let frame_size = size_of::<RtSigFrame>() as u64;
        // The frame base X is 8 mod 16 and ends at or below `fpstate`.
        let frame = (fpstate.checked_sub(frame_size + 8)? & !15) + 8;
        Some(FrameLayout { frame, fpstate })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::fault;
        use core::mem::offset_of;

        const LIMIT: u64 = 0x0000_8000_0000_0000;

        fn sample_gregs() -> Gregs {
            let mut gregs = [0u64; NGREG];
            for (index, slot) in gregs.iter_mut().enumerate() {
                *slot = 0x1000 + index as u64;
            }
            gregs[REG_RIP] = 0x40_0000;
            gregs[REG_RSP] = 0x7fff_f000;
            // PF, ZF and IF set, plus the reserved bit 1.
            gregs[REG_EFL] = 0x246;
            // cs = 0x33 and ss = 0x2b, the Linux x86-64 user selectors.
            gregs[REG_CSGSFS] = 0x33 | (0x2b << 48);
            gregs
        }

        fn stack() -> StackT {
            StackT {
                ss_sp: 0,
                ss_flags: 0,
                pad: 0,
                ss_size: 0,
            }
        }

        fn sample_frame(gregs: &Gregs, mask: u64) -> RtSigFrame {
            let info = SigInfo::from_fault(&fault::object_beyond_end(0x1234_5000));
            build_frame(&info, gregs, mask, stack(), 0xdead_0000, 0)
        }

        #[test]
        fn structure_sizes_match_linux_uapi() {
            assert_eq!(size_of::<StackT>(), 24, "stack_t");
            assert_eq!(size_of::<SigContext>(), 256, "struct sigcontext");
            assert_eq!(size_of::<UContext>(), 304, "struct ucontext");
            assert_eq!(size_of::<SigInfo>(), 128, "siginfo_t");
            assert_eq!(size_of::<RtSigFrame>(), 440, "struct rt_sigframe");
        }

        #[test]
        fn sigcontext_offsets_match_linux_uapi() {
            assert_eq!(offset_of!(SigContext, gregs), 0);
            assert_eq!(offset_of!(SigContext, fpstate), 184);
            assert_eq!(offset_of!(SigContext, reserved1), 192);
        }

        #[test]
        fn gregs_indices_follow_the_sigcontext_field_order() {
            // Field order in struct sigcontext: r8..r15, rdi, rsi, rbp, rbx, rdx, rax, rcx,
            // rsp, rip, eflags, cs/gs/fs/ss (u16 each), err, trapno, oldmask, cr2.
            assert_eq!(REG_R8, 0);
            assert_eq!(REG_R15, 7);
            assert_eq!(REG_RDI, 8);
            assert_eq!(REG_RSI, 9);
            assert_eq!(REG_RBP, 10);
            assert_eq!(REG_RBX, 11);
            assert_eq!(REG_RDX, 12);
            assert_eq!(REG_RAX, 13);
            assert_eq!(REG_RCX, 14);
            assert_eq!(REG_RSP, 15);
            assert_eq!(REG_RIP, 16);
            assert_eq!(REG_EFL, 17);
            assert_eq!(REG_CSGSFS, 18);
            assert_eq!(REG_ERR, 19);
            assert_eq!(REG_TRAPNO, 20);
            assert_eq!(REG_OLDMASK, 21);
            assert_eq!(REG_CR2, 22);
            assert_eq!(NGREG, 23);
        }

        #[test]
        fn gregs_byte_offsets_match_the_sigcontext_fields() {
            let base = offset_of!(SigContext, gregs);
            assert_eq!(base + REG_RIP * 8, 128, "rip");
            assert_eq!(base + REG_EFL * 8, 136, "eflags");
            assert_eq!(base + REG_CSGSFS * 8, 144, "cs, gs, fs, ss");
            assert_eq!(base + REG_CR2 * 8, 176, "cr2");
        }

        #[test]
        fn ucontext_offsets_match_asm_generic_ucontext() {
            assert_eq!(offset_of!(UContext, uc_flags), 0);
            assert_eq!(offset_of!(UContext, uc_link), 8);
            assert_eq!(offset_of!(UContext, uc_stack), 16);
            assert_eq!(offset_of!(UContext, uc_mcontext), 40);
            assert_eq!(offset_of!(UContext, uc_sigmask), 296);
        }

        #[test]
        fn siginfo_header_and_address_offsets_match_linux() {
            assert_eq!(offset_of!(SigInfo, si_signo), 0);
            assert_eq!(offset_of!(SigInfo, si_errno), 4);
            assert_eq!(offset_of!(SigInfo, si_code), 8);
            // The union starts at 16; _sigfault._addr (si_addr) is its first member.
            assert_eq!(offset_of!(SigInfo, fields), 16);
        }

        #[test]
        fn rt_sigframe_places_the_context_after_the_return_address() {
            assert_eq!(offset_of!(RtSigFrame, pretcode), 0);
            assert_eq!(offset_of!(RtSigFrame, uc), 8);
            assert_eq!(offset_of!(RtSigFrame, info), 312);
        }

        #[test]
        fn siginfo_from_a_fault_carries_signal_code_and_address() {
            let fault = fault::object_beyond_end(0x1234_5000);
            let info = SigInfo::from_fault(&fault);
            assert_eq!(info.si_signo, 7, "SIGBUS");
            assert_eq!(info.si_code, 2, "BUS_ADRERR");
            assert_eq!(info.fields[0], 0x1234_5000, "si_addr");
        }

        #[test]
        fn siginfo_from_a_fault_without_an_address_has_a_zero_address() {
            let fault = fault::classify_exception(fault::VECTOR_GENERAL_PROTECTION, 0, 0, 0, true)
                .expect("a user #GP is a signal");
            let info = SigInfo::from_fault(&fault);
            assert_eq!(info.si_signo, 11, "SIGSEGV");
            assert_eq!(info.si_code, 0x80, "SI_KERNEL");
            assert_eq!(info.fields[0], 0);
        }

        #[test]
        fn a_built_frame_holds_the_interrupted_state_and_round_trips() {
            let gregs = sample_gregs();
            let frame = sample_frame(&gregs, 0x5);
            assert_eq!(frame.pretcode, 0xdead_0000);
            assert_eq!(frame.info.si_signo, 7);
            assert_eq!(frame.uc.uc_mcontext.gregs, gregs);
            assert_eq!(frame.uc.uc_mcontext.fpstate, 0);
            assert_eq!(frame.uc.uc_mcontext.reserved1, [0; 8]);
            assert_eq!(frame.uc.uc_sigmask, 0x5);

            let restored = parse_frame(&frame, LIMIT).expect("a frame the kernel built parses");
            assert_eq!(restored.gregs, gregs);
            assert_eq!(restored.sigmask, 0x5);
        }

        #[test]
        fn a_handler_that_changes_rip_resumes_there() {
            let mut frame = sample_frame(&sample_gregs(), 0);
            frame.uc.uc_mcontext.gregs[REG_RIP] = 0x50_0000;
            let restored = parse_frame(&frame, LIMIT).expect("user rip is accepted");
            assert_eq!(restored.gregs[REG_RIP], 0x50_0000);
        }

        #[test]
        fn restored_eflags_keep_only_the_user_flags_and_interrupts() {
            let mut frame = sample_frame(&sample_gregs(), 0);
            frame.uc.uc_mcontext.gregs[REG_EFL] = u64::MAX;
            let restored = parse_frame(&frame, LIMIT).expect("user rip is accepted");
            // FIX_EFLAGS (AC RF OF DF TF SF ZF AF PF CF), then IF and bit 1.
            assert_eq!(restored.gregs[REG_EFL], 0x0005_0FD7);

            frame.uc.uc_mcontext.gregs[REG_EFL] = 0;
            let restored = parse_frame(&frame, LIMIT).expect("user rip is accepted");
            assert_eq!(restored.gregs[REG_EFL], EFLAGS_IF | EFLAGS_RESERVED1);
        }

        #[test]
        fn restored_code_and_stack_selectors_are_forced_to_user_privilege() {
            let mut frame = sample_frame(&sample_gregs(), 0);
            // cs = 0x08 and ss = 0x10 are kernel selectors (RPL 0); gs and fs stay as given.
            frame.uc.uc_mcontext.gregs[REG_CSGSFS] =
                0x08 | (0x0007 << 16) | (0x0009 << 32) | (0x10 << 48);
            let restored = parse_frame(&frame, LIMIT).expect("user rip is accepted");
            assert_eq!(
                restored.gregs[REG_CSGSFS],
                0x0b | (0x0007 << 16) | (0x0009 << 32) | (0x13 << 48)
            );
        }

        #[test]
        fn restored_mask_never_blocks_sigkill_or_sigstop() {
            let frame = sample_frame(&sample_gregs(), u64::MAX);
            let restored = parse_frame(&frame, LIMIT).expect("user rip is accepted");
            // SIGKILL is 9 (bit 8) and SIGSTOP is 19 (bit 18).
            assert_eq!(restored.sigmask, !((1 << 8) | (1 << 18)));
        }

        #[test]
        fn a_frame_with_a_kernel_or_out_of_range_pc_or_sp_is_refused() {
            let mut frame = sample_frame(&sample_gregs(), 0);
            frame.uc.uc_mcontext.gregs[REG_RIP] = LIMIT;
            assert_eq!(parse_frame(&frame, LIMIT), Err(FrameError::BadAddress));

            frame.uc.uc_mcontext.gregs[REG_RIP] = LIMIT - 1;
            assert!(parse_frame(&frame, LIMIT).is_ok());

            frame.uc.uc_mcontext.gregs[REG_RSP] = 0xffff_8000_0000_0000;
            assert_eq!(parse_frame(&frame, LIMIT), Err(FrameError::BadAddress));
        }

        #[test]
        fn the_frame_sits_below_the_red_zone_with_abi_alignment() {
            let sp = 0x7fff_f000;
            let layout = frame_layout(sp, FXSAVE_SIZE, true).expect("the stack has room");
            assert_eq!(
                layout.frame % 16,
                8,
                "(rsp + 8) is 16-byte aligned at entry"
            );
            assert_eq!(layout.fpstate % 64, 0, "XSAVE area is 64-byte aligned");
            assert!(layout.frame + size_of::<RtSigFrame>() as u64 <= layout.fpstate);
            assert!(layout.fpstate + FXSAVE_SIZE <= sp - RED_ZONE);
        }

        #[test]
        fn fresh_alternate_stack_uses_top_while_nested_frame_preserves_red_zone() {
            let top = 0x0001_0000;
            let fresh_alt = frame_layout(top, FXSAVE_SIZE, false).expect("room");
            let nested_alt = frame_layout(top, FXSAVE_SIZE, true).expect("room");
            assert!(fresh_alt.fpstate + FXSAVE_SIZE <= top);
            assert!(nested_alt.fpstate + FXSAVE_SIZE <= top - RED_ZONE);
            assert!(nested_alt.frame < fresh_alt.frame);
        }

        #[test]
        fn frame_layout_refuses_a_stack_without_room() {
            assert_eq!(frame_layout(100, FXSAVE_SIZE, true), None);
            assert_eq!(frame_layout(0, 0, false), None);
        }
    }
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
    fn frame_pointer_requires_alignment_and_user_bounds() {
        assert_eq!(validate_frame_pointer(0x2000, 416, LIM), Ok(()));
        assert_eq!(validate_frame_pointer(LIM - 416, 416, LIM), Ok(()));
        assert_eq!(
            validate_frame_pointer(0, 416, LIM),
            Err(SigFrameError::BadAddress)
        );
        assert_eq!(
            validate_frame_pointer(0x2008, 416, LIM),
            Err(SigFrameError::BadAddress)
        );
        assert_eq!(
            validate_frame_pointer(0x2000, 0, LIM),
            Err(SigFrameError::BadAddress)
        );
        assert_eq!(
            validate_frame_pointer(LIM - 400, 416, LIM),
            Err(SigFrameError::BadAddress)
        );
        assert_eq!(
            validate_frame_pointer(u64::MAX - 15, 32, LIM),
            Err(SigFrameError::BadAddress)
        );
    }
}

#[cfg(test)]
mod delivery_tests {
    use super::x86_64::*;

    const SIGINT: u64 = 2;
    const SIGSEGV_BIT: u64 = 1 << 10;
    const SIGKILL_BIT: u64 = 1 << 8;
    const SIGSTOP_BIT: u64 = 1 << 18;

    #[test]
    fn delivery_blocks_the_signal_and_its_action_mask() {
        // SIGSEGV blocks itself while its handler runs, and the action mask (SIGINT here) too.
        assert_eq!(delivery_mask(0, 11, 0, 0), SIGSEGV_BIT);
        assert_eq!(
            delivery_mask(0, 11, 1 << (SIGINT - 1), 0),
            SIGSEGV_BIT | (1 << 1)
        );
    }

    #[test]
    fn sa_nodefer_leaves_the_signal_unblocked() {
        assert_eq!(delivery_mask(0, 11, 0, SA_NODEFER), 0);
        // The mask already in force is kept either way.
        assert_eq!(delivery_mask(1 << 1, 11, 0, SA_NODEFER), 1 << 1);
    }

    #[test]
    fn delivery_never_blocks_sigkill_or_sigstop() {
        let mask = delivery_mask(u64::MAX, 4, u64::MAX, 0);
        assert_eq!(mask & (SIGKILL_BIT | SIGSTOP_BIT), 0);
    }

    #[test]
    fn sigaction_accepts_every_signal_but_kill_and_stop() {
        assert!(!sigaction_signal_refused(1));
        assert!(!sigaction_signal_refused(4));
        assert!(!sigaction_signal_refused(64));
        assert!(sigaction_signal_refused(0));
        assert!(sigaction_signal_refused(9));
        assert!(sigaction_signal_refused(19));
        assert!(sigaction_signal_refused(65));
    }

    #[test]
    fn restored_mxcsr_keeps_only_the_mask_bits() {
        // Reserved MXCSR bits (16 to 31) are cleared; the mask comes from the saved state.
        assert_eq!(sanitize_mxcsr(0xffff_ffff, 0xffbf), 0xffbf);
        assert_eq!(sanitize_mxcsr(0x0001_1f80, 0), 0x1f80);
    }
}
