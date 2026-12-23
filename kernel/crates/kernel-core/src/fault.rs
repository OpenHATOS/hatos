//! x86-64 CPU exception to Linux signal mapping (contract K1 in
//! `specs/001-firefox-on-hatos/contracts/kernel-abi.md`).
//!
//! This module is pure logic. Given the exception vector, the CPU error code, the faulting
//! address (CR2 for a page fault) and the instruction pointer, it returns the signal, `si_code`,
//! `si_addr` and failure-record cause that Linux x86 delivers for the same fault. The IDT glue
//! in `hatos-kernel/src/x86_64/` supplies those values and performs the delivery. Kernel-mode
//! faults are not mapped here: they keep their current handling.
//!
//! Sources, pinned in `linux/` (see `docs/linux-abi-reference.md`):
//! - `arch/x86/kernel/traps.c`: the vector-to-signal table, and `si_addr` set to the
//!   instruction address for `SIGFPE` and `SIGILL`.
//! - `arch/x86/mm/fault.c`: page faults give `SEGV_MAPERR`, `SEGV_ACCERR` or `SEGV_PKUERR`;
//!   object-backed access beyond the object gives `SIGBUS` with `BUS_ADRERR`.
//! - `include/uapi/asm-generic/siginfo.h` and `arch/x86/include/uapi/asm/signal.h`: the
//!   numeric values of the signals and `si_code`s.
//!
//! Not mapped (see `docs/kernel-build.md`): `#DB` (its `si_code` depends on `DR6`), `#NM`,
//! `#MF` and `#XM` (their `si_code` depends on FPU or MXCSR state this function does not
//! receive), and the machine-level vectors `NMI`, `#DF` and `#MC`. Linux treats those as
//! kernel-fatal, so [`classify_exception`] returns `None` for them.

/// `#DE`: integer divide error.
pub const VECTOR_DIVIDE: u8 = 0;
/// `#OF`: `INTO` overflow.
pub const VECTOR_OVERFLOW: u8 = 4;
/// `#BR`: `BOUND` range exceeded.
pub const VECTOR_BOUND: u8 = 5;
/// `#UD`: invalid opcode.
pub const VECTOR_INVALID_OPCODE: u8 = 6;
/// `#TS`: invalid task-state segment.
pub const VECTOR_INVALID_TSS: u8 = 10;
/// `#NP`: segment not present.
pub const VECTOR_SEGMENT_NOT_PRESENT: u8 = 11;
/// `#SS`: stack-segment fault.
pub const VECTOR_STACK_SEGMENT: u8 = 12;
/// `#GP`: general protection.
pub const VECTOR_GENERAL_PROTECTION: u8 = 13;
/// `#PF`: page fault.
pub const VECTOR_PAGE_FAULT: u8 = 14;
/// `#AC`: alignment check.
pub const VECTOR_ALIGNMENT_CHECK: u8 = 17;
/// `#BP`: `INT3` breakpoint.
pub const VECTOR_BREAKPOINT: u8 = 3;

/// `si_code` for signals raised by the kernel without a more specific reason (`SI_KERNEL`).
pub const SI_KERNEL: i32 = 0x80;
/// `SEGV_MAPERR`: address not mapped to an object.
pub const SEGV_MAPERR: i32 = 1;
/// `SEGV_ACCERR`: invalid permissions for a mapped object.
pub const SEGV_ACCERR: i32 = 2;
/// `SEGV_PKUERR`: a protection-key check failed.
pub const SEGV_PKUERR: i32 = 4;
/// `ILL_ILLOPN`: illegal operand. Linux uses this code for `#UD`.
pub const ILL_ILLOPN: i32 = 2;
/// `FPE_INTDIV`: integer divide by zero.
pub const FPE_INTDIV: i32 = 1;
/// `BUS_ADRALN`: invalid address alignment.
pub const BUS_ADRALN: i32 = 1;
/// `BUS_ADRERR`: non-existent physical address (access beyond an object).
pub const BUS_ADRERR: i32 = 2;
/// `BUS_OBJERR`: object-specific hardware or backing-store I/O error (#465).
pub const BUS_OBJERR: i32 = 3;

