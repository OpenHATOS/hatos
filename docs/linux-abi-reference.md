# Linux 7.3.7 AArch64 ABI reference and compatibility matrix

[Wiki home](README.md) · [Testing](testing.md) · [Kernel build](kernel-build.md)

HATOS targets the native 64-bit AArch64 Linux userspace ABI pinned by the
upstream `linux/` submodule (`v7.3.7`, commit
`c75c928bb4af01748aa107d9fb254e7ac79c49a9`) and the HATOS kernel configuration
fragment [config/qemu-pi3.config](../config/qemu-pi3.config).

Machine-readable baseline:
[docs/baselines/linux-7.3.7-arm64-abi.json](baselines/linux-7.3.7-arm64-abi.json)

Curated support & tracking input:
[config/linux-abi-support.json](../config/linux-abi-support.json)

Generator & delta tool:
[scripts/generate-linux-abi-reference.py](../scripts/generate-linux-abi-reference.py)
with the host-only compile-only UAPI layout fixture
[tests/linux-abi-uapi-probe.c](../tests/linux-abi-uapi-probe.c) (not compiled
into any guest binary; no effect on `just check-no-c`).

## Pinned baseline and applicability

| Dimension | Scope in HATOS |
| --- | --- |
| Upstream kernel pin | Linux `v7.3.7` (`c75c928bb4af01748aa107d9fb254e7ac79c49a9`) |
| Architecture & ABI | Native 64-bit `aarch64` EL0 (`common`, `64`, `renameat`, `rlimit`, `memfd_secret`) |
| AArch32 execution | **Out of scope** (`CONFIG_COMPAT` is unset; 425 `syscall_32.tbl` entries and `time32`/`32` variants excluded) |
| QEMU `raspi3b` | Both `HATOS_KERNEL=rust` (default) and `HATOS_KERNEL=linux` are booted and smoke-tested |
| Physical Pi 3 B Rev 1.2 | `HATOS_KERNEL=rust` is booted and verified on hardware; `just sd-image-linux` can generate a Linux SD image, but **physical Pi 3 B Linux fallback boot is untested** |

## Status taxonomy

- **`verified`**: Specific exercised behavior backed by executable tests or QEMU/Pi smoke evidence (`evidence` and `verified_scope` recorded). **Never implies full Linux interface parity.**
- **`pending-test`**: Dispatched in the Rust kernel without dedicated ABI comparison evidence yet; tracked by GitHub issue.
- **`rust-gap`**: Missing, stubbed, or returning `-ENOSYS` in the Rust kernel while applicable in the Linux 7.3.7 reference `.config`.
- **`unreviewed`**: Present in the native arm64 syscall table without a specific Rust dispatch or curated support classification yet (or gated by an unknown absent symbol).
- **`reference-disabled`**: Disabled in the pinned Linux 7.3.7 `.config` (`CONFIG_* = n` or source-verified absent Kconfig dependency in `deliberate_absent_config_gates`).
- **`reference-enosys`**: Mapped to `sys_ni_syscall` in `arch/arm64/tools/syscall_64.tbl` (`18: lookup_dcookie`, `42: nfsservctl`).
- **`out-of-scope`**: Excluded from the HATOS native AArch64 target (AArch32 compat).

## Native AArch64 syscall summary (Linux 7.3.7)

Derived directly from `arch/arm64/kernel/Makefile.syscalls` (`syscall_abis_64`)
and `arch/arm64/tools/syscall_64.tbl`:

