---
number: 7
title: Per-thread GS base on x86-64
status: accepted
date: 2026-12-16
---

# Per-thread GS base on x86-64

## Context and Problem Statement

WebAssembly runtimes, including the one in Firefox ESR, address their linear memory through the
GS segment (`%gs:` accesses), and they set the base with `arch_prctl(ARCH_SET_GS, addr)`. The
x86-64 kernel refuses that request with `EINVAL` (contract K15, research R14). The Firefox process
then aborts, so the request is the next blocker after the socket and advisory-call fixes.

The kernel already uses the GS mechanism for its own per-CPU data. Each CPU's `IA32_KERNEL_GS_BASE`
points at the `Local` record, which holds the kernel stack top and the CPU index, and the entry
paths reach it with `swapgs` (`x86_64/user.rs`, `syscall_stack!`; `x86_64/parallel.rs`, `finish`).
Any per-thread GS base must therefore coexist with that per-CPU pointer, and it must survive every
switch between threads, including the threads that application processors run from the rendezvous
(`x86_64/parallel.rs`).

How should the kernel save and restore a user GS base per thread, so that user code sees its own
base, the per-CPU pointer is never lost, and the signal frame cannot change the base?

## Decision Drivers

* Firefox's WebAssembly runtime needs `ARCH_SET_GS` and `ARCH_GET_GS` to work (K15, R14).
* The base is per thread: threads of a process have their own bases, and a fork copies the base.
* Application processors run threads from the rendezvous, so the base must travel in the handoff
  (`Transfer` in `x86_64/parallel.rs`), as the FS base already does.
* The kernel's per-CPU pointer must keep working: its `swapgs` pairs must not be disturbed.
* A user request must not be able to make the kernel fault. A non-canonical base is refused.
* The change should not add work to the entry paths that every system call and interrupt takes.

## Considered Options

* Save and restore `IA32_GS_BASE` per thread in the same way as the FS base (chosen)
* Swap GS on every kernel entry and exit, and keep the user GS base in a kernel-side slot
* Let user code set its GS base with `WRGSBASE`, and have the kernel only save it on a switch

## Decision Outcome

Chosen option: "Save and restore `IA32_GS_BASE` per thread in the same way as the FS base",
because it reuses the FS base mechanism and needs no change to the entry assembly, and because
the existing entry code already has the property that makes it correct.

**How the user GS base coexists with the per-CPU pointer.** The kernel's invariant is:

* `IA32_KERNEL_GS_BASE` (`0xC0000102`) holds the address of the CPU's `Local` record. It is read
  only inside a `swapgs` pair: the start and end of `syscall_stack!` and the `finish` path of the
  application processors.
* `IA32_GS_BASE` (`0xC0000101`) holds the current thread's user GS base in all kernel code. The
  system call entry ends its `swapgs` pair with the user value in `IA32_GS_BASE`
  (`syscall_stack!`). The timer and exception entries perform no `swapgs`, so they already run
  with the user value there. The return paths use `iretq` without `swapgs`, so user code resumes
  with `IA32_GS_BASE` as it was left.

The rules that follow:

1. **Context.** `Context` carries `gs_base`. `save_context` reads `IA32_GS_BASE` and
   `restore_context` writes it, as they do for `fs_base`. A fork and a thread creation copy the
   parent's base. An exec resets it to 0 (`exec_child`), as it resets the FS base.
2. **Application processors.** `Transfer` carries `gs`. `post` fills it, and `park` writes
   `IA32_GS_BASE` before the `iretq`. The AP never changes the base itself: user code cannot write
   the base without a system call, and `ap_syscall` restarts system calls on the dispatcher.
3. **Interface.** `arch_prctl(ARCH_SET_GS)` takes a base below `TASK_SIZE_MAX` (`0x7FFF_FFFF_F000`,
   Linux's limit). A higher value returns `EPERM`, as Linux does, and the base is unchanged.
   `arch_prctl(ARCH_GET_GS)` writes the base to the user word and returns `EFAULT` when that
   word is not writable. The validation is pure and host-tested in `kernel-core`.
4. **Signal frames.** The `sigcontext` carries the segment selectors only, and `parse_frame` does
   not load the `fs` and `gs` fields (`kernel-core/src/sigframe.rs`). The base is not in the frame,
   so neither delivery nor `rt_sigreturn` can change it.
5. **User `WRGSBASE`.** The kernel clears `CR4.FSGSBASE` on every CPU, so user code cannot change
   the base without a system call. Any change is then visible to the dispatcher, the only place
   that saves it.

## Considered options in detail

* **Save and restore `IA32_GS_BASE` per thread (chosen).** Reuses the FS base path. Its cost is
  two MSR accesses per switch, the same as the FS base. Its risk is the invariant above. A future
  change that uses a GS-relative access outside a `swapgs` pair would read the user base. The
  invariant is written here and tested by the K15 fixture, which runs threads on the application
  processors.
* **Swap GS on every entry and exit.** This is the Linux approach. It would add `swapgs` to the
  timer and exception entries and store the user base in a kernel slot. That changes every entry
  path and adds a `swapgs` to each one, with no behavior gain for HATOS, because the existing
  invariant already keeps the user base in `IA32_GS_BASE`.
* **User-controlled `WRGSBASE`.** This would let user code set the base without a system call,
  so the kernel would not validate it, and an application processor would lose a value that user
  code changed without a system call. It also needs `CR4.FSGSBASE`, which the kernel does not use.

## Consequences

* Good, because the change reuses the FS base mechanism, and the entry assembly is unchanged apart
  from the `save` and `restore` steps.
* Good, because a thread's base survives every switch, including those on the application
  processors, and a fork copies it.
* Good, because a non-canonical base is refused with `EPERM`, and a bad output word with `EFAULT`,
  so no request can make the kernel fault.
* Bad, because the design depends on the invariant that kernel code does not use GS outside a
  `swapgs` pair. The rule is recorded here and in `docs/kernel-build.md`. It must hold for any new
  entry path.
* Bad, because `ARCH_GET_FS` (`0x1003`) and `ARCH_SET_FS` with a non-canonical value stay as they
  were. This ADR does not change the FS base interface.

## Confirmation

* `tests/x86-k15-gs-base.rs` (contract `k15`, `just smoke-x86-rust-uefi`): sets the base, reads it
  back with `ARCH_GET_GS` and with `%gs:0`, refuses a non-canonical base with `EPERM`, checks two
  threads with different bases across `sched_yield` and preemption, checks that a fork inherits
  the base and an exec clears it, and checks that a signal handler sees the base and that it is
  unchanged after `rt_sigreturn`.
* Host tests in `kernel-core` for the `TASK_SIZE_MAX` limit.
* Review of every change to `save_context`, `restore_context`, `post` and `park`, which must keep
  the base in the same place as the FS base.

## More Information

* Contract K15 in `specs/001-firefox-on-hatos/contracts/kernel-abi.md`; research R14 in
  `specs/001-firefox-on-hatos/research.md`.
* Linux `arch/x86/kernel/process_64.c` (`do_arch_prctl_64`, `TASK_SIZE_MAX` check) for the
  `EPERM` behavior.
* Intel SDM, `IA32_GS_BASE` (`C0000101H`), `IA32_KERNEL_GS_BASE` (`C0000102H`) and `SWAPGS`.
* Related decisions: [0003](0003-x86-64-fault-delivery-and-the-linux-signal-frame-abi.md) for the
  signal frame, [0005](0005-sparse-per-process-address-space.md) for the user window.