/// Page-fault error-code bit P: the page was present (a protection violation).
const PF_PRESENT: u64 = 1 << 0;
/// Page-fault error-code bit PK: the fault was a protection-key violation.
const PF_PROTECTION_KEY: u64 = 1 << 5;

/// `si_code` for a signal sent by a process with `kill`, `tkill` or `tgkill` (`SI_USER`).
pub const SI_USER: i32 = 0;

/// A signal HATOS delivers that can end a process: a CPU fault signal, or a signal that `kill`
/// and the kernel's timers deliver (contract K26). Numbers follow Linux, which is the same on
/// x86-64 and `AArch64` for these signals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    /// `SIGHUP` (1).
    Hup,
    /// `SIGINT` (2).
    Int,
    /// `SIGILL` (4).
    Ill,
    /// `SIGTRAP` (5).
    Trap,
    /// `SIGABRT` (6).
    Abrt,
    /// `SIGBUS` (7).
    Bus,
    /// `SIGFPE` (8).
    Fpe,
    /// `SIGKILL` (9).
    Kill,
    /// `SIGUSR1` (10).
    Usr1,
    /// `SIGSEGV` (11).
    Segv,
    /// `SIGUSR2` (12).
    Usr2,
    /// `SIGALRM` (14).
    Alrm,
    /// `SIGTERM` (15).
    Term,
    /// `SIGRTMIN` (34).
    Rtmin,
}

impl Signal {
    /// The signal with Linux number `number`, or `None` for a number HATOS does not deliver.
    #[must_use]
    pub const fn from_number(number: u8) -> Option<Self> {
        Some(match number {
            1 => Self::Hup,
            2 => Self::Int,
            4 => Self::Ill,
            5 => Self::Trap,
            6 => Self::Abrt,
            7 => Self::Bus,
            8 => Self::Fpe,
            9 => Self::Kill,
            10 => Self::Usr1,
            11 => Self::Segv,
            12 => Self::Usr2,
            14 => Self::Alrm,
            15 => Self::Term,
            34 => Self::Rtmin,
            _ => return None,
        })
    }

    /// The name the failure record prints, for example `SIGSEGV`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Hup => "SIGHUP",
            Self::Int => "SIGINT",
            Self::Ill => "SIGILL",
            Self::Trap => "SIGTRAP",
            Self::Abrt => "SIGABRT",
            Self::Bus => "SIGBUS",
            Self::Fpe => "SIGFPE",
            Self::Kill => "SIGKILL",
            Self::Usr1 => "SIGUSR1",
            Self::Segv => "SIGSEGV",
            Self::Usr2 => "SIGUSR2",
            Self::Alrm => "SIGALRM",
            Self::Term => "SIGTERM",
            Self::Rtmin => "SIGRTMIN",
        }
    }

    /// The Linux signal number.
    #[must_use]
    pub const fn number(self) -> i32 {
        match self {
            Self::Hup => 1,
            Self::Int => 2,
            Self::Ill => 4,
            Self::Trap => 5,
            Self::Abrt => 6,
            Self::Bus => 7,
            Self::Fpe => 8,
            Self::Kill => 9,
            Self::Usr1 => 10,
            Self::Segv => 11,
            Self::Usr2 => 12,
            Self::Alrm => 14,
            Self::Term => 15,
            Self::Rtmin => 34,
        }
    }

    /// The default disposition from `signal(7)`. The fault signals and `SIGABRT` dump core by
    /// default. HATOS writes no core file, so the process ends by the signal without a core. The
    /// rest terminate the process.
    #[must_use]
    pub const fn default_action(self) -> DefaultAction {
        match self {
            Self::Ill | Self::Trap | Self::Abrt | Self::Bus | Self::Fpe | Self::Segv => {
                DefaultAction::Core
            }
            Self::Hup
            | Self::Int
            | Self::Kill
            | Self::Usr1
            | Self::Usr2
            | Self::Alrm
            | Self::Term
            | Self::Rtmin => DefaultAction::Term,
        }
    }
}

/// The default action of a signal when no handler is installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultAction {
    /// Terminate the process by the signal, with a core dump in Linux.
    Core,
    /// Terminate the process by the signal, without a core dump.
    Term,
}

