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

### Implementation status (T011, x86-64 Rust kernel)

- The option is `hatos.syscall-log=1` on the boot command line
  (`/etc/hatos/x86-cmdline`).
- Implemented: `kind=syscall` for each `ENOSYS`; `kind=option` for `prctl` refused
  with `ENOSYS` or `EOPNOTSUPP`, named `157:0:<option>` (prctl has no level, so the
  level is 0); `kind=path` for `ENOENT` from `open`, `openat`, `stat`, `lstat`,
  `newfstatat`, `access`, `faccessat` and `faccessat2`, with the path encoded as in
  commands.md.
- Not implemented yet: `kind=option` lines for `setsockopt`, `ioctl` and `fcntl`, and
  `kind=fault`. An `ENOSYS` from one of those calls is logged as `kind=syscall` under
  the call's number, not as an option; any other errno from them is not logged. A
  `kind=path` line is not written when the path is not valid UTF-8.
- Each process records at most 128 distinct keys. Refusals of further keys are not
  printed or counted. An `exec` replaces the comm used for new keys; keys already
  reported keep their comm, so each key's lines agree. The count lines are written when
  the process ends, and before `/init exit=` for PID 1.
- Checked by `just smoke-x86-rust-syscall-log`, which runs
  `tests/x86-k8-gap-log.rs` and parses the serial log with `scripts/firefox_gaps.py`.
  The Linux fallback kernel has no such option and does not run this fixture.
- Measured on the Firefox run (T015, run `firefox-esr-153.8.0-r0-rust-headless-1dcee797c265-20261215T232720Z`):
  `firefox-esr` reached the per-process limit, so its list is incomplete. The later
  refusals were not logged. The run also ended at a fault before the process exited, so
  the count lines were never written.

## K9. A browser fault is delivered to the process

- A user-mode fault in one process is delivered to that process as its Linux signal
  (K2), and the system keeps running (K1).
- Measured (T015): after its headless banner, `firefox-esr` (pid 12) took a write page
  fault at address 0 (`pc=0x40175a36da`). The kernel printed
  `HATOS x86 kernel: exception vector=000000000000000e code=0000000000000007 pc=00000040175a36da address=0000000000000000 pid=000000000000000c`
  and stopped the machine. The gap runner stops at that line.
- Tracked by #139 (signal delivery) and #445 (Firefox user story 2).

## K10. Advisory and memory-ordering syscalls do not report `ENOSYS`

- `readahead(2)` (x86-64 187) on a regular file returns `0`. It may do no prefetching,
  because the call is advisory. A bad descriptor returns `EBADF`.
- `membarrier(2)` (x86-64 324) with `MEMBARRIER_CMD_QUERY` returns the mask of commands
  HATOS supports. A command in the mask succeeds, and a command outside it returns
  `EINVAL`.
- Measured: `firefox-esr` was refused both calls with `ENOSYS` (`kind=syscall name=187`
  and `name=324`). The Firefox headless run went on past them. Tracked by #457 and #458.

## K11. `prctl(PR_SET_SECCOMP)` returns the errno K7 specifies

- K7 says `prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, NULL)` returns `EINVAL`.
- Measured: `firefox-esr` was refused option 22 with `ENOSYS` (`kind=option name=157:0:22`).
  The gap line does not record the arguments, so it is not known whether Firefox made the
  K7 call. Until that is known, the measurement and K7 disagree.
- This clause concerns the errno only. The sandbox itself is out of scope (R13). Tracked
  by #326.

## K12. Per-process procfs files exist in Linux format

- K6 says `/proc/self/stat` and `/proc/self/task/<tid>/stat` exist in Linux format.
- Measured: `firefox-esr` got `ENOENT` for `/proc/self/stat` and `/proc/self/task/17/stat`.
  This contradicts K6.
- `/proc/self/ns/user` returns `ENOENT`, which K6 states is correct.
- Tracked by #101.

## Gap-list scope for K9 to K12

- Only `firefox-esr` entries were triaged for these clauses. Other processes in the same
  run were refused other requests: the COSMIC probe (`/dev/dri/renderD128`,
  `/proc/bus/input/devices`), PID 1 (`/root`, `/run/user/0`), dbus-daemon and seatd
  sockets, and the greeter (`/proc/self/cgroup`). Those entries are in the gap JSON and
  are not clauses here. They are not Firefox's gaps.
- Not kernel gaps: 121 library search misses across 41 library names. The musl loader
  searches `/lib`, `/usr/local/lib` and `/usr/lib/firefox-esr` before it finds the library
  in the payload's `/usr/lib`. One optional read of `/etc/ld-musl-x86_64.path` also
  misses. The run loaded every library: it printed its headless banner.
