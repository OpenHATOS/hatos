<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/header-dark.svg">
    <img src="assets/header.svg" alt="HATOS: Linux kernel, Rust userspace from PID 1, Wayland and Slint" width="100%">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/kerryhatcher/hatos/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/kerryhatcher/hatos/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="License: GPL-3.0" src="https://img.shields.io/badge/license-GPL--3.0-blue.svg"></a>
  <img alt="Rust 1.100, edition 2024" src="https://img.shields.io/badge/rust-1.100%20%7C%20edition%202024-orange.svg">
  <img alt="Target: aarch64 musl" src="https://img.shields.io/badge/target-aarch64--unknown--linux--musl-informational.svg">
  <a href="https://coderabbit.ai"><img alt="CodeRabbit pull request reviews" src="https://img.shields.io/coderabbit/prs/github/kerryhatcher/hatos"></a>
  <a href="https://sonarcloud.io/project/overview?id=kerryhatcher_hatos"><img alt="SonarQube quality gate" src="https://sonarcloud.io/api/project_badges/measure?project=kerryhatcher_hatos&metric=alert_status"></a>
  <img alt="Status: proof of concept" src="https://img.shields.io/badge/status-proof%20of%20concept-yellow.svg">
</p>

**HATOS** (the HATcher Operating System) is a small Linux system whose
userspace is written in Rust, starting at PID 1, with a custom Wayland
compositor and a multi-app Slint launcher for the Raspberry Pi 3 B.

<p align="center">
  <img src="assets/screenshot-launcher.png" alt="The HATOS app launcher showing six apps in QEMU" width="48%">
  <img src="assets/screenshot-monitor.png" alt="System Monitor with live temperature, CPU, RAM and filesystem gauges" width="48%">
</p>

<p align="center"><sub>
Real frames captured from QEMU's emulated Raspberry Pi 3 B by the
<code>just smoke-launcher</code> and <code>just smoke-wayland</code> tests.
</sub></p>

## ✨ Features

- **🦀 Rust from PID 1** — system service manager, compositor, UI, network, SSH, and shell
- **⚙️ Service units and targets** — dependencies, readiness, restart policies, and `hatosctl`
- **Service journal** — service output, boot and shutdown records, and optional TLS syslog forwarding to a host collector
- **🪟 Custom Wayland compositor** — fullscreen apps, damage-based drawing
- **🚀 Multi-app launcher** — six apps, each its own process; Super returns
- **📊 Live gauges** — SoC temperature, CPU, RAM, and runtime filesystem
- **🔐 Built-in SSH server** — public-key login, remote exec, and PTY shell
- **📦 Static and tiny** — musl binaries in an initramfs, no disk image
- **🔒 C-free HATOS packages** — `just check-no-c` fails if any listed guest package compiles C; vendored
  ripgrep, FFF and russh builds are renamed `hrg`, `hff` and `hatos-russh`
- **🧪 Scripted QEMU checks** — boot, input, launcher, and SSH smoke tests

## 🚀 Quick Start

