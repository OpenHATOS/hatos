# hatos-boot

A pure-Rust AArch64 second-stage bootloader for the Raspberry Pi 3 B and QEMU `raspi3b`. It has a bare-metal serial console and a host-testable `no_std` library containing the boot logic.

## What it does

The loader initializes the serial console and memory mapping, reads supported files from SD storage, edits the device tree, and boots an ARM64 image. Its commands include U-Boot-style environment and command handling, A/B slot selection, watchdog control, FIT image verification, and HBT1 UART loading. The library shares device-tree parsing with `kernel-core`.

The loader implements the subsystems HATOS needs; it is not a general replacement for every U-Boot feature. For current integration and limitations, see the [architecture](../../../docs/architecture.md) and [kernel build guide](../../../docs/kernel-build.md).

## Build and test

From the repository root:

```sh
cargo test --manifest-path kernel/Cargo.toml -p hatos-boot
just build-boot
just smoke-boot
```

The smoke test boots the loader in QEMU and exercises the integrated boot path. Host tests alone do not verify hardware. See the [testing guide](../../../docs/testing.md) for prerequisites and details.

Licensed under GPL-2.0-or-later, as specified by the kernel workspace.
