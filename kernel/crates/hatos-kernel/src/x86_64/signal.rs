//! Contracts K1, K2, K5 and K26 for the x86-64 kernel: a CPU exception taken in user mode becomes a
//! Linux signal for the faulting thread, and an unhandled fault ends the process by that signal.
//! A process that ends by any other unhandled signal writes the same failure record (K26).
//!
//! The mapping, the frame layout and the mask rules are pure logic in `kernel_core::fault` and
//! `kernel_core::sigframe`, checked on the host. This module holds the IDT entries, the
//! assembly that turns an exception into a [`SyscallFrame`], the frame push and `rt_sigreturn`,
//! and the failure record line. Kernel-mode exceptions keep their halt in `user::fault`.
//!
//! See `docs/adr/0003-x86-64-fault-delivery-and-the-linux-signal-frame-abi.md`.
#![expect(
    unsafe_code,
    reason = "exception entries, frame copies to and from user memory, and the IDT are unsafe by nature"
)]

use super::IDT;
use super::serial;
use super::user::{self, FLOATING_POINT_STATE, SyscallFrame};
use alloc::string::String;
use core::arch::naked_asm;
use core::mem::{offset_of, size_of};
use core::ptr::{copy_nonoverlapping, read_unaligned};
use kernel_core::fault::{self, Cause, Fault, Signal};
use kernel_core::sigframe::x86_64 as frame_abi;
use kernel_core::sigframe::x86_64::{RtSigFrame, SigInfo, StackT};

/// `SA_ONSTACK`: run the handler on the alternate signal stack.
pub(super) const SA_ONSTACK: u64 = 0x0800_0000;
/// `SA_RESETHAND`: the disposition returns to the default when the handler is entered.
pub(super) const SA_RESETHAND: u64 = 0x8000_0000;
/// The present bit of a page-fault error code.
const PF_PRESENT: u64 = 1;
/// `SIGSEGV`, the signal for a frame that cannot be built or a bad `rt_sigreturn` frame.
pub(super) const SIGSEGV: u8 = 11;
/// Size of the FXSAVE area stored after the frame.
const FXSAVE_BYTES: usize = 512;
const _: () = assert!(frame_abi::FXSAVE_SIZE == FXSAVE_BYTES as u64);
/// Size of `struct rt_sigframe` on the user stack.
const FRAME_BYTES: usize = size_of::<RtSigFrame>();
/// Lowest address a restored instruction or stack pointer may take. Linux's `TASK_SIZE_MAX`.
const USER_VA_LIMIT: u64 = 0x0000_8000_0000_0000;
/// The `mxcsr` offset and `mxcsr_mask` offset in the FXSAVE area (Intel SDM Vol. 1, 10.5.1).
const FXSAVE_MXCSR: usize = 24;
const FXSAVE_MXCSR_MASK: usize = 28;

/// The trap details a fault stores in the saved context (`gregs[REG_ERR]`, `REG_TRAPNO` and
/// `REG_CR2`). Other entries carry no trap details.
#[derive(Clone, Copy)]
pub(super) struct Trap {
    pub(super) error: u64,
    pub(super) vector: u64,
    pub(super) cr2: u64,
}

impl Trap {
    /// No trap details, as for a signal from the kernel's own timers and children.
    pub(super) const NONE: Self = Self {
        error: 0,
        vector: 0,
        cr2: 0,
    };
}

/// The fault for a vector that has no user signal in `kernel_core::fault` yet (#DB, #NM,
/// #MF, #XM). Such a fault still ends the process, not the machine, as SIGSEGV with a
/// protection cause. Linux maps these to SIGTRAP and SIGFPE. The gap is in `docs/kernel-build.md`.
const UNMAPPED_USER_VECTOR: Fault = Fault {
    signal: Signal::Segv,
    si_code: fault::SI_KERNEL,
    si_addr: None,
    cause: Cause::Protection,
};

