# Kernel and image build

[Wiki home](README.md) · [Architecture](architecture.md) · [Testing](testing.md)

## Inputs and generated outputs

The build entry point is [scripts/build-qemu.sh](../scripts/build-qemu.sh),
invoked by `just build`. It performs these steps:

1. Build the complete Cargo workspace in release mode for ARM64 musl.
2. Copy `hatos-init` into the generated rootfs staging directory as `init`.
3. Generate an initramfs manifest containing `/init`, binaries, keys, and all
   `config/units/*` definitions under `/etc/hatos/units/`.
4. Copy the maintained kernel fragment and append its absolute manifest path.
5. Resolve that fragment through Linux's `allnoconfig` mechanism.
6. Build the uncompressed ARM64 `Image` and the upstream Pi 3 B DTB.
7. Generate a separate DTB describing QEMU's initialized framebuffer.

| Host path | Meaning |
| --- | --- |
| `linux/` | Pinned upstream Linux source submodule |
| `config/qemu-pi3.config` | Maintained configuration input |
| `target/aarch64-unknown-linux-musl/release/` | Cross-built Rust executables |
| `build/rootfs/init` | Staging copy of PID 1 |
| `build/initramfs.list` | Generated guest-file manifest |
| `build/linux-qemu/seed.config` | Generated fragment with absolute initramfs path |
| `build/linux-qemu/.config` | Fully resolved Linux configuration |
| `build/linux-qemu/arch/arm64/boot/Image` | Bootable uncompressed kernel with initramfs |
| `build/linux-qemu/arch/arm64/boot/dts/broadcom/bcm2837-rpi-3-b.dtb` | Upstream board DTB |
| `build/qemu-pi3-display.dtb` | Generated QEMU display DTB |

All Linux build commands use `O=build/linux-qemu` with an absolute path. Source
files and generated objects remain separate. There is no post-boot installation
step and no guest package database.

## Changing configuration

Edit [config/qemu-pi3.config](../config/qemu-pi3.config), then run `just build`.
Do not edit only the generated `.config`: the next build regenerates it from
the maintained fragment. Kconfig may disable a requested symbol if its
prerequisites are missing. Always inspect the resolved config after adding a
feature, for example:

```sh
rg '^CONFIG_(SHMEM|TMPFS|THERMAL|BCM2835_THERMAL|UNIX|EPOLL)=' build/linux-qemu/.config
```

The current kernel enables the BCM2835-family ARM64 platform, four CPUs,
PL011 serial diagnostics, virtual consoles, simplefb, USB DWC2/HID/evdev for keyboard and tablet,
Unix-domain sockets, epoll and related event interfaces, tickless idle,
high-resolution timers, thermal monitoring,
procfs/sysfs/devtmpfs, and full shared-memory/tmpfs support.

IPv4 TCP/UDP (`CONFIG_INET`), USB networking (`USB_USBNET`, `USB_NET_CDCETHER`,
`USB_NET_RNDIS_HOST`), Unix98 PTYs, and BCM2835 hardware randomness are enabled
for [networking and SSH](networking-ssh.md). Block storage, loadable modules,
and unrelated platforms remain omitted.

Full `CONFIG_SHMEM=y` and `CONFIG_TMPFS=y` matter: the minimal fallback with
shared memory disabled can provide a tmpfs-named filesystem without the bounded
capacity needed by the runtime-filesystem gauge. See [telemetry](telemetry.md).

## Display description

[prepare-display.py](../scripts/prepare-display.py) copies the upstream DTB and
adds `/framebuffer@3c100000` with `compatible = simple-framebuffer`:

| Property | Value |
| --- | --- |
| Physical base | `0x3c100000` |
| Reserved frame size | `0x180000` bytes |
| Dimensions | 1024×768 |
| Format | `r5g6b5` |
| Stride | 2048 bytes |

This matches QEMU's framebuffer offset into its reserved VideoCore RAM. The GUI
recipe also sets QEMU's framebuffer dimensions to 1024×768. Linux's `simplefb`
and framebuffer console recognize the device; the compositor later switches
the console to graphics mode and writes pixels directly.

This is a QEMU-specific contract, not a physical-board firmware recipe. If the
display dimensions, reserved RAM, or pixel format change, update the DTB
preparation, QEMU options, compositor, client, and smoke test together.

## Packaging applications

The initramfs manifest includes directories and device nodes as well as files.
A packaged program uses a line such as:

```text
file /bin/hatos-ui $root/target/aarch64-unknown-linux-musl/release/hatos-ui 755 0 0
```

`$root` is expanded by the build script. The final fields are mode, UID, and
GID. The build does not need root privileges to describe these guest attributes.
The seed includes `CONFIG_INITRAMFS_SOURCE` with the manifest's absolute path.
Linux embeds the file contents in the kernel, so a userspace change requires a
new `Image`, even if kernel source did not change.

See [creating crates](creating-crates.md) for a complete packaging example.

## Working with the Linux submodule

The parent repository stores a Git submodule pointer to upstream Linux v7.3.7.
It is normal for `linux/` to be at a detached release-tag commit. Check it with:

```sh
git submodule status
git -C linux describe --tags --exact-match
git -C linux status --short
```

Keep the source clean for ordinary HATOS work. For an intentional kernel update,
select a reviewed upstream revision, rebuild and test both guest paths, update
the documentation, and commit the new gitlink in the parent repository. Fetching
an upstream tag alone does not update that parent gitlink.

