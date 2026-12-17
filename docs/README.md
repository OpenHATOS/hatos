# HATOS documentation

HATOS runs a bare-metal AArch64 Linux-ABI Rust kernel (`kernel/`, the default
via `HATOS_KERNEL=rust`) and Rust userspace starting at PID 1, with the pinned
upstream Linux v7.3.7 submodule (`linux/`) kept untouched as a one-command
fallback (`HATOS_KERNEL=linux` or `just *-linux`). HATOS is a general-purpose
OS; its first supported board is the Raspberry Pi 3 B. It currently targets
both QEMU's Raspberry Pi 3 B machine and physical Raspberry Pi 3 Model B Rev 1.2 hardware
(HDMI Wayland/Iced GUI, USB HID, Ethernet, CYW43438 Wi-Fi, 3.5 mm PWM+DMA
audio, FAT32 microSD `/data`, and VideoCore IV MMAL 1080p H.264 video decode).
This wiki describes the implementation in this repository, including its
current limits.

## Start here

| Your goal | Read |
| --- | --- |
| Build and open HATOS for the first time | [Getting started](getting-started.md) |
| Launch, switch, and resume apps | [Launcher guide](launcher.md) |
| Use the console and gauges | [User guide](user-guide.md) |
| Manage services, boot targets, and restart policies | [Services and targets](services.md) |
| Connect remotely and configure the VM network | [Networking and SSH](networking-ssh.md) |
| Provision and recover Pi boot files over Ethernet | [U-Boot Ethernet](uboot-network.md) |
| Look up a host or guest command | [Command reference](commands.md) |
| Understand the boot chain and crate boundaries | [Architecture](architecture.md) |
| Implement packages for optional HATOS apps | [Hat Rack v1 format](hat-rack-format.md) |
| Add a Rust application or reusable library | [Creating crates](creating-crates.md) |
| Find or record an architecture decision | [Architecture decision records](adr/README.md) |
| Change the GUI or Wayland protocol path | [GUI and Wayland development](gui-wayland.md) |
| Add or interpret a system reading | [Telemetry](telemetry.md) |
| Read kernel panic records, the panic screen and kernel events | [Observability](observability.md) |
| Change the kernel or guest image | [Kernel and image build](kernel-build.md) |
| Compare stock x86-64 binaries across kernels | [x86-64 Linux compatibility](x86-linux-abi.md) |
| Check the pinned Linux 7.3.7 arm64 ABI matrix | [Linux ABI reference](linux-abi-reference.md) |
| Audit packaged POSIX Issue 8 (XCU) utilities | [POSIX utilities inventory](posix-utilities.md) |
| Review planned dynamic musl & file `mmap` support (D4) | [Dynamic userspace compatibility plan](superpowers/plans/2026-12-06-rust-kernel-dynamic-userspace.md) |
| Create bootable media (`hatos-imager` design & CLI) | [HATOS Imager design](imager-design.md) |
| Measure or investigate responsiveness | [Performance](performance.md) |
| Verify a change | [Testing](testing.md), [test classes and conventions](testing.md#test-classes-and-conventions) |
| Use or reproduce the physical x86-64 test machine | [x86-64 mini PC test machine](x86-mini-pc.md) |
| Diagnose a failure | [Troubleshooting](troubleshooting.md) |

## Reading paths

Users: [setup](getting-started.md) → [using HATOS](user-guide.md) →
[commands](commands.md) → [troubleshooting](troubleshooting.md).

Developers: [architecture](architecture.md) → [development workflow](development.md)
→ [crate tutorial](creating-crates.md) → [testing](testing.md).

Graphics developers: [architecture](architecture.md) → [GUI and Wayland](gui-wayland.md)
→ [kernel display setup](kernel-build.md) → [testing](testing.md).

## Documentation conventions

Shell blocks labeled **host** run in the repository directory on Fedora.
Blocks labeled **guest** run inside HATOS. Guest paths such as `/run/hatos`
refer to VM memory, not your workstation's files.

Pages link to related pages and to the code they describe. Start a contribution
with [AGENTS.md](../AGENTS.md); keep affected documentation updated in the same
commit as the implementation. Do not create or switch branches or worktrees unless the project owner
directs it; commit on the current branch. See [development workflow](development.md).

[Project overview](../README.md) · [Source repository](https://github.com/kerryhatcher/hatos)
