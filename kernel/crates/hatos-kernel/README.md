# hatos-kernel

The default HATOS bare-metal AArch64 kernel. It implements parts of the Linux userspace ABI for the Raspberry Pi 3 Model B and QEMU `raspi3b`, allowing HATOS to run statically linked AArch64 musl userspace.

The kernel handles CPU and memory setup, scheduling, system calls, virtual filesystems, networking, and board devices. Hardware-independent building blocks live in [kernel-core](../kernel-core/README.md). The pinned upstream Linux kernel remains an optional fallback.

## Build and test

From the repository root:

```sh
just build-rust-kernel
just check-kernel
just smoke
```

See the [kernel build guide](../../../docs/kernel-build.md) for build details and the [testing guide](../../../docs/testing.md) for QEMU and hardware checks. The [project README](../../../README.md) lists current limitations; Linux ABI compatibility is incomplete and the Rust kernel does not currently support file-backed `mmap`.

Licensed under GPL-2.0-or-later, as specified by the kernel workspace.