/// Builds a naked entry for an exception that pushes no error code.
macro_rules! plain_entry {
    ($name:ident, $vector:literal) => {
        #[unsafe(naked)]
        unsafe extern "C" fn $name() {
            naked_asm!(
                save_exception_registers!(),
                "xor edx, edx",
                exception_tail!(),
                vector = const $vector,
                fp = sym FLOATING_POINT_STATE,
                handler = sym exception,
            );
        }
    };
}

/// Builds a naked entry for an exception that pushes an error code. The error code is moved
/// into `rdx`, and the interrupt frame moves down over its slot, so the stack matches the
/// plain case.
macro_rules! error_entry {
    ($name:ident, $vector:literal) => {
        #[unsafe(naked)]
        unsafe extern "C" fn $name() {
            naked_asm!(
                save_exception_registers!(),
                "mov rdx, [rsp + 120]",
                "mov rax, [rsp + 128]",
                "mov [rsp + 120], rax",
                "mov rax, [rsp + 136]",
                "mov [rsp + 128], rax",
                "mov rax, [rsp + 144]",
                "mov [rsp + 136], rax",
                "mov rax, [rsp + 152]",
                "mov [rsp + 144], rax",
                "mov rax, [rsp + 160]",
                "mov [rsp + 152], rax",
                exception_tail!(),
                vector = const $vector,
                fp = sym FLOATING_POINT_STATE,
                handler = sym exception,
            );
        }
    };
}

/// Pushes the registers in the order of [`SyscallFrame`] (the same order as the timer and
/// system call entries in `user.rs`). The interrupt frame follows them on the stack.
macro_rules! save_exception_registers {
    () => {
        "push rax
        push r11
        push rcx
        push rbx
        push rbp
        push r12
        push r13
        push r14
        push r15
        push r9
        push r8
        push r10
        push rdx
        push rsi
        push rdi"
    };
}

/// Calls [`exception`] with the frame, the vector, the error code and CR2, and returns through
/// the saved registers. `rbx` keeps the frame address across the call.
macro_rules! exception_tail {
    () => {
        "mov rbx, rsp
        mov rdi, rsp
        mov esi, {vector}
        mov rcx, cr2
        fxsave64 [rip + {fp}]
        and rsp, -16
        call {handler}
        mov rsp, rbx
        fxrstor64 [rip + {fp}]
        pop rdi
        pop rsi
        pop rdx
        pop r10
        pop r8
        pop r9
        pop r15
        pop r14
        pop r13
        pop r12
        pop rbp
        pop rbx
        pop rcx
        pop r11
        pop rax
        iretq"
    };
}

plain_entry!(divide_entry, 0);
plain_entry!(debug_entry, 1);
plain_entry!(breakpoint_entry, 3);
plain_entry!(overflow_entry, 4);
plain_entry!(bound_entry, 5);
plain_entry!(invalid_opcode_entry, 6);
plain_entry!(device_not_available_entry, 7);
plain_entry!(x87_entry, 16);
plain_entry!(simd_entry, 19);
error_entry!(invalid_tss_entry, 10);
error_entry!(segment_not_present_entry, 11);
error_entry!(stack_segment_entry, 12);
error_entry!(general_protection_entry, 13);
error_entry!(page_fault_entry, 14);
error_entry!(alignment_check_entry, 17);

/// The interrupt gate for an exception vector. `user_callable` sets DPL 3, which lets user code
/// execute the instruction directly (`int3` and `into`).
fn gate(handler: unsafe extern "C" fn(), user_callable: bool) -> [u64; 2] {
    let pc = handler as *const () as u64;
    let attributes: u64 = if user_callable { 0xee } else { 0x8e };
    [
        (pc & 0xffff) | (8 << 16) | (attributes << 40) | ((pc & 0xffff_0000) << 32),
        pc >> 32,
    ]
}

