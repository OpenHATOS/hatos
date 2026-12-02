# HATOS

HATOS is a system built on Linux with Rust userspace from PID 1 onward. The goal
is a small, purpose-built graphical system, rather than a full desktop environment.
Open-source Rust crates and statically linked native libraries, including musl,
are welcome.

We develop against QEMU's Raspberry Pi 3 B machine first, then adapt the system
to a physical Raspberry Pi 3 B. The initial direct-framebuffer Slint proof of
concept now has a custom Rust Wayland compositor between Linux and the GUI.
This is a deliberately limited Wayland proof of concept, not a general-purpose
compositor or desktop environment. It does not use X11.

## Architecture

```text
Linux → hatos-init (PID 1) → hatos-compositor → hatos-ui (Slint)
                                 ↓                ↕
                          framebuffer/evdev    hatos-shell
```

| Component | Responsibility |
| --- | --- |
| `linux/` | Upstream kernel submodule, pinned to v7.3.7 |
| `crates/hatos-init` | Rust PID 1; mount virtual filesystems and supervise the initial application |
| `crates/hatos-compositor` | Custom Wayland server; own framebuffer and input, launch the Slint client |
| `crates/hatos-ui` | Slint graphical console; software renderer and Wayland client adapter |
| `crates/hatos-shell` | Rust command interpreter and headless diagnostic shell |
| `config/qemu-pi3.config` | Minimal kernel configuration for the emulated board |

GUI mode uses a real Unix-domain Wayland socket, xdg-shell configuration,
file-descriptor transfer through `wl_shm`, buffer release, and `wl_keyboard`
events. The compositor is implemented with the Rust `wayland-server` and
`wayland-protocols` crates. The client adapter uses `wayland-client`, keeping
Slint's renderer and application interface separate from the compositor.
The client does not open framebuffer or input devices in Wayland mode.

## Fedora setup

Install Rust through rustup; `rust-toolchain.toml` pins Rust 1.100.0 and the
`aarch64-unknown-linux-musl` target. Install host tools:

```sh
sudo dnf install just make gcc gcc-aarch64-linux-gnu binutils-aarch64-linux-gnu flex bison bc dtc qemu-system-aarch64
```

All guest executables are statically linked. The Wayland protocol implementation
uses the Rust backend; guest libwayland, a system compositor, fontconfig, and a
udev daemon are not required. The font is embedded at build time.

Clone with the kernel submodule:

```sh
git clone --recurse-submodules https://github.com/kerryhatcher/hatos.git
cd hatos
git submodule update --init --recursive
```

## Build and run

```sh
just build         # Static ARM64 Rust apps, embedded initramfs, kernel, DTBs
just gui           # Build and open the custom Wayland compositor + Slint client
just boot-gui      # Open existing graphical build artifacts
just run           # Build and start the headless diagnostic shell
just boot          # Start existing artifacts with serial diagnostics
just smoke         # Build and verify headless guest commands, CPUs, and memory
just smoke-wayland # Build; verify Wayland rendering and USB keyboard command entry
just check         # Rust formatting, lint, tests, documentation
```

Close the graphical QEMU window to stop that VM. For headless QEMU, exit with
Ctrl+A, then X. Set `JOBS` to limit kernel build parallelism or `CROSS_COMPILE`
to change the kernel compiler prefix. Cargo's linker is configured separately
in `.cargo/config.toml`.

The GUI launch uses the kernel argument `hatos.gui=1`. PID 1 mounts procfs,
sysfs, and devtmpfs, then supervises the compositor. The compositor creates
`/run/hatos/wayland-0` inside a directory with mode 0700 and launches the Slint
client with `XDG_RUNTIME_DIR`, `WAYLAND_DISPLAY`, and `HATOS_UI_BACKEND=wayland`.
The compositor exits if its client exits; PID 1 restarts the graphical session.
Headless mode starts the diagnostic shell instead.

## Display, input, and limits

The compositor presents one fullscreen 1024×768 XRGB/ARGB8888 shared-memory
surface, converting it to the emulated RGB565 framebuffer. Alpha is treated as
opaque. It accepts one client per session. Pool sizes and buffer bounds are
checked before reading client files. Pool resizing, popups, multiple windows,
output negotiation, scaling, GPU acceleration, clipboard, and drag-and-drop
are not implemented. This protocol subset is tested with HATOS's own Slint
adapter; arbitrary Wayland applications are not yet supported.

The compositor forwards USB evdev keyboard events over `wl_keyboard`, advertising
`NoKeymap`. The client currently applies a basic US mapping. XKB keymaps,
international layouts, pointer/touch input, and full modifier/repeat handling
are future work. The old direct framebuffer adapter remains in `hatos-ui` for
development, selected when `HATOS_UI_BACKEND` is not `wayland`.

The graphical console invokes `hatos-shell --command` for each submission. It
is not a PTY terminal: pipes, quoting, job control, and persistent session state
are not implemented. Commands run synchronously and can block UI interaction.
The headless shell supports `help`, `uname`, `cpuinfo`, `meminfo`, `pid`, `pwd`,
`cd`, `ls`, `cat`, and `echo`.

## Verification and artifacts

`just smoke-wayland` boots a separate headless QEMU instance, waits for the
compositor's first rendered frame, injects a command through the virtual USB
keyboard using QMP, and verifies its response through guest serial diagnostics.
It captures `build/wayland-smoke.ppm` and saves `build/wayland-smoke.log`.
The test terminates only its own QEMU process; it leaves the interactive GUI alone.

All kernel output lives in `build/linux-qemu/`; the upstream Linux submodule
stays clean. The resolved `.config` starts from `allnoconfig` plus our maintained
fragment. The generated display DTB describes QEMU's initialized VideoCore
framebuffer and must be revisited for physical hardware.

The kernel includes virtual consoles, simplefb, USB HID/evdev, Unix sockets,
and serial diagnostics. IP networking, block storage, loadable modules, and
unused platform drivers are omitted. Apps are embedded in the initramfs; no disk
image or separate root filesystem is required. Fonts and their license are in
`crates/hatos-ui/assets/`.

See [AGENTS.md](AGENTS.md) for project intent and development instructions.
