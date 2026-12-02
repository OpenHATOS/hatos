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

## Documentation wiki

Start at [docs/README.md](docs/README.md) for the cross-linked documentation.

- [Getting started](docs/getting-started.md) and [user guide](docs/user-guide.md)
- [Creating crates](docs/creating-crates.md) and [development workflow](docs/development.md)
- [Architecture](docs/architecture.md), [Wayland GUI](docs/gui-wayland.md), and [telemetry](docs/telemetry.md)
- [Kernel build](docs/kernel-build.md), [testing](docs/testing.md), and [troubleshooting](docs/troubleshooting.md)

## Architecture

```text
Linux → hatos-init (PID 1) → hatos-compositor → launcher + app processes
                                 ↓                ↕
                          framebuffer/evdev    hatos-shell
```

| Component | Responsibility |
| --- | --- |
| `linux/` | Upstream kernel submodule, pinned to v7.3.7 |
| `crates/hatos-init` | Rust PID 1; mount virtual filesystems and supervise applications and network services |
| `crates/hatos-compositor` | Wayland server, app supervision, fullscreen focus and input |
| `crates/hatos-graphics` | Shared damage geometry and event waits |
| `crates/hatos-apps` | Shared application catalog and launch allowlist |
| `crates/hatos-ui` | Slint launcher and app roles, software renderer, Wayland adapter |
| `crates/hatos-telemetry` | Guest thermal, CPU, memory, and runtime-filesystem sampling |
| `crates/hatos-net` | Rust IPv4 configuration and TCP/UDP probes |
| `crates/hatos-sshd` | Rust SSH server, key generation, exec and PTY sessions |
| `crates/hatos-shell` | Rust command interpreter and headless diagnostic shell |
| `config/qemu-pi3.config` | Minimal kernel configuration for the emulated board |

GUI mode starts a scrollable app launcher. Click an icon to launch or resume an
app, and press Super/Windows to return without closing it. Console, System
Monitor, Notes, Uptime Clock, Files, and About run as distinct, single-instance
processes using roles of the shared Slint executable. An Apps
button offers the same navigation when the host intercepts Super.

The custom Wayland compositor owns display/input access and switches between
cached fullscreen client surfaces. It accepts multiple registered app clients,
routes input only to the foreground app, and preserves background app state.
See [launcher and app lifecycle](docs/launcher.md).

## Fedora setup

Install Rust through rustup; `rust-toolchain.toml` pins Rust 1.100.0 and the
`aarch64-unknown-linux-musl` target. Install host tools:

```sh
sudo dnf install just make gcc clang openssh-clients gcc-aarch64-linux-gnu binutils-aarch64-linux-gnu flex bison bc dtc qemu-system-aarch64 python3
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
just smoke-launcher # Click/scroll, Super, independent PIDs, Notes retention
just bench-ui      # Multi-app performance measurements
just check         # Rust formatting, lint, tests, documentation
```

Close the graphical QEMU window to stop that VM. For headless QEMU, exit with
Ctrl+A, then X. Set `JOBS` to limit kernel build parallelism or `CROSS_COMPILE`
to change the kernel compiler prefix. Cargo's linker is configured separately
in `.cargo/config.toml`.

The GUI launch uses the kernel argument `hatos.gui=1`. PID 1 mounts procfs,
sysfs, devtmpfs, and devpts, mounts `/run` as a 64 MiB tmpfs, then supervises
the compositor, network configurator, and SSH daemon. The compositor creates `/run/hatos/wayland-0` inside a mode-0700
directory and launches each Slint app with `XDG_RUNTIME_DIR`, `WAYLAND_DISPLAY`,
`HATOS_UI_BACKEND=wayland`, and its `HATOS_APP_ID`.
The compositor supervises the launcher and app processes. Exiting apps are removed;
foreground app exit returns to the launcher. PID 1 restarts an exited compositor.
Headless mode starts the diagnostic shell instead.

## Display, input, and limits

There is one fullscreen surface per app, fixed at 1024×768. Native clients use
RGB565 directly; XRGB/ARGB8888 remains a compatibility path. The compositor
updates damaged pixels in a mapped framebuffer and draws a small software cursor.
The launch catalog is an allowlist; requests do not execute arbitrary paths.
Apps remain running when hidden and are resumed rather than duplicated. Hidden
UI rendering and sampling pause; their process state is retained. Event loops
wait on file descriptors instead of continuously polling. See
[performance](docs/performance.md) for the measured workload and tradeoffs.

