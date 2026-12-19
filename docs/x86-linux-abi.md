# x86-64 Linux binary compatibility

HATOS aims to run unmodified Linux software on x86-64 desktops, workstations
and servers. This page defines the minimum evidence for a release claiming
the tested subset. The [reviewed matrix](../config/x86-abi.json) describes
the behavior of each case. The [first measured results](baselines/linux-7.3.7-x86-64-abi.json)
include the kernel source tree, QEMU and Rust versions, config hashes and
SHA-256 digests of the shared archive and each executable and library.

## Run the comparison

Use a clean checkout of the pinned Linux submodule. Install the normal
[Linux and x86 dependencies](testing.md#x86-64-linux-vm) on an x86-64 glibc
Linux host, plus a C toolchain for the Linux build, flex, bison, bc, libelf
headers and the two Rust targets below. The host must provide a dynamically
linked `/usr/bin/true` using `/lib64/ld-linux-x86-64.so.2` and libc. The guest
includes libc from `/lib64` or `/lib/x86_64-linux-gnu`. Other host libraries
are outside this fixture. The first build needs the pinned Cargo packages
and can take several minutes.

```sh
git submodule update --init linux
rustup target add x86_64-unknown-linux-musl x86_64-unknown-uefi
just smoke-x86-abi
```

The [runner](../scripts/x86_abi.py) builds upstream Linux 7.3.7 at
`c75c928bb4af01748aa107d9fb254e7ac79c49a9` with `ARCH=x86`, `allnoconfig`
and the [pinned x86 QEMU fragment](../config/qemu-x86-64.config). It checks
the gitlink, clean source checkout, fragment digest and required options.
The resolved config is in `build/x86-abi/linux/.config`. Set `JOBS` to change
the Linux build parallelism (default 6).

The [static musl test init](../tests/x86-abi-init.rs), unmodified upstream
uutils coreutils 0.13.0 and diffutils 0.6.0 built by the
[guest tool installer](../scripts/guest-tools.sh), and the host's glibc
program and libraries are packed once. QEMU loads that archive as an
external initrd for Linux. The Rust UEFI kernel embeds the same archive.
Both guests use Q35, TCG, `-cpu max`, four configured vCPUs, 1536 MiB RAM
and no NIC. The reference config disables SMP, so thread creation here
tests creation and join only. The runner stops each disposable guest after
its end marker. Inspect `linux.log`, `rust.log` and `results.json` under
`build/x86-abi/`. A different host glibc, compiler or QEMU can change
observations. The runner prints a fresh
`evidence-*` directory on success. It contains that run’s report, serial logs
and resolved `linux.config`. Use this directory for release evidence. The
top-level scratch files are replaced by later runs.

## First results

Linux passed all 12 cases. The Rust kernel matched six. Each row below
covers only the named operation.

| Operation | Rust result |
| --- | --- |
| Static PIE coreutils `uname -m` | Printed `x86_64` |
| Static PIE diffutils `cmp` | Accepted two distinct files with equal bytes |
| Dynamic `/usr/bin/true` | Loaded with glibc and exited 0 |
| Open absent path | Returned ENOENT |
| Spawn and join a thread | Returned the expected value |
| Read `/proc/self/status` | Found a Pid field with value 1 |
| Handle `raise(SIGUSR1)` in PID 1 | Gap in the handler and delivery check |
| Read `/sys/devices/system/cpu/online` | Did not obtain the expected CPU list |
| Read `/dev/zero` | Did not obtain 32 zero bytes |
| `TIOCGWINSZ` on `/dev/console` | Did not succeed |
| Open a route netlink socket | Address family unsupported (errno 97) |
| Compare CPUID SSE2 with `/proc/cpuinfo` | Both sources did not report the expected flag together |

The upstream syscall table has 386 native `common` and `64` entries,
including reserved numbers. The guest logged unimplemented calls
273 (`set_robust_list`) and 334 (`rseq`). Stock program success can coexist
with these gaps. No coverage percentage follows from the table size.
Anything outside a named case remains unmeasured in this comparison.
For broader kernel regression checks run `just smoke-x86-rust-uefi`.

## Fixture controls (K1, K2, K5, K7)

The UEFI contract fixtures run on the Linux fallback as a control
([contracts/kernel-abi.md](../specs/001-firefox-on-hatos/contracts/kernel-abi.md)). This
is a measurement made for T036, not a release gate and not a `just` recipe.

Measured on 2026-12-18 with the pinned reference, Linux 7.3.7 at
`c75c928bb4af01748aa107d9fb254e7ac79c49a9`, built from a depth-1 `linux/` checkout with
`config/qemu-x86-64.config` as `KCONFIG_ALLCONFIG` for `allnoconfig`. Each fixture is compiled
with the flags in `scripts/smoke-x86-rust-uefi.py`, packed as `/init` in a `cpio newc`
initramfs, and booted under QEMU `q35,accel=tcg` with `-cpu max -smp 4 -m 1536 -no-reboot`
and the command line `console=ttyS0 rdinit=/init quiet panic=-1`.

| Fixture | Rust kernel (`just smoke-x86-rust-uefi`) | Linux 7.3.7 control | Difference |
| --- | --- | --- | --- |
| K1 fault survive | PASS | PASS | none |
| K2 signal handler | PASS | PASS | none |
| K5 stack | PASS | PASS | none on the clauses kept in the fixture |
| K7 probes | PASS | FAIL (expected) | `socket(AF_NETLINK, ...)` succeeds on Linux; K7 documents `EAFNOSUPPORT` as a deviation |

- K7: the Linux failure is the `AF_NETLINK` probe alone. The contract's own rule says
  Linux wins, so the netlink clause of K7 is now written as a documented deviation (maintainer decision,
  2026-12-18). The fixture is unchanged, the control failure is expected, and real netlink
  support is tracked in [#103](https://github.com/OpenHATOS/hatos/issues/103).
- K5: the fixture does not check the 256-page guard gap. With an unlimited soft limit, Linux
  keeps growing the stack past 1 GiB, so the HATOS-only bound fails on the control. The guard
  is covered by the `kernel-core` unit tests, and the limit is tracked in
  [#545](https://github.com/OpenHATOS/hatos/issues/545).

Reproduce the Linux side from a clean worktree (the `linux/` checkout must be at the gitlink
and clean):

```sh
git submodule update --init --depth 1 linux
make -C linux O=build/x86-linux-control/linux ARCH=x86 \
  KCONFIG_ALLCONFIG=config/qemu-x86-64.config allnoconfig
make -C linux O=build/x86-linux-control/linux ARCH=x86 -j"$(nproc)" bzImage
# Then, for each fixture (k1, k2, k5, k7): build it as /init, pack it, and boot it.
rustc --edition=2024 --target=x86_64-unknown-linux-musl -C panic=abort -C opt-level=2 \
  -D warnings -o build/x86-linux-control/k5/init tests/x86-k5-stack.rs
(cd build/x86-linux-control/k5 && echo init | cpio -o -H newc > initramfs.cpio)
qemu-system-x86_64 -machine q35,accel=tcg -cpu max -smp 4 -m 1536 -display none \
  -monitor none -nic none -no-reboot -serial file:build/x86-linux-control/k5/serial.log \
  -kernel build/x86-linux-control/linux/arch/x86/boot/bzImage \
  -initrd build/x86-linux-control/k5/initramfs.cpio \
  -append "console=ttyS0 rdinit=/init quiet panic=-1"
grep -a "HATOS K" build/x86-linux-control/k5/serial.log
```

## Release decision

1. Run `just check` and `just smoke-x86-abi` on the release candidate.
   The host tests validate the checked-in evidence without a VM.
   The QEMU comparison is a separate release step. Missing, malformed or
   repeated results, a failed reference probe, or a changed Rust outcome or
   logged syscall set blocks acceptance of the baseline. A passing gate
   means the observations match the declared limits. A `gap` remains a gap.
2. Investigate changed results, including improvements. Add or narrow a
   probe when needed, update reviewed expectations and documentation in
   the same PR, rerun both guests, then copy `results.json` from the printed evidence directory to
   `docs/baselines/linux-7.3.7-x86-64-abi.json` and rerun `just check-python`.
   Publish the candidate revision and its complete evidence directory with
   the release. Require `kernel_modified: false` and a clean source checkout. Keep unresolved differences
   explicit in the release notes. Track broader package qualification in
   [#322](https://github.com/OpenHATOS/hatos/issues/322).
3. Qualify the Pi independently using its [AArch64 matrix](linux-abi-reference.md)
   and [regression recipes](testing.md). Neither architecture substitutes
   for the other. Hardware-specific claims require separate board, firmware,
   device and driver results. This run makes no physical-device claims.

The target is native x86-64 ELF64. IA32 and x32 execution are out of scope.
Each kernel or configuration pin gets a reviewed baseline. Treat versioned
symbols, structure sizes and flags as distinct contracts. A passing loader
case applies to the recorded binary and glibc pair only. Extend the matrix
before claiming another version or hardware interface.