/// The fault kind written to the failure record (`data-model.md`, Failure record).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// Address not mapped, or an address that is misaligned or has no physical backing.
    BadAddress,
    /// The mapping exists but forbids the access, or a protection key forbids it.
    Protection,
    /// The instruction cannot be executed.
    IllegalInstruction,
    /// An arithmetic exception.
    Arithmetic,
    /// A breakpoint or trap that asks the process to stop.
    Abort,
    /// A stack-segment fault.
    Stack,
    /// A signal that is not a fault, which ended the process by its default action (K26).
    Killed,
}

impl Cause {
    /// The text used in the failure record.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BadAddress => "bad address",
            Self::Protection => "protection",
            Self::IllegalInstruction => "illegal instruction",
            Self::Arithmetic => "arithmetic",
            Self::Abort => "abort",
            Self::Stack => "stack",
            Self::Killed => "killed",
        }
    }
}

/// What a user-mode CPU fault becomes: the values of the `siginfo_t` and the failure record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    /// The signal to deliver to the faulting thread.
    pub signal: Signal,
    /// The `si_code` value.
    pub si_code: i32,
    /// The `si_addr` value. `None` means the signal carries no address; `Some(0)` is a
    /// `NULL` address that Linux reports explicitly.
    pub si_addr: Option<u64>,
    /// The failure-record cause.
    pub cause: Cause,
}

impl Fault {
    /// `SIGBUS` for a file-backed mapping fault: `BUS_ADRERR` for an access past EOF, or
    /// `BUS_OBJERR` for a backing-file read error (#465).
    #[must_use]
    pub const fn bus(si_code: i32, fault_address: u64) -> Self {
        Self {
            signal: Signal::Bus,
            si_code,
            si_addr: Some(fault_address),
            cause: Cause::BadAddress,
        }
    }

    /// The default action for this fault's signal.
    #[must_use]
    pub const fn default_action(&self) -> DefaultAction {
        self.signal.default_action()
    }
}

/// Map a CPU exception raised in user mode to the signal Linux x86 would deliver.
///
/// `error_code` is the CPU's error code, used only for `#PF`. `fault_address` is CR2 for `#PF`
/// and ignored otherwise. `pc` is the faulting instruction address. Returns `None` for a kernel
/// fault (`from_user` false) and for a vector that has no user signal in the table above.
#[must_use]
pub const fn classify_exception(
    vector: u8,
    error_code: u64,
    fault_address: u64,
    pc: u64,
    from_user: bool,
) -> Option<Fault> {
    if !from_user {
        return None;
    }
    let fault = match vector {
        VECTOR_DIVIDE => Fault {
            signal: Signal::Fpe,
            si_code: FPE_INTDIV,
            si_addr: Some(pc),
            cause: Cause::Arithmetic,
        },
        VECTOR_OVERFLOW => Fault {
            signal: Signal::Segv,
            si_code: SI_KERNEL,
            si_addr: None,
            cause: Cause::Arithmetic,
        },
        VECTOR_BOUND | VECTOR_INVALID_TSS | VECTOR_GENERAL_PROTECTION => Fault {
            signal: Signal::Segv,
            si_code: SI_KERNEL,
            si_addr: None,
            cause: Cause::Protection,
        },
        VECTOR_BREAKPOINT => Fault {
            signal: Signal::Trap,
            si_code: SI_KERNEL,
            si_addr: None,
            cause: Cause::Abort,
        },
        VECTOR_INVALID_OPCODE => Fault {
            signal: Signal::Ill,
            si_code: ILL_ILLOPN,
            si_addr: Some(pc),
            cause: Cause::IllegalInstruction,
        },
        VECTOR_SEGMENT_NOT_PRESENT => Fault {
            signal: Signal::Bus,
            si_code: SI_KERNEL,
            si_addr: None,
            cause: Cause::BadAddress,
        },
        VECTOR_STACK_SEGMENT => Fault {
            signal: Signal::Bus,
            si_code: SI_KERNEL,
            si_addr: None,
            cause: Cause::Stack,
        },
        VECTOR_PAGE_FAULT => page_fault(error_code, fault_address),
        VECTOR_ALIGNMENT_CHECK => Fault {
            signal: Signal::Bus,
            si_code: BUS_ADRALN,
            si_addr: Some(0),
            cause: Cause::BadAddress,
        },
        _ => return None,
    };
    Some(fault)
}

