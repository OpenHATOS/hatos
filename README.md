<p align="center">
  <img src="assets/hatos-hat.svg" alt="HATOS baseball cap with a terminal prompt" width="160" height="160">
</p>
<h1 align="center">HATOS</h1>
<p align="center">Rust kernel and userspace from EL1 to Iced</p>

<p align="center">
  <a href="https://github.com/kerryhatcher/hatos/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/kerryhatcher/hatos/actions/workflows/ci.yml/badge.svg"></a>
  <a href="#-license"><img alt="License: kernel GPL-2.0-or-later, userspace MIT OR Apache-2.0" src="https://img.shields.io/badge/license-kernel%20GPL--2.0--or--later%20%7C%20userspace%20MIT%20OR%20Apache--2.0-blue.svg"></a>
  <img alt="Rust 1.100, edition 2024" src="https://img.shields.io/badge/rust-1.100%20%7C%20edition%202024-orange.svg">
  <img alt="Target: aarch64 bare-metal + musl" src="https://img.shields.io/badge/target-aarch64%20rust%20kernel%20%2B%20musl-informational.svg">
  <img alt="First board: Raspberry Pi 3 B, verified in QEMU and on hardware" src="https://img.shields.io/badge/first%20board-Pi%203%20B%20%2B%20QEMU-brightgreen.svg">
  <a href="https://coderabbit.ai"><img alt="CodeRabbit pull request reviews" src="https://img.shields.io/coderabbit/prs/github/kerryhatcher/hatos"></a>
  <a href="https://sonarcloud.io/project/overview?id=OpenHATOS_hatos"><img alt="SonarQube quality gate" src="https://sonarcloud.io/api/project_badges/measure?project=OpenHATOS_hatos&metric=alert_status"></a>
  <a href="https://scorecard.dev/viewer/?uri=github.com/OpenHATOS/hatos"><img alt="OpenSSF Scorecard" src="https://api.scorecard.dev/projects/github.com/OpenHATOS/hatos/badge"></a>
</p>

**HATOS** (the HATcher Operating System) is a general-purpose operating system
written in Rust from the bare-metal AArch64 kernel up through PID 1, a custom
Wayland compositor, and a multi-app Iced GUI, with an optional Linux fallback.
It started on the Raspberry Pi 3 B, its first supported board; support for
more hardware is planned.

<p align="center">
  <img src="assets/screenshot-launcher.png" alt="The HATOS app launcher showing six apps" width="48%">
  <img src="assets/screenshot-monitor.png" alt="System Monitor with live temperature, CPU, RAM and filesystem gauges" width="48%">
</p>

<p align="center"><sub>
Iced frames captured from the HATOS Wayland compositor on QEMU.
</sub></p>

## ✨ Features

- **🦀 Rust from EL1 to GUI** — bare-metal AArch64 Linux-ABI kernel, PID 1, compositor, UI, SSH, and shell
- **🔁 Swappable kernel** — Rust kernel is default; switch back to upstream Linux v7.3.7 with `HATOS_KERNEL=linux`
- **🖥️ Verified on Pi 3 B** — HDMI framebuffer, USB HID, Ethernet, Wi-Fi, audio, microSD, and 1080p H.264 decode
- **🔒 C-free guest packages** — `just check-no-c` enforces zero C builds across HATOS guest crates (`hff`, `hgit`, `hrg`, `hatos-russh`, `hatos-syslog`)
- **⚙️ Service units and targets** — dependencies, readiness, restart policies, TLS syslog forwarding, and `hatosctl`
- **🪟 Custom Wayland compositor** — fullscreen apps with `SCM_RIGHTS` shared buffers, damage-based drawing, and `Ctrl+Alt+=/-/0` screen magnification
- **🚀 Multi-app launcher** — six apps, each its own process, with Light/Dark/High-Contrast themes, 100%–200% text scaling, reduced motion, and visible keyboard focus; press Super to return
- **📡 Dual-stack networking** — SMSC9514 Ethernet, CYW43438 WPA2-PSK Wi-Fi, DHCPv4, and OpenSSH on both
- **🎵 Audio and 1080p video** — 48 kHz PWM+DMA stereo `/dev/audio` and VideoCore IV MMAL `/dev/video0`
- **💾 Boot-safe microSD storage** — BCM2835 SDHOST + pure-Rust FAT32/LFN mounted at `/data`
- **🧪 Scripted hardware and VM tests** — automated QEMU and physical Pi 3 B bench smoke suites

## 🚀 Quick Start

