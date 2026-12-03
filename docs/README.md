# HATOS documentation

HATOS runs Rust userspace on a Linux kernel, starting with a Rust PID 1. Its
current development target is QEMU's Raspberry Pi 3 B machine. A custom Rust
Wayland compositor presents a scrollable Slint app launcher, graphical terminal, and System Monitor with live guest gauges.
This wiki describes the implementation in this repository, including its
current limits. Physical-board deployment is a future step.

## Start here

| Your goal | Read |
| --- | --- |
| Build and open HATOS for the first time | [Getting started](getting-started.md) |
| Launch, switch, and resume apps | [Launcher guide](launcher.md) |
| Use the console and gauges | [User guide](user-guide.md) |
| Manage services, boot targets, and restart policies | [Services and targets](services.md) |
| Connect remotely and configure the VM network | [Networking and SSH](networking-ssh.md) |
| Look up a host or guest command | [Command reference](commands.md) |
| Understand the boot chain and crate boundaries | [Architecture](architecture.md) |
| Add a Rust application or reusable library | [Creating crates](creating-crates.md) |
| Change the GUI or Wayland protocol path | [GUI and Wayland development](gui-wayland.md) |
| Add or interpret a system reading | [Telemetry](telemetry.md) |
| Change the kernel or guest image | [Kernel and image build](kernel-build.md) |
| Measure or investigate responsiveness | [Performance](performance.md) |
| Verify a change | [Testing](testing.md), [test classes and conventions](testing.md#test-classes-and-conventions) |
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
