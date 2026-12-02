# HATOS

HATOS is a system built on Linux with Rust userspace from PID 1 onward. The goal
is a small, purpose-built graphical system, rather than a full desktop environment.
Open-source Rust crates and statically linked native libraries, including musl,
are welcome.

We develop against QEMU's Raspberry Pi 3 B machine first, then adapt the system
to a physical Raspberry Pi 3 B. The current graphical work is a Slint proof of
concept that renders directly to the framebuffer. A custom Rust Wayland
compositor is a later phase; the proof of concept does not use Wayland or X11.

## Architecture

| Component | Responsibility |
| --- | --- |
| `linux/` | Upstream kernel submodule, pinned to v7.3.7 |
| `crates/hatos-init` | Rust PID 1; mount virtual filesystems and supervise the initial application |
| `crates/hatos-shell` | Rust command interpreter and headless diagnostic shell |
| `crates/hatos-ui` | Slint graphical console, software renderer, framebuffer/input adapter |
| `config/qemu-pi3.config` | Minimal kernel configuration for the emulated board |

The boot chain is Linux → embedded `/init` → Rust userspace. GUI mode starts the
Slint application; headless mode starts the diagnostic shell. Future service
management and Wayland work should preserve this separation.

## Fedora setup

Install Rust through rustup; `rust-toolchain.toml` pins Rust 1.100.0 and the
`aarch64-unknown-linux-musl` target. Install host tools:

```sh
sudo dnf install just make gcc gcc-aarch64-linux-gnu binutils-aarch64-linux-gnu flex bison bc dtc qemu-system-aarch64
```

Clone with the kernel submodule:

```sh
git clone --recurse-submodules https://github.com/kerryhatcher/hatos.git
cd hatos
# For an existing clone:
git submodule update --init --recursive
```

## Build and run

```sh
just build  # Static ARM64 Rust applications, embedded initramfs, kernel, board DTBs
just gui    # Build and open the direct-display Slint proof of concept
just boot-gui # Open existing graphical build artifacts
just run    # Build and start the headless diagnostic shell
just boot   # Start existing artifacts with serial diagnostics
just smoke  # Build and verify the headless guest
just check  # Rust formatting, lint, tests, documentation
```

Close the graphical QEMU window to stop that VM. For headless QEMU, exit with
Ctrl+A, then X. Set `JOBS` to limit kernel build parallelism or `CROSS_COMPILE`
to change the kernel compiler prefix. Cargo's linker is configured separately
in `.cargo/config.toml`.

## Display and input

The direct-display proof of concept uses Slint's software renderer with an
embedded DejaVu font (with Slint runtime font discovery disabled) and a QEMU-specific 1024×768 RGB565 framebuffer adapter.
USB keyboard events are read through Linux evdev. No compositor or desktop
services are required. The adapter is deliberately separate from the Slint UI
so that a Wayland backend can replace it later. Its initial keyboard mapping
is US layout; full layout handling, clipboard, mouse support, and terminal
emulation are future work.

The graphical console invokes the shell for each submitted command. It is a
command console, not a PTY terminal: pipes, quoting, job control, and persistent
shell session state are not implemented. Commands currently run synchronously, so a
long-running command blocks UI interaction until it finishes. The headless shell supports `help`,
`uname`, `cpuinfo`, `meminfo`, `pid`, `pwd`, `cd`, `ls`, `cat`, and `echo`.

## Build artifacts and kernel scope

All kernel output lives in `build/linux-qemu/`; the upstream source submodule
stays clean. `build/linux-qemu/.config` is resolved from `allnoconfig` and the
maintained configuration fragment. The build generates a display DTB describing
QEMU's initialized VideoCore framebuffer, without modifying upstream sources.
That display description must be revisited for physical hardware.

The kernel includes virtual consoles, simplefb, USB HID input, and serial
support for diagnostics. Networking, block storage, loadable modules, and unused
platform drivers are omitted. Applications are embedded in the initramfs, so
no disk image or separate root filesystem is required. Fonts and their license
are bundled under `crates/hatos-ui/assets/`.

See [AGENTS.md](AGENTS.md) for project intent and the requirement to update
documentation alongside code changes.