QEMU provides a USB keyboard and absolute-position USB tablet. The compositor
forwards pointer motion, left clicks, wheel scrolling, and keyboard input through
Wayland. Super is consumed globally by the compositor. The client currently
uses a basic US key map; international layouts and full modifier/repeat support
remain future work. General-purpose Wayland clients, multiple surfaces per app,
resizing, GPU acceleration, clipboard, and privilege isolation are not implemented.

The Console invokes `hatos-shell --command` per submission. It is not a PTY
terminal: pipes, quoting, job control, and persistent command-process state are
not implemented. Commands can block that app, but Super still works because the
compositor is a separate process. Notes is a RAM-only scratchpad, Files is a
read-only directory viewer, and Uptime Clock measures time since guest boot.

## Live gauges

Console and System Monitor refresh four gauges once per second while visible,
using guest kernel data:

| Gauge | Source | Meaning |
| --- | --- | --- |
| SoC temperature | CPU/SoC thermal zone under `/sys/class/thermal` | Degrees Celsius; gauge scale 0–100 °C |
| CPU usage | Deltas of aggregate `/proc/stat` counters | Busy time across all guest CPUs; idle and I/O wait excluded |
| RAM usage | `/proc/meminfo` | `(MemTotal - MemAvailable) / MemTotal`; detail shows MiB |
| Runtime filesystem | `statvfs(/run)` | Allocated blocks as a fraction of the 64 MiB runtime filesystem |

Temperature is the one hardware-sensor reading. QEMU emulates it at a fixed
value near 25 °C; it is not the host workstation's temperature. The other three
are live resource metrics, not additional physical sensors. Thermal zones are
discovered by their `type` rather than assuming zone zero is the CPU.

PID 1 mounts `/run` as a 64 MiB tmpfs. This filesystem is RAM-backed, contains the
Wayland socket and shared rendering buffer, and does not represent a disk.
The gauge targets `/run` rather than the initramfs root so its capacity is
explicit and reproducible. RAM and runtime-filesystem usage overlap; do not add
them together. CPU usage needs two valid samples; missing or failed sources
show `Unavailable` instead of fabricated values. These are monitoring gauges,
not thermal control or alarm policies.

Kernel interface references: [thermal sysfs](https://docs.kernel.org/driver-api/thermal/sysfs-api.html),
[procfs counters](https://docs.kernel.org/filesystems/proc.html), and
[QEMU's thermal model](https://gitlab.com/qemu-project/qemu/-/blob/master/hw/misc/bcm2835_thermal.c).

## Verification and artifacts

`just smoke-wayland` boots a separate headless QEMU instance, waits for the
compositor's first rendered frame, injects a command through the virtual USB
keyboard using QMP, and verifies its response through guest serial diagnostics. It also requires
all four gauges to report valid readings on a later telemetry update.
It captures `build/wayland-smoke.ppm` and saves `build/wayland-smoke.log`.
The test terminates only its own QEMU process; it leaves the interactive GUI alone.

All kernel output lives in `build/linux-qemu/`; the upstream Linux submodule
stays clean. The resolved `.config` starts from `allnoconfig` plus our maintained
fragment. The generated display DTB describes QEMU's initialized VideoCore
framebuffer and must be revisited for physical hardware.

The kernel includes virtual consoles, simplefb, USB HID/evdev, Unix sockets,
and serial diagnostics. Thermal monitoring and the BCM2835-family sensor
driver are enabled for the emulated SoC. IPv4 TCP/UDP, USB Ethernet, Unix PTYs, and the BCM2835 random-number driver
support the Rust network service and SSH server. Block storage, loadable modules,
and unused platform drivers are omitted. Apps are embedded in the initramfs; no disk
image or separate root filesystem is required. Fonts and their license are in
`crates/hatos-ui/assets/`.

See [AGENTS.md](AGENTS.md) for project intent and development instructions.

## Network and SSH

Start a freshly built VM with `just gui` or `just run`, then connect from another
host terminal with `just ssh`. QEMU forwards localhost port 2222 to guest port 22.
The Rust SSH server supports public-key login, remote commands, and an interactive
PTY shell. See [networking and SSH](docs/networking-ssh.md) for generated keys,
network configuration, verification, and current limits. Run `just smoke-ssh` for
an independent end-to-end SSH and TCP/UDP test.
