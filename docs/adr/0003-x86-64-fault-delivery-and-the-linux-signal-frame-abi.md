---
number: 3
title: x86-64 fault delivery and the Linux signal-frame ABI
status: accepted
date: 2026-12-15
---

# x86-64 fault delivery and the Linux signal-frame ABI

## Context and Problem Statement

On the x86-64 Rust kernel, a CPU exception raised in user mode that the kernel cannot resolve
stops the whole machine. The gap run for Firefox measured this: a write fault at address 0 in
`firefox-esr` printed `HATOS x86 kernel: exception vector=000000000000000e ...` and halted
(contract K9, [kernel-abi.md](../../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k9-a-browser-fault-is-delivered-to-the-process)).
Contract K1 requires that a user-mode fault ends at most the faulting process. Contract K2
requires that a process can install handlers that receive a Linux x86-64 `siginfo_t` and
`ucontext_t`, and that `rt_sigreturn` restores what the handler left. Firefox installs
SIGSEGV and SIGILL handlers when its first JavaScript runtime starts and aborts if that fails.

How should the kernel turn user-mode CPU faults into signals, and what frame does it push for
a handler? In particular: which signal and `si_code` does each vector produce, what is the
frame layout, and which parts are pure logic that can be tested on the host?

## Decision Drivers

* Stock Linux programs read the standard `siginfo_t` and `ucontext_t` offsets, so the frame
  must match Linux exactly (contract K2, research R2).
* A user fault must not stop the system (K1), and the process must end by its signal when no
  handler is installed.
* The mapping and the frame layout are the parts most likely to be wrong, so they must be
  host-testable without the kernel (`kernel-core` has no `unsafe`).
* The AArch64 kernel's signal-frame code (`kernel_core::sigframe`, the `UserSignalFrame`
  bookkeeping) must keep working unchanged.
* User memory written or read on the signal path is untrusted and must be validated.

## Considered Options

* Linux x86-64 layouts and Linux's vector-to-signal table, as pure logic in `kernel-core`, with
  the IDT glue in `hatos-kernel` (chosen)
* End the process on any fault and deliver no signals
* A HATOS-private frame of 440 bytes with its own field offsets
* Reuse the AArch64 frame types and add x86-64 cases to them

## Decision Outcome

Chosen option: "Linux x86-64 layouts and Linux's vector-to-signal table, as pure logic in
`kernel-core`", because it is the only option that lets Firefox's handlers read the fields they
expect, and it keeps the layout and the mapping in code that the host tests check against the
pinned Linux headers.

The rules that follow:

1. **Mapping.** `kernel-core/src/fault.rs` maps a user-mode vector, error code, fault address
   and instruction address to a signal, `si_code`, `si_addr` and failure-record cause, following
   `arch/x86/kernel/traps.c` and `arch/x86/mm/fault.c`. `#DE` gives SIGFPE/FPE_INTDIV, `#UD`
   gives SIGILL/ILL_ILLOPN, `#PF` gives SIGSEGV with SEGV_MAPERR when the P bit is clear,
   SEGV_ACCERR when it is set and SEGV_PKUERR for a protection-key fault. `#BP` gives SIGTRAP,
   `#AC` gives SIGBUS/BUS_ADRALN, and the general-protection and segment faults give SI_KERNEL
   with no address. Access beyond the end of a file-backed object gives SIGBUS/BUS_ADRERR. Kernel
   faults are not mapped. The vectors that have no user signal here are `#DB`, `#NM`, `#MF`,
   `#XM`, NMI, `#DF` and `#MC`. The virtual-memory layer decides SEGV_ACCERR for a page that is
   not present but whose mapping forbids the access, because the error code alone does not show
   that.
2. **Default action.** Each fault signal defaults to Core in `signal(7)`. HATOS writes no core
   file, so the process ends by its signal and the wait status has no core bit.
3. **Frame.** `kernel-core/src/sigframe.rs` (module `x86_64`) defines `stack_t`, `sigcontext`,
   `ucontext`, `siginfo_t` and `rt_sigframe` as `repr(C)` types, with sizes of 24, 256, 304, 128
   and 440 bytes. The `gregs` indices are the `sigcontext` field order. The frame is placed
   below the red zone on the normal stack and at the top of the alternate stack. Its base is 8
   modulo 16, so that `(rsp + 8)` is 16-byte aligned at handler entry. The FP state follows the
   frame, 64-byte aligned, and `sigcontext.fpstate` points to it.