/// `SIGBUS` for an access inside a file-backed mapping but beyond the end of its object
/// (contract K1). The virtual-memory layer calls this where Linux returns `VM_FAULT_SIGBUS`.
#[must_use]
pub const fn object_beyond_end(fault_address: u64) -> Fault {
    Fault {
        signal: Signal::Bus,
        si_code: BUS_ADRERR,
        si_addr: Some(fault_address),
        cause: Cause::BadAddress,
    }
}

/// `#PF` from the hardware error code alone. The P bit separates an unmapped page (`MAPERR`)
/// from a protection violation (`ACCERR`). Linux also reports `ACCERR` for a page that is
/// not present but whose VMA forbids the access. The virtual-memory layer must make that
/// decision, because this function does not see the mapping.
const fn page_fault(error_code: u64, fault_address: u64) -> Fault {
    let (si_code, cause) = if error_code & PF_PRESENT == 0 {
        (SEGV_MAPERR, Cause::BadAddress)
    } else if error_code & PF_PROTECTION_KEY != 0 {
        (SEGV_PKUERR, Cause::Protection)
    } else {
        (SEGV_ACCERR, Cause::Protection)
    };
    Fault {
        signal: Signal::Segv,
        si_code,
        si_addr: Some(fault_address),
        cause,
    }
}

/// One process-ending fault, as the failure record needs it (`data-model.md`, Failure record).
#[derive(Clone, Copy, Debug)]
pub struct FailureRecord<'a> {
    /// System time in nanoseconds when the fault was taken.
    pub time_ns: u64,
    /// Process id.
    pub pid: u32,
    /// Thread id.
    pub tid: u32,
    /// The process's command name (`comm`), as bytes.
    pub command: &'a [u8],
    /// The fault: signal, cause and address.
    pub fault: Fault,
    /// Instruction address where the fault was taken.
    pub pc: u64,
}

/// Longest command name the record prints. Linux keeps 15 bytes of `comm` plus a NUL.
const COMMAND_LIMIT: usize = 15;

/// Writes one failure-record line, with the fields in `data-model.md` in this order:
/// `time`, `pid`, `tid`, `command`, `signal`, `cause`, `address` and `pc`. The line has no
/// newline. An address is 16 hex digits, as in the kernel's other serial lines, or `-` when
/// the fault has none. A command byte outside `A-Za-z0-9._+-` prints as `?`.
///
/// # Errors
/// Returns the writer's error. It never fails on its own.
pub fn write_failure_record(
    out: &mut impl core::fmt::Write,
    record: &FailureRecord<'_>,
) -> core::fmt::Result {
    write!(
        out,
        "HATOS failure: time={} pid={} tid={} command=",
        record.time_ns, record.pid, record.tid
    )?;
    for &byte in record.command.iter().take(COMMAND_LIMIT) {
        let printable = byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-');
        out.write_char(if printable { char::from(byte) } else { '?' })?;
    }
    write!(
        out,
        " signal={} {} cause=\"{}\" address=",
        record.fault.signal.number(),
        record.fault.signal.name(),
        record.fault.cause.as_str()
    )?;
    match record.fault.si_addr {
        Some(address) => write!(out, "{address:016x}")?,
        None => out.write_str("-")?,
    }
    write!(out, " pc={:016x}", record.pc)
}

