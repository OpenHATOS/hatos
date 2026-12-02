# HATOS

Minimal Linux for QEMU's Raspberry Pi 3 B (`raspi3b`), built on Fedora.

## Build and run

Required tools: `just`, `make`, `gcc`, `aarch64-linux-gnu-gcc`, ARM64 binutils,
`flex`, `bison`, `bc`, and `qemu-system-aarch64`.
On Fedora install the missing tools with:

```sh
sudo dnf install just make gcc gcc-aarch64-linux-gnu binutils-aarch64-linux-gnu flex bison bc qemu-system-aarch64
```

The `linux/` directory must contain the upstream Linux source (currently v7.3.7).

```sh
just build  # kernel, board DTB, and embedded initramfs
just boot   # boot existing artifacts; exit with Ctrl+A, then X
just run    # build and boot
just smoke  # build and verify guest commands, four CPUs, and memory
```

Build outputs and the smoke log are in `build/`. Set `JOBS` to limit build
parallelism or `CROSS_COMPILE` to override the cross-compiler prefix.

`config/qemu-pi3.config` is expanded from allnoconfig, avoiding the broad
ARM64 default configuration. The final resolved configuration is
`build/linux-qemu/.config`. Kernel modules, networking, block devices,
graphics, and USB are omitted. The uncompressed ARM64 kernel is
`build/linux-qemu/arch/arm64/boot/Image`.

The embedded `/init` is a small static AArch64 program with no libc dependency.
Its prompt supports `help`, `uname`, `cpuinfo`, `meminfo`, and `reboot`.
This is a boot verification environment, not a POSIX shell or full distribution.
No disk image, external firmware, or root filesystem download is required.
Physical-board deployment will require additional configuration and boot files.
