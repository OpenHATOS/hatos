# Firefox (x86-64, musl) kernel interfaces vs. the HATOS x86-64 Rust kernel

Scope: which Linux kernel interfaces Firefox (ESR 140 / 2026 release, Alpine-style musl build) uses, and whether the HATOS
x86-64 Rust kernel provides them. Repo evidence is from the worktree at commit `5de6df4` (branch `x86-sigaction-defaults`).
Repo paths below are relative to the repo root. `user.rs` = `kernel/crates/hatos-kernel/src/x86_64/user.rs`,
`fs.rs` = `kernel/crates/hatos-kernel/src/x86_64/fs.rs`.

Method for syscall coverage: the x86 dispatcher is `dispatch()` (user.rs:4840-4946), which falls through to
`remaining_syscall()` (user.rs:5003-5035) and then `credentials_query()` (user.rs:3579-3614). Any number not matched
there returns `-ENOSYS` (user.rs:3603) and logs `HATOS x86 kernel: syscall unimplemented=` on serial (user.rs:5025-5031).
I grepped the match arms for each syscall number below.

Effort scale used throughout: S = days, M = 1-3 weeks, L = 1-2 months, XL = a quarter or more / architectural.

**Summary gap table (read this first; synthesised from the sections below)**

Legend: Y = implemented, P = partial, N = missing (ENOSYS or equivalent). "Start" = needed to start with every sandbox
disabled; "Sandbox" = needed only for the full sandbox.

