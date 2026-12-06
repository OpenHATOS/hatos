# `hatos-boot`: Pure-Rust U-Boot Reimplementation Plan

**Goal:** Replace the C U-Boot second-stage bootloader (`https://github.com/u-boot/u-boot`) on Raspberry Pi 3 B and QEMU `raspi3b` with `hatos-boot` (`kernel/crates/hatos-boot`), a pure-Rust `#![no_std]` AArch64 bootloader that implements U-Boot's core architecture, CLI, redundant CRC32 MMC environment, SD/ext4/FAT32 loading, FDT patching, BCM2837 hardware watchdog handoff, and `booti` kernel launch—while reusing HATOS's existing `kernel-core` parsers and keeping zero C dependencies.

**Context & Motivation:**
- HATOS already runs pure Rust from EL1 (`hatos-kernel`) through PID 1, compositor, and Iced GUI.
- Recent two-slot A/B update experiments (`worklog.md` 2026-12-05, `docs/system-updates.md`, #93) validated U-Boot v2026.10 on QEMU and physical Pi 3 B Rev 1.2 (loading a 30.5 MiB kernel from ext4 in 1.26 s at 23.2 MiB/s, saving trial consumption to a redundant MMC environment at 128 KiB / 512 KiB, and handing off with the BCM2837 watchdog armed for 9 seconds).
- Reimplementing those U-Boot subsystems in Rust under `kernel/crates/hatos-boot` keeps the entire HATOS boot chain memory-safe, auditable, host-testable, and C-free, and lets `hatos-boot` eventually unify both the A/B production bootloader and the `hatos-uartboot` bench chainloader.

**License & Workspace:**
- Lives in `kernel/crates/hatos-boot` (member of `kernel/Cargo.toml`, `GPL-2.0-or-later`, `publish = false`, Rust Edition 2024, workspace `unsafe_code = "deny"`).
- Hardware-independent logic lives in `src/lib.rs` (zero `unsafe`, `#![cfg_attr(not(test), no_std)]`, tested on `x86_64-unknown-linux-gnu`).
- Bare-metal entry, MMIO, cache/MMU control, and kernel jump live in `#[cfg(target_os = "none")]` modules with narrow `#[expect(unsafe_code, reason = ...)]` and `// SAFETY:` comments on every `unsafe` block.

---

## Upstream U-Boot to `hatos-boot` Subsystem Map

| Upstream U-Boot (`u-boot/u-boot`) | `hatos-boot` Rust Module | Status |
| --- | --- | --- |
| `arch/arm/cpu/armv8/start.S`, `common/board_f.c` | `src/main.rs` (`_start`, self-relocation to `0x0400_0000`, BSS zero, 64 KiB stack, 256 KiB static heap) | Phase 0 done |
| `include/image.h`, `arch/arm/lib/image.c` (`booti_setup`) | `src/image.rs` (`Arm64ImageHeader`, `compute_load_range`) | Phase 0 done |
| `env/common.c`, `env/mmc.c`, `lib/crc32.c` | `src/env.rs` (`EnvStore`, IEEE CRC32, redundant A/B `flags` wrap-around arbitration) | Phase 0 done (in-memory + wire format); Phase 2 (MMC I/O) |
| `common/cli.c`, `common/cli_hush.c`, `cmd/*.c` | `src/cmd.rs` (tokenizer, `;` chaining, `$var`/`${var}` expansion, built-in dispatch) | Phase 0 done (parser + core commands); Phases 1–6 (remaining commands) |
| `boot/bootstd` + HATOS A/B policy | `src/boot.rs` (`BootSlot`, `select_boot_slot`, trial consumption + fallback state machine) | Phase 0 done (state machine); Phase 4 (end-to-end) |
| `drivers/serial/serial_pl011.c` | `src/main.rs` -> `src/drivers/pl011.rs` (PL011 UART0, autoboot keypress timeout) | Phase 0 basic; Phase 1 timed RX |
| `arch/arm/cpu/armv8/cache_v8.c` | `src/arch/mmu.rs`, `src/arch/cache.rs` (identity-mapped D-cache/MMU for fast SD reads + clean disable before `booti`) | Phase 1 |
| `drivers/watchdog/bcm2835_wdt.c`, `cmd/wdt.c` | `src/drivers/wdt.rs` (`PM_WDOG` / `PM_RSTC`, `wdt start/stop/expire`) | Phase 1 |
| `drivers/mmc/bcm2835_sdhost.c`, `disk/part_dos.c`, `cmd/mmc.c` | `src/drivers/sdhost.rs` + `kernel-core::block` + MBR parser | Phase 2 |
| `fs/ext4/`, `fs/fat/`, `cmd/ext4.c`, `cmd/fat.c` | `src/fs.rs` wrapping `kernel-core::{ext4, fat32}` | Phase 2 |
| `lib/libfdt/`, `common/fdt_support.c`, `cmd/fdt.c` | `src/fdt_edit.rs` (`FDT_NOP`-safe in-place + relocate-and-grow FDT editor) | Phase 3 |
| `cmd/booti.c`, `arch/arm/lib/bootm.c` | `src/arch/handoff.rs` (cache flush, MMU off, `x0 = dtb_pa`, `x1..x3 = 0`, jump) | Phase 3 |
| `common/autoboot.c` | `src/autoboot.rs` (`bootdelay` countdown, `bootcmd` execution, recovery prompt on failure) | Phase 4 |
| `boot/image-fit.c`, `lib/rsa/`, `lib/sha256.c` | `src/fit.rs` (optional FIT container + SHA-256 / Ed25519 verification) | Phase 5 |
| `net/` (`dhcp`, `tftp`, `ping`), `drivers/usb/` | `src/net.rs` (`smoltcp` over SMSC9514 / CDC-ECM) + `HBT1` UART upload | Phase 6 |
| `drivers/video/`, `drivers/usb/host/dwc2.c` | HDMI framebuffer boot splash + USB keyboard autoboot interrupt | Phase 6 |

---

## Memory Map (Raspberry Pi 3 B & QEMU `raspi3b`)

`hatos-boot` must never collide with firmware DTBs, loaded kernels, or initramfs archives:

| Physical Range | Owner | Notes |
| --- | --- | --- |
| `0x0000_0000 .. 0x0000_1000` | Spin tables & firmware stubs | Secondary CPU release mailboxes (`0xd8`, `0xe0`, `0xe8`, `0xf0`) |
| `0x0008_0000 .. 0x0260_0000` | Kernel `Image` (`kernel_addr_r`) | Up to ~37.5 MiB (HATOS `Image` is ~30.5 MiB) |
| `0x0260_0000 .. 0x0280_0000` | QEMU DTB (`fdt_addr_r`) | Default QEMU `raspi3b` DTB placement |
| `0x0400_0000 .. 0x0420_0000` | **`hatos-boot` relocated image** | `.text`, `.rodata`, `.data`, `.bss`, 64 KiB stack, 256 KiB heap |
| `0x0800_0000 .. 0x1000_0000` | External initramfs (`ramdisk_addr_r`) | Optional initrd when not embedded in `Image` |
| `0x2eff_7400` (approx) | Pi 3 B firmware DTB | Passed in `x0` by `start.elf` |
| `0x3c00_0000 .. 0x3f00_0000` | VideoCore / HDMI framebuffer | Normal Non-Cacheable |
| `0x3f00_0000 .. 0x4100_0000` | BCM2837 & ARM Local MMIO | Device-nGnRnE |

---

## Phased Implementation Plan

### Phase 0 — Crate Scaffold & Host-Testable Core (Complete)
- [x] Create `kernel/crates/hatos-boot` (`Cargo.toml`, `build.rs`, `linker.ld`).
- [x] Implement `image::Arm64ImageHeader` parsing & `compute_load_range` overlap checks.
- [x] Implement `env::EnvStore` with U-Boot binary format, IEEE CRC32, and redundant `flags` wrap-around arbitration.
- [x] Implement `cmd` tokenizer, `;`-separated command lists, `$var`/`${var}` expansion, and `BuiltinCmd` registry.
- [x] Implement `boot::select_boot_slot` A/B trial-consumption state machine.
- [x] Implement self-relocating AArch64 `_start` (`0x0400_0000`), PL011 UART0, DTB summary (`bdinfo`), and interactive `hatos-boot>` prompt.
- [x] Wire into `just check-kernel` and `just build-boot`.

**Gate:** Host unit tests (`cargo test -p hatos-boot`), `clippy -D warnings` on both `x86_64-unknown-linux-gnu` and `aarch64-unknown-none-softfloat`, and `just check-licenses`.

---

### Phase 1 — Early Platform: EL Drop, Identity MMU/Caches, Generic Timer, Watchdog, Memory Commands
**Goal:** Bring `hatos-boot` to full bare-metal parity with U-Boot's early board init on both QEMU and Pi 3 B, including D-cache enablement (required so Phase 2 ext4 loads hit ~20+ MiB/s instead of ~1 MiB/s) and BCM2837 hardware watchdog control.

- [ ] **EL3/EL2 → EL1 or EL2 normalization** (`src/arch/boot.rs`): handle entry at EL3, EL2, or EL1 cleanly (matching `hatos-kernel/src/arch/boot.rs`), preserving `x0` (`dtb_pa`) and secondary-core spin-table mailboxes (`0xd8..0xf0`).
- [ ] **Identity-mapped MMU + D-cache/I-cache** (`src/arch/mmu.rs`, `src/arch/cache.rs`):
  - Build static 2 MiB block L1/L2 identity tables: `0x0000_0000..0x3c00_0000` Normal-WB-WA, `0x3c00_0000..0x3f00_0000` Normal-NC, `0x3f00_0000..0x4100_0000` Device-nGnRnE.
  - Provide `flush_dcache_range(start, len)` (`dc cvac`), `invalidate_icache_all()` (`ic iallu`), and `disable_mmu_and_caches()` for clean Linux/HATOS kernel handoff.
- [ ] **ARM Generic Timer** (`src/arch/timer.rs`): read `CNTFRQ_EL0` and `CNTPCT_EL0` for millisecond/microsecond delays (`udelay`, `get_timer_ms`) and non-blocking serial RX timeout (`bootdelay`).
- [ ] **BCM2837 Watchdog driver** (`src/drivers/wdt.rs`):
  - Implement `wdt start <ms>`, `wdt stop`, `wdt expire` against `PM_WDOG` (`0x24`) and `PM_RSTC` (`0x1c`) with `PM_PASSWORD` (`0x5a00_0000`) and 65,536 ticks/s scaling (max ~15.9 s hardware limit; reject/clamp values > 15,000 ms cleanly).
  - Note: Local QEMU 11.1.3 resets immediately (~21 ms) on `wdt start`, so automated QEMU tests verify reset trigger while physical Pi 3 B tests verify timed 9 s expiry.
- [ ] **Memory inspection commands** (`md`, `mw`, `run`): implement aligned memory display/write with bounds checks against RAM/MMIO ranges and `run <env_var>` execution.
- [ ] **QEMU smoke test** (`scripts/smoke-hatos-boot.py`): boot `hatos-boot.img` in QEMU `-M raspi3b`, verify banner, `bdinfo`, `setenv`/`printenv`, `md`, and `reset`.

**Gate:** `just smoke-boot` passes in QEMU; `just check-kernel` passes.

---

### Phase 2 — Storage, Redundant MMC Environment & Filesystems (`mmc`, `saveenv`, `ext4load`, `fatload`)
**Goal:** Read/write raw SD sectors, persist the redundant U-Boot-format environment at 128 KiB and 512 KiB, and load kernels from MBR ext4 (`p2`/`p3`) and FAT32 (`p1`) partitions.

- [ ] **BCM2835 SDHOST driver** (`src/drivers/sdhost.rs`):
  - Port/share the proven polled BCM2835 SDHOST driver from `hatos-kernel/src/drivers/sdhost.rs` (CMD0/8/55/41/2/3/7/9/16/17/18/24/25, multi-block reads for high throughput) implementing `kernel_core::block::BlockDevice`.
  - Keep a clean trait boundary so host unit tests can drive `mmc`, `saveenv`, `ext4load`, and `fatload` against an in-memory disk image!
- [ ] **MBR partition table parser** (`src/part.rs`): parse 4 primary MBR entries (LBA start, sector count, partition type `0x0c` FAT32 / `0x83` ext4), exposing `mmc part` and `0:<part>` device addressing.
- [ ] **Redundant MMC environment persistence** (`saveenv` + startup load):
  - Read primary copy at MMC offset `0x20000` (128 KiB, 16 KiB size) and redundant copy at `0x80000` (512 KiB, 16 KiB size) via `EnvStore::load_redundant`.
  - On `saveenv`, write **only to the inactive copy** with incremented `flags` and fresh CRC32, then flush/sync—matching U-Boot's power-fail-safe redundant env protocol.
  - Verify binary compatibility with `hatos-image` and upstream U-Boot's `mkenvimage -r`.
- [ ] **Filesystem loaders** (`src/fs.rs`):
  - Wire `kernel_core::ext4` (read-only mount, extent tree lookup, streaming file read directly into target physical RAM address) for `ext4load mmc 0:<part> <addr> <path>` and `ext4ls`.
  - Wire `kernel_core::fat32` for `fatload mmc 0:<part> <addr> <path>` and `fatls`.
  - Set `$filesize` (hex) after every load, matching U-Boot convention.
- [ ] **Performance target:** Measure 30.5 MiB ext4 kernel load time on physical Pi 3 B (target ≤ 2.0 s, matching U-Boot's 1.26 s).

**Gate:** Host tests against a real `mke2fs`-formatted ext4 + FAT32 disk image; QEMU smoke verifies `mmc part`, `saveenv` across reboot (including simulated torn primary copy), `fatload`, and `ext4load`.

---

### Phase 3 — FDT Editor & ARM64 Kernel Handoff (`fdt`, `booti`, `go`)
**Goal:** Patch `/chosen/bootargs` and initrd ranges in the hardware DTB and boot both the HATOS Rust kernel and the upstream Linux v7.3.7 fallback kernel cleanly.

- [ ] **Pure-Rust `#![no_std]` FDT Editor** (`src/fdt_edit.rs`):
  - Build on `kernel_core::dtb` with `FDT_NOP`-safe traversal.
  - Support relocating/expanding a DTB into a writable buffer (`fdt_open_into`), updating/inserting string and u64 properties under `/chosen` (`bootargs`, `linux,initrd-start`, `linux,initrd-end`), and verifying FDT header totalsize/alignment (`8`-byte aligned).
  - Implement `fdt addr <addr>`, `fdt print [path]`, `fdt set <path> <prop> <val>`.
  - Host unit tests: round-trip patched DTBs through `kernel_core::dtb::parse_dtb` and `dtc -I dtb -O dts`.
- [ ] **ARM64 `booti` & `go` handoff** (`src/arch/handoff.rs`):
  - Validate kernel header with `hatos_boot::image::Arm64ImageHeader::parse` and `compute_load_range` (refuse overlap with `hatos-boot` or DTB).
  - If `initrd_addr` is not `-`, patch `linux,initrd-start` / `linux,initrd-end` into the DTB.
  - Patch `$bootargs` into `/chosen/bootargs` when set.
  - Clean D-cache over kernel + DTB + initrd ranges, disable MMU and D-cache, invalidate I-cache, issue `dsb sy; isb`, and branch to kernel entry with `x0 = dtb_pa, x1 = 0, x2 = 0, x3 = 0` (per `Documentation/arch/arm64/booting.rst`).
  - `go <addr>`: flush caches and jump directly to raw AArch64 payload (used for bare-metal tests and watchdog stall tests).

**Gate:** QEMU smoke boots both `hatos-kernel` (`Image`) and upstream Linux (`HATOS_KERNEL=linux`) from ext4 via `hatos-boot` `booti` all the way to `hatos-init` PID 1 and shell prompt.

---

### Phase 4 — Autoboot, A/B Slot Selector & Physical Pi 3 B Watchdog Verification
**Goal:** Full drop-in replacement for U-Boot in HATOS's two-slot update flow (`docs/system-updates.md`, #93).

- [ ] **Autoboot loop** (`src/autoboot.rs`):
  - Read `bootdelay` (default `2` s; `0` skips wait; `-2` disables interrupt).
  - Print `Hit any key to stop autoboot: N` with 1-second ticks via `CNTPCT_EL0`; any UART byte drops to `hatos-boot>`.
- [ ] **Integrated A/B boot flow**:
  - Load redundant MMC env; if both copies fail CRC32, log a clear error and enter serial recovery (`hatos-boot>`) rather than booting an unknown slot (per `docs/system-updates.md`).
  - Call `hatos_boot::boot::select_boot_slot(&mut env)`.
  - If `decision.is_trial`: persist `hatos_trial_left=0` to the inactive MMC env copy **before** loading/jumping. If saving fails, fall back immediately to `confirmed`.
  - Load `/boot/Image` from `decision.target.mbr_partition()` (`p2` or `p3`), set `hatos.root=LABEL=hatos-root-a|b`, arm BCM2837 watchdog if `decision.watchdog_ms` is `Some(ms)`, and `booti`.
  - On any load/header error for a trial slot, disarm watchdog (or keep safe), switch to `decision.fallback`, and boot the confirmed slot.
- [ ] **`hatos-image` & `just` integration**:
  - Add `HATOS_PI_KERNEL8=hatos-boot` option to `scripts/install-pi3-sd.py` and `hatos-image` so `hatos-boot.img` can be installed as `kernel8.img` on p1.
- [ ] **Physical Pi 3 B bench verification** (spare/backed-up card):
  - Verify `hatos-boot` loads HATOS from ext4, reaches SSH, and confirms read-only root + writable `/data`.
  - Intentionally stall a trial slot payload before PID 1 with 9 s watchdog armed; verify BCM2837 resets the Pi, `hatos-boot` returns in ~12 s, sees `hatos_trial_left=0`, and boots the confirmed slot cleanly.
  - Record exact timings and UART transcripts in `worklog.md`.

**Gate:** QEMU A/B fallback smoke + physical Pi 3 B watchdog rollback test pass.

---

### Phase 5 — Verified Boot (FIT Images & Cryptographic Signatures)
**Goal:** Reimplement U-Boot's FIT (`bootm`) verified boot in pure Rust without OpenSSL/C.

- [ ] **FIT (Flattened Image Tree) parser** (`src/fit.rs`): parse `.itb` FDT containers (`/images/*`, `/configurations/*`, `hash-1` SHA-256 nodes, `signature-1` nodes) using `kernel_core::dtb`.
- [ ] **Pure-Rust SHA-256 & Ed25519 verification**: verify image digests and signatures against a compile-time or provisioned public key before `booti`/`bootm` handoff (aligning with `docs/system-updates.md` release signing).
- [ ] **Optional decompression**: pure-Rust `gzip`/`lz4` support if compressed kernels/initrds are desired.

**Gate:** Host tests with valid, tampered, and wrong-key FIT images; QEMU `bootm` verified-boot smoke test.

---

### Phase 6 — Extended U-Boot Parity (UART Chainload, Network Boot, Display/USB)
**Goal:** Optional capabilities to retire `hatos-uartboot` and support headless/interactive recovery over network or HDMI.

- [ ] **Built-in `HBT1` UART recovery** (`loadhbt` command): absorb `hatos-uartboot`'s framed CRC32 + dynamic baud-rate protocol so a single `hatos-boot` binary serves both production SD boot and bench UART deploys (`just deploy-pi3`).
- [ ] **Network boot (`dhcp`, `tftpboot`, `ping`)**: reuse `smoltcp` (already in `kernel/Cargo.toml`) over DWC2 + SMSC9514 (Pi 3 B) / CDC-ECM (QEMU) for PXE/TFTP kernel fetching.
- [ ] **HDMI boot splash & USB HID keyboard**: reuse VideoCore Property Mailbox framebuffer init to show a minimal boot status banner and allow USB keyboard autoboot interruption on physical Pi 3 B.

---

## Explicit Non-Goals

To keep `hatos-boot` small, auditable, and maintainable, it intentionally does **not** aim to reimplement:
- Multi-architecture or multi-board support beyond `AArch64` BCM2837 / Raspberry Pi 3 B and QEMU `raspi3b` (keep board MMIO DTB-driven so Pi 4/5 can be added cleanly later, without premature abstraction).
- U-Boot SPL/TPL (on Raspberry Pi 3 B, VideoCore `bootcode.bin` + `start.elf` already initialize SDRAM and load `kernel8.img`).
- UEFI (`EFI_LOADER`), ACPI, legacy `uImage` (CRC32 pre-FIT), or full POSIX Hush scripting (keep command chaining, variables, and `run` simple and deterministic).
- C code or bindgen wrappers of upstream U-Boot.

---

## Verification & Quality Rules

- Every phase adds host unit tests (`cargo test --manifest-path kernel/Cargo.toml --target x86_64-unknown-linux-gnu -p hatos-boot`) before bare-metal integration.
- `just check-kernel` and `just check-licenses` must remain green at every commit.
- Update `docs/architecture.md`, `docs/system-updates.md`, `README.md`, and append milestones/measurements to `worklog.md` as each phase lands.