/// Installs the exception entries in the IDT that `entry.rs` loads. Vector 8 (#DF), NMI (2) and
/// #MC (18) stay unset, as before: they are machine-level and not user faults (contract K1).
///
/// # Safety
/// Called once on the boot processor, before user code runs and before interrupts are unmasked.
pub(super) unsafe fn install_exception_gates() {
    // SAFETY: The IDT is a static that only the boot processor writes during setup, before any
    // user code or other processor can take an exception through it.
    unsafe {
        IDT[0] = gate(divide_entry, false);
        IDT[1] = gate(debug_entry, false);
        IDT[3] = gate(breakpoint_entry, true);
        IDT[4] = gate(overflow_entry, true);
        IDT[5] = gate(bound_entry, false);
        IDT[6] = gate(invalid_opcode_entry, false);
        IDT[7] = gate(device_not_available_entry, false);
        IDT[10] = gate(invalid_tss_entry, false);
        IDT[11] = gate(segment_not_present_entry, false);
        IDT[12] = gate(stack_segment_entry, false);
        IDT[13] = gate(general_protection_entry, false);
        IDT[14] = gate(page_fault_entry, false);
        IDT[16] = gate(x87_entry, false);
        IDT[17] = gate(alignment_check_entry, false);
        IDT[19] = gate(simd_entry, false);
    }
}

/// Called by every exception entry, with the frame the entry built on the kernel stack. A page
/// fault that the memory layer can resolve returns at once. Other faults from kernel mode halt,
/// as before. A fault from user mode becomes a signal.
extern "sysv64" fn exception(frame: *mut SyscallFrame, vector: u64, code: u64, cr2: u64) {
    // SAFETY: The entry built this complete frame on the faulting thread's kernel stack, and the
    // entry does not return until this call does.
    let frame = unsafe { &mut *frame };
    let from_user = frame.cs & 3 == 3;
    let mut bus_code = None;
    if vector == 14 {
        match user::resolve_page_fault(cr2, code) {
            super::vm::FaultOutcome::Resolved => return,
            super::vm::FaultOutcome::Segv => {}
            super::vm::FaultOutcome::Bus(si_code) => bus_code = Some(si_code),
        }
    }
    if !from_user {
        user::fault(vector, code, frame.instruction);
    }
    user_fault(frame, vector, code, cr2, bus_code);
}

/// Delivers a user-mode fault: to the handler when one is installed and the signal is not
/// blocked, otherwise by the default action, which ends the process.
fn user_fault(frame: &mut SyscallFrame, vector: u64, code: u64, cr2: u64, bus_code: Option<i32>) {
    let fault = if let Some(si_code) = bus_code {
        Fault::bus(si_code, cr2)
    } else {
        // An address outside the user window and the on-demand regions has no mapping for the
        // process, so it is `SEGV_MAPERR` even when the hardware reports the page present.
        let classified = if vector == 14 && !user::user_address(cr2) {
            code & !PF_PRESENT
        } else {
            code
        };
        fault::classify_exception(
            u8::try_from(vector).unwrap_or(u8::MAX),
            classified,
            cr2,
            frame.instruction,
            true,
        )
        .unwrap_or(UNMAPPED_USER_VECTOR)
    };
    let signal = u8::try_from(fault.signal.number()).unwrap_or(SIGSEGV);
    let action = user::handler_action(signal);
    if action[0] > 1 && !user::signal_blocked(signal) {
        let info = SigInfo::from_fault(&fault);
        let trap = Trap {
            error: code,
            vector,
            cr2: if vector == 14 { cr2 } else { 0 },
        };
        if enter_handler(frame, signal, action, info, frame.rax, trap).is_ok() {
            if action[1] & SA_RESETHAND != 0 {
                user::reset_handler(signal);
            }
            return;
        }
    }
    log_failure(frame, &fault);
    user::end_faulted(frame, signal);
}