4. **`rt_sigreturn`.** The frame is parsed as untrusted input. `rip` and `rsp` must be below the
   user address-space limit. `eflags` keeps only the `FIX_EFLAGS` bits, and `IF` is set. `cs` and
   `ss` are forced to RPL 3, as Linux's `COPY_SEG_CPL3` does. `gs` and `fs` are not loaded.
   `SIGKILL` and `SIGSTOP` are removed from the restored mask.
5. **Layering.** The layout, the mapping, the default actions and the frame parse are pure logic
   in `kernel-core`. The IDT entries, the user-stack copy, `rt_sigaction` and the failure-record
   log line are in `hatos-kernel/src/x86_64/`. That glue is not written yet; it is tasks T029 to
   T033 in [tasks.md](../../specs/001-firefox-on-hatos/tasks.md).

### Consequences

* Good, because a handler reads the Linux `siginfo_t` and `ucontext_t` fields that Firefox and
  other stock programs use, and the offsets are checked against the pinned UAPI headers by host
  tests.
* Good, because the mapping and the frame parse are testable on the host. `kernel-core` keeps
  `unsafe_code = "deny"`.
* Good, because the AArch64 `sigframe` bookkeeping is unchanged. Its tests still pass alongside
  the x86-64 module.
* Bad, because the mapping is a table copied from Linux's behaviour. Vectors `#DB`, `#NM`, `#MF`
  and `#XM` are not mapped yet, so a user fault of those kinds still has no signal. `#MF` and
  `#XM` need FPU or MXCSR state that the mapping does not receive. The gaps are listed in the
  module documentation of `kernel-core/src/fault.rs` and in `docs/kernel-build.md`.
* Bad, because the `SEGV_ACCERR` decision for a page that is not present depends on the
  virtual-memory layer, which is not implemented yet.
* Bad, because the XSAVE layout for the FP state is not part of this decision. Only the pointer
  and the 64-byte alignment are fixed here. A handler that needs extended state sees the FXSAVE
  area only until the XSAVE layout is added.
* Bad, because until the glue in `hatos-kernel` lands, user faults still halt the machine
  (K9). Contract K1 is met only when the UEFI fixtures T023 and T024 pass on the Rust kernel.

### Confirmation

* `just check-kernel` runs the host tests in `kernel-core/src/fault.rs` and
  `kernel-core/src/sigframe.rs`. The layout tests check the sizes and offsets against the
  pinned headers `arch/x86/include/uapi/asm/sigcontext.h`, `include/uapi/asm-generic/ucontext.h`,
  `include/uapi/asm-generic/siginfo.h` and `arch/x86/include/asm/sigframe.h`.
* The UEFI fixtures `tests/x86-k1-fault-survive.rs` and `tests/x86-k2-signal-handler.rs`
  (tasks T023 and T024) check the behaviour end to end on the Rust and Linux kernels. They are
  not written yet.
* Review: a change to the mapping or the frame layout must update the test that cites the Linux
  header for that value.

## Pros and Cons of the Options

### Linux x86-64 layouts and the Linux vector table in `kernel-core`

* Good, because stock programs see the Linux frame, and the Linux behaviour is the reference.
* Good, because the logic is pure, host-tested and free of `unsafe`.
* Bad, because the frame carries Linux's quirks, such as the separate `fs` and `gs` slots.

### End the process on any fault, no signals

* Good, because it is the smallest change and removes the halt.
* Bad, because Firefox aborts when it cannot install its SIGSEGV and SIGILL handlers, and
  WebAssembly and crash reporting need real delivery (research R2).

### A HATOS-private frame

* Good, because the layout could be chosen freely.
* Bad, because Firefox reads the standard `ucontext` offsets, so the private layout would not
  work with it.

### Reuse the AArch64 frame types

* Good, because there is less new code.
* Bad, because the AArch64 `UserSignalFrame` describes an AArch64 context (`SPSR`, `ELR`, `SP`).
  Mixing the two would change code that already works, and the x86-64 frame has a different
  shape.

## More Information

* Contract clauses: [K1](../../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k1-a-user-mode-fault-never-stops-the-system),
  [K2](../../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k2-signal-handlers),
  [K5](../../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k5-stack) and
  [K9](../../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k9-a-browser-fault-is-delivered-to-the-process).
* Research: [R2](../../specs/001-firefox-on-hatos/research.md#r2-deliver-process-faults-as-linux-compatible-signals-on-x86-64-adr).
* Plan: [plan.md](../../specs/001-firefox-on-hatos/plan.md), milestone M1, ADR 1 in the list of
  ADRs. The "ADR 1" label there is the working name for this record.
* Issues: #139 (signal delivery) and #445 (Firefox user story).
* Related: [ADR 0002](0002-linux-compatibility-before-c-and-c-reduction-naming-and-provenance.md)
  states that Linux compatibility comes first.
