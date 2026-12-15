# Contract: x86-64 kernel behaviour that Firefox depends on

**Reference**: the pinned Linux ABI ([docs/linux-abi-reference.md](../../../docs/linux-abi-reference.md);
x86-64 matrix tracked in #321). Where this contract and Linux differ, Linux wins and this
file is wrong.

The purpose of this contract is Linux application compatibility: stock Linux programs
must see what Linux gives them, so that they run unchanged.

Each clause is checked by one x86 UEFI fixture, which is also run on the Linux fallback
kernel as a control. Clauses K1 to K8 come from the audited research. Clauses added by
the measured gap list are appended as K9 onwards during implementation.

## K1. A user-mode fault never stops the system

- An unresolved CPU exception raised in user mode is converted to a signal for the
  faulting thread: SIGSEGV (bad address or protection), SIGBUS (object-backed access
  beyond the object), SIGILL (invalid opcode), SIGFPE (arithmetic), SIGTRAP (breakpoint).
- With the default disposition the whole process ends. `wait4` in the parent reports
  death by that signal, not a normal exit code.
- Other processes keep running. The kernel writes one failure record
  ([data-model.md](../data-model.md#failure-record)).
- A fault in kernel mode is unchanged by this contract.

## K2. Signal handlers

- `rt_sigaction` accepts a handler for every signal except SIGKILL and SIGSTOP, and
  honours `SA_SIGINFO`, `SA_ONSTACK`, `SA_NODEFER`, `SA_RESTART` and `SA_RESETHAND`.
- A handler installed with `SA_SIGINFO` receives a Linux x86-64 `siginfo_t` and
  `ucontext_t`. For fault signals `si_addr` is the faulting address, `si_code`
  distinguishes unmapped from protected, and `uc_mcontext.gregs` holds every
  general-purpose register including RIP, RSP and RBP.
- `rt_sigreturn` restores the context as the handler left it. A handler may change RIP
  and resume elsewhere.
- A fault while the same signal is blocked, or a fault on the signal stack with no
  space left, ends the process as in K1.

## K3. Address space

- A process may reserve at least 8 GiB of address space with
  `mmap(PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE)` in a single call, and
  hold several such reservations, without consuming memory.
- `mprotect` and `mmap(MAP_FIXED)` inside a reservation commit or decommit pages.
  Memory is consumed when a page is first written.
- An address hint is advisory. `MAP_FIXED_NOREPLACE` fails with `EEXIST` over an
  existing mapping.
- When a process or the system reaches its memory limit, `mmap` or `brk` returns
  `ENOMEM`, or the first touch of an over-committed page ends that process as in K1.
  The system stays responsive.

## K4. Shared memory

- `memfd_create` accepts `MFD_CLOEXEC` and `MFD_ALLOW_SEALING` and returns `EINVAL` for
  flags it does not implement.
- `open("/proc/self/fd/N", O_RDONLY | O_CLOEXEC)` on a memfd returns a new description
  of the same object that cannot be written or mapped writable.
- `mmap(MAP_SHARED)` of a memfd works with `PROT_READ` or `PROT_READ | PROT_WRITE`,
  with or without an address hint, and at a non-zero offset. Writes through one mapping
  are visible through every other mapping of the object, in every process.
- Descriptors pass between processes over `SCM_RIGHTS` and keep these properties.

## K5. Stack

- The initial thread's stack can grow to at least 8 MiB.
- `getrlimit(RLIMIT_STACK)` reports the real limit.
- Overflow raises SIGSEGV as in K1 and K2 and can be handled on an alternate stack.

## K6. Process information

- `/proc/self/fd` is a directory with one entry per open descriptor.
- `/proc/self/task` lists the process's threads.
- `/proc/self/maps`, `/proc/self/stat`, `/proc/self/status`, `/proc/cpuinfo` and
  `/proc/meminfo` exist in Linux format. Fields HATOS cannot supply are zero, not absent.
- `/proc/self/ns/user` does not exist while HATOS has no user namespaces.

## K7. Probes for features HATOS does not have

- `prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, NULL)` returns `EINVAL`.
- `seccomp(2)` returns `ENOSYS`.
- `socket(AF_NETLINK, ...)` and `socket(AF_INET6, ...)` return `EAFNOSUPPORT`.
- Unknown `setsockopt` options return `ENOPROTOOPT`. Options that are safe to ignore
  are accepted; the list is in the implementing change.

## K8. Refused requests are visible

- With the diagnostic boot option set, every system call that returns `ENOSYS`, and
  every `prctl`, `setsockopt`, `ioctl` or `fcntl` request refused as unknown, produces
  one serial log line in the gap-list format
  ([commands.md](./commands.md#gap-list-log-line)).
- Without the option, behaviour is as today.