/// Writes the failure record for a process that ends by a fault, and the fault-map line after it.
fn log_failure(frame: &SyscallFrame, fault: &Fault) {
    let pid = write_record(frame, fault);
    // HATOS: diagnostic only. Names the mapping that holds the faulting instruction, so a
    // library offset can be read from the failure (docs/firefox.md, fault map).
    let region = user::mapped_ranges()
        .into_iter()
        .find(|range| (range.start..range.end).contains(&frame.instruction))
        .map(|range| (range.start, range.end, range.prot));
    let mut map = String::new();
    let _ = fault::write_fault_map(&mut map, pid, frame.instruction, region);
    serial(&map);
    serial("\r\n");
    super::gap_log::faulted(fault.signal.number());
}

/// Writes the failure record for a process that ends by a signal it does not handle, sent by
/// `kill` or raised by a kernel timer (contract K26). The line is a fault's line with
/// `cause="killed"` and no address. A fault uses `log_failure`, which also writes its fault map.
pub(super) fn log_signal_death(frame: &SyscallFrame, signal: u8) {
    let Some(signal) = Signal::from_number(signal) else {
        return;
    };
    let fault = Fault {
        signal,
        si_code: fault::SI_USER,
        si_addr: None,
        cause: Cause::Killed,
    };
    write_record(frame, &fault);
}

/// Writes one failure-record line for the active process (`data-model.md`, Failure record):
/// time, pid, tid, command, signal, cause, address and pc. Returns the process id.
fn write_record(frame: &SyscallFrame, fault: &Fault) -> u32 {
    let command = user::current_command();
    let length = command
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(command.len());
    let record = fault::FailureRecord {
        time_ns: u64::try_from(super::processors::now()).unwrap_or(0),
        pid: user::current_pid().cast_unsigned(),
        tid: user::current_tid().cast_unsigned(),
        command: &command[..length],
        fault: *fault,
        pc: frame.instruction,
    };
    let mut line = String::new();
    // Writing to a String cannot fail.
    let _ = fault::write_failure_record(&mut line, &record);
    serial(&line);
    serial("\r\n");
    record.pid
}

/// Converts the signal words that `user.rs` builds for control, alarm and child signals to the
/// kernel-core `siginfo_t`. Word 4 is `si_pid`, word 5 `si_uid` and word 6 `si_status`.
pub(super) fn siginfo_from_words(words: [u32; 7]) -> SigInfo {
    let mut fields = [0_u64; 14];
    fields[0] = u64::from(words[4]) | (u64::from(words[5]) << 32);
    fields[1] = u64::from(words[6]);
    SigInfo {
        si_signo: words[0].cast_signed(),
        si_errno: 0,
        si_code: words[2].cast_signed(),
        pad: 0,
        fields,
    }
}