## Experimental Rust kernel build (Milestone 1)

An experimental AArch64 Linux-ABI Rust kernel lives in a separate Cargo
workspace under `kernel/` (`kernel-core` + `hatos-kernel`), leaving `linux/`
untouched. Its current tested capability is **Milestone 1 (headless HATOS)**:
ARM64 Linux `Image` boot on QEMU `-M raspi3b`, `EL3`/`EL2` → `EL1` transition,
higher-half `TTBR1_EL1` MMU + `TTBR0_EL1` 3-level 4 KiB page tables, 4 KiB
bitmap frame allocator + 16 MiB kernel heap, `VBAR_EL1` exception vectors,
100 Hz ARM Generic Timer IRQs, BCM2835 HW RNG, 4-core SMP spin-table bring-up,
PL011 TX/RX UART interrupts, `FDT_NOP`-safe DTB discovery, static ELF64 loading
with I-cache sync, `.ex_table`-protected `uaccess`, preemptive SMP scheduling
with eager `fork()`/`execve()`/NEON preservation, VFS (`/` CPIO rootfs,
64 MiB `/run` tmpfs, `/proc`, `/sys`, `/dev`, `/dev/pts` stub), pipes, and
`AF_UNIX` sockets. This boots unmodified `/init` (`hatos-init` PID 1) into
`console.target`, `hatos-console`, interactive `hatos-shell`, and `hatosctl`.

Material limits of the current Rust kernel compared to Linux:
- Headless only: no `/dev/fb0` framebuffer, Wayland `SCM_RIGHTS` FD passing, or
  DWC2 USB HID input yet (planned for Milestone 2).
- No USB CDC-Ethernet, TCP/IP (`smoltcp`), or full Unix98 PTYs yet (`hatos-net`
  and `hatos-sshd` remain Linux-only; planned for Milestone 3).
- Uses eager `fork()` page copying (instead of CoW) and single-user root-only
  permissions (`UID = 0`).
- Milestone 1 headless boot (4 CPUs, PID 1, `hatos-console`, interactive shell,
  and `/bin/hatosctl status`) is verified on both QEMU `-M raspi3b` and a
  physical Raspberry Pi 3 Model B Rev 1.2 via PL011 serial console.

```sh
just check-kernel           # fmt, clippy (host + aarch64-unknown-none-softfloat), host tests, docs
just build-rust-kernel      # build userspace initramfs, compile standalone DTB, build Rust Image
just build-rust-kernel-slim # fast ~160 KiB kernel-only Image (uses external DTB initrd)
just build-uartboot         # build 4 KiB AArch64 UART chainloader (hatos-uartboot)
just boot-rust-kernel       # boot build/rust-kernel/Image in headless QEMU raspi3b
just smoke-rust-kernel      # build and verify Milestone 1 PID 1, shell, 4 CPUs, and hatosctl
just smoke-uartboot         # verify hatos-uartboot + slim kernel + external initrd in QEMU
just deploy-pi3             # power-cycle Pi 3 B, upload slim kernel over UART, boot to hatos>
just smoke-pi3              # deploy-pi3 + live Milestone 1 and 80-byte serial burst check
```

[scripts/build-rust-kernel.sh](../scripts/build-rust-kernel.sh) packs the same
userspace binaries into `build/rust-kernel/initramfs.cpio` via
[scripts/pack-initramfs.py](../scripts/pack-initramfs.py), compiles
`kernel/dts/qemu-raspi3b.dts` with `dtc` (requiring no Linux checkout), and
writes `build/rust-kernel/Image`. Requires the
`aarch64-unknown-none-softfloat` Rust target (`kernel/rust-toolchain.toml`).

## Physical Pi deployment (UART chainloader workflow)

For rapid bare-metal iteration on a physical Raspberry Pi 3 B without swapping
the SD card:

1. Copy the official Pi 3 B boot firmware (`bootcode.bin`, `start.elf`,
   `fixup.dat`, `bcm2710-rpi-3-b.dtb`, `overlays/disable-bt.dtbo`),
   `build/rust-kernel/uartboot.img` as `kernel8.img`, and
   `build/rust-kernel/initramfs.cpio` onto a FAT32 SD card once.
2. Set `config.txt` to enable 64-bit boot, PL011 on GPIO14/15, and external
   initrd loading:
   ```ini
   arm_64bit=1
   kernel=kernel8.img
   initramfs initramfs.cpio 0x08000000
   enable_uart=1
   dtoverlay=disable-bt
   uart_2ndstage=1
   ```
3. Run `just deploy-pi3` or `just smoke-pi3` over the
   [XIAO RP2040 UART bridge](../tools/xiao-uart-bridge/README.md) to stream a
   fresh `Image-slim` (~160 KiB) at `921600` baud with CRC32 verification and
   boot straight into HATOS (pass `--initrd build/rust-kernel/initramfs.cpio`
   to `scripts/deploy-pi3.py` whenever userspace also changes).

The VM's generated framebuffer node and fixed temperature model still do not
prove physical-board GUI operation; physical HDMI/framebuffer and USB HID
validation remain planned for Milestone 2.

Related: [troubleshooting](troubleshooting.md) · [GUI and Wayland](gui-wayland.md)