| Metric | Count | Notes |
| --- | --- | --- |
| Native arm64 syscalls | 328 | `common` (287) + `64` (37) + `renameat` (1) + `rlimit` (2) + `memfd_secret` (1) |
| `__NR_syscalls` bound | 473 | Unassigned slot gaps: `244..=259` (16) and `295..=423` (129) |
| `verified` (scoped) | 9 | `openat`, `read`, `write`, `fsync`, `pselect6`, `mount`, `umount2`, `pivot_root`, `swapon` |
| `pending-test` | 101 | Dispatched in Rust kernel; tracked under `#77`–`#107`, `#139`–`#147` |
| `rust-gap` | 80 | Missing, stubbed, or `-ENOSYS` in Rust kernel (includes `setns`/`unshare` whose entries are always built) |
| `unreviewed` | 62 | Unmapped in Rust kernel and not yet assigned a curated gap rule |
| `reference-disabled` | 74 | Gated off by `.config` with audited upstream `gate_source` (`CONFIG_IO_URING=n`, `CONFIG_AIO=n`, `CONFIG_SYSVIPC=n`, `CONFIG_POSIX_MQUEUE=n`, `CONFIG_BPF_SYSCALL=n`, `CONFIG_SECCOMP=n`, `CONFIG_INOTIFY_USER=n`, `CONFIG_FANOTIFY=n`, `CONFIG_MEMBARRIER=n`, `CONFIG_RSEQ=n`, `CONFIG_RSEQ_SLICE_EXTENSION=absent`, `CONFIG_MULTIUSER=n`, `CONFIG_ADVISE_SYSCALLS=n`, `CONFIG_USERFAULTFD=n`, `CONFIG_SECRETMEM=n`, `CONFIG_KEXEC=absent`, `CONFIG_KEXEC_FILE=n`, `CONFIG_MODULES=n`, etc.) |
| `reference-enosys` | 2 | `lookup_dcookie`, `nfsservctl` |

## Non-syscall UAPI groups

| Group | Reference source | Status & tracking |
| --- | --- | --- |
| `procfs` | `fs/proc/`, `fs/proc_namespace.c` | `/proc/self/mountinfo` & `/proc/1/root` scoped-verified (`just smoke-rust-mounts`); `/proc/{cmdline,version,cpuinfo,meminfo,stat,uptime,swaps,vmstat}` `pending-test` (`#101`); `/proc/self/maps` & `/proc/<pid>/*` `rust-gap` (`#101`, `#143`) |
| `sysfs` | `fs/sysfs/`, `drivers/base/`, `drivers/thermal/` | Minimal tree `pending-test` (`#101`, `#102`) |
| `device_ioctls` | `drivers/tty/`, `drivers/video/fbdev/`, `drivers/input/evdev.c`, `drivers/watchdog/bcm2835_wdt.c` | `/dev/fb0` screeninfo + mmap scoped-verified (`just smoke-rust-gui`, `#70`, `#102`); TTY/PTY, evdev, watchdog, GPIO/I2C/SPI/VCHIQ `pending-test` (`#24`, `#79`, `#102`) |
| `sockets_netlink` | `net/unix/af_unix.c`, `net/ipv4/af_inet.c`, `net/netlink/af_netlink.c` | `AF_UNIX` Wayland + `SCM_RIGHTS` scoped-verified (`just smoke-rust-gui`, `#25`, `#103`); `AF_INET` `pending-test` (`#38`, `#103`); `AF_NETLINK` `rust-gap` (`#103`); `AF_INET6` & `AF_PACKET` `reference-disabled` |
| `auxv_vdso` | `fs/binfmt_elf.c`, `arch/arm64/kernel/vdso/vdso.lds.S` | Core `AT_*` keys `pending-test` (`#95`, `#100`, `#107`); `LINUX_2.6.39` vDSO (`__kernel_rt_sigreturn`, `__kernel_gettimeofday`, `__kernel_clock_gettime`, `__kernel_clock_getres`, `__kernel_getrandom`) `rust-gap` (`#100`) |
| `optional_and_compat` | `arch/arm64/tools/syscall_32.tbl`, `kernel/nsproxy.c`, `kernel/cgroup/`, `io_uring/` | AArch32 compat (`CONFIG_COMPAT=n`, 425 entries) `out-of-scope` (`#106`); namespaces & cgroups v2 (`CONFIG_NAMESPACES=absent`, `CONFIG_CGROUPS=n`) `reference-disabled` (`#104`); async I/O & optional subsystems `reference-disabled` (`#105`) |

## Artifact fields and config availability

Each syscall record in [docs/baselines/linux-7.3.7-arm64-abi.json](baselines/linux-7.3.7-arm64-abi.json) records:

- **`rust_dispatch`**: Observed dispatch state from `kernel/crates/kernel-core/src/abi.rs` and `kernel/crates/hatos-kernel/src/syscall/mod.rs` (`dispatched`, `stub_zero`, `explicit_enosys`, or `unmapped`), anchored by SHA-256 fingerprints in `rust_dispatch_audit`. Both `rust_dispatch` and the `rust_dispatch_audit` hashes represent the Rust kernel source at baseline generation time and will change with later kernel edits (opt-in `just abi-reference-check` audits live dispatch against the baseline, while CI `just check-python` validates against the baseline's recorded snapshot).
- **`config_availability`**: `enabled` (`CONFIG_*=y`), `disabled` (`# CONFIG_* is not set`), `disabled-absent` (absent from `.config` and source-verified in `deliberate_absent_config_gates`), `unknown` (absent from `.config` and not allowlisted — conservatively classified `unreviewed`), or `unaudited` (no explicit `config_gate` attached).
- **`syscall_summary`**: Includes `skipped_tag_counts` (excluded non-native ABI tags from `syscall_64.tbl`) and `compat32_table_count` (425 entries in `syscall_32.tbl`).

## Regenerating and verifying the inventory

By default, the generator reads the repository's `linux/` submodule and
[config/qemu-pi3.config](../config/qemu-pi3.config), resolves `.config`
out-of-tree in a temporary directory via `make ARCH=arm64 KCONFIG_ALLCONFIG=...
allnoconfig`, and requires a clean `linux/` working tree whose `HEAD` matches the
repository `linux` gitlink (`git ls-tree HEAD linux`), with the pinned `v7.3.7`
tag fetched for byte-for-byte `--check`:

```sh
# host
just abi-reference
just abi-reference-check
```

When verifying from a linked worktree without populating a duplicate `linux/`
checkout, override the read-only Linux source path:

```sh
# host
HATOS_LINUX_SRC=../hatos9-size/linux just abi-reference-check
```

- **AArch64 compiler selection**: On `x86_64` hosts, `aarch64-linux-gnu-gcc` is
  selected automatically; on native `aarch64`/`arm64` hosts, `cc`/`gcc` is
  selected. Override with `--cc` or `HATOS_ARM64_CC`.
- **CI validation**: `just check-python` runs fixture-only unit tests in
  [tests/test_linux_abi_reference.py](../tests/test_linux_abi_reference.py) and
  validates the committed baseline JSON without requiring `linux/`, `make`, or
  a cross-compiler.

## Release ABI delta review (Linux version bumps)

When updating the `linux/` submodule to a new Linux release:

1. Generate a candidate baseline with `--allow-head-mismatch` into a temporary
   path (e.g. `build/abi-candidate.json`). The generator automatically resolves
   [config/qemu-pi3.config](../config/qemu-pi3.config) out-of-tree against the
   candidate `linux/` checkout before extracting UAPI headers and layouts. If
   the candidate kernel enables or disables a gated non-syscall interface, the
   validator rejects stale `interface_groups` classifications; either update a
   candidate copy of [config/linux-abi-support.json](../config/linux-abi-support.json)
   and pass it with `--support` (keeping the pinned baseline inputs unchanged)
   or resolve the reported conflicts and re-run before diffing:

   ```sh
   # host
   python3 scripts/generate-linux-abi-reference.py \
     --allow-head-mismatch \
     --output build/abi-candidate.json
   ```

2. Diff the pinned baseline against the candidate:

   ```sh
   # host
   python3 scripts/generate-linux-abi-reference.py \
     --diff docs/baselines/linux-7.3.7-arm64-abi.json build/abi-candidate.json
   ```

3. Review every reported change:
   - Effective `CONFIG_*` changes (ensure `config/qemu-pi3.config` still resolves
     intended options and update `curated_config_symbols` if new gates apply).
   - Added, removed, or renamed native syscalls in `syscall_64.tbl` (add
     `config/linux-abi-support.json` overrides/rules and tracking issues).
   - `uapi_layouts`, `uapi_constants`, and `vdso` symbol/version changes.
4. Once `linux/` is pinned at the new commit and `config/linux-abi-support.json`
   is updated, write the new baseline under `docs/baselines/`. If the versioned
   filename changes (e.g. `linux-7.3.7-arm64-abi.json` -> `linux-7.4.0-arm64-abi.json`),
   update all baseline path/count consumers:
   - Default `--output` in [scripts/generate-linux-abi-reference.py](../scripts/generate-linux-abi-reference.py)
   - Baseline path and expected native syscall count in [tests/test_linux_abi_reference.py](../tests/test_linux_abi_reference.py)
   - Links and summary counts in [README.md](../README.md), [docs/testing.md](testing.md), [docs/commands.md](commands.md), and this guide
   Then verify with `just abi-reference-check` and `just check-python`.