/// Pushes the signal frame for `signal`, and points the thread at its handler (contract K2).
///
/// The frame goes on the alternate stack when `SA_ONSTACK` is set and the thread is not on it
/// already, otherwise below the stack pointer past the red zone. A frame that does not fit on
/// the alternate stack, or a page that cannot be written, fails with `Err`, and the caller
/// ends the process.
///
/// `rax` is the value the interrupted code sees in `rax` (the system call result for a
/// signal taken at a system call boundary, or the faulting `rax` otherwise).
pub(super) fn enter_handler(
    frame: &mut SyscallFrame,
    signal: u8,
    action: [u64; 4],
    info: SigInfo,
    rax: i64,
    trap: Trap,
) -> Result<(), ()> {
    let [handler, flags, restorer, action_mask] = action;
    if user::user_buffer(handler, 1, false).is_none()
        || user::user_buffer(restorer, 1, false).is_none()
    {
        return Err(());
    }
    // The mask the frame records. Inside `rt_sigsuspend` it is the mask from before the wait,
    // and the handler still runs with the wait's mask (contract K18).
    let restore = user::frame_mask();
    let alternate = user::signal_stack();
    let current = frame.stack;
    let on_alternate = alternate.contains(current);
    let use_alternate = flags & SA_ONSTACK != 0
        && alternate.size != 0
        && alternate.flags & user::SS_DISABLE == 0
        && !on_alternate;
    let (top, skip_red_zone) = if use_alternate {
        (alternate.base.checked_add(alternate.size).ok_or(())?, false)
    } else if on_alternate {
        // Already running on the alternate stack: preserve the interrupted handler's red zone.
        (current, true)
    } else {
        (current, true)
    };
    let layout = frame_abi::frame_layout(top, FXSAVE_BYTES as u64, skip_red_zone).ok_or(())?;
    if (use_alternate || on_alternate) && layout.frame < alternate.base {
        // A fault on the signal stack with no room left ends the process (contract K2).
        return Err(());
    }

    let registers = [
        frame.args[4],
        frame.args[5],
        frame.args[3],
        frame.r11,
        frame.r12,
        frame.r13,
        frame.r14,
        frame.r15,
        frame.args[0],
        frame.args[1],
        frame.rbp,
        frame.rbx,
        frame.args[2],
        rax.cast_unsigned(),
        frame.rcx,
        frame.stack,
        frame.instruction,
        frame.flags,
        (frame.cs & 0xffff) | ((frame.ss & 0xffff) << 48),
        trap.error,
        trap.vector,
        restore,
        trap.cr2,
    ];
    let mut gregs: frame_abi::Gregs = [0; frame_abi::NGREG];
    gregs.copy_from_slice(&registers);

    let stack = StackT {
        ss_sp: alternate.base,
        ss_flags: i32::try_from(alternate.status(current).flags).unwrap_or(0),
        pad: 0,
        ss_size: alternate.size,
    };
    let record = frame_abi::build_frame(&info, &gregs, restore, stack, restorer, layout.fpstate);

    // SAFETY: The FP state and the frame are written only after both ranges are checked as user
    // memory. The FP buffer is the kernel's copy of this thread's state, and the record is a
    // plain `repr(C)` value of exactly `FRAME_BYTES` bytes.
    unsafe {
        let fp_out = user::user_buffer(layout.fpstate, FXSAVE_BYTES, true).ok_or(())?;
        copy_nonoverlapping(
            (&raw const FLOATING_POINT_STATE.0).cast::<u8>(),
            fp_out,
            FXSAVE_BYTES,
        );
        let frame_out = user::user_buffer(layout.frame, FRAME_BYTES, true).ok_or(())?;
        copy_nonoverlapping((&raw const record).cast::<u8>(), frame_out, FRAME_BYTES);
    }

    // The frame holds the restored mask, so a `rt_sigsuspend` wait ends here.
    user::end_suspension();
    let blocked =
        frame_abi::delivery_mask(user::signal_mask(), u64::from(signal), action_mask, flags);
    user::set_signal_mask(blocked);
    user::enter_handler_state(alternate.flags & user::SS_AUTODISARM != 0);

    frame.stack = layout.frame;
    frame.instruction = handler;
    frame.args[0] = u64::from(signal);
    frame.args[1] = layout.frame + offset_of!(RtSigFrame, info) as u64;
    frame.args[2] = layout.frame + offset_of!(RtSigFrame, uc) as u64;
    Ok(())
}