You need Fedora (or similar), [rustup](https://rustup.rs), and the host
tools listed under [Installation](#-installation).

```sh
git clone --recurse-submodules https://github.com/kerryhatcher/hatos.git
cd hatos
just gui
```

`just gui` builds the kernel and apps, then opens QEMU's Raspberry Pi 3 B
in a GTK window. On subsequent runs it replaces this checkout’s GUI VM after
the build succeeds, discarding its in-memory guest state. Click an icon to
launch an app. Press Super (the Windows key) to return to the launcher.

## 📑 Table of Contents

- [Why HATOS](#-why-hatos)
- [Installation](#-installation)
- [Usage](#-usage)
- [Architecture](#-architecture)
- [Limits](#-limits)
- [Documentation](#-documentation)
- [Contributing](#-contributing)
- [License](#-license)
- [Acknowledgements](#-acknowledgements)

## 💡 Why HATOS

Most Linux systems carry a large C userspace. HATOS asks a narrower
question: how small can a graphical Linux be if every program you write
is Rust, from the first process on?

It is a purpose-built system, not a desktop environment. Linux stays the
kernel, and the upstream submodule stays unchanged. Everything above it
is split into clear layers: UI, app logic, Wayland protocol handling, and
Linux display and input access.

QEMU's Raspberry Pi 3 B comes first. A physical board follows.

## 📦 Installation

Install Rust with rustup. `rust-toolchain.toml` pins Rust 1.100.0 and the
`aarch64-unknown-linux-musl` target.

```sh
sudo dnf install just make gcc clang openssh-clients \
  gcc-aarch64-linux-gnu binutils-aarch64-linux-gnu \
  flex bison bc dtc qemu-system-aarch64 python3 \
  sqlite sqlite-devel pkgconf-pkg-config openssl
```

Then clone with the kernel submodule:

```sh
git clone --recurse-submodules https://github.com/kerryhatcher/hatos.git
cd hatos
git submodule update --init --recursive
```

| Host | Status |
| --- | --- |
| Fedora Linux | Developed and tested |
| Other Linux | Should work with equivalent packages; untested |
| macOS, Windows | Not supported |

All guest programs are statically linked. The guest needs no libwayland,
fontconfig, or udev daemon. The font is embedded at build time.

## 🕹️ Usage

```sh
just build          # Static ARM64 apps, initramfs, kernel, device trees
just gui            # Build and replace the GUI VM
just boot-gui       # Replace the GUI VM with existing artifacts
just run            # Build and start the headless diagnostic shell
just boot           # Start existing artifacts with serial diagnostics
just ssh            # Connect to a running VM over SSH
just check          # Format, lint, test, and document the workspace
```

`just check` requires `cargo-nextest`; CI runs it with the nextest `ci` profile.
Host line coverage on main before merge commit `9b584e1` measured 84.52% on
2026-12-03, including test support;
[testing](docs/testing.md#coverage-by-crate-measured-2026-12-03-new-code-tests) lists the files
and measurement limits. The recipe runs workspace tests with nextest and
doctests separately with Cargo. Service tests cover unit validation, readiness
notifications, generated service inputs, and consistency of the shipped unit graph.
PID 1 tests cover service commands, control-socket boundaries, boot-target parsing,
process guards, dependency invariants, failures, and process-group cleanup.
Telemetry tests cover fake-root sampling, invalid counters, and bounded readings.
Catalog tests check app metadata and exact launch allowlist lookup.
`hatosctl` tests cover command parsing, output formatting, and fake PID 1 replies.
Network tests cover ioctl argument encoding and TCP/UDP probes with bounded loopback fixtures.
Shell host tests cover built-in commands, error exits, interactive recovery, and input boundaries.
Syslog, collector, forwarding, journal, FFF, and UI tests cover framing, storage,
decision logic, wrapper errors, and in-memory Console and Files behavior.

Close the QEMU window to stop the GUI VM. For headless mode, press
Ctrl+A, then X.

<details>
<summary><b>Verification commands</b></summary>

```sh
just smoke           # Headless boot, four CPUs, and memory
just smoke-wayland   # Wayland rendering and USB keyboard command entry
just smoke-launcher  # Click, scroll, Super, PIDs, Notes retention
just smoke-ssh       # SSH auth, remote exec, PTY shell, TCP/UDP
just smoke-services  # Service lifecycle, target switching, GUI/SSH independence
just smoke-hgit      # hgit everyday commands and clone/remote/fetch in the guest over host git http-backend
just smoke-forwarding # Syslog, graceful poweroff, SQLite FTS, and archive retention (after journal-install)
just bench-ui        # Multi-app performance measurements
```

See [testing](docs/testing.md) for what each check proves and the [test classes and conventions](docs/testing.md#test-classes-and-conventions).

</details>

<details>
<summary><b>Apps in the launcher</b></summary>

| App | What it does |
| --- | --- |
| Console | Interactive Brush terminal with uutils coreutils |
| System Monitor | Shows sensors and resource usage |
| Notes | A RAM-only scratchpad that stays open |
| Uptime Clock | Time since the VM booted |
| Files | Read-only directory browsing and FFF fuzzy path search |
| About | About HATOS |

Hidden apps keep running and are resumed, not started again. Their
rendering and sampling pause while hidden.

</details>

<details>
<summary><b>Connect over SSH</b></summary>

QEMU forwards localhost port 2222 to guest port 22. With a VM running,
run `just ssh` from another terminal. The Rust SSH server supports
public-key login and runs Brush for remote commands and interactive terminals.
Brush supports line editing, tab completion, and pipelines. The guest ships
uutils coreutils, including `ls -la`, `sort`, and `uname -a`. Run `hff hatos /bin`
in Console or SSH to fuzzy-search guest file paths, and `hrg PATTERN PATH` to
search file contents (see [command reference](docs/commands.md)).
See [networking and SSH](docs/networking-ssh.md) for keys and limits.

</details>

Set `JOBS` to limit kernel build parallelism, and `CROSS_COMPILE` to
change the kernel compiler prefix. Cargo's linker lives in
`.cargo/config.toml`.

## 🧱 Architecture

```text
Linux → hatos-init (PID 1): units, dependencies, targets
          ├─ network.service → sshd.service → SSH shells
          ├─ compositor.service → launcher + app processes
          └─ console.service → text-console shell
```

| Component | Responsibility |
| --- | --- |
| `linux/` | Upstream kernel submodule, pinned to v7.3.7 |
| `crates/hatos-init` | PID 1: core mounts, unit lifecycle, targets, orphan reaping |
| `crates/hatos-service` | Shared unit schema, control protocol, readiness helper |
| `crates/hatosctl` | Service control, poweroff, and journal queries |
| `crates/hatos-logd` | Host TLS syslog collector with SQLite FTS and gzip archives |
| `crates/hatos-syslog` | Shared TLS configuration (rustls on the pure Rust RustCrypto provider, not `ring`) and syslog framing |
| `crates/hatos-console` | Text-console session setup and shell entry point |
| `crates/hatos-compositor` | Wayland server library, app supervision, focus, input, and framebuffer binary |
| `crates/hatos-graphics` | Shared damage geometry and event waits |
| `crates/hatos-apps` | App catalog and launch allowlist |
| `crates/hatos-ui` | Slint launcher and apps, software renderer |
| `crates/hatos-telemetry` | Thermal, CPU, memory, and filesystem sampling |
| `crates/hatos-net` | IPv4 configuration and TCP/UDP probes |
| `crates/hatos-sshd` | SSH server with exec and PTY sessions |
| `crates/hatos-russh` | HATOS build of russh with pure Rust ciphers instead of `ring` |
| `crates/hatos-shell` | Command interpreter and diagnostic shell |
| `crates/hatos-ff` | `hff`: fuzzy file path search CLI |
| `crates/hatos-git` | `hgit`: small Git client with anonymous HTTP(S) clone/fetch on pure Rust gitoxide |
| `crates/hatos-ff-search` | HATOS build of the FFF search engine, modified to remove C dependencies |
| `crates/hatos-rg` | `hrg`: HATOS build of ripgrep, modified to remove C dependencies |
| `config/qemu-pi3.config` | Minimal kernel config for the emulated board |

Unit definitions in `config/units/` select graphical, console, or multi-user
targets. PID 1 has no GUI dependencies. Use `/bin/hatosctl status` and
`/bin/hatosctl logs [UNIT] [OPTIONS]` inside HATOS. See
[system services](docs/services.md#read-the-service-journal) for administration. Use `just journal-install`
and `just run-forwarding` to retain logs on the host. See the
[collector guide](docs/services.md#forward-the-journal-to-kudzu) for queries and
graceful poweroff.

The compositor owns display and input. It keeps one cached fullscreen
surface per app and sends input only to the foreground app. See the
[architecture guide](docs/architecture.md) for the boot chain.

## ⚠️ Limits

This is a deliberately limited proof of concept. It is tested on QEMU
only; the physical Raspberry Pi 3 B has not been tried.

- One fullscreen 1024×768 surface per app; no resizing
- Basic US key map; no international layouts or key repeat
- No general-purpose Wayland clients, GPU acceleration, or clipboard
- No privilege isolation between apps
- The Console displays a fixed 96×36 monochrome terminal with no scrollback
- QEMU's temperature reading is a fixed emulated value near 25 °C

The generated display device tree describes QEMU's framebuffer and needs
review for real hardware.

## Host test notes
The compositor host tests exercise Wayland globals, first-frame presentation, damage, pixel conversion, focus, input, and shared-memory and session protocol errors, client disconnects, windowless frame requests, and input isolation with in-process clients; run `cargo nextest run --locked -p hatos-compositor`. The launcher and UI helper tests run on the host with `cargo nextest run --locked -p hatos-ui`; see [testing](docs/testing.md).

The SSH server uses a shared configuration constructor for its authentication policy and a shared session-admission decision for channel-open replies. SSH subsystem requests receive a failure response. The SSH listener passes its configured shell to each connection; the guest uses `/bin/brush`. SSH-launched shells do not inherit the service readiness notification socket. The SSH server host tests cover key generation, authorization, PTY sizing, shell construction, and loopback SSH authentication, sessions, limits, cleanup, and output backpressure, plus the server-side pre-authentication admission and refusal reply; run `cargo nextest run --locked -p hatos-sshd`.

The compositor rejects presentation damage rectangles outside the display bounds.

Compositor session supervision accepts an injected runtime directory and application spawner for host tests; the guest uses `/run/hatos` and its normal UI spawner.

Launched UI applications do not inherit `HATOS_NOTIFY_SOCKET`, the service readiness notification socket.

The compositor rejects unknown Wayland clients and failed application spawns without ending the session; session I/O failures remain fatal.

The compositor processes at most 32 launch requests per loop iteration.

Host compositor tests cover input focus and bounds, pixel presentation, launch requests, and application reaping with isolated session fixtures.

Client admission uses peer credentials and disconnects clients that do not belong to a supervised application.

Unknown client connections are shut down immediately before backend cleanup.

Host tests assert session rejection diagnostics for isolated invalid requests, spawn failures, and unknown clients.

## 📚 Documentation

Start at the [documentation wiki](docs/README.md).

| Your goal | Read |
| --- | --- |
| First build | [Getting started](docs/getting-started.md) |
| Use the apps | [Launcher](docs/launcher.md), [user guide](docs/user-guide.md) |
| Look up a command | [Command reference](docs/commands.md) |
| Add a crate | [Creating crates](docs/creating-crates.md) |
| Change the GUI | [GUI and Wayland](docs/gui-wayland.md) |
| Manage system services | [Services and targets](docs/services.md) |
| Change the kernel | [Kernel build](docs/kernel-build.md) |
| Add a sensor | [Telemetry](docs/telemetry.md) |
| Measure speed | [Performance](docs/performance.md) |
| Fix a problem | [Troubleshooting](docs/troubleshooting.md) |

## 🤝 Contributing

Contributions are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) for
setup, checks, and the pull request process. Please follow the
[code of conduct](CODE_OF_CONDUCT.md). Report security problems as
described in [SECURITY.md](SECURITY.md).

Pull requests are reviewed by [CodeRabbit](https://coderabbit.ai) (configured in
`.coderabbit.yaml`, "chill" profile) and scanned by SonarCloud
(`sonar-project.properties` and `.github/workflows/sonarcloud.yml`). The scan
uploads Clippy findings and `cargo llvm-cov nextest` LCOV coverage (`just coverage`
reproduces the coverage report locally with `cargo-nextest`, `cargo-llvm-cov`,
and `llvm-tools-preview`). Doctests are not included in coverage. A few reviewed, rule-and-file scoped findings
(upstream russh test keys, an upstream ripgrep macro, a deliberate umask probe, a
developer-run script) are suppressed in `sonar-project.properties`; all other code,
including the vendored copies, is analysed. The scan needs
the repository secret `SONAR_TOKEN`, the SonarCloud project `kerryhatcher_hatos` with automatic analysis
turned off, and the CodeRabbit GitHub app on the repository. The scan runs in CI;
whether SonarCloud applies the Clippy and LCOV reports to Rust files is not yet
confirmed, and the default quality gate requires 80% coverage of new code.

Questions and bug reports go to
[GitHub Issues](https://github.com/kerryhatcher/hatos/issues). Project intent
and development rules live in [AGENTS.md](AGENTS.md).

## 📄 License

HATOS is licensed under the [GNU GPL v3.0](LICENSE). Bundled fonts and
their licenses are in `crates/hatos-ui/assets/`.

## 🙏 Acknowledgements

- [Linux](https://kernel.org) for the kernel
- [Slint](https://slint.dev) for the UI toolkit and software renderer
- [musl libc](https://musl.libc.org) for static linking
- [QEMU](https://www.qemu.org) for the Raspberry Pi 3 B emulation
- [Wayland](https://wayland.freedesktop.org) for the display protocol
- [russh](https://github.com/warp-tech/russh) by Pierre-Étienne Meunier and contributors:
  `hatos-russh` is based on russh 0.65.4 but modified (Apache-2.0)
- [FFF](https://github.com/dmtrKovalenko/fff) by Dmitriy Kovalenko and contributors:
  `hatos-ff-search` is based on `fff-search` 0.11.1-nightly.f9760ac but modified (MIT)
- [gitoxide](https://github.com/GitoxideLabs/gitoxide) (`gix`) by Sebastian Thiel and contributors:
  pure Rust Git used by `hff` and `hgit` (MIT OR Apache-2.0), unmodified
- [ureq](https://github.com/algesten/ureq), [rustls](https://github.com/rustls/rustls), and [rustls-rustcrypto](https://github.com/RustCrypto/rustls-rustcrypto): unmodified pure Rust HTTP and TLS dependencies (MIT OR Apache-2.0; rustls also ISC)
- [webpki-roots](https://github.com/rustls/webpki-roots): unmodified Mozilla trust anchors (CDLA-Permissive-2.0)
- [ripgrep](https://github.com/BurntSushi/ripgrep) by Andrew Gallant and contributors:
  `hrg` is based on ripgrep 16.0.0 but modified (Unlicense OR MIT)