/// Writes the diagnostic line that follows a fatal fault: the mapping that holds the
/// faulting instruction, as `region=<start>-<end> prot=<r><w><x>`, or `region=none`. It is
/// not a contract line. A reader with the library's ELF headers turns the region start into
/// the load base, which locates the instruction in the library. The line has no newline.
///
/// # Errors
/// Returns the writer's error. It never fails on its own.
pub fn write_fault_map(
    out: &mut impl core::fmt::Write,
    pid: u32,
    pc: u64,
    region: Option<(u64, u64, u64)>,
) -> core::fmt::Result {
    write!(out, "HATOS fault map: pid={pid} pc={pc:016x} ")?;
    match region {
        Some((start, end, prot)) => write!(
            out,
            "region={start:016x}-{end:016x} prot={}{}{}",
            if prot & 1 != 0 { 'r' } else { '-' },
            if prot & 2 != 0 { 'w' } else { '-' },
            if prot & 4 != 0 { 'x' } else { '-' },
        ),
        None => out.write_str("region=none"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Page-fault error-code bits, Intel SDM Vol. 3A, section 6.15.
    const PF_P: u64 = 1 << 0;
    const PF_W: u64 = 1 << 1;
    const PF_U: u64 = 1 << 2;
    const PF_PK: u64 = 1 << 5;

    const USER_PC: u64 = 0x0000_0040_0000_1000;
    const FAULT_ADDR: u64 = 0x0000_0000_0000_0010;

    fn user(vector: u8, error_code: u64) -> Option<Fault> {
        classify_exception(vector, error_code, FAULT_ADDR, USER_PC, true)
    }

    #[test]
    fn signal_numbers_are_linux_values() {
        // arch/x86/include/uapi/asm/signal.h
        assert_eq!(Signal::Ill.number(), 4);
        assert_eq!(Signal::Trap.number(), 5);
        assert_eq!(Signal::Bus.number(), 7);
        assert_eq!(Signal::Fpe.number(), 8);
        assert_eq!(Signal::Segv.number(), 11);
    }

    #[test]
    fn si_codes_are_linux_values() {
        // include/uapi/asm-generic/siginfo.h
        assert_eq!(SI_KERNEL, 0x80);
        assert_eq!(SEGV_MAPERR, 1);
        assert_eq!(SEGV_ACCERR, 2);
        assert_eq!(SEGV_PKUERR, 4);
        assert_eq!(ILL_ILLOPN, 2);
        assert_eq!(FPE_INTDIV, 1);
        assert_eq!(BUS_ADRALN, 1);
        assert_eq!(BUS_ADRERR, 2);
    }

    #[test]
    fn divide_error_is_sigfpe_intdiv_at_the_instruction() {
        let fault = user(VECTOR_DIVIDE, 0).expect("a user divide error is a signal");
        assert_eq!(fault.signal, Signal::Fpe);
        assert_eq!(fault.si_code, FPE_INTDIV);
        assert_eq!(fault.si_addr, Some(USER_PC));
        assert_eq!(fault.cause, Cause::Arithmetic);
    }

    #[test]
    fn invalid_opcode_is_sigill_at_the_instruction() {
        let fault = user(VECTOR_INVALID_OPCODE, 0).expect("a user #UD is a signal");
        assert_eq!(fault.signal, Signal::Ill);
        assert_eq!(fault.si_code, ILL_ILLOPN);
        assert_eq!(fault.si_addr, Some(USER_PC));
        assert_eq!(fault.cause, Cause::IllegalInstruction);
    }

    #[test]
    fn read_of_unmapped_page_is_segv_maperr_at_the_fault_address() {
        let fault = user(VECTOR_PAGE_FAULT, PF_U).expect("a user #PF is a signal");
        assert_eq!(fault.signal, Signal::Segv);
        assert_eq!(fault.si_code, SEGV_MAPERR);
        assert_eq!(fault.si_addr, Some(FAULT_ADDR));
        assert_eq!(fault.cause, Cause::BadAddress);
    }

    #[test]
    fn write_to_read_only_page_is_segv_accerr() {
        let fault = user(VECTOR_PAGE_FAULT, PF_P | PF_W | PF_U).expect("a user #PF is a signal");
        assert_eq!(fault.signal, Signal::Segv);
        assert_eq!(fault.si_code, SEGV_ACCERR);
        assert_eq!(fault.si_addr, Some(FAULT_ADDR));
        assert_eq!(fault.cause, Cause::Protection);
    }

    #[test]
    fn protection_key_violation_is_segv_pkuerr() {
        let fault = user(VECTOR_PAGE_FAULT, PF_P | PF_PK | PF_U).expect("a user #PF is a signal");
        assert_eq!(fault.si_code, SEGV_PKUERR);
        assert_eq!(fault.cause, Cause::Protection);
    }

    #[test]
    fn general_protection_is_sigsegv_with_si_kernel_and_no_address() {
        let fault = user(VECTOR_GENERAL_PROTECTION, 0).expect("a user #GP is a signal");
        assert_eq!(fault.signal, Signal::Segv);
        assert_eq!(fault.si_code, SI_KERNEL);
        assert_eq!(fault.si_addr, None);
        assert_eq!(fault.cause, Cause::Protection);
    }

    #[test]
    fn breakpoint_is_sigtrap_with_si_kernel_and_no_address() {
        let fault = user(VECTOR_BREAKPOINT, 0).expect("a user #BP is a signal");
        assert_eq!(fault.signal, Signal::Trap);
        assert_eq!(fault.si_code, SI_KERNEL);
        assert_eq!(fault.si_addr, None);
        assert_eq!(fault.cause, Cause::Abort);
    }

    #[test]
    fn alignment_check_is_sigbus_bus_adraln_with_null_address() {
        let fault = user(VECTOR_ALIGNMENT_CHECK, 0).expect("a user #AC is a signal");
        assert_eq!(fault.signal, Signal::Bus);
        assert_eq!(fault.si_code, BUS_ADRALN);
        assert_eq!(fault.si_addr, Some(0));
        assert_eq!(fault.cause, Cause::BadAddress);
    }

    #[test]
    fn stack_segment_fault_is_sigbus_with_stack_cause() {
        let fault = user(VECTOR_STACK_SEGMENT, 0).expect("a user #SS is a signal");
        assert_eq!(fault.signal, Signal::Bus);
        assert_eq!(fault.si_code, SI_KERNEL);
        assert_eq!(fault.si_addr, None);
        assert_eq!(fault.cause, Cause::Stack);
    }

    #[test]
    fn overflow_is_sigsegv_with_si_kernel() {
        let fault = user(VECTOR_OVERFLOW, 0).expect("a user #OF is a signal");
        assert_eq!(fault.signal, Signal::Segv);
        assert_eq!(fault.si_code, SI_KERNEL);
        assert_eq!(fault.si_addr, None);
    }

    #[test]
    fn kernel_mode_faults_are_not_mapped() {
        for vector in [
            VECTOR_DIVIDE,
            VECTOR_BREAKPOINT,
            VECTOR_INVALID_OPCODE,
            VECTOR_GENERAL_PROTECTION,
            VECTOR_PAGE_FAULT,
            VECTOR_ALIGNMENT_CHECK,
        ] {
            assert_eq!(
                classify_exception(vector, PF_P, FAULT_ADDR, USER_PC, false),
                None,
                "vector {vector}"
            );
        }
    }

    #[test]
    fn vectors_without_a_user_signal_are_not_mapped() {
        // NMI, #DB, #NM, #DF, #MF, #MC and #XM.
        for vector in [2, 1, 7, 8, 16, 18, 19] {
            assert_eq!(user(vector, 0), None, "vector {vector}");
        }
    }

    #[test]
    fn every_fault_signal_defaults_to_core() {
        for signal in [
            Signal::Ill,
            Signal::Trap,
            Signal::Bus,
            Signal::Fpe,
            Signal::Segv,
        ] {
            assert_eq!(signal.default_action(), DefaultAction::Core);
        }
    }

    #[test]
    fn a_fault_reports_its_signal_default_action() {
        let fault = user(VECTOR_DIVIDE, 0).expect("a user divide error is a signal");
        assert_eq!(fault.default_action(), DefaultAction::Core);
    }

    #[test]
    fn access_beyond_an_object_is_sigbus_bus_adrerr_at_the_address() {
        let fault = object_beyond_end(FAULT_ADDR);
        assert_eq!(fault.signal, Signal::Bus);
        assert_eq!(fault.si_code, BUS_ADRERR);
        assert_eq!(fault.si_addr, Some(FAULT_ADDR));
        assert_eq!(fault.cause, Cause::BadAddress);
    }

    #[test]
    fn causes_use_the_failure_record_names() {
        assert_eq!(Cause::BadAddress.as_str(), "bad address");
        assert_eq!(Cause::Protection.as_str(), "protection");
        assert_eq!(Cause::IllegalInstruction.as_str(), "illegal instruction");
        assert_eq!(Cause::Arithmetic.as_str(), "arithmetic");
        assert_eq!(Cause::Abort.as_str(), "abort");
        assert_eq!(Cause::Stack.as_str(), "stack");
    }
}

#[cfg(test)]
mod failure_record_tests {
    use super::*;

    const USER_PC: u64 = 0x0000_0040_1700_0000;

    #[test]
    fn signal_names_follow_signal_seven() {
        assert_eq!(Signal::Ill.name(), "SIGILL");
        assert_eq!(Signal::Trap.name(), "SIGTRAP");
        assert_eq!(Signal::Bus.name(), "SIGBUS");
        assert_eq!(Signal::Fpe.name(), "SIGFPE");
        assert_eq!(Signal::Segv.name(), "SIGSEGV");
    }

    #[test]
    fn failure_line_carries_every_data_model_field() {
        // A write to address 0 from user mode: #PF, error code W|U, page not present.
        let fault = classify_exception(VECTOR_PAGE_FAULT, 0b110, 0, USER_PC, true).unwrap();
        let record = FailureRecord {
            time_ns: 1_234,
            pid: 12,
            tid: 13,
            command: b"firefox-esr",
            fault,
            pc: USER_PC,
        };
        let mut line = String::new();
        write_failure_record(&mut line, &record).unwrap();
        assert_eq!(
            line,
            "HATOS failure: time=1234 pid=12 tid=13 command=firefox-esr signal=11 SIGSEGV \
             cause=\"bad address\" address=0000000000000000 pc=0000004017000000"
        );
    }

    #[test]
    fn fault_map_line_names_the_region_that_holds_the_instruction() {
        // Diagnostic line after a fatal fault: the mapping that holds the faulting
        // instruction, with its PROT_* bits as r, w and x.
        let mut line = String::new();
        write_fault_map(
            &mut line,
            11,
            0x0000_0100_1751_36da,
            Some((0x0000_0100_1000_0000, 0x0000_0100_1200_0000, 0b101)),
        )
        .unwrap();
        assert_eq!(
            line,
            "HATOS fault map: pid=11 pc=00000100175136da region=0000010010000000-0000010012000000 prot=r-x"
        );
    }

    #[test]
    fn fault_map_line_says_when_no_region_holds_the_instruction() {
        let mut line = String::new();
        write_fault_map(&mut line, 2, USER_PC, None).unwrap();
        assert_eq!(
            line,
            format!("HATOS fault map: pid=2 pc={USER_PC:016x} region=none")
        );
    }

    #[test]
    fn failure_line_marks_a_fault_without_an_address() {
        // #GP has no faulting address, so the field is a dash rather than zero.
        let fault = classify_exception(VECTOR_GENERAL_PROTECTION, 0, 0, USER_PC, true).unwrap();
        let record = FailureRecord {
            time_ns: 0,
            pid: 2,
            tid: 2,
            command: b"init",
            fault,
            pc: USER_PC,
        };
        let mut line = String::new();
        write_failure_record(&mut line, &record).unwrap();
        assert_eq!(
            line,
            "HATOS failure: time=0 pid=2 tid=2 command=init signal=11 SIGSEGV \
             cause=\"protection\" address=- pc=0000004017000000"
        );
    }

    #[test]
    fn failure_line_keeps_the_command_to_linux_comm_length_and_printable_bytes() {
        let fault = classify_exception(VECTOR_DIVIDE, 0, 0, USER_PC, true).unwrap();
        let record = FailureRecord {
            time_ns: 5,
            pid: 3,
            tid: 3,
            command: b"0123456789abcdefgh",
            fault,
            pc: USER_PC,
        };
        let mut line = String::new();
        write_failure_record(&mut line, &record).unwrap();
        assert!(
            line.contains(" command=0123456789abcde signal=8 SIGFPE "),
            "{line}"
        );

        let odd = FailureRecord {
            command: b"bad name\"\n",
            ..record
        };
        let mut line = String::new();
        write_failure_record(&mut line, &odd).unwrap();
        assert!(line.contains(" command=bad?name?? "), "{line}");
    }
}

#[cfg(test)]
mod signal_death_tests {
    //! Contract K26: a process that ends by a signal it does not handle writes one record, in the
    //! same line as a fault's, with `cause="killed"` and no address.
    use super::*;

    const USER_PC: u64 = 0x0000_0040_1700_0000;

    #[test]
    fn delivered_signals_keep_linux_numbers_and_names() {
        let table = [
            (1, Signal::Hup, "SIGHUP"),
            (2, Signal::Int, "SIGINT"),
            (6, Signal::Abrt, "SIGABRT"),
            (9, Signal::Kill, "SIGKILL"),
            (10, Signal::Usr1, "SIGUSR1"),
            (11, Signal::Segv, "SIGSEGV"),
            (12, Signal::Usr2, "SIGUSR2"),
            (14, Signal::Alrm, "SIGALRM"),
            (15, Signal::Term, "SIGTERM"),
            (34, Signal::Rtmin, "SIGRTMIN"),
        ];
        for (number, signal, name) in table {
            assert_eq!(Signal::from_number(number), Some(signal), "{name}");
            assert_eq!(signal.number(), i32::from(number), "{name}");
            assert_eq!(signal.name(), name);
        }
        // SIGPIPE (13) is not a signal HATOS delivers, and neither is SIGCHLD (17).
        assert_eq!(Signal::from_number(13), None);
        assert_eq!(Signal::from_number(17), None);
    }

    #[test]
    fn default_actions_follow_signal_seven() {
        assert_eq!(Signal::Abrt.default_action(), DefaultAction::Core);
        assert_eq!(Signal::Segv.default_action(), DefaultAction::Core);
        for signal in [
            Signal::Hup,
            Signal::Int,
            Signal::Kill,
            Signal::Usr1,
            Signal::Usr2,
            Signal::Alrm,
            Signal::Term,
            Signal::Rtmin,
        ] {
            assert_eq!(
                signal.default_action(),
                DefaultAction::Term,
                "{}",
                signal.name()
            );
        }
    }

    #[test]
    fn killed_process_writes_one_record_line_without_an_address() {
        let record = FailureRecord {
            time_ns: 77,
            pid: 9,
            tid: 9,
            command: b"firefox-esr",
            fault: Fault {
                signal: Signal::Term,
                si_code: SI_USER,
                si_addr: None,
                cause: Cause::Killed,
            },
            pc: USER_PC,
        };
        let mut line = String::new();
        write_failure_record(&mut line, &record).unwrap();
        assert_eq!(
            line,
            "HATOS failure: time=77 pid=9 tid=9 command=firefox-esr signal=15 SIGTERM \
             cause=\"killed\" address=- pc=0000004017000000"
        );
    }

    #[test]
    fn sigsegv_sent_with_kill_names_the_same_signal_as_a_fault() {
        let record = FailureRecord {
            time_ns: 1,
            pid: 5,
            tid: 5,
            command: b"fixture",
            fault: Fault {
                signal: Signal::Segv,
                si_code: SI_USER,
                si_addr: None,
                cause: Cause::Killed,
            },
            pc: USER_PC,
        };
        let mut line = String::new();
        write_failure_record(&mut line, &record).unwrap();
        assert!(
            line.contains(" signal=11 SIGSEGV cause=\"killed\" address=- pc="),
            "{line}"
        );
        assert_eq!(Cause::Killed.as_str(), "killed");
    }

    #[test]
    fn bus_fault_reports_sigbus_with_code_and_address() {
        let eof = Fault::bus(BUS_ADRERR, 0x0000_0100_0000_2000);
        assert_eq!(eof.signal, Signal::Bus);
        assert_eq!(eof.si_code, BUS_ADRERR);
        assert_eq!(eof.si_addr, Some(0x0000_0100_0000_2000));
        assert_eq!(eof.cause, Cause::BadAddress);
        let io = Fault::bus(BUS_OBJERR, 0x0000_0100_0000_3000);
        assert_eq!(io.signal, Signal::Bus);
        assert_eq!(io.si_code, BUS_OBJERR);
    }
}