/// `rt_sigreturn`. The handler returned to the restorer, so the frame starts 8 bytes below the
/// stack pointer. Every field is user data: the frame is copied, parsed and checked before any
/// register changes (contract K2). A bad frame ends the process with SIGSEGV.
pub(super) fn return_from_handler(frame: &mut SyscallFrame) -> i64 {
    let Some(address) = frame.stack.checked_sub(8) else {
        return reject(frame, "frame address underflow");
    };
    let Some(input) = user::user_buffer(address, FRAME_BYTES, false) else {
        return reject(frame, "frame not readable");
    };
    // SAFETY: `user_buffer` checked that the whole frame is readable. `RtSigFrame` is plain
    // integers in a `repr(C)` layout, so every bit pattern is a valid value.
    let record: RtSigFrame = unsafe { read_unaligned(input.cast::<RtSigFrame>()) };
    let restored = match frame_abi::parse_frame(&record, USER_VA_LIMIT) {
        Ok(restored) => restored,
        Err(error) => {
            serial_detail("parse_frame", &alloc::format!("{error:?}"));
            return reject(frame, "frame rejected");
        }
    };
    let fpstate = record.uc.uc_mcontext.fpstate;
    if fpstate != 0 && !restore_fp_state(fpstate) {
        return reject(frame, "fp state not readable");
    }

    let gregs = restored.gregs;
    frame.args[4] = gregs[0];
    frame.args[5] = gregs[1];
    frame.args[3] = gregs[2];
    frame.r11 = gregs[3];
    frame.r12 = gregs[4];
    frame.r13 = gregs[5];
    frame.r14 = gregs[6];
    frame.r15 = gregs[7];
    frame.args[0] = gregs[8];
    frame.args[1] = gregs[9];
    frame.rbp = gregs[10];
    frame.rbx = gregs[11];
    frame.args[2] = gregs[12];
    frame.rcx = gregs[14];
    frame.stack = gregs[15];
    frame.instruction = gregs[16];
    frame.flags = gregs[17];
    frame.cs = gregs[18] & 0xffff;
    frame.ss = (gregs[18] >> 48) & 0xffff;
    user::set_signal_mask(restored.sigmask);
    user::restore_signal_stack(
        record.uc.uc_stack.ss_sp,
        record.uc.uc_stack.ss_flags,
        record.uc.uc_stack.ss_size,
    );
    gregs[13].cast_signed()
}

/// Ends a process whose signal frame cannot be restored. The failure record names SIGSEGV,
/// as the Linux `rt_sigreturn` does for a bad frame.
fn reject(frame: &mut SyscallFrame, step: &str) -> i64 {
    serial("HATOS signal frame rejected: ");
    serial(step);
    serial("\r\n");
    let fault = Fault {
        signal: Signal::Segv,
        si_code: fault::SI_KERNEL,
        si_addr: None,
        cause: Cause::Protection,
    };
    log_failure(frame, &fault);
    user::end_faulted(frame, SIGSEGV)
}

/// Writes a debugging detail line to the serial console.
fn serial_detail(name: &str, value: &str) {
    serial("HATOS signal detail: ");
    serial(name);
    serial("=");
    serial(value);
    serial("\r\n");
}

/// Loads the FP state a signal frame saved. `mxcsr` keeps only the bits the mask allows, so a
/// frame cannot set reserved bits and fault the `fxrstor` (Linux `fpu__sigframe_restore`).
/// Returns false when the state cannot be read from user memory.
fn restore_fp_state(address: u64) -> bool {
    let Some(input) = user::user_buffer(address, FXSAVE_BYTES, false) else {
        return false;
    };
    // SAFETY: `user_buffer` checked that the FXSAVE area is readable. The copy goes into the
    // kernel's buffer, which the syscall exit restores with `fxrstor`. The buffer is 16-byte aligned.
    unsafe {
        let state = (&raw mut FLOATING_POINT_STATE.0).cast::<u8>();
        copy_nonoverlapping(input, state, FXSAVE_BYTES);
        let mask = state.add(FXSAVE_MXCSR_MASK).cast::<u32>().read_unaligned();
        let mxcsr = state.add(FXSAVE_MXCSR).cast::<u32>().read_unaligned();
        state
            .add(FXSAVE_MXCSR)
            .cast::<u32>()
            .write_unaligned(frame_abi::sanitize_mxcsr(mxcsr, mask));
    }
    true
}