| Interface (x86-64 nr) | Firefox use | HATOS | Evidence | Needed for | Effort |
|---|---|---|---|---|---|
| **User-mode CPU exceptions -> signals** (#PF, #GP, #UD) | MOZ_CRASH null-write, wasm traps (SIGILL/ud2), wasm bounds (SIGSEGV), stack guard pages | **N: any unresolved user fault halts the whole machine** | `page_fault_handler` ends in `fault(14, ...)` (user.rs:5089-5150); `fault()` prints and calls `super::halt()` (user.rs:5152-5170); #GP/#UD go to the same `fault` (user.rs:5037-5046); docs: "Delivery of hardware faults as SIGBUS or SIGSEGV is still pending" (docs/kernel-build.md:235-237) | **Start** (any crash, assert or stack overflow takes down the OS; wasm needs it to work at all) | L |
| rt_sigaction (13) for SIGILL, SIGFPE, SIGTRAP, SIGUSR1/2, SIGPROF, SIGSYS, SIGRTMIN+n | wasm SIGILL handler (MOZ_CRASH if refused), profiler SIGPROF, sandbox SIGSYS, TSYNC fallback RT signal | **P**: real handlers only for SIGHUP/INT/ABRT/TERM/34, SIGALRM, SIGCHLD, SIGPIPE; SIGSEGV/SIGBUS stored but never delivered; others return `EOPNOTSUPP` for a handler | user.rs:2389-2440 (`_ => ... if action[0] > 1 { return -EOPNOTSUPP }`) | **Start** (SIGILL) / Sandbox (SIGSYS, RT) | M (once fault delivery exists) |
| kill/tgkill/tkill (62/234/200) | profiler sampling (SIGPROF), TSYNC fallback, liveness `tgkill(pid,tid,0)` | **P**: only signals 0, 9, 1, 2, 6, 15, 34; `pid <= 0` (process groups) -> EOPNOTSUPP | user.rs:2197-2207, CONTROL_SIGNALS user.rs:561 | Start (P ok), Sandbox fallback | S-M |
| Per-process address space | libxul + JIT 2044 MiB reservation + wasm 4 GiB+guard reservations | **P: fixed 768 MiB window** (`USER_SIZE`, `x86-desktop-memory`) | user.rs:26-30; docs/x86-mini-pc.md:863-869 | **Start** (JIT reservation is 2044 MiB) | XL |
| mmap (9) MAP_PRIVATE/ANON/FIXED/NORESERVE, PROT_NONE reservations | allocator, JIT, GC chunks | **P**: works inside the window; MAP_NORESERVE is silently stripped; non-archive file mappings are copied whole into private RAM | user.rs:1986-2003, 1893-1984; docs/x86-mini-pc.md:870-873 | Start | (window is the issue) |
| mmap MAP_SHARED of memfd | IPC shared memory | **P**: only with `hint == 0`, `flags == MAP_SHARED` exactly, PROT_READ or PROT_READ|WRITE | user.rs:1991-2001, 1664-1702 | Start | S |
| mmap MAP_SHARED of tmpfs / regular file (`/dev/shm` fallback) | shm_open fallback path | **N** ("Shared mappings of regular filesystem files are still pending") | docs/kernel-build.md:246-247 | Start (if memfd path is rejected, see /proc/self/fd) | M |
| mprotect (10) incl. PROT_EXEC, RW->RX toggles | JIT W^X | **Y** (RWX allowed, no W^X policy; pages must already be mapped) | user.rs:2005-2025, `page_flags` user.rs:1811-1827 | Start | - |
| munmap (11) partial | GC chunk trimming, shm FindFreeAddressSpace | **Y** (page-granular inside window) | user.rs:1871-1891 | Start | - |
| madvise (28) | mozjemalloc purge (MADV_FREE), musl mallocng (MADV_FREE) | **N** (ENOSYS) - Firefox ignores the error, so memory is just not returned | no arm; mozjemalloc ignores return | Start (tolerated) | S |
| mremap (25) | musl `pthread_getattr_np` main-thread stack probe, musl realloc of big blocks | **N** | no arm; musl loop exits on non-ENOMEM errno | Start (degraded: main-thread stack size reads as 4 KiB) | S-M |
| memfd_create (319) | IPC shared memory (preferred) | **P**: MFD_CLOEXEC, MFD_ALLOW_SEALING only; MFD_NOEXEC_SEAL -> EINVAL (Firefox retries without it) | fs.rs:2723-2738 | Start | - |
| fcntl F_ADD_SEALS/F_GET_SEALS incl. F_SEAL_FUTURE_WRITE | memfd freezing | **Y** | fs.rs:4117-4118; memfd.rs SEAL_FUTURE_WRITE const | Start | - |
| `/proc/self/fd/N` reopen O_RDONLY | read-only dup of memfd (probe in parent and GPU) | **N** (/proc has only `self/` (empty), `net/ip`, `cmdline`) | fs.rs:866-872 | **Start** (without it Firefox drops memfd and uses shm_open on /dev/shm, which hits the MAP_SHARED-file gap) | S-M |
| ftruncate (77) | shm sizing | **Y** | user.rs:2999-3001 | Start | - |
| posix_fallocate -> fallocate (285) | shm_open path | **N** (Firefox falls back to ftruncate on EOPNOTSUPP/EINVAL/ENODEV but not ENOSYS; musl posix_fallocate returns the errno) | no arm | Start only on shm_open path | S |
| socketpair (53) AF_UNIX SOCK_STREAM/SEQPACKET + sendmsg/recvmsg SCM_RIGHTS | IPC channels | **Y** | dispatcher user.rs:4874-4876, 4870-4871; SCM_RIGHTS fs.rs:3760, user.rs:3794, 3889; docs/kernel-build.md:171-176, 197-199 | Start | - |
| getpeername (52) on AF_UNIX | misc | **N** for Unix sockets (only inet path handles 52) | unix_socket_call default `_ => -ENOSYS` (user.rs:~4019) | minor | S |
| pipe/pipe2 (22/293), eventfd/eventfd2 (290), epoll (291/233/232/281/441), poll/ppoll (7/271) | event loops, GLib | **Y** (`eventfd` old nr 284, `epoll_create` old nr 213 missing; musl uses new ones) | user.rs:4872-4873, 4837, 4902-4907 | Start | - |
| pselect6 (270), select (23) | some libs | **N** on x86 (AArch64 kernel has it per README:605) | no arm | minor | S |
| futex (202) WAIT/WAKE/REQUEUE/CMP_REQUEUE/BITSET | pthreads, condvars | **Y**; FUTEX_LOCK_PI etc. -> ENOSYS/EOPNOTSUPP (musl probes then falls back); CLOCK_REALTIME only for WAIT_BITSET | user.rs:4425-4475 | Start | - |
| set_robust_list/get_robust_list (273/274) | musl pthread_create / robust mutexes | **N** (musl ignores the result unless robust mutexes are used) | no arm | Start (tolerated) | S |
| clone (56) | pthreads, posix_spawn, sandbox namespace launch | **P**: only musl pthread flags `0x3d0f00` (+CLONE_DETACHED) and `CLONE_VM|CLONE_VFORK|SIGCHLD`; everything else ENOSYS | user.rs:1179-1180, 1227-1235 | Start (Y for these), Sandbox (N: CLONE_NEWUSER etc.) | - / XL |
| fork (57), execve (59), wait4 (61) | child processes (plain `fork()` when no namespaces) | **Y** | user.rs:4927-4930 | Start | - |
| clone3 (435), waitid (247), pidfd_open (434) | newer libs; not needed by musl | **N** | no arms | probably not | S each |
| Process / task limits | Firefox parent ~60-100 threads + 4-8 content processes + GPU/RDD/socket/utility | **P**: 64 process slots (desktop), 512 runnable tasks (cosmic), 512 fds/process (cosmic) | user.rs:741-752; fs.rs:130-134 | Start (tight) | S to raise; M if memory-bound |
| Scheduling of separate processes | multi-process browser | **P**: "Threads of different processes do not run simultaneously"; one process mapped at a time | docs/kernel-build.md:280-286 | Start (works, slow) | XL |
| sched_getaffinity (204) | CPU count (musl sysconf) | **Y** | user.rs:4341-4360 | Start | - |
| sched_setaffinity (203), getcpu (309), sched_getscheduler/param (143-145), get/setpriority (140/141) | thread priority hints | **N** (Firefox tolerates failures) | no arms | nice-to-have | S |
| getrandom (318) | NSS, JS, hashing | **Y** (RDRAND; ENOSYS if CPU lacks RDRAND) | user.rs:4904; docs/kernel-build.md:306-307 | Start | - |
| clock_gettime (228), clock_nanosleep (230), nanosleep (35) | timers | **Y** | user.rs:4894-4899 | Start | - |
| clock_getres (229) | TimeStamp init | **N** | no arm | Start (probably tolerated) | S |
| timerfd_create/settime/gettime (283/286/287) | GLib / event loops | **Y** | user.rs:4861-4863, 4259-4290 | Start | - |
| signalfd/signalfd4 (282/289) | GLib child watch | **P** (only for control, alarm and child-exit signals) | docs/kernel-build.md:369-371 | Start | - |
| timer_create (222-226), setitimer/getitimer (38/36) | profiler (older), some libs | **N** | no arms | profiler only | M |
| rt_sigtimedwait (128), rt_sigsuspend (130), rt_sigpending (127), rt_tgsigqueueinfo (297) | misc, crash helper | **N** | no arms | minor | S-M |
| sigaltstack (131) | wasm/JS handlers use SA_ONSTACK | **Y** | user.rs:2351, 4916; frame layout user.rs:607-622 | Start | - |
| inotify (253-255, 294) | file watching (GIO, fontconfig) | **Y** (create/delete/write events) | user.rs:4723-4734; docs/kernel-build.md:296-301 | Start | - |
| prctl (157) | PR_SET_NAME (thread names), PR_SET_VMA anon names, PR_SET_DUMPABLE, PR_SET_PTRACER, PR_SET_NO_NEW_PRIVS, PR_SET_SECCOMP probe | **P**: only PR_SET/GET_PDEATHSIG (sig 0/9/15), PR_SET/GET_NO_NEW_PRIVS (38/39); everything else ENOSYS | user.rs:3616-3654 | Start (failures tolerated); Sandbox (NO_NEW_PRIVS OK, PR_SET_SECCOMP missing) | S |
| seccomp (317) + SECCOMP_FILTER_FLAG_TSYNC | seccomp-bpf sandbox | **N** | no arm; prctl(22) -> ENOSYS | Sandbox | L (needs a BPF interpreter + SIGSYS delivery) |
| unshare (272), setns (308), CLONE_NEW* | namespaces | **N** | no arms; clone rejects | Sandbox | XL |
| `/proc/self/ns/{user,pid,net,ipc}` | namespace probe | **N** | fs.rs:866-872 | Sandbox | with namespaces |
| `/proc/self/uid_map`, `gid_map`, `setgroups` | user-ns setup | **N** | fs.rs:866-872 | Sandbox | with namespaces |
| chroot (161), capset/capget (125/126) | chroot helper, DropAllCaps | **N** | no arms | Sandbox | M |
| membarrier (324), rseq (334) | not required (musl emulates membarrier with signal 34) | **N** | no arms | optional | S |
| getrlimit/setrlimit/prlimit64 (97/160/302) | RLIMIT_AS, RLIMIT_STACK, RLIMIT_NOFILE, RLIMIT_CORE | **P**: only resource 7 (NOFILE); others EINVAL | user.rs:4950-4999 | Start (SpiderMonkey treats getrlimit failure as unlimited) | S |
| sysinfo (99), getrusage (98), times (100) | memory reporters, telemetry | **N** | no arms | tolerated | S |
| umask (95), link/symlink (86/88/265/266), utimensat (280), fchdir (81), dup3 (292), statx (332), renameat2 (316), close_range (436), fadvise64 (221) | profile directory management (lock symlink `lock -> ip:+pid`), cache, NSS DB | **N** | no arms; docs/x86-mini-pc.md:874 lists link/symlink/utimensat/umask missing | **Start** (profile lock uses `symlink`; falls back to fcntl lock? see Gaps) | S each |
| /proc/self/maps, /proc/self/status, /proc/self/task, /proc/self/stat, /proc/self/smaps, /proc/self/statm, /proc/cpuinfo, /proc/meminfo, /proc/stat | memory reporters, sandbox TSYNC fallback (/proc/self/task), CPU info, crash reporter | **N** | fs.rs:866-872 (only `/self`, `/net/ip`, `/cmdline`); `/proc/self/exe` readlink special case fs.rs:3251-3268; `/proc/self/root` special case fs.rs:1393-1423 | Start (mostly tolerated); Sandbox fallback needs /proc/self/task | M (procfs generator) |
| /sys/devices/system/cpu/* | CPU topology, cache sizes | **N** (sysfs has only class/block, class/net, input, drm) | fs.rs:873-882 | tolerated | S |
| AF_INET TCP/UDP + DNS | browsing | **Y** (SOCK_STREAM/SOCK_DGRAM, plus ICMP datagram) | x86_64/inet.rs:33-40; net/mod.rs:863-893 | Start | - |
| AF_INET6 | IPv6 / dual-stack | **N** (EAFNOSUPPORT) | fs.rs:3611-3645 | Start (Firefox falls back to v4; Happy Eyeballs) | L |
| AF_NETLINK NETLINK_ROUTE | network-change detection | **N** (only NETLINK_KOBJECT_UEVENT = 15; others EAFNOSUPPORT) | fs.rs:3625-3645 | tolerated (monitor thread exits) | M |
| setsockopt: TCP_NODELAY, SO_REUSEADDR, SO_RCVTIMEO/SNDTIMEO | Necko | **P**: only these; everything else ENOPROTOOPT (SO_KEEPALIVE, SO_RCVBUF/SNDBUF, SO_LINGER, IP_TOS, TCP_KEEPIDLE, IPV6_V6ONLY...) | user.rs:3300-3348 | Start (Necko mostly ignores; risk) | S-M |
| sendmmsg/recvmmsg (307/299) | QUIC/HTTP3 (neqo, quinn-udp) | **N** | no arms | HTTP/3 (pref-disable) | S |
| ptrace (101), process_vm_readv (310) | crash reporter (minidump writer) | **N** | no arms | Not needed with crash reporter disabled | L |

**Recommended order of kernel work for "Firefox starts with sandboxing disabled"** (inference, synthesised from the sections below)
1. **User fault → signal delivery, and kill-the-process instead of halt** (L). Without this, any Firefox crash freezes the OS and wasm cannot work.
2. **Accept handlers for all catchable signals** (S), then deliver SIGILL/SIGFPE/SIGSEGV/SIGBUS/SIGTRAP from exceptions and SIGPROF/SIGUSR*/RT signals from `tgkill` (M).
3. **Address space**: either enlarge the per-process virtual window to several GiB with lazy backing (L-XL) or patch `MaxCodeBytesPerProcess` down and disable wasm huge memory (S, Firefox-side patch/prefs).
4. **Shared memory**: `/proc/self/fd/N` read-only reopen for memfds and hinted `MAP_SHARED` mappings (S-M); optionally `/dev/shm` + `MAP_SHARED` tmpfs files + `fallocate` (M).
5. **Small syscalls** (S each): `madvise`, `mremap` (or ENOMEM for the probe), `umask`, `symlink`/`link`/`utimensat`, `dup3`, `fchdir`, `clock_getres`, `sysinfo`, `getrusage`, `set_robust_list` (store and ignore), `prctl(PR_SET_NAME/PR_GET_NAME/PR_SET_DUMPABLE)`, more `prlimit` resources, more `setsockopt` no-ops, `getpeername` on Unix sockets.
6. **Procfs basics** (M): `/proc/self/{fd,task,maps,status,stat}`, `/proc/cpuinfo`, `/proc/meminfo`, `/sys/devices/system/cpu/{online,possible}`.
7. Optional for performance/features: NETLINK_ROUTE (M), AF_INET6 (L), `sendmmsg/recvmmsg` (S), concurrent scheduling of separate processes (XL).

Full sandbox, additionally: seccomp-bpf with TSYNC and SIGSYS (L), user/net/ipc namespaces with uid/gid maps and `/proc/self/ns/*` (XL), `chroot` + capabilities (M), and the `/proc/self/task` + RT-signal TSYNC fallback.

---

## Firefox Linux sandbox requirements (seccomp-bpf, TSYNC, namespaces, chroot, NO_NEW_PRIVS) and how to disable each level

### Takeaway
The full Firefox Linux sandbox needs seccomp-bpf with TSYNC (or a signal-broadcast fallback over `/proc/self/task`),
`prctl(PR_SET_NO_NEW_PRIVS)`, unprivileged user namespaces with PID/NET/IPC namespaces, `/proc/self/{ns,uid_map,gid_map}`,
`chroot` and capabilities. HATOS has only `PR_SET_NO_NEW_PRIVS`; every other piece is missing. Firefox detects the
missing pieces and runs unsandboxed rather than refusing to start, and env vars disable each process type explicitly.

### Cited Findings
- Firefox probes seccomp-bpf with `prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, nullptr)` and treats `EFAULT` (not `EINVAL`) as "available"; TSYNC is probed with `syscall(__NR_seccomp, SECCOMP_SET_MODE_FILTER, SECCOMP_FILTER_FLAG_TSYNC, nullptr)` expecting `EFAULT` — [SandboxInfo.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/security/sandbox/linux/SandboxInfo.cpp)
- Namespace support (`kHasPrivilegedUserNamespaces`) is detected by `access()` on `/proc/self/ns/user`, `pid`, `net`, `ipc`; `kHasUserNamespaces` by `clone(SIGCHLD|CLONE_NEWUSER)` whose child calls `unshare(CLONE_NEWPID)`; result cached in env `MOZ_ASSUME_USER_NS` — [SandboxInfo.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/security/sandbox/linux/SandboxInfo.cpp)
- Env vars read by SandboxInfo: `MOZ_DISABLE_CONTENT_SANDBOX`, `MOZ_DISABLE_GMP_SANDBOX`, `MOZ_PERMISSIVE_CONTENT_SANDBOX`, `MOZ_SANDBOX_LOGGING`, `MOZ_SANDBOX_LOGGING_FOR_TESTS`, `MOZ_FAKE_NO_SANDBOX`, `MOZ_FAKE_NO_SECCOMP_TSYNC`, `MOZ_ASSUME_USER_NS` — [SandboxInfo.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/security/sandbox/linux/SandboxInfo.cpp)
- `SetContentProcessSandbox` returns false when the content sandbox is disabled; `SetRemoteDataDecoderSandbox` and `SetUtilitySandbox` return silently when `kHasSeccompBPF` is unset (or `MOZ_DISABLE_RDD_SANDBOX` is set for RDD). Once a sandbox is actually being applied, failures of `prctl(PR_SET_NO_NEW_PRIVS)` or seccomp install `MOZ_CRASH` — [Sandbox.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/security/sandbox/linux/Sandbox.cpp)
- TSYNC path calls `seccomp(SECCOMP_SET_MODE_FILTER, SECCOMP_FILTER_FLAG_TSYNC | SPEC_ALLOW)`, retrying without SPEC_ALLOW on EINVAL. Without TSYNC, `BroadcastSetThreadSandbox` enumerates `/proc/self/task`, picks a free real-time signal (scanning SIGRTMAX..SIGRTMIN for SIG_DFL), sends it with `tgkill`, waits on a futex, and checks liveness with `tgkill(pid,tid,0)`; unresponsive threads after 10 s crash the process — [Sandbox.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/security/sandbox/linux/Sandbox.cpp)
- A SIGSYS handler (SA_SIGINFO|SA_NODEFER) is installed before the filter; violations are reported and, if `gSandboxCrashOnError`, the process exits; env `MOZ_SANDBOX_CRASH_ON_ERROR` overrides — [Sandbox.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/security/sandbox/linux/Sandbox.cpp)
- Launch-time namespaces: `SandboxLaunch::Configure` does nothing without seccomp-bpf or at level 0; content level ≥1 adds `CLONE_NEWIPC`, ≥4 adds chroot and (level 5, or 4 when graphics OK) `CLONE_NEWNET`; GMP/RDD/Utility add chroot + NEWNET (+NEWIPC except RDD); any flags or chroot add `CLONE_NEWUSER`. `CLONE_NEWPID` is not used here. Without unprivileged user namespaces, `Configure` returns before setting fork flags; with no flags, `Fork()` calls plain `fork()` — [SandboxLaunch.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/security/sandbox/linux/launch/SandboxLaunch.cpp)
- The namespaced fork uses glibc-style `clone()` on a small stack plus `setjmp/longjmp`; the child writes `/proc/self/uid_map`/`gid_map`, denies `setgroups`, then `DropAllCaps()`. The chroot helper is a `ForkWithFlags(CLONE_FS)` process that keeps `CAP_SYS_CHROOT` and calls `chroot("/proc/self/fdinfo")`. Children also get `LD_PRELOAD=libmozsandbox.so` even when namespaces are unavailable — [SandboxLaunch.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/security/sandbox/linux/launch/SandboxLaunch.cpp)
- HATOS: `prctl` implements only options 1, 2, 38, 39 (PDEATHSIG and NO_NEW_PRIVS) and returns ENOSYS for 22 (PR_SET_SECCOMP) — [user.rs:3616-3654](kernel/crates/hatos-kernel/src/x86_64/user.rs); syscall 317 (seccomp), 272 (unshare), 308 (setns), 161 (chroot), 125/126 (capget/capset) have no dispatcher arm — [user.rs:4840-5035](kernel/crates/hatos-kernel/src/x86_64/user.rs)
- HATOS `clone` accepts only the musl pthread flag set `0x003d_0f00` (+`CLONE_DETACHED`) or exactly `CLONE_VM|CLONE_VFORK|SIGCHLD`; anything else (incl. `SIGCHLD|CLONE_NEWUSER`, `CLONE_FS`) returns ENOSYS — [user.rs:1179-1180, 1227-1235](kernel/crates/hatos-kernel/src/x86_64/user.rs)
- HATOS procfs contains only `/self` (empty dir), `/net/ip` and `/cmdline` — [fs.rs:866-872](kernel/crates/hatos-kernel/src/x86_64/fs.rs); docs note `no_new_privs` is retained across exec and honoured — [docs/kernel-build.md:373-377](docs/kernel-build.md)

### Inferences
- On HATOS today, `prctl(PR_SET_SECCOMP)` returns ENOSYS (not EFAULT), so `kHasSeccompBPF` is false, and `access("/proc/self/ns/user")` fails, so namespaces are off. Firefox will therefore run every child unsandboxed and launch them with plain `fork()`+exec — which HATOS supports. Setting the env vars is still recommended to avoid code paths that assume partial sandbox support: `MOZ_DISABLE_CONTENT_SANDBOX=1 MOZ_DISABLE_GMP_SANDBOX=1 MOZ_DISABLE_RDD_SANDBOX=1 MOZ_DISABLE_SOCKET_PROCESS_SANDBOX=1 MOZ_DISABLE_UTILITY_SANDBOX=1` and pref `security.sandbox.content.level=0` (the last two env vars and the pref key were not visible in the fetched files; they are widely documented but I did not verify them against current source — see Gaps).
- Children still get `LD_PRELOAD=libmozsandbox.so`; on musl this needs the dynamic loader to handle LD_PRELOAD, which musl does. No kernel feature is needed for that.
- Full-sandbox effort on HATOS: seccomp-bpf (classic BPF interpreter, per-thread filter state, TSYNC, `SECCOMP_RET_TRAP` -> SIGSYS with siginfo `si_syscall`/`si_arch`, `SECCOMP_RET_ERRNO`) ≈ L; user/net/ipc namespaces with uid_map/gid_map, `/proc/self/ns/*`, `chroot`, capabilities ≈ XL because HATOS has one global mount namespace and credential model ("Every x86 process shares this mount namespace and filesystem root", fs.rs:1421). The full sandbox also depends on signal delivery (SIGSYS, RT signals) which in turn depends on the fault-delivery work below.
- Content sandbox levels 1-3 need only seccomp (+ NEWIPC via user ns); a reasonable intermediate target is seccomp-bpf + TSYNC without namespaces, which Firefox supports (it just skips the namespace/chroot parts).

### Gaps
- Exact current names/locations of `MOZ_DISABLE_SOCKET_PROCESS_SANDBOX` and `MOZ_DISABLE_UTILITY_SANDBOX` and the `security.sandbox.content.level` pref key were not shown in the fetched files (`IsUtilitySandboxEnabled` lives elsewhere; SandboxLaunch's level getter wasn't shown). The firefox-source-docs Linux sandbox page now redirects to source.firefox.dev and returned 404.
- Whether the parent process shows a startup warning / refuses some features when seccomp is missing (e.g. `about:support` "Sandbox" section) was not checked.

## Process / IPC model: fork/clone/posix_spawn, socketpair + SCM_RIGHTS, shared memory, eventfd, epoll, pipes, futex, robust lists, sched_getaffinity, getrandom

### Takeaway
The IPC primitives Firefox needs are mostly present (fork/exec, vfork-style posix_spawn, Unix socketpairs with SCM_RIGHTS,
memfd + seals, eventfd, epoll, pipes, futex, getrandom, sched_getaffinity). The one concrete startup blocker is shared
memory: Firefox's memfd probe in the parent requires reopening `/proc/self/fd/N` read-only, which HATOS lacks, and its
fallback (`shm_open` on `/dev/shm` + `MAP_SHARED` of a tmpfs file) is also unsupported. Process/thread count limits and
the "one process mapped at a time" scheduler are the other structural risks.

### Cited Findings
- Firefox shared memory prefers `memfd_create("mozilla-ipc", MFD_CLOEXEC|MFD_ALLOW_SEALING[|MFD_NOEXEC_SEAL])`, retrying without `MFD_NOEXEC_SEAL` on EINVAL; the probe also verifies that a read-only dup works (in the parent and GPU processes), and if that fails memfd is not used — [SharedMemoryPlatform_posix.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/ipc/glue/SharedMemoryPlatform_posix.cpp)
- For freezable memory on memfd, the read-only fd is produced by reopening `/proc/self/fd/N` (`DupReadOnly`); freezing adds `F_SEAL_GROW|F_SEAL_SHRINK|F_SEAL_SEAL` plus `F_SEAL_FUTURE_WRITE` (retrying without it on EINVAL), and size seals are added at creation (failure non-fatal) — [SharedMemoryPlatform_posix.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/ipc/glue/SharedMemoryPlatform_posix.cpp)
- Without memfd, Firefox uses `shm_open("/org.mozilla.ipc.<pid>.N", O_RDWR|O_CREAT|O_EXCL, 0600)` + immediate unlink, `posix_fallocate` (falling through to `ftruncate` only on EOPNOTSUPP/EINVAL/ENODEV), and a second `shm_open(..., O_RDONLY)` for the frozen handle — [SharedMemoryPlatform_posix.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/ipc/glue/SharedMemoryPlatform_posix.cpp)
- Mapping is `mmap(hint, size, PROT_READ[|PROT_WRITE], MAP_SHARED, fd, offset)` without MAP_FIXED; if a non-null hint isn't honoured it unmaps and fails. Free-space probing uses an anonymous `PROT_NONE` `MAP_NORESERVE|MAP_PRIVATE` mapping, then `munmap`; `Protect` uses `mprotect` — [SharedMemoryPlatform_posix.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/ipc/glue/SharedMemoryPlatform_posix.cpp)
- HATOS `memfd_create` accepts only `MFD_CLOEXEC|MFD_ALLOW_SEALING`, else EINVAL — [fs.rs:2723-2738](kernel/crates/hatos-kernel/src/x86_64/fs.rs); `F_ADD_SEALS`(1033)/`F_GET_SEALS`(1034) are implemented — [fs.rs:4117-4118](kernel/crates/hatos-kernel/src/x86_64/fs.rs); `memfd.rs` defines `SEAL_FUTURE_WRITE` — [memfd.rs:17-22](kernel/crates/hatos-kernel/src/x86_64/memfd.rs)
- HATOS `mmap` only takes the shared path when `hint == 0 && protection in {PROT_READ, PROT_READ|PROT_WRITE} && flags == MAP_SHARED`; memfds are then mapped with `install_shared_mapping`. Any other MAP_SHARED request falls into `private_mmap`, which rejects flags without `MAP_PRIVATE` (EINVAL) — [user.rs:1986-2003, 1664-1702, 1893-1907](kernel/crates/hatos-kernel/src/x86_64/user.rs)
- HATOS docs: "Shared mappings of regular filesystem files are still pending"; "A memfd cannot shrink or move its storage to grow while it is mapped" — [docs/kernel-build.md:244-247](docs/kernel-build.md); "A writable `MAP_SHARED` file mapping is rejected" — [docs/x86-mini-pc.md:870-873](docs/x86-mini-pc.md)
- HATOS `/dev/shm` is not created by devtmpfs and is not in `config/fstab` (only `/tmp` tmpfs) — [fs.rs:883-900](kernel/crates/hatos-kernel/src/x86_64/fs.rs), [config/fstab](config/fstab)
- HATOS supports `socketpair` (53), `sendmsg`/`recvmsg` (46/47) with `SCM_RIGHTS`; docs describe fd passing over Unix seqpacket and stream sockets — [user.rs:4870-4876, 3794](kernel/crates/hatos-kernel/src/x86_64/user.rs), [docs/kernel-build.md:171-176, 197-199](docs/kernel-build.md). README still lists "SCM_RIGHTS" among known open gaps for the AArch64 kernel — [README.md:619](README.md)
- HATOS `fork` (57) copies the private image; `clone(CLONE_VM|CLONE_VFORK|SIGCHLD)` serves musl `posix_spawn`; `execve` supports a dynamic interpreter — [docs/kernel-build.md:263-270](docs/kernel-build.md), [user.rs:1227-1273](kernel/crates/hatos-kernel/src/x86_64/user.rs)
- musl `_Fork` uses `SYS_fork` on x86-64 when defined, and `pthread_create` calls `SYS_set_robust_list` (result ignored) — local musl source `src/process/_Fork.c:35-38`, `src/thread/pthread_create.c:161` (zig 0.15.2 bundled musl at `/mnt/storage/projects/hatos/build/toolchains/zig-x86_64-linux-0.15.2/lib/libc/musl/src/`)
- HATOS futex: WAIT/WAKE (0/1), REQUEUE/CMP_REQUEUE (3/4), WAIT_BITSET/WAKE_BITSET (9/10); FUTEX_CLOCK_REALTIME only with WAIT_BITSET; PI ops are explicitly refused ("musl probes FUTEX_LOCK_PI before enabling priority inheritance") — [user.rs:4425-4475](kernel/crates/hatos-kernel/src/x86_64/user.rs)
- HATOS has no arm for 273/274 (set/get_robust_list) — [user.rs:4840-5035](kernel/crates/hatos-kernel/src/x86_64/user.rs)
- HATOS limits: `PROCESS_SLOTS` 64 with `x86-desktop-memory` (32 otherwise); `RUNNABLE_LIMIT` 512 with `x86-cosmic-memory`, 256 desktop, 64 otherwise; `FD_LIMIT` 512 (cosmic) or 128 — [user.rs:741-752](kernel/crates/hatos-kernel/src/x86_64/user.rs), [fs.rs:130-134](kernel/crates/hatos-kernel/src/x86_64/fs.rs). "Threads share their process slot and count toward the ... runnable limit" — [docs/kernel-build.md:248-252](docs/kernel-build.md)
- HATOS scheduling: "The kernel maps one process at a time ... Threads of different processes do not run simultaneously" — [docs/kernel-build.md:280-286](docs/kernel-build.md)
- HATOS `getrandom` uses RDRAND and returns ENOSYS on CPUs without it — [docs/kernel-build.md:306-307](docs/kernel-build.md); `sched_getaffinity` reports started CPUs (up to 64) — [user.rs:4341-4360](kernel/crates/hatos-kernel/src/x86_64/user.rs), [docs/kernel-build.md:275-279](docs/kernel-build.md)
- HATOS `kill`/`tgkill` accept only signals 0, 9 and the control set {1,2,6,15,34}; `kill(pid<=0)` returns EOPNOTSUPP — [user.rs:2197-2207, 561](kernel/crates/hatos-kernel/src/x86_64/user.rs)

### Inferences
- Startup path for shared memory on HATOS today: `memfd_create` succeeds, but the parent's read-only-dup probe (open `/proc/self/fd/N`, O_RDONLY) fails → `HaveMemfd()` false → `shm_open` path → `/dev/shm` does not exist (ENOENT) and even if mounted as tmpfs, `posix_fallocate` returns ENOSYS (no fallocate arm, and Firefox only falls back on EOPNOTSUPP/EINVAL/ENODEV) and `MAP_SHARED` of a tmpfs file is rejected. So shared memory allocation fails and IPC cannot start. **Cheapest fix (S-M):** make `open("/proc/self/fd/N", O_RDONLY)` return a new read-only open file description for the same memfd (and make the shared mmap path honour read-only memfd descriptors and non-null hints). Alternative (M): implement MAP_SHARED for tmpfs files + `fallocate` and mount `/dev/shm`.
- `MOZ_SHM_NO_SEALS` env var exists but does not bypass the read-only dup probe, so it does not help.
- A multi-process Firefox will work functionally on the one-process-at-a-time scheduler but every IPC round trip forces a full address-space switch; the 768 MiB windows are per process, so this is a performance, not correctness, issue. Configure `dom.ipc.processCount=1`/`fission.autostart=false` to reduce process count; 64 process slots is enough for that.
- Thread budget: a typical Linux Firefox parent runs ~60-100 threads and each content process ~25-40 (general knowledge, not verified here). 512 runnable tasks covers a parent + a few content processes, but the 64-task limit of non-cosmic builds does not. The 512-fd ceiling is plausible for the parent but could be hit with many tabs (Firefox raises RLIMIT_NOFILE itself).
- Robust futex lists and PI futexes are not needed by Firefox on musl (musl falls back). `membarrier` is emulated by musl via signal broadcast (`src/linux/membarrier.c`) using signal 34, which HATOS supports.

### Gaps
- Whether the fork server (`MOZ_FORKSERVER`) is enabled by default on Linux in ESR 140 was not verified; if so it forks from a process with libxul loaded, which on HATOS copies that process's touched private pages.
- Exact Firefox thread counts on Linux were not measured.
- How Firefox's child-process watcher reaps children (SIGCHLD handler vs `waitpid` polling vs pidfd) in current source was not checked; HATOS supports SIGCHLD handlers and wait4 but not `pidfd_open` (434) or `waitid` (247).

## JIT and memory: mmap/mprotect PROT_EXEC, MAP_NORESERVE reservations vs the 768 MiB address space, madvise, guard pages, SIGSEGV/SIGBUS/SIGILL handlers, sigaltstack, rseq, membarrier

### Takeaway
This is where Firefox and HATOS collide hardest. SpiderMonkey reserves **2044 MiB** of executable address space at
JS init on x86-64 and fails `JS_Init` if the reservation fails; HATOS gives each process only a 768 MiB window. Wasm
installs SIGSEGV **and SIGILL** handlers (and `MOZ_CRASH`es if `sigaction` fails); HATOS refuses a SIGILL handler with
EOPNOTSUPP and, worse, any unresolved user-mode page fault, #GP or #UD halts the entire machine instead of signalling the
process. mprotect/PROT_EXEC and sigaltstack themselves are fine.

### Cited Findings
- `MaxCodeBytesPerProcess = 2044 * 1024 * 1024` on 64-bit (140 MiB on 32-bit), described as a JIT-spraying limit — [ProcessExecutableMemory.h](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/js/src/jit/ProcessExecutableMemory.h)
- The reservation is a single `MozTaggedAnonymousMmap(randomHint, ..., PROT_NONE, MAP_NORESERVE|MAP_PRIVATE|MAP_ANON)`; if it returns MAP_FAILED, `ProcessExecutableMemory::init()` returns false. Commit = `mmap(MAP_FIXED|MAP_PRIVATE|MAP_ANON)` with the needed protection; decommit = `mmap(PROT_NONE, MAP_FIXED...)`; no madvise; W^X toggling is via `mprotect` when `writeProtectCode` is set, else pages are RWX — [ProcessExecutableMemory.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/js/src/jit/ProcessExecutableMemory.cpp)
- `InitializeJit()` calls `InitProcessExecutableMemory()` only `if (HasJitBackend())`, and returns false on failure; `JS::detail::InitWithFailureDiagnostic` returns `"js::jit::InitializeJit() failed"` when that happens — [JitContext.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/js/src/jit/JitContext.cpp), [Initialization.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/js/src/vm/Initialization.cpp)
- `JS::DisableJitBackend()` sets `JitOptions.disableJitBackend`; Initialization.cpp does not itself check it — [Initialization.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/js/src/vm/Initialization.cpp)
- Wasm huge memory: each 32-bit memory reserves "4GiB + R bytes ... regardless of the memory's byteLength"; enabled process-wide at startup unless pref `wasm_disable_huge_memory`, `gc::SystemAddressBits() < 38`, or a finite `gc::VirtualMemoryLimit()` below 2^38. When disabled, explicit bounds checks are used and the reservation is the clamped max length + guard — [WasmMemory.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/js/src/wasm/WasmMemory.cpp), [WasmProcess.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/js/src/wasm/WasmProcess.cpp)
- Wasm signal handlers on Linux x86-64: SIGSEGV and SIGILL (`kWasmTrapSignal = SIGILL`; SIGBUS only on ARM), flags `SA_SIGINFO|SA_NODEFER|SA_ONSTACK`; handler reads `si_addr` and RIP/RSP/RBP from `uc_mcontext.gregs` and rewrites RIP to the trap stub; on Unix a failed `sigaction` does `MOZ_CRASH("unable to install wasm trap handler")`. Unhandled faults are forwarded to the previous handler, restoring SIG_DFL — [WasmSignalHandlers.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/js/src/wasm/WasmSignalHandlers.cpp)
- mozjemalloc purges with `madvise(MADV_FREE)` (or `pages_decommit` when MALLOC_DECOMMIT) and does not check the return value; a failed `pages_commit` on the new-chunk path is a `MOZ_RELEASE_ASSERT` — [mozjemalloc.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/memory/build/mozjemalloc.cpp)
- HATOS `USER_SIZE` = 768 MiB with `x86-desktop-memory` (64 MiB otherwise); `BRK_BASE` 744 MiB; 256 KiB stack — [user.rs:21-37](kernel/crates/hatos-kernel/src/x86_64/user.rs); anonymous non-fixed mmaps must end `<= BRK_BASE` or ENOMEM — [user.rs:1926-1932](kernel/crates/hatos-kernel/src/x86_64/user.rs)
- HATOS `mmap` strips `MAP_NORESERVE` ("The backing is already accounted for in the fixed per-process window") — [user.rs:1986-1990](kernel/crates/hatos-kernel/src/x86_64/user.rs); allowed private flags are PRIVATE|FIXED|ANONYMOUS|DENYWRITE|EXECUTABLE|STACK — [user.rs:1893-1907](kernel/crates/hatos-kernel/src/x86_64/user.rs); a non-fixed hint is ignored (placement by `free_mapping_start`) — [user.rs:1854-1869, 1917-1934](kernel/crates/hatos-kernel/src/x86_64/user.rs)
- HATOS `page_flags`: PROT_NONE → NX-only (reserved, not present), PROT_EXEC clears NX, W and X may be combined; `mprotect` fails ENOMEM if any page in range is unmapped — [user.rs:1811-1827, 2005-2025](kernel/crates/hatos-kernel/src/x86_64/user.rs)
- HATOS page fault handler resolves only lazy/COW pages; otherwise `fault(14, code, pc)`, and `fault()` prints the vector and pid then calls `super::halt()` — a `cli; hlt` loop — for user and kernel faults alike. #UD (vector 6) and #GP (13) go straight to `fault` — [user.rs:5037-5170](kernel/crates/hatos-kernel/src/x86_64/user.rs), [entry.rs:680-685](kernel/crates/hatos-kernel/src/x86_64/entry.rs)
- HATOS `rt_sigaction`: SIGBUS/SIGSEGV dispositions stored; SIGPIPE, SIGALRM, SIGCHLD and control signals {1,2,6,15,34} accept handlers; every other signal accepts only SIG_DFL/SIG_IGN and returns `EOPNOTSUPP` for a handler — [user.rs:2389-2440](kernel/crates/hatos-kernel/src/x86_64/user.rs), [docs/kernel-build.md:235-240](docs/kernel-build.md)
- HATOS signal frames: 440-byte frame with "304-byte ucontext and 128-byte siginfo", SA_ONSTACK + sigaltstack honoured — [user.rs:607-622, 2549-2600](kernel/crates/hatos-kernel/src/x86_64/user.rs)
- No dispatcher arms for madvise (28), mremap (25), msync (26), mincore (27), membarrier (324), rseq (334) — [user.rs:4840-5035](kernel/crates/hatos-kernel/src/x86_64/user.rs)
- docs: 768 MiB window blocks rustc-sized programs; non-archive file mappings copy the whole file into private memory — [docs/x86-mini-pc.md:863-873](docs/x86-mini-pc.md)
- musl `pthread_getattr_np` on the main thread probes stack size with `mremap(p-l-PAGE_SIZE, PAGE_SIZE, 2*PAGE_SIZE, 0)` in a loop while `errno == ENOMEM`; any other errno stops the loop with size = 1 page — local musl `src/thread/pthread_getattr_np.c` (zig 0.15.2 bundled musl)

### Inferences
- **Startup blocker #1 (address space):** with the JIT backend enabled, the 2044 MiB PROT_NONE reservation cannot fit in a 768 MiB window, `InitializeJit()` fails, `JS_Init` fails, and Firefox aborts before showing a window. Options: (a) grow the per-process virtual window to ≥ 4-8 GiB of *virtual* space with demand paging (HATOS already maps frames lazily; the window is a fixed virtual region at `USER_BASE`, so the change is mainly page-table/rights-table sizing, `RIGHTS` array size and fork copying, i.e. L-XL), or honour MAP_NORESERVE reservations outside the RAM-backed window (L); (b) build/configure Firefox so `HasJitBackend()` is false (e.g. `--disable-jit`-like build or calling `JS::DisableJitBackend()` early — I did not verify a runtime pref/env that does this before `JS_Init`), which makes JS interpreter-only and very slow; (c) patch `MaxCodeBytesPerProcess` down (e.g. 128-256 MiB) in a HATOS-specific build — smallest change, S, but a source patch.
- Wasm huge memory: `gc::SystemAddressBits()` on HATOS is unclear (mmap hints are ignored), and getrlimit(RLIMIT_AS) returns EINVAL which SpiderMonkey treats as "unlimited", so huge memory may be enabled and each wasm memory would try to reserve 4 GiB+guard and fail. Set pref `javascript.options.wasm_disable_huge_memory=true` (pref name inferred from `JS::Prefs::wasm_disable_huge_memory`; verify) or `javascript.options.wasm=false`.
- **Startup blocker #2 (signals):** the wasm SIGILL handler install returns EOPNOTSUPP → `MOZ_CRASH` → MOZ_CRASH writes to address 0 → user page fault → **HATOS halts the whole machine**. When the eager install happens (JS runtime creation vs first wasm compile) was not confirmed, but a strong assumption is that it happens during startup. Minimum fix (S): accept and store handlers for SIGILL/SIGFPE/SIGTRAP/SIGUSR1/2/SIGPROF/RT signals like SIGSEGV. Real fix (L): deliver synchronous exceptions to user handlers — build a Linux-compatible `rt_sigframe` (siginfo with `si_signo/si_code/si_addr`, `ucontext_t` with full `gregs`, `fpregs` pointer, `uc_sigmask`), honour SA_NODEFER/SA_ONSTACK, return via `rt_sigreturn` restoring possibly-modified RIP/RSP; and on SIG_DFL kill only the process (with core-style wait status) rather than `halt()`. The existing 304-byte ucontext layout must be checked against what WasmSignalHandlers reads (`uc_mcontext.gregs[REG_RIP]` etc.).
- Killing only the faulting process instead of halting is itself a must-have even with crash reporting disabled: `MOZ_CRASH`, `MOZ_RELEASE_ASSERT`, null derefs and thread stack-guard hits are routine in browser bugs, and on HATOS each one would freeze the OS.
- `mremap` ENOSYS makes musl report a 4 KiB main-thread stack from `pthread_getattr_np`. If any Firefox/SpiderMonkey code sizes the main-thread JS stack quota from `pthread_getattr_np`, scripts would hit "too much recursion" immediately. Returning ENOMEM for the probe pattern, or implementing `mremap` (S-M), avoids this.
- madvise ENOSYS is tolerated (mozjemalloc ignores it) but freed memory is never returned, so memory growth within the 768 MiB window is faster. Implementing MADV_DONTNEED/MADV_FREE as "zero and release frames" is S given `zero_backing` already returns frames (user.rs:1886-1888).
- Firefox's `MozTaggedAnonymousMmap` uses `prctl(PR_SET_VMA, PR_SET_VMA_ANON_NAME, ...)` to label mappings (general knowledge; not verified in this session); HATOS returns ENOSYS, which is harmless.
- rseq and membarrier are not needed on x86-64 musl (glibc registers rseq; musl does not).

### Gaps
- I did not confirm whether wasm signal handlers are installed eagerly at JS runtime creation or lazily at first wasm use; the fetched code mentions both "eager and lazy installation".
- I did not find a runtime pref/env var that disables the JIT backend (and thus the 2044 MiB reservation) before `JS_Init` in Firefox. `javascript.options.baselinejit/ion=false` disable tiers but likely not `HasJitBackend()`.
- `gc::SystemAddressBits()` implementation (whether it probes with mmap hints) was not fetched.
- Firefox binary sizes (libxul ~150 MB on Alpine) are general knowledge, not verified; whether Firefox lives in the boot archive (shared, mapped in place) or on disk (copied whole into each process's private window) changes the memory budget a lot.

## Threads, timers, inotify and process introspection (/proc, /sys, sysinfo, prlimit)

### Takeaway
musl pthreads, TLS, futexes, `tgkill` for permitted signals, `clock_nanosleep`, `timerfd`, `epoll`, `inotify` and
`sched_getaffinity` all exist. Missing are almost all of procfs (`/proc/self/maps|status|task|stat|fd`, `/proc/cpuinfo`,
`/proc/meminfo`), `/sys/devices/system/cpu`, `sysinfo`, `getrusage`, `clock_getres`, most `prctl` options and most
`prlimit` resources. Firefox tolerates most of these at startup (they feed memory reporters, telemetry and system info);
the ones that matter are `/proc/self/fd` (shared memory, above) and `/proc/self/task` (sandbox TSYNC fallback).

### Cited Findings
- HATOS `clone` thread path validates stack, TLS, `child_tid`, `parent_tid` for the musl flag set (CLONE_VM|FS|FILES|SIGHAND|THREAD|SYSVSEM|SETTLS|PARENT_SETTID|CHILD_CLEARTID = `0x003d_0f00`) — [user.rs:1179-1226](kernel/crates/hatos-kernel/src/x86_64/user.rs); `set_tid_address` (218) and `arch_prctl(ARCH_SET_FS)` (158) are implemented, other arch_prctl codes return -22 — [user.rs:4937-4946](kernel/crates/hatos-kernel/src/x86_64/user.rs)
- HATOS docs: musl pthreads with shared address space, per-thread TLS, futex wait/wake; sibling threads can run in parallel on other CPUs; thread-directed signals for musl setxid synchronisation — [docs/kernel-build.md:160-170, 272-286](docs/kernel-build.md)
- HATOS timers: `clock_gettime` (228), `clock_nanosleep` (230), `nanosleep` (35), `alarm` (37), timerfd (283/286/287), signalfd (282/289); no `clock_getres` (229), `timer_create` (222), `setitimer` (38) — [user.rs:4840-4946, 4259-4290](kernel/crates/hatos-kernel/src/x86_64/user.rs); "Timer waits still occupy the CPU until their deadlines" — [docs/kernel-build.md:308](docs/kernel-build.md)
- HATOS inotify (253/254/255/294) supports create, delete and write events with epoll readiness — [user.rs:4723-4734](kernel/crates/hatos-kernel/src/x86_64/user.rs), [docs/kernel-build.md:296-301](docs/kernel-build.md)
- HATOS procfs content: `/self` (empty directory), `/net/ip`, `/cmdline`; special-cased `readlink /proc/self/exe` and `/proc/<pid>/root` — [fs.rs:866-872, 3251-3268, 1393-1423](kernel/crates/hatos-kernel/src/x86_64/fs.rs); the AArch64 kernel, by contrast, has `/proc/self/maps`, `/proc/meminfo`, `/proc/self/stat`, `/proc/self/mountinfo` — [docs/kernel-build.md:833, 1173, 1199, 1392](docs/kernel-build.md)
- HATOS sysfs content: `class/block`, `class/net`, input and DRM entries only — [fs.rs:873-882](kernel/crates/hatos-kernel/src/x86_64/fs.rs)
- HATOS `getrlimit`/`setrlimit`/`prlimit64` support only resource 7 (RLIMIT_NOFILE); other resources return EINVAL; prlimit on other PIDs → ESRCH — [user.rs:4950-4999](kernel/crates/hatos-kernel/src/x86_64/user.rs)
- HATOS `prctl` handles only 1, 2, 38, 39 — [user.rs:3616-3654](kernel/crates/hatos-kernel/src/x86_64/user.rs) (so `PR_SET_NAME`=15, `PR_SET_DUMPABLE`=4, `PR_SET_PTRACER`, `PR_SET_VMA` return ENOSYS)
- The sandbox TSYNC fallback reads only `/proc/self/task` among procfs paths — [Sandbox.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/security/sandbox/linux/Sandbox.cpp)
- HATOS `uname` reports sysname `HATOS`, release `0.1.0-hatos-rust`, machine `x86_64` — [docs/kernel-build.md:292-295](docs/kernel-build.md)

### Inferences
- Thread naming via `prctl(PR_SET_NAME)` / musl `pthread_setname_np` will fail silently; cosmetic only. Writing `/proc/self/task/<tid>/comm` fails too.
- Firefox reads `/proc/self/maps`, `/proc/self/smaps`, `/proc/self/statm`, `/proc/meminfo`, `/proc/cpuinfo` and `/sys/devices/system/cpu/*` for memory reporters, `nsSystemInfo`, the profiler and crash reports (general knowledge; individual call sites not verified in this session). They fail gracefully in normal Linux containers that hide them, so they are likely tolerated, but a procfs generator (M) would also help other ports (GLib, Mesa).
- `uname().sysname == "HATOS"` (not "Linux") might affect user-agent/OS detection or libraries that check sysname; unverified risk.
- `clock_getres` ENOSYS: musl's `clock_getres` has no vDSO path, so the error reaches callers such as `mozilla::TimeStamp` init; likely tolerated but S to add.

### Gaps
- No source-verified list of which `/proc` and `/sys` files Firefox *requires* (as opposed to opportunistically reads) at startup.
- Whether Firefox's `XPCJSContext` main-thread stack quota uses `pthread_getattr_np` (affected by missing `mremap`) or `getrlimit(RLIMIT_STACK)` (EINVAL on HATOS) was not checked.

## Networking: TCP/UDP/IPv6, DNS via getaddrinfo/resolv.conf, netlink route socket, SO_* options

### Takeaway
IPv4 TCP and UDP sockets (with a smoltcp stack, DHCP and DNS over UDP/TCP) work, which is enough for basic HTTP/1.1 and
HTTP/2 browsing over IPv4. Missing: AF_INET6 (EAFNOSUPPORT), NETLINK_ROUTE (EAFNOSUPPORT; Firefox's link monitor simply
stops), `sendmmsg`/`recvmmsg` (HTTP/3/QUIC), and most socket options beyond TCP_NODELAY, SO_REUSEADDR and
SO_RCVTIMEO/SNDTIMEO. The payload lacks a CA bundle and an automatically populated `/etc/resolv.conf`.

### Cited Findings
- HATOS `socket()`: `AF_INET` → inet socket; `AF_NETLINK` (16) only with protocol 15 (`NETLINK_KOBJECT_UEVENT`, SOCK_RAW/SOCK_DGRAM); any other non-AF_UNIX domain → `EAFNOSUPPORT` (so `AF_INET6` and `NETLINK_ROUTE` fail) — [fs.rs:3611-3645](kernel/crates/hatos-kernel/src/x86_64/fs.rs)
- HATOS inet socket kinds: `(SOCK_STREAM, 0|6)`, `(SOCK_DGRAM, 0|17)`, and `(SOCK_DGRAM, 1)` ICMP — [x86_64/inet.rs:33-40](kernel/crates/hatos-kernel/src/x86_64/inet.rs); shared stack "Handle backing an open Linux AF_INET socket (SOCK_STREAM or SOCK_DGRAM)" — [net/mod.rs:863-893](kernel/crates/hatos-kernel/src/net/mod.rs)
- HATOS `setsockopt` on inet sockets: TCP_NODELAY, SO_REUSEADDR (accepted, no-op), SO_RCVTIMEO/SO_SNDTIMEO; everything else `ENOPROTOOPT` — [user.rs:3300-3348](kernel/crates/hatos-kernel/src/x86_64/user.rs); `getsockopt` SO_ERROR supported — [docs/kernel-build.md:177](docs/kernel-build.md)
- HATOS mini-PC payload: "DNS over UDP and TCP all work"; but "There is no CA bundle (`/etc/ssl/certs/ca-certificates.crt`), nothing copies the DHCP DNS server into `/etc/resolv.conf`" — [docs/x86-mini-pc.md:840-845, 880-884](docs/x86-mini-pc.md)
- Firefox's Linux link monitor opens `socket(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE)`, binds to RTMGRP_IPV4/IPV6_IFADDR, LINK, NEIGH, IPV4/IPV6_ROUTE, and dumps RTM_GETLINK/GETNEIGH/GETADDR/GETROUTE; if the socket fails, `Run()` returns `NS_ERROR_FAILURE` without logging and the monitor never completes its initial scan — [NetlinkService.cpp](https://raw.githubusercontent.com/mozilla-firefox/firefox/main/netwerk/system/netlink/NetlinkService.cpp)
- No dispatcher arm for `sendmmsg` (307) / `recvmmsg` (299) — [user.rs:4840-5035](kernel/crates/hatos-kernel/src/x86_64/user.rs)

### Inferences
- Without NETLINK_ROUTE, Firefox never learns of link changes and never computes a network ID; browsing should still work (link status is treated as unknown). Implementing a minimal NETLINK_ROUTE (RTM_GETLINK/GETADDR/GETROUTE dumps for lo + eth0, no multicast events) is M.
- `AF_INET6` returning EAFNOSUPPORT is handled by NSPR/Necko for dual-stack fallback; set `network.dns.disableIPv6=true` to avoid AAAA lookups. musl `getaddrinfo` reads `/etc/resolv.conf` and `/etc/hosts` and uses UDP/TCP sockets — supported, but `/etc/resolv.conf` must be populated (payload task, S).
- HTTP/3 (neqo + quinn-udp style batching) would need `sendmmsg`/`recvmmsg` and possibly `UDP_SEGMENT`/`IP_RECVTOS` options; disable with `network.http.http3.enable=false` until added.
- Necko sets options like SO_KEEPALIVE, TCP_KEEPIDLE/INTVL/CNT, SO_LINGER, IP_TOS and buffer sizes (general knowledge, call sites not verified); most failures are ignored, but each one should be checked during bring-up. Accepting and storing them as no-ops (as done for SO_REUSEADDR) is S.

### Gaps
- No verified list of the exact socket options Necko treats as fatal.
- TLS performance/correctness and the NSS CA store were out of scope (payload issue).

