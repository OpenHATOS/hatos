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

### Implementation status (T034, x86-64 Rust kernel)

- Met: the stack commits 64 KiB at `execve` and grows on fault inside a 1 GiB `PROT_NONE`
  reservation, up to the soft `RLIMIT_STACK`, with a 256-page guard gap below the reservation
  (`kernel-core/src/stack.rs`, `vm.rs`). `getrlimit` reports 8 MiB soft and unlimited hard, as
  Linux does. `setrlimit` stores both values; a lowered soft limit applies to later growth.
  Overflow past the soft limit or into the guard gap is SIGSEGV.
- Not met: a soft limit above 1 GiB is stored, but growth stops at 1 GiB. Linux grows to the
  soft limit ([#545](https://github.com/OpenHATOS/hatos/issues/545)). The contract's wording
  does not require more than 8 MiB.
- Fixture: `tests/x86-k5-stack.rs`, with the failure records `[11, 11]` checked by
  `scripts/smoke-x86-rust-uefi.py`. It passes on the Linux control as well
  ([results](../../../docs/x86-linux-abi.md#fixture-controls-k1-k2-k5-k7)). The 256-page guard
  gap is not in the fixture, because Linux does not keep the same guard for an unlimited stack.
  The kernel-core unit tests cover it.
- Heavy fixture: `tests/x86-k5-stack-heavy.rs` (`HATOS_X86_SMOKE_CONTRACT=k5-heavy`, which also
  runs under `HATOS_X86_SMOKE_COSMIC_MEMORY=1`). It covers a 256 KiB and a 2 MiB frame, 1 MiB of
  recursion, pipe I/O with buffers below the committed stack, three 2 MiB pthread stacks, a
  signal raised 24 frames deep, and the same frame and buffer steps after `execve`. It passes on
  the current tree in the default, COSMIC-memory and hardware profiles. It does not reproduce
  the Firefox install stall. [#567](https://github.com/OpenHATOS/hatos/issues/567) remains open.
  Its measurements show no K5 failure. The install is slow because each small read and write
  waits on the emulated NVMe data disk, so the time follows host load. The pre-#546 commit makes
  the same syscalls; its per-call costs were lower in a run at lower host load, which the
  measurements do not separate from load.

## K6. Process information

- `/proc/self/fd` is a directory with one entry per open descriptor.
- `/proc/self/task` lists the process's threads.
- `/proc/self/maps`, `/proc/self/stat`, `/proc/self/status`, `/proc/cpuinfo` and
  `/proc/meminfo` exist in Linux format. Fields HATOS cannot supply are zero, not absent.
- `/proc/self/ns/user` and `/proc/self/ns/mnt` read as links in Linux form, such as
  `user:[4026531837]`. They did not exist before HATOS had these namespaces (#605).

## K7. Probes for features HATOS does not have

- `prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, NULL)` returns `EINVAL`.
- `seccomp(2)` returns `ENOSYS`.
- `socket(AF_INET6, ...)` returns `EAFNOSUPPORT`.
- `socket(AF_NETLINK, ...)` returns `EAFNOSUPPORT`. This is a documented deviation, not a
  Linux behaviour: Linux accepts the call. HATOS refuses it because it has no netlink
  implementation, and Firefox falls back when the call fails. Linux wins in the long run:
  [#103](https://github.com/OpenHATOS/hatos/issues/103) tracks real netlink support, and
  this clause is removed when it lands. The Linux control is expected to differ here.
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
  level is 0); `kind=option` for `setsockopt` refused with `ENOPROTOOPT`, named
  `54:<level>:<option>` (added for K13); `kind=option` for `arch_prctl` refused with
  `EINVAL`, named `158:0:<code>` (the prctl convention; added for K15); `kind=path` for
  `ENOENT` from `open`, `openat`, `stat`, `lstat`, `newfstatat`, `access`, `faccessat`
  and `faccessat2`, with the path encoded as in commands.md.
- Implemented for K20: `kind=process` for each `fork` (57), `clone` (56) or `execve` (59) that the
  kernel refuses, named `<call>:<reason>` and written with the errno the call returned (see K20).
  A refused `clone` that is `ENOSYS` is also logged as `kind=syscall`, as before.
- Implemented for K25: `kind=option` for any errno from `sendmsg` (46, named `46:0:<flags>`),
  `recvmsg` (47, `47:0:<flags>`), `getsockopt` (55, `55:<level>:<option>`, for ENOPROTOOPT) and
  `fcntl` (72, `72:<command>:<argument>`). The name is `kernel_core::gap_log::option_name`.
  The errno is part of the key, so one request that fails with two errnos has two lines.
- Implemented for K29: `kind=option` for `getitimer` (36) and `setitimer` (38) refused with `EINVAL`
  for `ITIMER_VIRTUAL` or `ITIMER_PROF`, named `36:0:<which>` or `38:0:<which>`. A bad timeval for
  `ITIMER_REAL` is `EINVAL` too, and is not logged.
- Implemented for #455: `kind=option` for `ioctl` (16) refused with `ENOTTY`, `EOPNOTSUPP`, or
  `ENOSYS`, named `16:0:<request>` (low 32 bits); `kind=fault` for fatal user-mode faults, named
  by signal number with `result=EFAULT`; `kind=path` for non-UTF-8 paths (percent-encoded from raw
  bytes directly when `read_path` rejects invalid UTF-8 with `EINVAL`, while `ENOENT` applies to
  valid-UTF-8 missing paths that reach filesystem lookup); and a dropped-key counter per process,
  printed on exit as `HATOS gap overflow: pid=<n> comm=<name> dropped=<n>` when any new keys
  exceeded the cap or failed to reserve storage.
- Diagnostic, not a gap line: the first `sendmsg` refusal per descriptor kind prints
  `HATOS rights refusal: pid=<n> fd=<n> file=<kind>` (at most 64 lines), which names the file
  kind that cannot be passed (K25).
- Each process records at most 1024 distinct keys (raised from 128 by #455, because
  the Firefox run reached 128 and hid the rest). Further new keys (or new keys whose storage
  reservation fails) increment the process's dropped counter and are reported via
  `HATOS gap overflow:` on exit. An `exec` replaces the comm
  used for new keys; keys already reported keep their comm, so each key's lines agree. The count
  lines are written when the process ends, and before `/init exit=` for PID 1.
- Checked by `just smoke-x86-rust-syscall-log`, which runs
  `tests/x86-k8-gap-log.rs` and parses the serial log with `scripts/firefox_gaps.py`.
  The Linux fallback kernel has no such option and does not run this fixture.
- Measured on the Firefox run (T015, run `firefox-esr-153.8.0-r0-rust-headless-1dcee797c265-20261215T232720Z`):
  `firefox-esr` reached the per-process limit, so its list is incomplete. The later
  refusals were not logged. The run also ended at a fault before the process exited, so
  the count lines were never written.
- Re-measured (run `firefox-esr-153.8.0-r0-rust-headless-f1ec262c002b-20261216T034722Z`,
  see [research.md R14](../research.md#r14-firefox-is-installed-outside-the-atomic-base-image-as-a-hat-rack-package-adr)):
  the log holds 1525 keys, 736 of them from `firefox-esr`, with no key dropped by the cap.
- The `HATOS fault map:` line written after a user fault is a diagnostic, not a contract
  line. It names the mapped range that holds the faulting instruction, so a binary or
  library offset can be found.

## K9. A browser fault is delivered to the process

- A user-mode fault in one process is delivered to that process as its Linux signal
  (K2), and the system keeps running (K1).
- Measured (T015, first run, before K1 and K2): after its headless banner, `firefox-esr`
  (pid 12) took a write page fault at address 0 (`pc=0x40175a36da`). The kernel printed
  `HATOS x86 kernel: exception vector=000000000000000e code=0000000000000007 pc=00000040175a36da address=0000000000000000 pid=000000000000000c`
  and stopped the machine. The gap runner stops at that line.
- Re-measured (run `...f1ec262c002b-20261216T034722Z`): the fault is delivered. The
  kernel writes `HATOS failure: ... signal=11 SIGSEGV cause="bad address" address=0000000000000000`
  and keeps running. The probe script ends with status 139. The store is the one
  `mozalloc_abort` makes after the WebAssembly runtime's abort (K15). The kernel's
  `HATOS fault map:` line gives the binary offset.
- Tracked by #139 (signal delivery) and #445 (Firefox user story 2).

## K10. Advisory and memory-ordering syscalls do not report `ENOSYS`

- `readahead(2)` (x86-64 187) on a regular file returns `0`. It may do no prefetching,
  because the call is advisory. A bad descriptor returns `EBADF`.
- `membarrier(2)` (x86-64 324) with `MEMBARRIER_CMD_QUERY` returns the mask of commands
  HATOS supports. A command in the mask succeeds, and a command outside it returns
  `EINVAL`.
- Measured: `firefox-esr` was refused both calls with `ENOSYS` (`kind=syscall name=187`
  and `name=324`). The Firefox headless run went on past them. Tracked by #457 and #458.
- Status (x86-64 Rust kernel): implemented. `membarrier` `MEMBARRIER_CMD_QUERY` returns
  the mask `0x1f`. `MEMBARRIER_CMD_GLOBAL` succeeds. The expedited commands return `EPERM`
  until the process registers for them, and succeed after registration. Registration is
  per process: a fork inherits it, and an exec clears it. `MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE`
  and flags return `EINVAL`. `readahead` returns `0` for a regular file, `EBADF` for a
  descriptor that is not open, and `EINVAL` for a pipe. It prefetches nothing. Checked by
  `tests/x86-k10-advisory.rs`. In run `...034722Z` neither call is refused with `ENOSYS`.

## K11. `prctl(PR_SET_SECCOMP)` returns the errno K7 specifies

- K7 says `prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, NULL)` returns `EINVAL`.
- Measured: `firefox-esr` was refused option 22 with `ENOSYS` (`kind=option name=157:0:22`).
  The gap line does not record the arguments, so it is not known whether Firefox made the
  K7 call. Until that is known, the measurement and K7 disagree.
- Status: the kernel returns `EINVAL` for option 22 (K7, `tests/x86-k7-probes.rs`). In run
  `...034722Z` option 22 is not logged at all, so Firefox no longer gets `ENOSYS` for it.
- This clause concerns the errno only. The sandbox itself is out of scope (R13). Tracked
  by #326.

## K12. Per-process procfs files exist in Linux format

- K6 says `/proc/self/stat` and `/proc/self/task/<tid>/stat` exist in Linux format.
- Measured: `firefox-esr` got `ENOENT` for `/proc/self/stat` and `/proc/self/task/17/stat`.
  This contradicts K6.
- `/proc/self/ns/user` returned `ENOENT` in that run, which was correct until #605 added
  user namespaces.
- Status: in run `...034722Z` `/proc/self/stat` is not refused. Other procfs and sysfs
  misses are listed in K16. Tracked by #101.

## K13. AF_UNIX sockets accept `SO_PASSCRED`

- `setsockopt(SOL_SOCKET, SO_PASSCRED, &int, 4)` on an AF_UNIX stream or seqpacket
  socket returns `0`. `getsockopt(SOL_SOCKET, SO_PASSCRED)` reads the value back as
  `0` or `1`.
- An unknown option on an AF_UNIX socket returns `ENOPROTOOPT`, and a descriptor that is
  not a socket returns `ENOTSOCK`.
- `fcntl(F_SETFL, O_NONBLOCK)` is read back by `F_GETFL`.
- Measured: Firefox's crash-reporter channel is `socketpair(AF_UNIX, SOCK_SEQPACKET, 0)`,
  then `setsockopt(SO_PASSCRED)` and `fcntl(F_SETFL, O_NONBLOCK)`. Before this clause the
  `setsockopt` returned `ENOTSOCK`, and Firefox aborted with `can't create crash reporter socketpair()`
  (first run, `pc=0x40175a36da` in libxul). The run `...034722Z` no longer reaches that abort.
- Limit: credential records (`SCM_CREDENTIALS`) are not delivered on receive. The flag is
  kept and read back only.
- Checked by `tests/x86-k13-socket-options.rs` (contract `k13`).

## K14. A receive on a connected AF_UNIX stream waits for the peer

- A `read`, `recv` or `recvmsg` on a connected AF_UNIX stream socket that has no
  `O_NONBLOCK` and no data waits until the peer sends. It returns the data, or `0` when
  the peer has closed, as on Linux. `MSG_DONTWAIT` and `O_NONBLOCK` return `EAGAIN` at once.
- Before this clause these calls returned `EAGAIN` at once, so a child that read before
  its parent wrote failed. `tests/x86-k4-shared-memory.rs` (SCM_RIGHTS between a parent and
  a child) failed for that reason. After the `recv` and `recvmsg` change alone it failed in
  4 of 5 runs. After the `read` change it passed 5 of 5.
- Pipes and datagram sockets are unchanged. Datagram pairs already waited in `recvfrom`.
- Checked by `tests/x86-k14-blocking-receive.rs` (contract `k14`).

## K15. `arch_prctl(ARCH_SET_GS)` and `ARCH_GET_GS` set and read the thread's GS base

- `arch_prctl(ARCH_SET_GS, base)` makes `base` the calling thread's GS base. A `base` at or above
  `TASK_SIZE_MAX` (`0x7ffffffff000`) returns `EPERM` and leaves the base unchanged, as on Linux.
- `arch_prctl(ARCH_GET_GS, out)` writes the base to the user word at `out`. An `out` that is not
  writable returns `EFAULT`.
- Each thread keeps its own base across context switches and on the application processors. A
  fork child inherits the base. An exec clears it. Signal delivery and `rt_sigreturn` leave it
  unchanged.
- `ARCH_GET_FS` (`0x1003`) and the other codes still return `EINVAL`. `ARCH_SET_FS` (`0x1002`) is
  unchanged.
- The gap before K15 (run `...f1ec262c002b-20261216T034722Z`): `kind=option name=158:0:4097
  result=EINVAL pid=11 comm=firefox-esr`. The WebAssembly runtime then aborted and Firefox took
  SIGSEGV at address 0. Run `...b77c933b6c57-20261216T050706Z` no longer logs this refusal, and
  it no longer stops at the abort. See [research.md R14](../research.md#r14-firefox-is-installed-outside-the-atomic-base-image-as-a-hat-rack-package-adr).
- The design is recorded in [ADR 0007](../../../docs/adr/0007-per-thread-gs-base-on-x86-64.md).
- Checked by `tests/x86-k15-gs-base.rs` (contract `k15`), including syscall-free `cpuid`
  APIC-ID-bracketed `%gs` and `%fs` checks proving application-processor handoff without `ap_fault`
  BSP fallback ([#473](https://github.com/OpenHATOS/hatos/issues/473)). See
  [docs/kernel-build.md](../../../docs/kernel-build.md#per-thread-gs-base-contract-k15).
- The effect on Firefox is measured in [research.md R14](../research.md#r14-firefox-is-installed-outside-the-atomic-base-image-as-a-hat-rack-package-adr).

## K16. Procfs, sysfs and device paths Firefox reads (measured; decided per path in K21 to K23)

- Measured `ENOENT` in run `...034722Z` for `firefox-esr` and its children:
  `/proc/11/oom_score_adj`, `/proc/142/statm`, `/proc/142/smaps`, `/proc/self/cgroup`,
  `/proc/sys/crypto/fips_enabled`, `/sys/devices/cpu`, `/sys/devices/system/cpu`,
  `/sys/devices/system/cpu/present`, `/sys/devices/virtual/dmi/id/product_name`,
  `/sys/devices/virtual/dmi/id/product_sku`, `/dev/random`, `/dev/urandom`,
  `/etc/resolv.conf`, `/etc/localtime`, `/etc/os-release` and `/etc/fonts/local.conf`.
- Some of these are expected to be absent on HATOS. `getrandom` is not refused, so Firefox
  has a source of entropy. Whether `/dev/urandom` must exist is not measured.
- Decided per path (x86-64 Rust kernel; implementation and checks in K21 to K23):
  - `/proc/self/cgroup`: implemented as an empty file, because HATOS has no cgroups (`k23`).
  - `/proc/sys/crypto/fips_enabled`: implemented, reads `0\n`, because there is no FIPS mode (`k23`).
  - `/dev/random` and `/dev/urandom` (1:8 and 1:9): implemented as character devices on devtmpfs.
    Reads return bytes from the RDRAND source that `getrandom` uses, so they never block. Writes
    are accepted and discarded. A write on a read-only descriptor is `EBADF` (`k23`).
  - `/proc/self/comm`: implemented (K21). It is not in the measured list but PR_SET_NAME is.
  - `/proc/<pid>/oom_score_adj`, `/proc/<pid>/statm` and `/proc/<pid>/smaps` for a pid other than
    the caller: still `ENOENT`. procfs serves the calling process only (K6). Limit, not done.
  - `/sys/devices/...` and `/sys/devices/virtual/dmi/id/...`: still `ENOENT`. HATOS has no sysfs
    device tree, and `/sys/crypto/fips_enabled` is its only sysfs file. `ENOENT` is the errno for an
    absent path. Limit, not done.
  - `/etc/resolv.conf`, `/etc/localtime`, `/etc/os-release` and `/etc/fonts/local.conf` are image
    content, not kernel behaviour, so they are outside this contract.
- Issues #469 and #470 track this work; the decisions above are the record of the outcome.

## K17. Other requests refused with `ENOSYS` (measured, not triaged)

- In run `...034722Z` the `firefox-esr` process was refused with `ENOSYS`:
  - prctl option 15 (`PR_SET_NAME`, 178 times) and option `1398164801` (`PR_SET_VMA`,
    61 times), option `1499557217` (`PR_SET_PTRACER`) and option 23 (`PR_CAPBSET_READ`).
  - syscalls 7, 24, 60, 86, 88, 93, 95, 99, 140, 202, 229 and 328. The kernel printed its
    `syscall unimplemented=` line for 93, 140, 229 and 328 in the same run. For the others
    the cause of the `ENOSYS` is not triaged.
- `PR_SET_NAME` returning `ENOSYS` is a gap for a Linux-compatible kernel: Linux returns `0`.
- Status (x86-64 Rust kernel):
  - Implemented in K21: prctl `PR_SET_NAME` (15), `PR_GET_NAME` (16) and `PR_SET_VMA` (`0x53564d41`,
    anonymous names only); syscalls `umask` (95), `getrusage` (98), `getpriority` (140),
    `setpriority` (141) and `clock_getres` (229).
  - Implemented in K22: `waitid` (247) and `epoll_pwait` (281, with its sigmask).
  - Implemented in K23: `fchown` (93).
  - Implemented in K28: `fchownat` (260), `fallocate` (285), `gettimeofday` (96), `ioprio_get`
    (252), `prctl` `PR_SET_PTRACER`, and `clone(SIGCHLD, stack)` as fork. `link`, `symlink`,
    `utimensat` and `readlink` were already routed; K28 checks them.
  - Not implemented: the `futex` operations (202), not triaged in K28; the futex decision waits for
    the measured run (see research R14). `chown` (92) and `lchown` (94) were already routed.
  - The remaining list after this change is the R14 re-measurement. Issues #469 and #470 are
    commented, not closed.

## K18. `rt_sigsuspend` waits for a signal; `kill`, `tkill` and `tgkill` deliver to a process or thread

- `rt_sigsuspend` (x86-64 130) reads an 8-byte signal set. A size other than 8 returns `EINVAL`,
  and an unreadable set returns `EFAULT`. The call runs the thread with that set as its mask
  (SIGKILL and SIGSTOP are never blocked) and waits until a signal arrives that is neither blocked
  nor ignored. An alarm or child-exit notice that is due also ends the wait.
- A handler for that signal runs. Its signal frame records the mask from before the call, so
  `rt_sigreturn` restores that mask, and the call returns `-1` with `EINTR`. A signal whose
  default action is to end the process ends it, as K1 describes, and `wait4` reports death by
  that signal.
- An ignored signal that is not blocked does not end the wait. A blocked signal stays pending until
  the mask allows it, and its handler runs when the thread returns from the call that unblocked it.
- `kill`, `tkill` and `tgkill` deliver SIGHUP, SIGINT, SIGABRT, SIGUSR1, SIGUSR2, SIGTERM and
  SIGRTMIN. `tkill` and `tgkill` deliver to the thread they name. Signal 0 checks only that the
  target exists. A process or thread that does not exist returns `ESRCH`. Other signals still
  return `EOPNOTSUPP`, and `kill` still refuses PID 1 with `EPERM`. K26 adds SIGSEGV to the
  signals `kill` delivers.
- Status (x86-64 Rust kernel): implemented. The pure rules (signal sets, `sigprocmask` changes,
  the mask a frame restores, and which pending signals may end a wait) are in
  `kernel-core/src/sigmask.rs` with unit tests. Checked by `tests/x86-k18-sigsuspend.rs`
  (contract `k18`). The gap before K18 (issue #474): Firefox called `rt_sigsuspend` 467,280 times
  in one run, each refused with `ENOSYS` (`syscall unimplemented=0x82`), and `kill` with SIGUSR1
  returned `EOPNOTSUPP`.
- Follow-up improvements (`#478`, `#587`):
  - Nested signal delivery works, including `rt_sigsuspend` called from inside a signal handler.
  - Ignored unblocked signals are discarded at send time and never interrupt `nanosleep`,
    `futex`, `poll`/`epoll`, blocking `read`, `pause`, or `rt_sigsuspend` with `EINTR`.
  - `kill` reports `SI_USER` (0) and `tkill`/`tgkill` report `SI_TKILL` (-6) with sender `si_pid`
    and `si_uid`.
  - `rt_sigpending` (127), `rt_sigtimedwait` (128), and `pause` (34, `#587`) are implemented and
    tested in `k18` and `k29`.
- Limits, not part of this clause:
  - Signals outside `CONTROL_SIGNALS`, `SIGSEGV`, `SIGKILL`, and `SIGSTOP` still return
    `EOPNOTSUPP` from `kill`.

## K19. `pwritev2` (328) writes a vector at an offset, or at the file position when the offset is -1

- `pwritev2(fd, iov, iovcnt, pos_l, pos_h, flags)` (x86-64 328) gathers the `iovcnt` iovecs and
  writes them at byte offset `pos_l` without changing the file position. On x86-64 `pos_h` is
  ignored, as on Linux. A `pos_l` of -1 (all ones) writes at the file's current position and
  advances it, as `writev` does.
- A negative offset other than -1 returns `EINVAL`. Any nonzero `flags` returns `EOPNOTSUPP`, and
  that is checked before the offset. HATOS implements no `RWF_*` flag, so `RWF_NOWAIT`,
  `RWF_APPEND` and the other hints are refused rather than applied.
- An iovec count above 1024 returns `EINVAL`, a null iovec array with a count of 1 or more returns
  `EFAULT`, and a descriptor that is not open returns `EBADF`.
- Status (x86-64 Rust kernel): implemented. The argument rules are in
  `kernel-core/src/vectored.rs` with unit tests. Checked by `tests/x86-k19-pwritev2.rs` (contract
  `k19`), which runs on an anonymous memfd.
- The gap before K19 (run `firefox-esr-153.8.0-r0-rust-headless-b30713ec49a9-20261216T072712Z`):
  `firefox-esr` pid 11 was refused syscall 328 with `ENOSYS` 5,301 times, in a tight loop that
  began after its cache index write. The caller was not identified. See
  [research.md R14](../research.md#r14-firefox-is-installed-outside-the-atomic-base-image-as-a-hat-rack-package-adr).
- Limits, not part of this clause:
  - `pwritev` (296), `preadv` (295) and `preadv2` (327) are still not routed on the x86-64 path.
    The generic syscall module has a `pwritev` that this path does not call.
  - `RWF_*` flags are refused, not applied. `RWF_DSYNC` and `RWF_SYNC` are not durable here.
  - A fork that is refused in a Firefox child is not part of this clause. It is K20.

## K20. A fork is refused only when the live process or task limit is reached

- `fork` (57) and `clone` (56) that create a process or a thread are refused with `EAGAIN` when
  the runnable queue holds `RUNNABLE_LIMIT` tasks, or when the live process groups reach
  `PROCESS_SLOTS`. Exited children that no parent has waited for are not live, so they do not
  count against the live limit. As on Linux, a zombie does not count against the task limit.
- While a vfork child is pending, `fork` and `clone` are still refused with `EAGAIN`. That gate is
  unchanged.
- An exited child is kept until its parent waits for it, so `wait4` and `getpgid` still find it.
  Unreaped exits are held in the kernel heap, one record each, and an exit does not fail for lack of
  a slot.
- Status (x86-64 Rust kernel): implemented. Checked by `tests/x86-k20-fork-zombies.rs` (contract
  `k20`), on the plain x86-uefi build with 32 process slots: twenty children exit unreaped, then
  sixteen live children are forked without a pause, and every fork must succeed.
- The refusal is logged (K8): `kind=process name=57:process-slots result=EAGAIN`, with a
  `HATOS process refusal:` line that gives the counts the refusal was measured against, the first
  time each (call, reason) is refused in a process.
- The cause, measured (issue #481; run `firefox-esr-153.8.0-r0-rust-headless-k20-before-20261216T075619Z`):
  `firefox-esr` pid 151 and pid 467 were refused `fork` with `57:process-slots` `EAGAIN`. At the
  first refusal there were 19 live process groups, 45 unreaped exited children and `PROCESS_SLOTS`
  64, so the old limit was 64 − 45 = 19 and the nineteenth live group was refused. The runnable queue
  held 118 of 512 tasks, no vfork child was pending, and the frame pool was 6 % used. The
  refusal left the child with `MOZ_CRASH(failed to fork)`. The before-fix record is in
  [research.md R14](../research.md#re-measurement-after-the-k20-fix-481).

## K21. Thread names, umask, priority, resource usage and clock resolution

- prctl `PR_SET_NAME` (15) stores the name in the calling task. At most 15 bytes are kept, plus a
  NUL. A longer name is truncated, not refused. A NULL name is `EFAULT`. `PR_GET_NAME` (16) copies
  the 16-byte name, NUL-terminated and zero-padded. `/proc/self/comm` shows the stored name with a
  newline.
- prctl `PR_SET_VMA` (`0x53564d41`) with `PR_SET_VMA_ANON_NAME` (0) checks its arguments. The
  address must be page-aligned (else `EINVAL`). The optional name is read up to 80 bytes (longer is
  `EINVAL`). The range must be mapped (else `ENOMEM`). Other operations are `EINVAL`. Names are
  validated but not stored, so `/proc/<pid>/maps` does not show them.
- `umask` (95) returns the old mask and sets the new one, masked to `0o777`. Creation modes of
  `open`, `openat` (with `O_CREAT`), `mkdir` and `mkdirat` are `mode & ~umask`. The mask is kept per
  task and copied on fork and clone. Processes and threads do not share one `fs_struct` yet, so
  this is a documented limit.
- `getpriority` (140) returns `20 - nice`, the raw kernel encoding. `which` is `PRIO_PROCESS`,
  `PRIO_PGRP` or `PRIO_USER`; any other value is `EINVAL`, and no matching target is `ESRCH`.
  `setpriority` (141) checks the change with `resource::validate_setpriority`, so lowering the
  value needs `CAP_SYS_NICE`. The nice value is stored per task but is not used by the scheduler.
- `getrusage` (98) accepts `RUSAGE_SELF`, `RUSAGE_CHILDREN` and `RUSAGE_THREAD`. Another `who` is
  `EINVAL`, and a NULL buffer is `EFAULT`. The 144-byte result is zero-filled: HATOS does not yet
  account CPU time or memory.
- `clock_getres` (229) reports a resolution of 1 ns for `CLOCK_MONOTONIC`, `CLOCK_MONOTONIC_RAW`,
  `CLOCK_BOOTTIME` and `CLOCK_REALTIME`. Other clocks are `EINVAL`. A NULL `res` is accepted.
- Status (x86-64 Rust kernel): implemented. Checked by `tests/x86-k21-process-state.rs` (contract
  `k21`). The pure logic is in `kernel-core` (`task_name`, `resource`, `procfs`) with unit tests.

## K22. `waitid` reports exited children in `siginfo_t`; `epoll_pwait` takes a sigmask

- `waitid` (247) takes `P_ALL`, `P_PID` or `P_PGID` (id 0 is the caller's group). Any other
  `idtype` is `EINVAL`. Options outside `WNOHANG`, `WSTOPPED`, `WEXITED`, `WCONTINUED` and `WNOWAIT`
  are `EINVAL`, and so is a call with none of `WEXITED`, `WSTOPPED` or `WCONTINUED`.
- An exited child is reported with `SIGCHLD` in `si_signo`, `CLD_EXITED` or `CLD_KILLED` in
  `si_code`, the pid at offset 16, the uid at offset 20 and the status at offset 24. The child is
  then reaped, unless `WNOWAIT` leaves it waitable.
- `WNOHANG` returns 0 and a zeroed record when no child has exited. Without it, the call blocks
  until a child exits. No matching child is `ECHILD`. A NULL `infop` is accepted.
- Limit: `WSTOPPED` and `WCONTINUED` never report. HATOS keeps no stop or continue state.
- `epoll_pwait` (281) with a non-NULL sigmask requires a set size of 8 (else `EINVAL`). The mask is
  installed for the wait and restored on every return, including `EINTR`. A signal that the temporary
  mask unblocks runs its handler and interrupts the wait with `EINTR`. The handler's frame saves the
  caller's mask.
- Status (x86-64 Rust kernel): implemented. Checked by `tests/x86-k22-wait-epoll.rs` (contract
  `k22`). The `epoll_pwait` checks run in a forked child, because `kill` refuses every signal to pid 1
  (EPERM) and the fixture is `/init`. The check was run against two mutants (waitid and the sigmask
  install disabled); each one made the fixture fail.

## K23. `/dev/random`, `/dev/urandom`, procfs entries Firefox reads, and `fchown`

- `/dev/random` (1:8) and `/dev/urandom` (1:9) exist on devtmpfs. Reads return bytes from the RDRAND
  source that `getrandom` uses, and they do not block. Writes are accepted and discarded. A write
  on a read-only descriptor is `EBADF`. `/dev/random` and `/dev/urandom` are both `0666`.
- `/proc/sys/crypto/fips_enabled` reads `0\n`. `/proc/self/cgroup` exists and is empty. HATOS has
  no cgroups.
- `fchown` (93) changes the owner of a regular file or directory descriptor. `-1` leaves an id as it
  is. A read-only mount is `EROFS`, and the volume checks privilege (`EPERM`). `chown` (92) and
  `lchown` (94) were already routed. `fchownat` (260) was not routed here; K28 routes it, with
  `dirfd` resolution.
- Status (x86-64 Rust kernel): implemented. Checked by
  `tests/x86-k23-device-paths.rs` (contract `k23`). The fixture mounts devtmpfs on `/dev` and procfs
  on `/proc` itself, because a contract fixture runs as its own `/init` and the kernel mounts neither.

## K24. A missing `PT_INTERP` is looked up beside the program

- When an ELF program's `PT_INTERP` path does not exist (`ENOENT`), the kernel runs the program with
  an interpreter found beside it. The candidates are tried in this order, and the first regular file
  that exists is used: `<program dir>/<basename>`, then `<program dir>/../lib/<basename>`, where
  `<basename>` is the last component of `PT_INTERP` and `<program dir>` is the directory of the
  program's resolved path. A program directly under `/` gets only `/<basename>`. A program in a
  top-level directory gets no sibling candidate, so `/lib` is never searched.
- The absolute `PT_INTERP` path wins when it exists, and it is the only path tried when it exists.
  Only `ENOENT` for it starts the search.
- A candidate is looked up without following a symbolic link at its final component. A link, or
  anything that is not a regular file, counts as absent. Any other error from a candidate ends the
  `execve` with that error.
- If no candidate exists, `execve` fails with `ENOENT`, as it does today.
- The process's `/proc/self/exe` is the program, not the interpreter.
- The search stops at one directory above the program, and a candidate longer than 4095 bytes is
  skipped. The rules are in [ADR 0008](../../../../docs/adr/0008-interpreter-lookup-beside-the-program-for-relocated-packages.md).
- **Deliberate difference from Linux.** Linux refuses a missing interpreter with `ENOENT` and has no
  fallback. This clause differs from Linux only for a program whose absolute interpreter is missing
  and present beside it or in the sibling `lib`. Programs with an existing interpreter, and programs
  whose interpreter is missing everywhere, behave as on Linux. ADR 0008 is "proposed" until the
  maintainer reviews this difference.
- Status (x86-64 Rust kernel): implemented in `kernel-core/src/interp_search.rs` (host unit tests,
  run by `just check-kernel`) and in `x86_64/user.rs` (`load_interpreter`, `beside_program`) with
  `x86_64/fs.rs` (`interpreter_candidate`). Checked by `tests/x86-k24-interp-fallback.rs` (contract
  `k24`), with helper programs from `tests/x86-k24-interp-helpers.rs`. The fixture's cases are A
  (beside the program), B (sibling `lib`), C (the absolute path wins over a loader beside the
  program), D (missing everywhere), E (a symbolic link beside the program is not followed) and F
  (the directory two levels up is not searched).
- The Linux fallback control does not run this fixture. On Linux cases A, B, E and F fail with
  `ENOENT`, by design (see the deliberate difference above).

## K25. Socket buffer options, and descriptors that are SOCK_SEQPACKET or SOCK_DGRAM sockets

- `getsockopt(SOL_SOCKET, SO_SNDBUF)` and `getsockopt(SOL_SOCKET, SO_RCVBUF)` on an AF_UNIX
  stream, seqpacket or datagram socket, or on an unbound stream socket, return the stored size in a
  4-byte int. A new socket reports `212992` (Linux `wmem_default` and `rmem_default`).
- `setsockopt` with the same options stores what Linux stores: the request is capped at `212992`
  (`wmem_max` and `rmem_max`), then doubled, and the result is never below `4608`
  (`SOCK_MIN_SNDBUF`). A negative request is an unsigned value above the cap. A later
  `getsockopt` returns the stored value. A request of `4096` reads back as `8192`, and a request
  above the cap reads back as `425984`.
- `sendmsg` with `SCM_RIGHTS` may pass a descriptor of an AF_UNIX `SOCK_SEQPACKET` or `SOCK_DGRAM`
  socket, as Linux does. Before K25 the call returned `EOPNOTSUPP`. A packet whose rights reach its
  receiver returns `ETOOMANYREFS`, as a stream does.
- Limit: the other descriptor kinds (for example `inet`, `epoll`, `eventfd`, `timerfd`, `signalfd`,
  `inotify` and `uevent`) still return `EOPNOTSUPP` from `sendmsg`. They are not sent by Firefox's
  IPC in the measured run. `SO_SNDBUFFORCE` and `SO_RCVBUFFORCE` are not implemented. The uevent
  monitor keeps its own buffer rule, unchanged.
- Measured (before this clause, Firefox run `firefox-esr-153.8.0-r0-cosmic-smoke-20261216T111644Z`):
  the content and IPC processes logged `55:1:7` `ENOPROTOOPT` (`getsockopt(SO_SNDBUF)`), which
  Chromium reports as `Unable to determine pipe buffer size`. The run printed 65 `pipe error: Not
  supported` lines, and the first 64 refusals each logged `HATOS rights refusal: ... file=seqpacket`
  (the detail line is capped at 64). So the `EOPNOTSUPP` came from `sendmsg` passing a
  `SOCK_SEQPACKET` descriptor. The flags were `64` (MSG_DONTWAIT, no MSG_NOSIGNAL), which the
  kernel accepts.
- Logger artifact, not a kernel refusal: the `recvmsg` lines with flags `0x40000000`
  (`47:0:1073741824`) that show `EOPNOTSUPP` in run `...111644Z`, and `EINVAL`, `ENOENT` and
  `EUNKNOWN` in run `...112759Z`, were not this call's results. A blocking `recvmsg` that waits
  switches to another thread of the same process, and `restore_context` returns that thread's
  saved result. The K8 check compared only process ids, so it passed the other thread's result
  to this call. The check now compares thread ids (`x86_64/gap_log.rs::observe`). In run
  `...113916Z`, made after that change, no such line appears; the only `47` lines are `EAGAIN`.
  Whether the saved results reach userspace was not measured. The code path is the only evidence.
- Checked by `tests/x86-k25-ipc-sockets.rs` (contract `k25`), which `scripts/smoke-x86-rust-uefi.py`
  runs. The buffer rule is `kernel_core::socket_buffer`, with host unit tests run by
  `just check-kernel`.

## K26. A process that ends by a signal it does not handle writes one failure record

- A process that ends by a signal with its default action writes one failure record line on the
  serial console, in the format of a fault's line (`data-model.md`, Failure record). Its `cause`
  is `killed`, its `address` is `-`, and its `pc` is the instruction the process would resume at.
  The signals are SIGSEGV sent with `kill`, SIGKILL, SIGABRT, SIGTERM, SIGHUP, SIGINT, SIGUSR1,
  SIGUSR2, SIGALRM and SIGRTMIN. A fault that ends the process is recorded as K1 describes.
- `kill`, `tkill` and `tgkill` deliver SIGSEGV as well as the signals K18 lists. SIGSEGV sent by
  `kill` runs the handler that `rt_sigaction` installed for SIGSEGV, and it is blocked and ignored
  as any signal is.
- A process that exits, a handler that runs and returns, and a signal the process ignores write
  no record. `exit` and `exit_group` write no record.
- Status (x86-64 Rust kernel): implemented. The fault and signal names, and the line, are in
  `kernel-core/src/fault.rs` (test module `signal_death_tests`). The record is written by
  `user.rs` (`deliver_pending`) through `signal.rs` (`log_signal_death`). Checked by
  `tests/x86-k26-signal-failure-record.rs` (contract `k26`), which expects the records of SIGSEGV,
  SIGKILL, SIGABRT and SIGTERM in that order and none for the other three children.
- Limits, not part of this clause:
  - A failure record does not name the sender of a `kill` (though `SA_SIGINFO`, `signalfd`, and
    `rt_sigtimedwait` now report `SI_USER`/`SI_TKILL` with sender `si_pid`/`si_uid` for `SIGSEGV`
    sent via `kill`/`tkill`/`tgkill`, `#478`).
  - The `pc` is the instruction at the return from the call that delivered the signal, not the
    instruction that sent it.

## K27. `/proc/<pid>` of other live processes is read-only and readable by any process

- `/proc/<pid>/stat`, `/proc/<pid>/status` and `/proc/<pid>/cmdline` exist for every live process
  and are read-only. Any process may read them, as Linux allows for these files: the mode is
  `0444`, and the read has no permission check.
- A process is live while one of its threads is running or queued, or while it is a vfork parent
  that waits for its child's exec. An exited child that no parent has waited for is not live. Its
  files do not exist, and it is not listed.
- `/proc` lists the pids of the live processes as directories, beside its other entries.
- `cmdline` is the argument vector: each argument followed by a NUL byte. It is the argv of the
  last exec, or the boot argv (`/init`) for pid 1, or the parent's argv for a process that has not
  exec'd since its fork. It is cut at 4096 bytes (`kernel_core::procfs::CMDLINE_LIMIT`). The
  environment is not returned.
- `stat` and `status` of another process have the fields of K6. Its `State` is `S`. Its command,
  parent, thread count, ids, capability sets and `no_new_privs` are supplied. Its virtual size
  (`stat` field 23, `VmSize`) and its open-descriptor count (`FDSize`) are zero, as are the
  memory and counter fields, because HATOS does not report them for another process.
- For the calling process, `/proc/<own pid>/stat` and `status` have the same text as
  `/proc/self/stat` and `/proc/self/status`.
- Status (x86-64 Rust kernel): implemented. The text is in `kernel-core/src/procfs.rs` (tests
  `other_process_tests`). The live set and the argv table are in `user.rs`, and the directories are
  refreshed by `fs.rs` (`refresh_process_directories`) at each `open` and `stat` of a `/proc` path.
  Checked by `tests/x86-k27-proc-other.rs` (contract `k27`): child A is exec'd with arguments,
  `cmdline` matches byte for byte, a child with uid 1000 reads A's files, and after SIGKILL and
  `wait` A's files and its directory entry are gone.
- Limits, not part of this clause:
  - A zombie (exited, not yet reaped) is not listed, where Linux lists it in state `Z`.
  - `cmdline` is the exec-time vector. A process that rewrites its argv memory (`setproctitle`)
    is not seen, where Linux shows the rewritten text.
  - `stat` and `status` are snapshots taken at `open`, and `stat` of a pid file reports size 0.
  - Only an absolute path refreshes the pid directories. A path relative to a directory descriptor,
    and `access`, `readlink` and `faccessat` do not refresh them.
  - `/proc/<pid>/fd`, `/proc/<pid>/maps`, `/proc/<pid>/task` and `/proc/<pid>/environ` are not
    generated for other processes.

## K28. File operations, clock and process calls Firefox makes

- `link` (86) and `linkat` (265) make a hard link. A directory is `EPERM`, an existing new name is
  `EEXIST`, a missing source is `ENOENT`, and a link across mounts is `EXDEV`. Without
  `AT_SYMLINK_FOLLOW`, `linkat` links a final symbolic link itself; with it, the target.
- `symlink` (88) and `symlinkat` (266) make a symbolic link. `readlink` (89) and `readlinkat`
  (267) return the target without a NUL, and a short buffer is filled and truncated. A zero buffer
  and a regular file are `EINVAL`.
- `utimensat` (280) sets the access and modification times. `UTIME_NOW` sets the current time,
  `UTIME_OMIT` leaves that time as it is, and a NULL array sets both to now. A nanosecond field
  that is not below 1e9 (and is not a marker) is `EINVAL`. `AT_SYMLINK_NOFOLLOW` sets the time of a
  symbolic link itself. A NULL path with a descriptor is `futimens`.
- `fallocate` (285, `#540`) with mode 0 reserves unwritten ext4 extents across `[offset, offset + length)`
  and extends the file to `offset + length`; the new bytes read as zeros and `st_blocks` increases.
  `FALLOC_FL_KEEP_SIZE` reserves unwritten ext4 extents without changing `st_size`. When free space
  on ext4 is insufficient, both return `ENOSPC` without modifying `st_size` or `st_blocks` (note:
  reservation accounts for data blocks; splitting an unwritten extent during a later partial write
  may still need one free metadata block for an extent-tree leaf on a full volume).
  `FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE` zeroes partial edge blocks, frees full interior
  blocks on ext4 (`st_blocks` drops while `st_size` stays unchanged), and zeroes the existing range
  in place on memory files and memfds (write-sealed memfds return `EPERM`). The checks run in
  Linux's order:
  - an unknown mode bit, and `PUNCH_HOLE` without `KEEP_SIZE`, are `EOPNOTSUPP`;
  - a descriptor not open for writing is `EBADF`;
  - a pipe is `ESPIPE`, a directory is `EISDIR`, and another object is `ENODEV`;
  - a negative offset or a length of zero or less is `EINVAL`;
  - an offset and length past 16 TiB are `EFBIG`.
  `ZERO_RANGE` and the other modes remain `EOPNOTSUPP`.
- `fchownat` (260) changes the owner and group of a name relative to a directory descriptor.
  `AT_SYMLINK_NOFOLLOW` changes a final symbolic link itself. An empty name is allowed only with
  `AT_EMPTY_PATH`, which changes the object the descriptor names. Any other flag is `EINVAL`, a
  missing name is `ENOENT`, and a relative name from a non-directory is `ENOTDIR`.
- `gettimeofday` (96) writes the realtime clock as a `timeval` with microseconds. Either pointer
  may be NULL; a bad pointer is `EFAULT`. The timezone is zero.
- `ioprio_set` (251, `#541`) and `ioprio_get` (252, `#541`) store a per-task 16-bit I/O priority
  (copied on fork/clone, cleared to `0` on `execve`). `ioprio_set` validates classes/levels
  (`IOPRIO_CLASS_RT` requires `CAP_SYS_ADMIN` or `CAP_SYS_NICE`, `IOPRIO_CLASS_NONE` requires level
  `0`, unknown classes or out-of-range values are `EINVAL`) and checks target UID / permitted
  capabilities (`EPERM`) before updating any matching task (`ESRCH` when no task matches).
  `ioprio_get` with `IOPRIO_WHO_PROCESS` returns the raw stored value (`0` if never set);
  `IOPRIO_WHO_PGRP` and `IOPRIO_WHO_USER` compute each member's effective priority (mapping unset
  tasks to best-effort `(nice + 20) / 5`, which is `16388` at nice `0`) and return the best
  (numerically smallest) value among matching live tasks (`ESRCH` when none match; unknown `which`
  is `EINVAL`).
- `prctl(PR_SET_PTRACER)` (`0x59616d61`) returns `0` for `0`, for `PR_SET_PTRACER_ANY` (-1) and for a
  live pid. A pid that is not live, or another negative pid, is `EINVAL`, as Linux with Yama.
- `prctl(PR_CAPBSET_READ, cap)` (option `23`, `#542`) returns `1` for valid capability numbers
  `0..=40` (`CAP_LAST_CAP`) and `EINVAL` for out-of-range or negative capability numbers, matching
  Linux with a full bounding set.
- `clone(SIGCHLD, stack)` is `fork`: the child is a copy of the caller, and it runs on `stack` when
  `stack` is not zero. The other flag combinations keep their refusals.
- Limits, not part of this clause: stored I/O priorities are not yet used by a block I/O scheduler;
  `PR_SET_PTRACER` records nothing, because HATOS has no ptrace; `PR_CAPBSET_DROP` is not implemented;
  `ZERO_RANGE` and other `fallocate` modes beyond mode 0, `KEEP_SIZE` and `PUNCH_HOLE | KEEP_SIZE`
  are not implemented; `futex` (202) is not in K28.
- Status (x86-64 Rust kernel): implemented. Checked by `tests/x86-k28-fileops.rs` (contract `k28`,
  on an NVMe data volume that holds the ext4 `/data`) and `tests/x86-k28-process.rs` (contract
  `k28-process`). The fixtures were red on the kernel before this clause: `fallocate`, `fchownat`,
  `gettimeofday`, `ioprio_get`, `PR_SET_PTRACER`, `PR_CAPBSET_READ` and `clone(SIGCHLD)` failed, and the hard-link,
  symbolic-link and `utimensat` checks already passed. The pure logic is in `kernel-core`
  (`fallocate`, `ioprio`, `ptracer`, `timeofday`, `cred::fchownat_flags`, `cred::capbset_read`) with unit tests.

## K29. Interval timers: `setitimer`, `getitimer` and `alarm` for `ITIMER_REAL`

- `setitimer(which, new, old)` (38), `getitimer(which, current)` (36) and `alarm(seconds)` (37)
  use the process's real-time timer, `ITIMER_REAL` (`which` 0). Busybox `wget -T 10` and other
  Linux programs call them for timeouts.
- `setitimer` arms the timer for `it_value` and reloads `it_interval` after each expiry; a zero
  `it_interval` makes a one-shot timer. A zero `it_value` disarms the timer, and the interval is
  dropped. The previous value is written to `old` when `old` is not null. A null `new` is an
  all-zero value, which disarms the timer, as Linux accepts it.
- `getitimer` writes the time left to the next expiry and the interval. The time left is cut to
  microseconds.
- `alarm(seconds)` arms a one-shot timer, and zero cancels it. It returns the time that was left,
  in whole seconds rounded up: a microsecond part, however small, adds one second, and less than a
  microsecond is zero.
- An expiry raises SIGALRM for the process. With its default action the process ends, and wait4
  reports death by SIGALRM, with one failure record (K26). A handler runs as K2 describes. A blocking
  call that the signal interrupts returns `EINTR`, as for other signals. An ignored SIGALRM is
  discarded, and the timer still reloads.
- A periodic timer that delivers late moves to the next point on its original grid, so the period
  does not drift. Periods that were missed are not replayed: one expiry is one signal.
- `fork` and `vfork` children start disarmed; a new thread shares the existing process timer
  (`#586`). It is preserved across `execve`, as `alarm(2)` says (maintainer decision 2026-12-19:
  Linux wins).
- `ITIMER_VIRTUAL` (1) and `ITIMER_PROF` (2) are not implemented. `getitimer` and `setitimer` refuse
  them with `EINVAL`, and each refusal is a gap-log line, `kind=option` named `36:0:<which>` or
  `38:0:<which>` (K8).
- `EINVAL` also covers a `tv_usec` outside `0..999999`, a negative `tv_sec` or `tv_usec`, in either
  `it_value` or `it_interval`. A call with such a value changes nothing and is not logged.
- `EFAULT` covers an unreadable `new` (or `current`, for `getitimer`) and an unwritable `old`. The
  write to `old` happens after the timer is set, so a failed write leaves the new value in place.
- These calls do not return `ENOSYS`.
- Status (x86-64 Rust kernel): implemented. The state machine is `kernel_core::itimer::RealItimer`,
  with unit tests for arm, rearm, disarm, the old value, interval reload, catch-up after missed
  periods, and rounding (`just check-kernel`). The kernel side is in `x86_64/user.rs`: the timer
  lives in `PROCESS_ITIMERS` keyed by `tgid` (`#586`), shared across threads of one process, and a
  delivered, discarded or signalfd-read SIGALRM takes the expiry. The fixture
  `tests/x86-k29-itimer.rs` (contract `k29`) checks the delay and the interval, the old values and
  the `getitimer` remainder, `alarm`, cancel, the EINTR of a blocking `read` and `pause` (`#587`),
  per-process timer sharing across threads (`#586`), the fork child, the default action, the exec
  preservation, and the refusals. It does not check the grid and catch-up rules (unit tests do),
  the ignored-SIGALRM reload, or signalfd. It runs in the plain smoke, and the failure record it
  expects is SIGALRM.
- Limits: a process that runs without making a system call takes SIGALRM at its next system call or
  timer tick, as K18 describes. `pause` (34) is implemented (`#587`) and `ITIMER_REAL` is per
  process (`#586`), both checked in `k29`. The timer is not measured in Firefox yet.

## Gap-list scope for K9 to K12

- Only `firefox-esr` entries were triaged for these clauses. Other processes in the same
  run were refused other requests: the COSMIC probe (`/dev/dri/renderD128`,
  `/proc/bus/input/devices`), PID 1 (`/root`, `/run/user/0`), dbus-daemon and seatd
  sockets, and the greeter (`/proc/self/cgroup`). Those entries are in the gap JSON and
  are not clauses here. They are not Firefox's gaps.
- Clauses K13 to K17 are scoped the same way: Firefox's own entries, from run
  `...034722Z` (see [research.md R14](../research.md#r14-firefox-is-installed-outside-the-atomic-base-image-as-a-hat-rack-package-adr)).
- Not kernel gaps: 121 library search misses across 41 library names. The musl loader
  searches `/lib`, `/usr/local/lib` and `/usr/lib/firefox-esr` before it finds the library
  in the payload's `/usr/lib`. One optional read of `/etc/ld-musl-x86_64.path` also
  misses. The run loaded every library: it printed its headless banner.
