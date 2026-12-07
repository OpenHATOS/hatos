# HATOS open boot firmware (`bootcode`)

An open replacement for the closed Raspberry Pi 3 B boot chain
(`bootcode.bin`, `start*.elf`, `fixup*.dat`), being built from a disassembly of
the stock firmware and the public `VideoCore` IV documentation.

This directory is a scaffold. It establishes the architecture, the toolchain
wiring, and the register map; the bring-up itself is not implemented yet.

## Why the VPU image is C, not Rust

The Pi 3 B boot chain runs in two places:

| Stage | Runs on | ISA | Language here |
|---|---|---|---|
| stage 1 — clocks, UART, SDRAM, load + start the ARM | `VideoCore` IV VPU | `vc4` | **C / assembly** (`vc4/`) |
| stage 2 — FAT, ELF, kernel | ARM Cortex-A53 | `aarch64` | Rust (planned) |
| host tooling | build machine | `x86_64` | **Rust** (`crates/`) |

`rustc` and LLVM have **no `VideoCore` IV backend**, so the stage-1 image
cannot be written in Rust today. It is built with the `vc4-elf-gcc` cross
toolchain (see `build/tools/vc4-env.sh` at the repository root). Rust owns
everything it can: the register map (which generates the C header the VPU code
compiles against), the image/ELF tooling, and — next — the ARM stage-2 loader.

## Layout

```
bootcode/
  crates/hatos-bootcode/   Rust: register map + image/ELF tooling (safe, host-only)
  vc4/                     VPU stage-1: start.S, clock.c, timer.c, uart.c, main.c, vc4.h, linker.ld
  justfile                 build (needs vc4-elf-gcc) and check recipes
```

The register map lives once, in `crates/hatos-bootcode/src/regs.rs`. The build
runs `hatos-bootcode regs --c-header` to emit `vc4/regs.h`, so the C and Rust
sides cannot drift.

## Build

```sh
# from the repository root
. build/tools/vc4-env.sh          # vc4-elf-gcc/objdump/objcopy on PATH
just -f bootcode/justfile build   # -> bootcode/build/bootcode.bin

# Rust-only checks (no VC4 toolchain needed)
just -f bootcode/justfile check
```

## Image facts (verified against the stock `bootcode.bin`)

- The Boot ROM loads the image at `0x80000000` (L2 cache used as RAM before
  SDRAM is up) and enters at `0x80000200`; the first `0x200` bytes are zero.
- `version r0` returns a VPU version/CPU id whose bits 4..15 are the chip
  revision, which the stock firmware branches on.
- System timer and delay use `ST_CLO` (`0x7e003004`), made 1 MHz via
  `CM_TIMERCTL`/`CM_TIMERDIV`.
- The stock PLL math is floating point and writes registers through pointers
  held in data structures (`CM_PLLC`, `A2W_PLLC_*`, `CM_PLLD`, `A2W_PLLD_*`).
- The stock hand-off copies a ~512-byte routine to `0x60004000`, invalidates
  the L1 instruction cache (`L1_IC0_CONTROL`, `0x7ee02000`), and jumps to the
  `start.elf` ELF entry.

See `../build/pi3-firmware/analysis/bootcode-entry-annotated.md` for the
annotated entry path and `../worklog.md` for the investigation notes.

## Status

- [x] Register map and C-header generation
- [x] Image layout and ELF entry tooling
- [x] Buildable stage-1 image (GPIO + PL011 banner)
- [x] System timer (1 MHz), UART clock (3 MHz) and `udelay`, all from the crystal
- [x] VPU PLL (PLLC, 250 MHz) with a lock-check fallback to the crystal
- [x] LPDDR2 SDRAM bring-up (DDR PLL 398.4 MHz, timings, PVT calibration, self test) — untested on hardware
- [x] SD card (SDHOST, SD/SDHC, 4-bit) and FAT16/32 reads (8.3 + long names) — untested on hardware
- [ ] Load `armstub8` + kernel and start the ARM
- [ ] Rust ARM stage-2 loader

## Provenance

The register names come from the Broadcom `VideoCore` IV headers vendored by
[hermanhermitage/videocoreiv] and [redox-rpi/rpi-open-firmware]. The bring-up
*behaviour* (which registers, in what order) was recovered by disassembling the
stock `bootcode.bin` with `vc4-elf-objdump` from the redox-rpi `vc4-toolchain`.
No stock code is copied. The `redox-rpi` `bootcode/` (GPLv2+) is a working
open stage-1 on the 3B+ and is the main reference for behaviour and for the
SDRAM sequence.

[hermanhermitage/videocoreiv]: https://github.com/hermanhermitage/videocoreiv
[redox-rpi/rpi-open-firmware]: https://github.com/redox-rpi/rpi-open-firmware
