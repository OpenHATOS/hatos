# kernel-core

Hardware-independent, host-testable building blocks for the HATOS Rust kernel. The library is `no_std` outside its test configuration and is part of the separate [kernel workspace](../../Cargo.toml).

## Scope

The library collects kernel-facing primitives and parsers, including Linux ABI definitions, device tree and ELF parsing, filesystem and block support, memory and process helpers, USB classes, and device protocol structures. The actual kernel and board drivers live in the other kernel crates; this library is not a bootable kernel by itself.

## Development

From the repository root, run:

```sh
cargo test --manifest-path kernel/Cargo.toml -p kernel-core
```

See the [project README](../../../README.md) and [testing guide](../../../docs/testing.md) for whole-system builds and verification. Host tests exercise reusable logic; they do not replace QEMU or physical-board testing.

Licensed under GPL-2.0-or-later, as specified in the kernel workspace manifest.