You need Fedora (or similar), [rustup](https://rustup.rs), and the host
tools listed under [Installation](#-installation).

```sh
git clone https://github.com/kerryhatcher/hatos.git
cd hatos
just gui
```

`just gui` builds the default Rust kernel and ARM64 musl apps, then opens
QEMU's Raspberry Pi 3 B in a GTK window. Click an icon to launch an app, and
press Super (the Windows key) to return to the launcher.

To swap back to the upstream Linux kernel at any time, initialize the submodule
and pass `HATOS_KERNEL=linux`:

```sh
git submodule update --init --recursive
HATOS_KERNEL=linux just gui
```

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

Most small systems carry a large C kernel and C userspace. HATOS explores how
clean and small a graphical OS can be when you write both the
bare-metal kernel and every userspace service in Rust.

The Rust kernel implements the Linux AArch64 ABI directly, so the exact same
unmodified musl binaries run on either the Rust kernel or upstream Linux. You
can compare behavior side by side or fall back to Linux with one environment
variable.

## 📦 Installation

Install Rust with [rustup](https://rustup.rs). Both `rust-toolchain.toml` and
`kernel/rust-toolchain.toml` pin Rust 1.100.0 along with the
`aarch64-unknown-linux-musl` and `aarch64-unknown-none-softfloat` targets.

```sh
sudo dnf install just make gcc clang openssh-clients \
  gcc-aarch64-linux-gnu binutils-aarch64-linux-gnu \
  flex bison bc dtc qemu-system-aarch64 python3 \
  sqlite sqlite-devel pkgconf-pkg-config openssl \
  e2fsprogs dosfstools
```

`e2fsprogs` (1.47.x: `mke2fs`, `debugfs`, `e2fsck`) and `dosfstools` are used
by the host SD-image builder `hatos-image` and its tests; `hatos-image` refuses
other `e2fsprogs` versions.

Clone the repository (add `--recurse-submodules` only if you also want the
optional Linux fallback checkout):

```sh
git clone --recurse-submodules https://github.com/kerryhatcher/hatos.git
cd hatos
```

| Host | Status |
| --- | --- |
| Fedora Linux | Developed and tested |
| Other Linux | Should work with equivalent packages; untested |
| macOS, Windows | Not supported |

All guest programs are statically linked. The guest needs no `libwayland`,
`fontconfig`, or `udev` daemon, and the font is embedded at build time.

## 🕹️ Usage

```sh
just build          # Build the Rust kernel and update the persistent SD image
just gui            # Build and launch the graphical QEMU Raspberry Pi 3 B VM
just boot-gui       # Replace the GUI VM using existing artifacts
just run            # Build and start the headless serial shell
just boot           # Start headless QEMU from the existing SD image
just check          # Check userspace, Rust kernel, dependency licences, Python UI comparison tests, and ADRs
just check-licenses # Check dependency licence policy and fixtures
just audit          # Audit userspace, kernel, and bootcode lockfiles with cargo-audit (RustSec)
just lint-workflows # Lint GitHub Actions workflows with zizmor
just secrets        # Scan git history and workspace for secrets with gitleaks
just miri           # Run Miri UB checks on host-testable crates (requires nightly + miri)
just geiger         # Report unsafe Rust counts across userspace and kernel crates
just semgrep        # Run Semgrep CE rulesets (Rust, Python, GitHub Actions)
just vet            # Check Cargo dependency audits with cargo-vet
just adr-doctor     # Check MADR architecture decision records in docs/adr (requires adrs)
just fuzz           # Run short cargo-fuzz smoke across parser targets (requires nightly + cargo-fuzz)
just smoke          # Verify headless Rust kernel boot (PID 1, 4 CPUs, shell, silent unimplemented-syscall ENOSYS)
```

`just build`, `just run` and `just gui` preserve the SD image's data partition.
Files in `/home`, `/var`, `/usr/local` and `/etc/local` live on that
partition. The default image is `build/hatos-sd.img`. Use `just sd-image-linux`
and `just boot-linux` to boot the same image with the upstream Linux kernel.
The SD system and its recovery console include `/bin/sync`. See the
[storage guide](docs/storage.md) for recovery and maintenance.

`just smoke-sdroot-faults` exercises filesystem refusal and repair on a disposable image.
`just smoke-sdroot-preflight` checks recovery with incomplete or invalid SD roots,
including Linux framebuffer recovery with a USB keyboard.
Root preflight checks static ELF64 executables against the running architecture
on AArch64 and x86-64.
`just smoke-sdroot-degraded-gui` opens the graphical Console and powers off with the data partition unavailable.

`just smoke-x86-rust-uefi` boots the experimental x86-64 Rust kernel in a
four-vCPU OVMF VM and runs a static musl fixture as PID 1. It checks that
the kernel retains the firmware ACPI root pointer across boot services exit.
A CPU-bound
pthread workload checks timer preemption and four distinct processor IDs.
The fixture
checks serial console and null-device I/O, anonymous memory mapping, heap growth, vectored reads and writes, descriptor polling and epoll, CPU random bytes, signal masks, the initial RAM-backed mounts,
file metadata and permissions, repeated edge-triggered epoll wakeups on an
unread event counter, a Unix98 pseudo-terminal round trip, and a
pathname Unix datagram exchange. It also covers Unix stream pairs and pathname listeners with peer credentials and file-descriptor passing, anonymous
pipes, descriptor duplication and redirection, working directories, directory reads, RAM file writes, resizing, positioned reads and writes, rename and unlink, clock queries and
timer waits, and the no-child wait result. A successful child exec releases its vfork parent. Child exec can load a musl interpreter and map shared libraries. Services can spawn and reap their own children. The x86 scheduler supports
32 live child-process slots (exited children that are not reaped yet do not take one, contract K20)
and a 64-task runnable limit, subject to available memory. See the
[x86-64 kernel smoke instructions](docs/kernel-build.md#experimental-x86-64-rust-kernel). The x86 initramfs can
select a boot target through `/etc/hatos/x86-cmdline`. Each process has a sparse 128 GiB address space, where a reservation costs no memory and committed memory is limited to 4 GiB per process. The kernel logs supported
OVMF framebuffer modes during boot and exposes a supported mode as `/dev/fb0`.
The QEMU PS/2 keyboard and relative mouse are available through evdev. An opt-in
[x86 desktop memory profile](docs/kernel-build.md#x86-desktop-memory-profile)
provides larger private process windows for experimental sessions and supports
VirtIO GPU buffers above 4 GiB. The x86 kernel sizes its memory from the UEFI
memory map and maps a page of RAM when it is first touched, so a process uses
only the memory it writes. Files in the boot archive are shared copy-on-write.
`just smoke-x86-rust-net` checks the x86 Rust kernel's DHCP lease, ICMP
echo, DNS and HTTP from musl userspace over QEMU `igb` and VirtIO-net.
The same userspace checks passed on the mini PC's [Intel I225-V](docs/x86-mini-pc.md#igc-i225-v-driver).
The driver polls one interface. Desktop resolver configuration is separate.
With `hatos.syscall-log=1` on the kernel command line, the Rust kernel prints one serial
gap line for each refused system call, unknown `prctl` option, missing path, and refused `fork`,
`clone` or `execve` (with its reason class), with a count line at exit. `just smoke-x86-rust-syscall-log`
checks this and parses the log with `scripts/firefox_gaps.py`. See [refused-request log](docs/kernel-build.md#refused-request-log-contract-k8).

`HATOS_X86_SMOKE_GOP_DISPLAY=1920x1080 just smoke-x86-rust-uefi` checks
the firmware framebuffer, two DRM page flips and their pixel output.
See [mini PC display modes](docs/x86-mini-pc.md#display-modes-and-frame-copy-cost).

The [x86-64 live installer](docs/x86-mini-pc.md#live-installer) uses Iced
to show the NVMe disk and request confirmation. **Installation erases the
selected disk.** Test with `just smoke-x86-installer` on disposable QEMU
media before network booting a physical machine.
The installed Rust EFI mounts the active ext4 system slot read-only from
NVMe. `/home` and `/var` use the persistent data partition. On the mini PC,
set NVMe first in Aptio's fixed boot order; otherwise PXE takes priority
again after power-off.
An opt-in [signed NVMe update](docs/x86-mini-pc.md#signed-nvme-updates)
uses the signed HTTPS release channel with a provisioned public key, or a
private HTTP server with an explicit bench URL. It replaces the inactive
system slot, not the shared EFI. Use `just smoke-x86-update` for disposable
bench tests and `just smoke-x86-release GENERATION` for a published release.
`just build-x86-cosmic-wifi` produces a separate [Linux COSMIC RAM
boot](docs/x86-mini-pc.md#wi-fi-on-the-linux-fallback) with an encrypted
Wi-Fi configuration. It does not add a wireless driver to the installed Rust kernel.
The mini PC reopened a file saved in COSMIC Text Editor across a cold boot.
Allow several minutes for [the first login](https://github.com/OpenHATOS/hatos/issues/424).

`just run-x86-rust-desktop` opens the stock desktop.
`just smoke-x86-rust-desktop` verifies rendering, mouse launch, and typing in Notes.
The [experimental COSMIC VM](docs/kernel-build.md#cosmic-login-and-editor-vm)
uses the Rust kernel and HATOS PID 1 with a separately packaged Alpine COSMIC
payload, including Compose tables for the en_US.UTF-8 greeter and session.
The local greeter does not wait for DHCP or SSH.
Persistent COSMIC images include [musl linker files and Cargo settings](docs/kernel-build.md#cargo-in-the-cosmic-data-vm).
The data VM can opt into VirtIO Ethernet. The Rust toolchain itself is separate.
The image bundles COSMIC Files, Terminal, Text Editor, and Player, with the
shared MIME database, COSMIC desktop associations, and Alpine Git for
Text Editor’s local project tools. The guest includes `notify-send` for
checking notifications from a COSMIC session. The image uses a HATOS
adaptation of System76 COSMIC Notifications Epoch 1.0.15 for the
notification center on the VM.
The [optional HATOS COSMIC Store probe](docs/kernel-build.md#cosmic-login-and-editor-vm)
is based on System76 COSMIC Store and uses signed offline Hat Rack catalogs.
One persistent x86-64 VM image exercised all five apps under HATOS PID 1.
The run verified a Files-to-Edit save after reboot, Player playback and
subtitles, and the signed Store install, launch, upgrade, and removal workflow.
See the [test results and limits](docs/kernel-build.md#cosmic-vm-qualification).
Native x86 userspace supports alternate signal stacks and can use
`mkdir -p` through existing system directories. The kernel exposes pending
control, alarm, and child-exit signals through `signalfd` and `signalfd4`.
Native x86 userspace can query process session IDs with `getsid` and set the
`no_new_privs` process flag. The kernel supports set-group-ID execution for
root-owned, protected programs on the boot RAM filesystem. The COSMIC image
uses a root-owned session service for screen locking and Alpine PAM for
unlocking. The standard GTK image passed Super+Escape, password unlock,
logout, seat release, and a second login. The power-menu lock was verified in
the native diagnostic guest. Failed graphical startup opens a serial
recovery shell. See [#351](https://github.com/OpenHATOS/hatos/issues/351).
Set `HATOS_X86_RUST_DATA=1` when building the COSMIC image and launch with
`--data-disk` to persist home and Hat Rack data on an ext4 VM disk. Use
`rack launch <id>` to start an installed Hat Rack Wayland app from that session.
HATOS UI uses anonymous memory files for Wayland buffers where supported and
falls back to files in the runtime directory on older kernels. Its Wayland
client supports the standard XRGB8888 format and can redraw while the
compositor holds the previous frame. The Player
payload includes GStreamer subtitle rendering, deinterlacing, and audio effects
and runs Player
with Mesa software OpenGL. Its desktop entry runs the setup script through
`/bin/sh`. The x86 kernel detects the QEMU VirtIO sound
transport and verifies that QEMU can prepare and release a stereo PCM stream
during boot. The opt-in sound smoke test sends a test tone and checks QEMU’s
WAV recording. The COSMIC payload includes a GStreamer sink that sends Player
audio to `/dev/hatos-pcm`. The [native HD Audio driver](docs/x86-mini-pc.md#native-hd-audio)
uses that same device. `just smoke-x86-rust-hda` checks stereo output with
QEMU `intel-hda` and `hda-duplex`. The Rust kernel also plays USB Audio Class 1.0
output (full speed, 48 kHz stereo) on the xHCI controller, checked by
`just smoke-x86-rust-usb-audio` in QEMU only; the mini PC front jack is not yet
verified on hardware ([#390](https://github.com/OpenHATOS/hatos/issues/390)).
Player qualification is tracked in [#376](https://github.com/OpenHATOS/hatos/issues/376). Interactive
shells can seek in x86 RAM files such as their command history. PTY seeks return
`ESPIPE`. The x86 PTY sends Ctrl+C to the foreground process group when
terminal signal processing is enabled, including when the foreground command
is sleeping. The image uses a solid background when the upstream wallpaper is missing.
The COSMIC VM uses 8 GiB of guest RAM and allows 512 descriptors per
process to accommodate the panel applets.
Build with
`HATOS_COSMIC_EDITOR_PROOF=1` to verify graphical login
and a byte-for-byte save in COSMIC Text Editor. The x86 kernel supports passing
Unix listeners, connected streams, and pipe descriptors for COSMIC panel applets. Empty, zero-timeout
polls let other runnable tasks make progress. The image includes the D-Bus
activation file for the COSMIC system tray watcher. The x86 kernel supports
futex requeue operations used by musl condition variables and lets other
tasks run during repeated clock reads. The ELF startup stack carries the
process credentials that musl uses to determine secure-execution mode. The x86
Unix socket send path validates the sender credentials used by GDBus. The COSMIC
VM mounts procfs so same-user services can open a live process’s root directory.
The image includes the COSMIC desktop portal for native app file dialogs.

`just check` requires `cargo-nextest`, `cargo-deny`, and `adrs` (`cargo install adrs`); CI runs nextest with the `ci` profile.
The justfile sets `RUSTC_WRAPPER` to `sccache` when it is on `PATH` (install it with `cargo binstall sccache`); an existing `RUSTC_WRAPPER` takes precedence, and `RUSTC_WRAPPER= just ...` turns it off. The wrapper applies to `just` recipes and the scripts they call, not to bare `cargo` commands. CI caches both Cargo workspaces (`.` and `kernel/`) with `Swatinem/rust-cache`. The dev profile uses `debug = "line-tables-only"` (backtraces keep file and line, but debuggers lose variable info), and the userspace workspace also uses `split-debuginfo = "unpacked"`. Release profiles are unchanged. Not done: a faster cross linker for `aarch64-unknown-linux-musl` (needs `lld` or `mold` installed) and a reduced-optimization local release profile.
The dependency licence gate allows GPLv2, MIT, Apache, BSD and the other
licences listed in [deny.toml](deny.toml). It excludes the GPLv3 family by
owner policy. HATOS-owned crates are exempt when marked
`publish = false`; new HATOS crates must use that setting. The gate also checks
that GPL-3.0-only is rejected and GPL-2.0-only is accepted.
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

The x86 VM provides one virtual terminal. Login services can query VT 1
and request automatic activation through `/dev/tty0` or `/dev/tty1`.
A session leader can claim the console with `TIOCSCTTY`. The kernel
releases the claim when that leader exits. A worker can request
a parent-death SIGTERM or SIGKILL. The kernel delivers the signal at
a dispatch boundary and reports signal termination through wait4.
The x86 guest can arm an alarm, interrupt poll or epoll, and return
from a SIGALRM handler. `alarm`, `setitimer` and `getitimer` use the
real-time interval timer, `ITIMER_REAL`, which repeats with its
interval (contract K29). The kernel checks alarms on syscalls and timer
ticks. Handler return restores the saved register state. A child exit
can also interrupt poll or epoll with SIGCHLD. The exit status stays
available through wait4. The x86 guest supports SIGHUP, SIGINT, SIGABRT, and
SIGTERM handlers and delivery to an authorized positive PID. Thread-directed
signals support musl synchronizing effective credential changes across pthreads,
including when a receiving thread is waiting on a futex.

The x86 kernel supports connected Unix datagram pairs for session
workers. Blocking `recvfrom` yields to runnable tasks while waiting for a
packet. Each receive consumes one packet and discards any truncated bytes.
Connected Unix stream and datagram sockets support directional shutdown.
Unix sequenced-packet pairs preserve message boundaries, report
truncation in recvmsg, and can transfer file descriptors with SCM_RIGHTS.
Socket clients can query SO_ERROR after a synchronous kernel connect.
Draining a socket with recvmsg or recvfrom rearms edge-triggered reads
when more data arrives.
Service launchers can set their descriptor limit within the x86 ceiling
of 128 and block on pipe reads while their child starts.
A readlink of `/proc/self/exe` reports the calling process's executable
path as resolved at its last successful exec.

The x86 kernel reports the calling task's user and group IDs and uses its
effective IDs for Unix socket peer credentials. The RAM filesystem checks
credentials for directory traversal, opens, file creation, and execution.
A privileged task can set user IDs, group IDs, and supplementary groups
before launching a session. The RAM filesystem preserves initramfs UID
and GID values for provisioned home directories. Privileged services
can assign owners and groups to runtime paths with `chown` and `lchown`. The x86 UEFI fixture tests the change to a
non-root account and verifies its RAM filesystem permissions. The
COSMIC greeter and authenticated session are still experimental.
The x86 RAM-backed kernel accepts `mlockall` and `munlockall`.
User pages stay resident because the kernel has no swap.

The x86 PS/2 keyboard and pointer expose evdev identity and capability
queries, sysfs input class links, and device-number links. Seat managers
can open the input devices read/write and pass their descriptors over Unix
stream sockets.

The experimental x86 VirtIO GPU diagnostic exposes DRM/KMS topology and
presents a guest-written framebuffer using legacy modesetting. The card
reports dumb-buffer support and one primary plane with XRGB8888 and ARGB8888 support. Backing buffers
can include padded rows and be shared through PRIME DMA-BUF descriptors.
A process can map multiple graphics buffers at once. Anonymous memfd files
support shared mappings, growth through `ftruncate` while mapped, and seals
for Wayland clients. Thread-heavy
processes can start child processes while scheduler capacity remains. The
x86 RAM filesystem supports file sync and directory-relative rename for
application save paths.
The driver reports page-flip completion after the VirtIO flush. Sysfs lists
the card under its VirtIO PCI device when the diagnostic is enabled. See the
[kernel build guide](docs/kernel-build.md) for the QEMU
smoke command and current display limitations.

### x86-64 Linux compatibility

Run `just smoke-x86-abi` to compare identical stock programs and ABI probes on
Linux 7.3.7 and the Rust kernel. The [first comparison](docs/x86-linux-abi.md)
matched six of twelve cases, including all three stock programs. The remaining
gaps include signal delivery, CPU reporting, virtual files, ioctl and netlink.

### x86-64 Linux VM

Use QEMU x86-64 and OVMF to run HATOS's Wayland desktop with the pinned Linux
kernel. Install the `x86_64-unknown-linux-musl` Rust target and the host tools
listed in the [x86-64 VM testing guide](docs/testing.md#x86-64-linux-vm).

```sh
just run-x86-linux
just smoke-x86-linux
just smoke-x86-linux --accel tcg
```

The guest uses software-rendered graphics and virtual USB input. The Rust
kernel and physical Ryzen hardware have separate bring-up work.

<details>
<summary><b>Swap to the upstream Linux kernel fallback</b></summary>

The pinned upstream Linux v7.3.7 submodule (`linux/`) stays untouched and ready
for A/B comparison. Set `HATOS_KERNEL=linux` or call the explicit `*-linux`
recipes:

```sh
HATOS_KERNEL=linux just build    # or: just build-linux
HATOS_KERNEL=linux just gui      # or: just gui-linux
HATOS_KERNEL=linux just run      # or: just run-linux
HATOS_KERNEL=linux just smoke    # or: just smoke-linux
just smoke-wayland               # Linux QEMU Wayland + keyboard smoke test
just smoke-launcher              # Linux QEMU 6-app launcher + state smoke test
just ui-baseline                 # Record the current Linux QEMU UI metrics
just ui-compare                  # Compare Linux QEMU UI metrics with the baseline
just smoke-ssh-linux             # Linux QEMU USB-net SSH smoke test
just smoke-hgit                  # Linux QEMU hgit local + HTTP clone/fetch smoke test
just smoke-services              # Linux QEMU PID 1 lifecycle smoke test
just smoke-forwarding            # Linux QEMU mutual-TLS syslog smoke test
just smoke-forwarding-sdroot     # Verify SD preflight and storage teardown in the forwarded journal
just bench-ui                    # Linux QEMU multi-app performance measurements
just ssh                         # Connect to a running Linux QEMU VM over SSH
```

</details>

<details>
<summary><b>Verification and physical Raspberry Pi 3 B bench commands</b></summary>

```sh
just check-no-c      # Verify guest crates and crates.io tools compile no C code
just coverage        # Write LCOV host coverage to build/sonar/lcov.info
just smoke-gui       # QEMU Rust kernel graphical.target + Iced screendump
just smoke-hid       # QEMU Rust kernel DWC2 USB HID keyboard -> compositor
just smoke-ssh       # QEMU Rust kernel full OpenSSH, 128 KiB stdin pipe, TCP/UDP
just smoke-audio     # QEMU Rust kernel /dev/audio + /proc/audio check
just smoke-storage   # QEMU Rust kernel SDHOST + FAT32 /data across 2 boots
just smoke-linux-sd  # Linux QEMU mounts FAT32 and ext4, then activates swap
just smoke-rust-sd   # Rust QEMU checks ext4 persistence across a hard stop, rebuild, and reboot
just smoke-rust-swap # Rust QEMU checks swapped data under memory pressure
just smoke-rust-file-mmap # Rust QEMU checks regular-file MAP_PRIVATE mmap, SIGBUS, and PROT_EXEC
just smoke-linux-root-handoff  # Linux QEMU switches root and tests console recovery
just smoke-linux-sd-persistence  # Linux QEMU hard-stop recovery and a degraded GUI session
just smoke-video     # QEMU Rust kernel VCHIQ/MMAL clean degradation check
just smoke-uartboot  # QEMU hatos-uartboot + slim kernel + external initrd
just smoke-boot      # QEMU hatos-boot (EL1, MMU, SDHOST, ext4load, fdt, A/B autoboot + wdt rollback, booti)
just smoke-ab1       # QEMU: hatos-image ab1 card image boots slot A, a slot B trial and rolls back through hatos-boot
just install-pi3-sd  # Stage standalone Pi 3 B SD boot files in build/pi3-sd/
just deploy-pi3      # Stream slim Rust kernel to Pi 3 B via XIAO UART bridge
just smoke-pi3-ssh   # Pi 3 B OpenSSH over Ethernet (keys, PTY, concurrency)
just smoke-pi3-gui   # Pi 3 B HDMI Iced launcher via Flint capture card
just smoke-pi3-hid   # Pi 3 B ESP32-S3 USB HID + LAN9514 hotplug check
just smoke-pi3-audio # Pi 3 B 3.5 mm PWM+DMA stereo audio via C920 mic
just smoke-pi3-storage # Pi 3 B microSD /data persistence across real reboot
just smoke-pi3-wifi  # Pi 3 B CYW43438 scan, WPA2-PSK, DHCPv4, SSH over wlan0
just smoke-pi3-video # Pi 3 B 1080p MMAL H.264 decode + 48 kHz audio (Flint + C920)
just ssh-pi3         # Open an SSH session on the live Raspberry Pi 3 B
```

See [testing](docs/testing.md) for what each check proves and the [test classes and conventions](docs/testing.md#test-classes-and-conventions).

</details>

<details>
<summary><b>Apps in the launcher</b></summary>

| App | What it does |
| --- | --- |
| Console | Interactive Brush terminal with uutils coreutils |
| System Monitor | Shows SoC temperature, CPU, RAM, and filesystem gauges |
| Notes | A RAM-only scratchpad that stays open |
| Uptime Clock | Time since the system booted |
| Files | Directory browsing and FFF fuzzy path search |
| About | About HATOS |

Hidden apps keep running and resume when re-selected. Their rendering and
sampling pause while hidden.

</details>

<details>
<summary><b>SSH, bundled CLI tools, and Pi 3 B media playback</b></summary>

The Rust SSH server (`hatos-sshd` on pure-Rust `hatos-russh`) supports
public-key login and runs Brush for remote commands and interactive terminals.
Run `just ssh-pi3` to connect to a physical Pi 3 B, or `just ssh` to connect to
a running Linux QEMU VM on localhost port 2222. The guest ships uutils
coreutils, uutils diffutils (`diff`, `cmp`), `hff` fuzzy path search (`hff hatos /bin`), `hrg` content search
(`hrg PATTERN PATH`), and `hgit` (see [command reference](docs/commands.md),
[networking and SSH](docs/networking-ssh.md), and the
[POSIX utilities inventory](docs/posix-utilities.md)).

On a physical Raspberry Pi 3 B, `hatosctl play` streams Annex-B H.264 to
`/dev/video0` (VideoCore IV MMAL `ril.video_decode` → `ril.video_render`) in
sync with 48 kHz s16le stereo PCM on `/dev/audio`:

```sh
hatosctl play --video /data/clip.h264 --audio /data/clip.pcm --fps 30
hatosctl play --video http://192.168.1.199:18082/clip.h264 --audio http://192.168.1.199:18082/clip.pcm --fps 30
```

When playback ends, `/dev/video0` closes its HDMI overlay cleanly and restores
the Iced launcher underneath.

</details>

## 🧱 Architecture

Hat Rack manages optional apps in writable storage outside the immutable base.
The [v1 package and offline catalog format](docs/hat-rack-format.md) defines
the contract for the builder and installer.

```text
HATOS Rust Kernel (EL1) [or Linux fallback]
  └─ hatos-init (PID 1): core mounts, units, dependencies, targets
       ├─ network.service → sshd.service → SSH shells (eth0 + wlan0)
       ├─ compositor.service → launcher + 6 independent app processes
       └─ console.service → text-console shell
```

| Component | Responsibility |
| --- | --- |
| `kernel/` | Default bare-metal AArch64 Linux-ABI Rust kernel (`hatos-kernel`, `kernel-core`, `hatos-uartboot`): 4-core SMP, CoW `fork`, `mremap`, partition-backed swap and OOM handling, POSIX UID/GID/capabilities, VFS, `AF_UNIX`/`SCM_RIGHTS`, `smoltcp` IPv4/DHCPv4, DWC2 USB (Boot/non-Boot HID, SMSC9514/CDC-ECM Ethernet, BBB MSC `/dev/sda`, UAC1 audio), CYW43438 Wi-Fi & BT HCI (`/dev/hci0`), PWM+DMA & VCHIQ HDMI audio, thermal throttling, GPIO/I2C/SPI (`/dev/{gpiochip0,i2c-1,spidev0.0}`), SDHOST block devices, journaled ext4, and legacy FAT32/ext2 `/data`, VideoCore IV VCHIQ/MMAL + V3D QPU & CSI camera |
| `linux/` | Pinned upstream Linux v7.3.7 submodule kept clean as an instant fallback (`HATOS_KERNEL=linux`) |
| `bootcode/` | Open Raspberry Pi 3 B boot firmware (in progress): a VideoCore IV VPU stage-1 built with `vc4-elf-gcc`, plus Rust host tooling (`hatos-bootcode`) for the register map and image layout. See [bootcode/README.md](bootcode/README.md) |
| `crates/hatos-init` | PID 1: core mounts, unit lifecycle, targets, journal, orphan reaping |
| `crates/hatos-service` | Shared unit schema, control protocol, readiness helper |
| `crates/hatosctl` | Service control, journal queries, reboot/poweroff, `play` media player, and `update` (signed A/B release staging and HTTPS fetch) |
| `crates/hatos-release` | Signed release bundle format, boot-environment codec and slot-state transitions shared by `hatosctl update` and `hatos-image release` |
| `crates/hatos-logd` | Host mutual-TLS syslog collector with SQLite FTS, gzip archives and OpenObserve log forwarding |
| `crates/hatos-otel` | Guest OpenTelemetry instrumentation and OTLP transport |
| `crates/hatos-otel-collector` | Guest [OTLP collector](docs/telemetry.md#guest-otlp-collector) for logs, metrics, and traces |
| `crates/hatos-mcp` | Host-only read-only MCP endpoint (loopback `127.0.0.1:5090`) over the OpenObserve telemetry, for AI agents |
| `crates/hatos-otel-gateway` | Host mutual-TLS gateway that forwards guest OTLP to OpenObserve with host-side credentials |
| `crates/hatos-syslog` | Shared TLS configuration (`rustls` on the pure-Rust `rustls-rustcrypto` provider) and syslog framing |
| `crates/hatos-gap-line` | Parser for the Firefox-on-HATOS gap-list serial line (host tooling; see [docs/firefox.md](docs/firefox.md)) |
| `crates/hatos-console` | Text-console session setup and shell entry point |
| `crates/hatos-compositor` | Wayland server library, app supervision, focus, evdev input, and framebuffer binary |
| `crates/hatos-graphics` | Shared damage geometry and event waits |
| `crates/hatos-apps` | App catalog and launch allowlist |
| `crates/hatos-ui` | Iced launcher and apps with a tiny-skia software renderer and AccessKit-compatible semantic tree (`a11y`) |
| `crates/hatos-telemetry` | Thermal, CPU, memory, and filesystem sampling |
| `crates/hatos-clock` | [Offline clock](docs/services.md#offline-wall-time) for Pi SD boots. Saves a lower bound, with no correction for time powered off. |
| `crates/hatos-net` | IPv4 configuration and TCP/UDP probes |
| `crates/hatos-sshd` | SSH server with public-key auth, exec, and PTY sessions |
| `crates/hatos-russh` | HATOS build of russh with pure-Rust ciphers instead of `ring` |
| `crates/hatos-shell` | Command interpreter and diagnostic shell |
| `crates/hatos-ff` | `hff`: fuzzy file path search CLI |
| `crates/hatos-ff-search` | HATOS build of the FFF search engine, modified to remove C dependencies |
| `crates/hatos-git` | `hgit`: small Git client with anonymous HTTP(S) clone/fetch on pure-Rust gitoxide |
| `crates/hatos-rg` | `hrg`: HATOS build of ripgrep, modified to remove C dependencies |
| `tools/xiao-uart-bridge` | `#![no_std]` Embassy USB CDC-ACM to UART0 bridge for XIAO RP2040 |
| `tools/esp32s3-hid-injector` | `#![no_std]` ESP32-S3 UART-driven USB boot keyboard/mouse for Pi 3 B bench tests |
| `config/qemu-pi3.config` | Minimal Linux kernel config fragment for the fallback build |

Unit definitions in `config/units/` select graphical, console, or multi-user
targets. PID 1 has no GUI dependencies. Use `/bin/hatosctl status` and
`/bin/hatosctl logs [UNIT] [OPTIONS]` inside HATOS. See
[system services](docs/services.md#read-the-service-journal) for administration.
To export to a configured OTLP/HTTPS receiver, see the
[guest collector setup](docs/telemetry.md#guest-otlp-collector).
Use `just telemetry-install` on Kudzu for [OpenObserve](https://openobserve.ai)
(AGPL-3.0; a host-only development tool that is never shipped or linked into
HATOS) and the telemetry gateway; see
[system services](docs/services.md#opentelemetry-store-on-kudzu-openobserve).
It also installs `hatos-mcp`, a read-only [MCP](docs/telemetry.md#mcp-endpoint-for-ai-agents)
endpoint so AI agents can query the telemetry without the OpenObserve password.
Use `just journal-install` and `just run-forwarding` to retain logs on the host;
see the [collector guide](docs/services.md#forward-the-journal-to-kudzu) for
queries and graceful poweroff.

The compositor owns display and input. It keeps one cached fullscreen surface
per app and sends input only to the foreground app. See the
[architecture guide](docs/architecture.md) for the boot chain.

The [SSH VM diagnostics](docs/telemetry.md#ssh-vm-diagnostics) can export child lifecycle logs, traces and latency metrics to an OTLP receiver during QEMU tests. The SSH server periodically checks child exit status as a fallback when an exit notification is missed; the underlying notification behavior remains under investigation.

## ⚠️ Limits

- Firefox (planned as an optional Hat Rack package, not yet working as a user feature) runs without
  its web-content sandbox and renders in software only. Do not use it for sensitive accounts or
  untrusted sites. Every Firefox limit has a record and a `limitation` issue; see
  [Firefox on HATOS, Limits](docs/firefox.md#limits). Its update procedure is in
  [config/firefox/UPDATING.md](config/firefox/UPDATING.md); publishing the catalog is blocked
  ([#532](https://github.com/OpenHATOS/hatos/issues/532)).
- Firefox, as a Hat Rack package, publishes its COSMIC launcher entry from the package. Whether a running COSMIC lists the entry without a session restart, and whether it accepts the absolute icon path, is not measured yet ([#522](https://github.com/OpenHATOS/hatos/issues/522), [#523](https://github.com/OpenHATOS/hatos/issues/523)). See [Firefox on HATOS](docs/firefox.md#limits).
- Hat Rack has an x86-64 musl host package builder and offline catalog publisher.
  The x86-64 staging workflow includes `rack`. Signed import, installation,
  CLI launch, removal and generation rollback passed a two-boot Tuido test
  in the x86-64 Linux QEMU guest. A packaged Iced fixture also rendered
  after a normal launcher selection. The Fedora-built RustyWX package also
  rendered through the launcher using its private runtime. The native x86-64
  Rust kernel also verified packaged Tuido service startup and todo
  persistence on native ext4 across a VM stop and reboot.
  The native VirtIO block smoke verified reads, writes, and flushes on a
  disposable image. Native x86 QEMU can also opt into journaled ext4 for
  its Rack store and user data. The native kernel checks for aged journal
  transactions during guest activity and reports file renames to inotify
  watchers. Run `just smoke-rack-x86-native` to verify
  the CLI lifecycle over two boots. The native desktop smoke opened Notes
  with that disk attached. Rack also cleaned an interrupted staging tree
  on native ext4. RustyWX verified on native ext4 after reboot.
  It exceeds the stock kernel's private memory window. The Ubuntu package
  rendered under the 20 GiB QEMU profile exposed by
  `just run-x86-rust-persistent-large`. The hosted Ubuntu packaging workflows
  remain unverified.
  Use `rack verify` to check
  installed payloads against their retained package archives and
  `rack --plan gc` to preview cleanup of interrupted staging.
  A saved transaction plan can be checked at apply time with `--expect-plan`.
  `rack history` reports the effective generation and any fallback reason.
  Use `rack --json` for versioned output in scripts.
  Packaged apps can declare a data schema to block incompatible older
  launches after rollback. Run `just smoke-rack-x86 --accel tcg` to exercise
  the Wayland launch and rollback guard in QEMU.
  See the [package format and builder](docs/hat-rack-format.md).
- The opt-in Pi 3 B A/B updater supports signed releases, offline-root key delegation and operator-triggered HTTPS fetch, trial, confirmation and rollback. The client budgets download time from the signed release size. Physical Pi testing covered HTTPS fetch, confirmation and watchdog fallback ([system updates](docs/system-updates.md)).
- Unicode-capable journal regex matching keeps the guest `hatosctl` at about
  1.18 MB stripped; its size-focused build disables regex acceleration, so
  matching can be slower. See [hatosctl size](docs/services.md#hatosctl-size)
  and [#9](https://github.com/kerryhatcher/hatos/issues/9).
- Snyk does not scan Rust source here: Snyk Code's Rust support is Enterprise early access.
  Cargo dependencies are scanned through `snyk sbom test`, which the CLI lists as an
  Enterprise-plan feature. `wgpu` and `naga` (`SNYK-RUST-NAGA-7251687`) are excluded from
  the compiled build graph and Snyk SBOM across all three shipped targets because HATOS
  uses `tiny-skia` (`iced_renderer` `wgpu` feature disabled). See
  [Snyk dependency and code scan](docs/testing.md#snyk-dependency-and-code-scan).

HATOS is a focused research OS and hardware bring-up platform, not a full
desktop distribution.

- Default service units launch as `UID = 0`, while the kernel enforces `setuid`/`setgid`/DAC/capability checks once a process drops privileges
- The AArch64 kernel builds the Linux arm64 signal frame, with FP/NEON state. It has no alternate signal stack ([#77](https://github.com/OpenHATOS/hatos/issues/77)), does not restart interrupted syscalls under `SA_RESTART` ([#98](https://github.com/OpenHATOS/hatos/issues/98)), and ends a process on most CPU faults instead of raising a signal ([#139](https://github.com/OpenHATOS/hatos/issues/139)). The x86-64 frame saves FXSAVE state only ([#140](https://github.com/OpenHATOS/hatos/issues/140)). See [signal frames](docs/kernel-build.md#aarch64-signal-frame-140).
- One fullscreen 1024×768 RGB565 surface per app. Iced renders in software, and the compositor presents frames on `/dev/fb0`.
- Basic US key map; Boot HID verified in hardware/QEMU while non-boot HID, USB mass storage (`/dev/sda`), USB audio (`/dev/audio-usb`), BT HCI (`/dev/hci0`), and CSI camera (`/dev/camera0`) await physical peripheral testing
- VideoCore IV H.264 hardware decode supports up to 1080p High Profile (4K Level 5.1 exceeds BCM2837 hardware limits)
- UI host fixtures exercise Console and Files using temporary directories and a test shell. Guest smoke tests cover boot, the UART, guest Brush, and real file search.
- The Rust kernel's legacy `/data` auto-mount accepts plain ext2 and falls back to FAT32 when the first ext-family partition requires a journal or unsupported features. An explicit `hatos.root=` leaves `/data` mounting to userspace. The legacy ext2 writer maps direct plus single-, double-, and triple-indirect blocks (and `i_size_high` for `large_file` regular files). When handling an entry mutation, a supported HTree-indexed directory is validated and capacity-checked before its index flag is cleared to convert it to a linear directory, so `EFBIG` and `ENOSPC` insertion failures preserve HTree flags and metadata; directories with invalid records or holes remain read-only. Cross-parent directory renames update the moved directory's `..` entry and parent link counts (including empty-directory replacement and `EMLINK` protection at the legacy 32,000-link limit).
- The Rust kernel dispatches `pselect6` (`select`/`pselect`, [#83](https://github.com/kerryhatcher/hatos/issues/83)) on the same readiness path as `ppoll`, enforcing `0 <= nfds <= FD_SETSIZE` (`1024`, matching `RLIMIT_NOFILE`) with `EINVAL` above `1024`; no current HATOS file object emits `POLLPRI` for `exceptfds`, though a descriptor closed concurrently after prevalidation may report `POLLNVAL` in `exceptfds`, matching Linux.
- Edge-triggered `epoll` watches on the AArch64 Rust kernel rearm on every successful read, write, socket accept, and `eventfd` write, including while readiness stays asserted. Repeated `eventfd` writes wake a watcher each time, so an async child waiter woken through `SIGCHLD` observes every exiting child ([#510](https://github.com/OpenHATOS/hatos/issues/510)).
- The pinned Linux `v7.3.7` native AArch64 ABI reference, `CONFIG_*` feature gates, AArch32 exclusion (`CONFIG_COMPAT` unset), and per-interface compatibility status are tracked in the [Linux ABI reference](docs/linux-abi-reference.md) and [baseline JSON](docs/baselines/linux-7.3.7-arm64-abi.json) ([#106](https://github.com/kerryhatcher/hatos/issues/106)).
- On Linux NFSv4.2, the image builder [refuses retirement of a read-only `.pre-fsck` backup](docs/storage.md#read-only-backups-on-nfs). Use local ext4 for that operation.
- The SD-image builder (`hatos-image`) needs `e2fsprogs` 1.47.x and a Linux host. Both kernels switch to the read-only SD root from an embedded minimal boot archive and can run a graphical session with storage unavailable in QEMU. Graphical Pi QEMU boots support [recovery with a USB keyboard](docs/troubleshooting.md) on either kernel. Headless boots retain serial recovery. The Rust kernel skips the optional [FAT mount](https://github.com/kerryhatcher/hatos/issues/69) at `/boot`.
- `just sd-image-pi` stages an image using locally supplied firmware. Guarded flashing and Rust SD-root boot were verified on a physical Pi 3 B. The Linux fallback was tested in QEMU. An interrupted first flash can resume at readback with the [original token and image](docs/storage.md). [Firmware for published images](https://github.com/kerryhatcher/hatos/issues/71)
- The default Pi SD card has one system root. `HATOS_PI_LAYOUT=ab1 just sd-image-pi` builds the A/B card with two 4 GiB slots, shared data and redundant boot state. Provision it on a spare card before running the update commands. See [storage](docs/storage.md#the-ab-ab1-layout) and [system updates](docs/system-updates.md).
- The Rust kernel runs statically linked userspace. The on-device toolchain needs dynamic ELF loading (`PT_INTERP`) and shared file-backed `mmap`: see [Plan D4](docs/superpowers/plans/2026-12-06-rust-kernel-dynamic-userspace.md) ([#72](https://github.com/kerryhatcher/hatos/issues/72), [#95](https://github.com/kerryhatcher/hatos/issues/95), [#141](https://github.com/OpenHATOS/hatos/issues/141)). Regular-file `MAP_PRIVATE` `mmap` is implemented as a copy-in snapshot (with `SIGBUS` past EOF and `PROT_EXEC` cache maintenance), enabling `hgit status`, `commit`, and `restore` on the Rust kernel.
- In-guest rustup and Cargo builds remain unverified on the x86-64 Rust kernel. Reservations of 8 GiB and more work (contract K3 passes; [#408](https://github.com/OpenHATOS/hatos/issues/408)). `mremap` cannot move a range that mixes protections, `MAP_SHARED` works for memfds and the framebuffer (a shared mapping counts against a 64 MiB aperture per process, 128 MiB in the desktop profile). A `MAP_SHARED` mapping of a file outside the boot archive is read-only, and a writable shared file mapping fails with `EACCES`. Such a file is read on first touch through a page cache that is not coherent with `write(2)` and keeps nothing after its last mapping goes away. A read error on first touch ends the process with SIGSEGV, not SIGBUS. MemFs and ext4 support hard links, symbolic links, explicit timestamps and per-process creation masks. Hard-link aliases have limitations for directory notifications ([#498](https://github.com/OpenHATOS/hatos/issues/498)) and device nodes ([#499](https://github.com/OpenHATOS/hatos/issues/499)). The fast copy calls (`sendfile`, `copy_file_range`) still require caller fallbacks; `fallocate` supports mode 0, `FALLOC_FL_KEEP_SIZE`, and `FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE` ([#540](https://github.com/OpenHATOS/hatos/issues/540)). The COSMIC data VM and installed images include a CA bundle and use `hatos-net` to populate `resolv.conf`. See [the research notes](docs/x86-mini-pc.md#on-device-rustup-and-cargo-research) ([#412](https://github.com/OpenHATOS/hatos/issues/412)).
- The Rust kernel's `/proc/self/fd/N` reopens only memfd descriptors (other kinds return `ENXIO`), and the generated `/proc/self` files (`stat`, `status`, `maps`, `fd`, `task`), `/proc/cpuinfo` and `/proc/meminfo` are snapshots taken at `open`, with fields the kernel does not track set to zero. `/proc/self/ns/user` does not exist, as K6 requires. `/proc/<pid>/stat`, `status` and `cmdline` are read-only for every live process (K27): `cmdline` is the exec-time argument vector cut at 4096 bytes, and the other processes' virtual size and descriptor count read as zero. Exited, unreaped children are not listed. See [the K4 and K6 notes](docs/kernel-build.md#shared-memory-and-process-information-contracts-k4-k6) and [the K26 and K27 notes](docs/kernel-build.md#signal-death-records-and-other-processes-procfs-files-contracts-k26-k27).
- The COSMIC payload build installs current Alpine packages, so it is not reproducible. A 2026-12-14 build with `cosmic-comp` 1.12 and libinput 1.32 stopped before the greeter; reuse the tested payload ([#433](https://github.com/OpenHATOS/hatos/issues/433)).
- On the mini PC, clicking **Applications** in the COSMIC panel removes the button and opens no launcher ([#434](https://github.com/OpenHATOS/hatos/issues/434)).
- The x86-64 Rust kernel's USB audio playback (`usb-audio`, full speed, 48 kHz stereo) is verified in QEMU only. The mini PC front jack is not verified with this driver, and capture, high-speed devices and the shared Pi transport are not done ([#390](https://github.com/OpenHATOS/hatos/issues/390), [#538](https://github.com/OpenHATOS/hatos/issues/538)).
- The Rust kernel keeps the SD root read-only and mounts the HATOS ext4 data partition read/write. It replays the internal JBD2 journal and reclaims legacy ext4 orphans on writable media. Journal recovery can continue on the Linux fallback after a hard stop. Directory opens build a snapshot of at most 4 MiB. The writer supports extent trees up to depth one. An ordered data write failure disables further writes on that mount. The Rust fstab activates one SD swap partition. The Linux fallback also mounts the FAT32 boot partition.
- The Rust kernel resolves guest paths through a vnode mount tree and supports tmpfs, bind and move mounts, lazy unmount, and the dot-to-dot root pivot. See [the kernel build guide](docs/kernel-build.md).
- The default Rust kernel still ignores `O_NOFOLLOW`, so the descriptor-relative symlink confinement in `hgit` and `hatos-ff-search` is race-safe only on the Linux fallback kernel ([#20](https://github.com/kerryhatcher/hatos/issues/20))
- `hgit checkout` and `hgit restore` perform best-effort rollback of worktree, index, and `HEAD` changes on mid-operation failures (reporting recovery errors and preserving backup copies if rollback itself fails), and `hgit diff` reads worktree entries descriptor-relatively without pathname reopens; concurrent hostile writers inside the worktree remain outside `hgit`'s trust boundary ([#30](https://github.com/kerryhatcher/hatos/issues/30))
- `hatos-init` stop signals only the service's process group and does not contain detached descendants ([#31](https://github.com/kerryhatcher/hatos/issues/31))
- The x86-64 Rust kernel delivers user-mode faults to installed handlers, or ends the process by the signal with one `HATOS failure:` line. Limits: `#DB`, `#NM`, `#MF` and `#XM` end the process as SIGSEGV rather than their Linux signals; NMI, `#DF` and `#MC` are not handled; the stack starts with 64 KiB committed and grows on fault into unmapped space up to the soft `RLIMIT_STACK` (8 MiB by default; unlimited hard limit, as Linux does) while keeping a 256-page guard gap above the next mapping below the stack ([#545](https://github.com/OpenHATOS/hatos/issues/545); [kernel build notes](docs/kernel-build.md#stack-limit-and-refused-probes-contracts-k5-k7)); signal frames save FXSAVE state only, not XSAVE/AVX ([#140](https://github.com/OpenHATOS/hatos/issues/140)); an unknown `prctl` option returns `ENOSYS` where Linux returns `EINVAL`, kept for the syscall gap-log contract. `arch_prctl` sets and reads the per-thread GS base (`ARCH_SET_GS`, `ARCH_GET_GS`, contract K15, including verified application-processor `%gs`/`%fs` handoff, [#473](https://github.com/OpenHATOS/hatos/issues/473)); `ARCH_GET_FS` still returns `EINVAL` ([kernel build notes](docs/kernel-build.md#per-thread-gs-base-contract-k15)). `rt_sigsuspend`, `rt_sigpending`, `rt_sigtimedwait` and `pause` wait for or inspect signals, and `kill`, `tkill` and `tgkill` deliver SIGHUP, SIGINT, SIGABRT, SIGUSR1, SIGUSR2, SIGTERM and SIGRTMIN to a process or thread with `SI_USER`/`SI_TKILL` sender metadata (contract K18, [#478](https://github.com/OpenHATOS/hatos/issues/478)), and SIGSEGV too (K26). A process that ends by any such signal with its default action writes one `HATOS failure:` line with `cause="killed"`, as a fault does (K26). Other signals still return `EOPNOTSUPP` ([kernel build notes](docs/kernel-build.md#signal-wait-and-delivery-to-processes-and-threads-contract-k18)). The UEFI contract fixtures K1, K2, K5, K7, K18, K26, K27 and K29 cover this; the Linux fallback kernel does not run them ([#139](https://github.com/OpenHATOS/hatos/issues/139)). Interval timers (contract K29) are `ITIMER_REAL` only: `ITIMER_VIRTUAL` and `ITIMER_PROF` return `EINVAL`; the timer is shared per process across threads ([#586](https://github.com/OpenHATOS/hatos/issues/586)) and kept across `execve`, as on Linux ([kernel build notes](docs/kernel-build.md#interval-timers-contract-k29)). See [kernel build notes](docs/kernel-build.md#fault-mapping-and-signal-frames-contracts-k1-k2). File and clock calls of contract K28 are implemented with these limits: `fallocate` reserves ext4 data blocks as unwritten extents (reporting `ENOSPC` when free space cannot cover the range; splitting an unwritten extent during a later partial write may still need an extra free block for an extent-tree leaf on a full volume) and supports `FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE` (zeroing partial edge blocks and freeing full interior blocks on ext4; zeroing the range in place on memory files and memfds), while `ZERO_RANGE` and other modes still return `EOPNOTSUPP` ([#540](https://github.com/OpenHATOS/hatos/issues/540)); `ioprio_set` and `ioprio_get` store and aggregate per-task I/O priorities (copied on fork, cleared on exec, best effective priority for `PGRP`/`USER`) without weighting block I/O requests yet; `PR_SET_PTRACER` checks the pid only, as HATOS has no ptrace; `gettimeofday` reports a zero timezone; `prctl(PR_CAPBSET_READ)` (option 23) returns `1` for `0..=40` (`CAP_LAST_CAP`) and `EINVAL` for invalid or negative values (`PR_CAPBSET_DROP` is not implemented). The `futex` (202) call is still open ([kernel build notes](docs/kernel-build.md#file-operations-clock-and-process-calls-contract-k28)).
- The Rust kernel has known open gaps in OOM lock ordering, fork rollback, IRQ-off latency, PTY and descriptor limits, SCM_RIGHTS, netboot (HTTP netboot is unauthenticated and opt-in), FAT32/ext2 rename and VCHIQ port reuse ([#21](https://github.com/kerryhatcher/hatos/issues/21)-[#28](https://github.com/kerryhatcher/hatos/issues/28)); the new hardening is host-tested but lacks guest and hardware tests ([#29](https://github.com/kerryhatcher/hatos/issues/29))
- Non-PTY SSH in QEMU can still time out during command execution or transfer ([#38](https://github.com/OpenHATOS/hatos/issues/38)).
- SSH DATA delivery can stall on a full application queue, and a locally closed channel with deferred output holds its quota slot until the peer grants window or closes ([#33](https://github.com/kerryhatcher/hatos/issues/33)); some build-time dependency advisories are accepted ([#34](https://github.com/kerryhatcher/hatos/issues/34)); Windows watcher confinement in `hatos-ff-search` is best effort ([#35](https://github.com/kerryhatcher/hatos/issues/35)); netboot metadata allocation is infallible, so heap exhaustion while validating a downloaded initramfs panics instead of falling back ([#26](https://github.com/kerryhatcher/hatos/issues/26)); `MAP_SHARED` regular-file `mmap` still returns `ENOSYS` on the AArch64 Rust kernel ([#141](https://github.com/OpenHATOS/hatos/issues/141))
- HATOS does not claim POSIX or freedesktop.org conformance. The [utility inventory](docs/posix-utilities.md) lists 86 of the 155 POSIX.1-2024 utilities as not provided, including `sh`, `awk`, `sed`, `grep`, `find` and `ps` ([#644](https://github.com/OpenHATOS/hatos/issues/644), [#89](https://github.com/OpenHATOS/hatos/issues/89)).
- The native HATOS session has no D-Bus service, so applications cannot use desktop interfaces that depend on it ([#645](https://github.com/OpenHATOS/hatos/issues/645)). MIME associations and `xdg-open`, autostart, trash, notifications, secret storage, privilege authorization and seat management are not provided there ([#646](https://github.com/OpenHATOS/hatos/issues/646)).
- Locales, manual pages, scheduled jobs (`cron`, `at`), console user login and `ptrace` are not provided ([#647](https://github.com/OpenHATOS/hatos/issues/647)).
- The kernel is licensed `GPL-2.0-or-later`, not `GPL-2.0-only`; the kernel's dependencies are all permissive, so `GPL-2.0-only` remains possible, and the choice is tracked in [#40](https://github.com/kerryhatcher/hatos/issues/40)

## Host test notes
The SD-image builder crates are `hatos-fsprobe` (C-free ext4, FAT32 and swap header probes shared with the guest), `hatos-mount` (the guest's label-aware fstab mounter with ext4 superblock checks; see [hatos-mount](crates/hatos-mount/README.md)) and `hatos-image` (host-only: MBR layout, locked data-preserving updates, abandoned private new-image build cleanup, durable `.pre-fsck` retirement on build/reset including readable read-only backups on local Linux filesystems, staged `fsck`, and privately staged namespace-atomic no-clobber exclusive partition extraction with scoped dead-PID stage directory reclaim assuming a trusted parent directory); run `cargo nextest run --locked -p hatos-fsprobe -p hatos-image -p hatos-mount`. `just smoke-linux-sd` exercises the builder and mounter together. See [hatos-image](crates/hatos-image/README.md) for the builder commands.

The compositor host tests exercise Wayland globals, first-frame presentation, damage, pixel conversion, focus, input, and shared-memory and session protocol errors, client disconnects, windowless frame requests, and input isolation with in-process clients; run `cargo nextest run --locked -p hatos-compositor`. UI tests use injected run and proc paths and an in-memory serial writer to check distinct state files, marker lines, and UART open retry; the Iced harness runs toolkit-neutral parity scenarios for launcher, app behavior, input, and rendering. Run `cargo nextest run --locked -p hatos-ui`. See the [baseline instructions](docs/testing.md#slint-ui-baseline) for the Linux QEMU comparison. `just ui-snapshots` exports optional Iced frames to `build/ui-snapshots/iced/` for layout review. `just smoke-wayland` and `just smoke-launcher` exercise guest Telemetry and Notes callbacks respectively; see [testing](docs/testing.md).

The SSH server uses a shared configuration constructor for its authentication policy and a shared session-admission decision for channel-open replies. SSH subsystem requests receive a failure response. The SSH listener passes its configured shell to each connection; the guest uses `/bin/brush`. SSH-launched shells do not inherit the service readiness notification socket. The SSH server host tests cover key generation, authorization, PTY sizing, shell construction, and loopback SSH authentication, sessions, limits, cleanup, and output backpressure, plus the server-side pre-authentication admission and refusal reply; run `cargo nextest run --locked -p hatos-sshd`.

The compositor rejects presentation damage rectangles outside the display bounds.

Compositor session supervision accepts an injected runtime directory and application spawner for host tests; the guest resolves `XDG_RUNTIME_DIR` (defaulting to `/run/user/0`, mode `0700`) and uses its normal UI spawner.

Launched UI applications do not inherit `HATOS_NOTIFY_SOCKET`, the service readiness notification socket.

The compositor rejects unknown Wayland clients and failed application spawns without ending the session; session I/O failures remain fatal.

The compositor processes at most 32 launch requests per loop iteration.

Host compositor tests cover input focus and bounds, pixel presentation, launch requests, and application reaping with isolated session fixtures.

Client admission uses peer credentials and disconnects clients that do not belong to a supervised application.

Unknown client connections are shut down immediately before backend cleanup.

Host tests assert session rejection diagnostics for isolated invalid requests, spawn failures, and unknown clients.

## 📚 Documentation

Start with the [repository documentation](docs/README.md). Port plans and
research are also available in the [HATOS GitHub Wiki](https://github.com/kerryhatcher/hatos/wiki).
See the [development workflow](docs/development.md#live-github-wiki) for how
wiki changes are published after a pull request merges.

| Your goal | Read |
| --- | --- |
| First build | [Getting started](docs/getting-started.md) |
| Use the apps | [Launcher](docs/launcher.md), [user guide](docs/user-guide.md) |
| Look up a command | [Command reference](docs/commands.md) |
| Add a crate | [Creating crates](docs/creating-crates.md) |
| Change the GUI | [GUI and Wayland](docs/gui-wayland.md) |
| Manage system services | [Services and targets](docs/services.md) |
| Kernel & Pi 3 B build | [Kernel build](docs/kernel-build.md) |
| Open boot firmware | [bootcode/README.md](bootcode/README.md) |
| Linux 7.3.7 arm64 ABI | [Linux ABI reference](docs/linux-abi-reference.md) |
| POSIX Issue 8 utilities | [POSIX utilities inventory](docs/posix-utilities.md) |
| Windows compatibility | [Windows compat](docs/wincompat.md) |
| Add a sensor | [Telemetry](docs/telemetry.md) |
| Measure speed | [Performance](docs/performance.md) |
| Verify a change | [Testing](docs/testing.md) |
| Fix a problem | [Troubleshooting](docs/troubleshooting.md) |

## 🤝 Contributing

Contributions are welcome! Read [CONTRIBUTING.md](CONTRIBUTING.md) for setup,
how to run `just check` and smoke tests, and the pull request process. Please
follow the [code of conduct](CODE_OF_CONDUCT.md) and report security issues as
described in [SECURITY.md](SECURITY.md).

Fresh worktrees include [GitHub Spec Kit for Claude, Codex and Oh My Pi](docs/development.md#spec-kit-in-worktrees).
Run `just speckit-check` to verify the setup. Each worktree tracks its own active feature.

Pull requests are reviewed by [CodeRabbit](https://coderabbit.ai) (configured in
`.coderabbit.yaml`, "chill" profile) and scanned by SonarCloud
(`sonar-project.properties` and `.github/workflows/sonarcloud.yml`). The scan
uploads Clippy findings and `cargo llvm-cov nextest` LCOV coverage (`just coverage`
reproduces the coverage report locally with `cargo-nextest`, `cargo-llvm-cov`,
and `llvm-tools-preview`). Doctests are not included in coverage. A few reviewed,
rule-and-file scoped findings (upstream russh test keys, an upstream ripgrep
macro, a deliberate umask probe, a developer-run script) are suppressed in
`sonar-project.properties`; all other code, including the vendored copies, is
analysed. The default quality gate requires 80% coverage of new code.

Pull requests from this repository (not forks, which cannot read the `SNYK_TOKEN` secret)
are also scanned by Snyk (`.github/workflows/snyk.yml`, run locally with `just snyk` after
`snyk auth`). Cargo dependencies of the userspace and kernel workspaces are checked through
a CycloneDX SBOM, and Python code through Snyk Code. The gate fails on unaccepted high or critical
dependency findings and on high Snyk Code findings. Exceptions are reviewed entries in
`config/snyk/accepted-risks.json`, each with an expiry date. See
[Snyk dependency and code scan](docs/testing.md#snyk-dependency-and-code-scan).

Questions, bug reports, and ideas go to
[GitHub Issues](https://github.com/kerryhatcher/hatos/issues). Project intent
and rules live in [AGENTS.md](AGENTS.md).

## 📄 License

HATOS is licensed by component:

- The kernel (`kernel/`) is licensed under the [GNU GPL v2.0 or later](LICENSE)
  (`GPL-2.0-or-later`).
- The userspace crates (`crates/`) and the device firmware tools (`tools/`) are
  licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE),
  at your option (`MIT OR Apache-2.0`).

Dependency licences are checked against [`deny.toml`](deny.toml) by
`just check-licenses`, and pull requests also run `actions/dependency-review-action`
with the same licence allow-list alongside `cargo-audit`, `OSV-Scanner`,
`Grype` vulnerability checks, Syft SPDX SBOM generation, StepSecurity
Harden-Runner (`audit` mode on Linux CI runners), SLSA build provenance
attestations for imager release artifacts (`gh attestation verify <artifact> --repo OpenHATOS/hatos`),
GitHub secret scanning with push protection enabled in repository settings,
Gitleaks and TruffleHog (`--results=verified`, CI-only AGPL-3.0 tool exception)
secret scans, and
automated Cargo and GitHub Actions updates via Renovate (`renovate.json`) and
Dependabot security updates.

Userspace programs are separate ELF files in the guest initramfs; they are not
linked into the kernel. The image installs all three licence texts under
`/etc/hatos/licenses/` (`HATOS-GPL-2.0.txt`, `HATOS-MIT.txt`,
`HATOS-Apache-2.0.txt`).

Bundled fonts and their licenses are in `crates/hatos-ui/assets/`. Vendored and
crates.io components keep their own licenses (see `config/licenses/`).
`hatos-russh` stays Apache-2.0 because it is a modified fork of an Apache-2.0
upstream.

## 🙏 Acknowledgements

- [Rust](https://www.rust-lang.org) and [smoltcp](https://github.com/smoltcp-rs/smoltcp) for the kernel and network stack
- [Iced](https://iced.rs) (MIT) for widgets, input, and tiny-skia software rendering
- [musl libc](https://musl.libc.org) for static userspace linking
- [QEMU](https://www.qemu.org) for Raspberry Pi 3 B emulation
- [Linux](https://kernel.org) for the ABI reference and optional fallback kernel
- [Wayland](https://wayland.freedesktop.org) for the display protocol
- [russh](https://github.com/warp-tech/russh) by Pierre-Étienne Meunier and contributors:
  `hatos-russh` is based on russh 0.65.4 but modified (Apache-2.0)
- [FFF](https://github.com/dmtrKovalenko/fff) by Dmitriy Kovalenko and contributors:
  `hatos-ff-search` is based on `fff-search` 0.11.1-nightly.f9760ac but modified (MIT)
- [System76 COSMIC Notifications](https://github.com/pop-os/cosmic-notifications)
  Epoch 1.0.15 (GPLv3), adapted as HATOS COSMIC Notifications. The
  [downstream changes](config/cosmic-vm/notifications/HATOS-CHANGES.md)
  describe the longer startup handshake.
- [gitoxide](https://github.com/GitoxideLabs/gitoxide) (`gix`) by Sebastian Thiel and contributors:
  pure Rust Git used by `hff` and `hgit` (MIT OR Apache-2.0), unmodified
- [ureq](https://github.com/algesten/ureq), [rustls](https://github.com/rustls/rustls), and [rustls-rustcrypto](https://github.com/RustCrypto/rustls-rustcrypto): unmodified pure Rust HTTP and TLS dependencies (MIT OR Apache-2.0; rustls also ISC)
- [webpki-roots](https://github.com/rustls/webpki-roots): unmodified Mozilla trust anchors (CDLA-Permissive-2.0)
- [OpenTelemetry Rust](https://github.com/open-telemetry/opentelemetry-rust): unmodified `opentelemetry*` 0.33 crates used by `hatos-otel` (Apache-2.0)
- [OpenObserve](https://github.com/openobserve/openobserve): unmodified pinned container image run only on the development host (AGPL-3.0)
- [ripgrep](https://github.com/BurntSushi/ripgrep) by Andrew Gallant and contributors:
  `hrg` is based on ripgrep 16.0.0 but modified (Unlicense OR MIT)
