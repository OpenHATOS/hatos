# Testing and verification

[Wiki home](README.md) · [Development workflow](development.md)

## Choose the right evidence

| Change | Required evidence to consider |
| --- | --- |
| Rust parser or library logic | Format, Clippy, focused tests, workspace checks |
| New guest executable | ARM64 cross-build, packaging, execution in QEMU |
| PID 1 or kernel configuration | Headless boot plus relevant graphical check |
| Wayland or UI behavior | Wayland and launcher smoke tests, screenshot review |
| Telemetry | Parser/error tests and live guest readings |
| Documentation only | Source/command review, working local links, valid examples |

A host unit test does not establish ARM64 boot compatibility. A kernel log that
reaches `/init` does not establish that the GUI rendered or accepted input.
Use the smallest set of checks that establishes the behavior you changed.

## Workspace checks

```sh
just check
```

`just check` runs both `just check-userspace` and `just check-kernel`:
formatting, Clippy with warnings denied (host userspace, host `kernel-core`, and
bare-metal `aarch64-unknown-none-softfloat`), unit tests, and rustdoc with
warnings denied. Both use their committed lockfiles. Generated API pages are
under `target/doc/` and `kernel/target/aarch64-unknown-none-softfloat/doc/`.

For a focused iteration:

```sh
cargo test --locked -p hatos-telemetry
cargo test --locked -p hatos-shell
cargo fmt --check
```

Use `cargo fmt` to apply formatting. Do not weaken workspace lints to make a
new crate pass; isolate and justify the specific low-level exceptions it needs.

## Headless guest smoke test

```sh
just smoke          # default Rust kernel (scripts/smoke-rust-kernel.py)
just smoke-linux    # upstream Linux fallback (scripts/smoke-qemu.py)
```

With the default `HATOS_KERNEL=rust`, `just smoke` builds `build/rust-kernel/Image`
and runs [scripts/smoke-rust-kernel.py](../scripts/smoke-rust-kernel.py) in
headless QEMU. Pass `HATOS_KERNEL=linux just smoke` (or `just smoke-linux`) to
run [scripts/smoke-qemu.py](../scripts/smoke-qemu.py) against the Linux
submodule instead. Both check startup evidence, kernel output, four CPU entries,
and memory information, and terminate their own emulator in cleanup.

The shell is a child of PID 1. The `PID 1` startup evidence in the log belongs
to init; do not interpret the shell's own PID command as proof it is init.

## Wayland, input, and telemetry smoke test

```sh
just smoke-wayland
```

[scripts/smoke-wayland.py](../scripts/smoke-wayland.py) builds first, then:

1. Starts a separate QEMU with the display disabled on the host, but with the
   emulated framebuffer and USB keyboard present.
2. Opens a private QMP connection and waits for the compositor to present a frame.
3. Waits for USB keyboard enumeration.
4. Launches Console with Enter using a virtual key press.
5. Checks a persistent working directory, Ctrl+C interruption, a uutils
   pipeline, and the PTY device through the virtual keyboard.
6. Captures Console and checks it did not sample telemetry.
7. Opens System Monitor, verifies all four telemetry values on a later update,
   and captures the monitor.
8. Stops its QEMU process and removes its QMP socket.

Artifacts:

| Path | Content |
| --- | --- |
| `build/wayland-smoke.log` | Kernel and guest diagnostics |
| `build/wayland-smoke.ppm` | Console framebuffer capture |
| `build/wayland-monitor-smoke.ppm` | System Monitor framebuffer capture |
| `build/wayland-smoke.qmp` | Temporary socket; normally removed on exit |

The test leaves an independent interactive GUI VM alone. Do not run two copies
of the same smoke test concurrently: their artifact/socket names are fixed.
The `just` wrappers also rebuild shared artifacts, so serialize build/test
operations that write to the same output tree.

For diagnostics with existing, known-current artifacts, you can run the Python
scripts directly to skip rebuilding. Do not use that shortcut as proof that
new source changes were compiled.

## Launcher and retained app state

```sh
just smoke-launcher
```

[scripts/smoke-launcher.py](../scripts/smoke-launcher.py) starts its own QEMU and
waits for keyboard and tablet enumeration. It clicks Console and submits a
command, starts Notes and types text, returns with Super, and starts Monitor.
It confirms hidden Notes receives no Monitor keystrokes. Then it scrolls the
launcher to Files and performs a fuzzy search. It resumes Notes and compares
the editor pixels with the prior capture, tolerating the blinking caret. It also opens Clock and About and checks
the on-screen Apps control. Each catalog app must have exactly one start and a
distinct PID.

Logs are in `build/launcher-smoke.log`; the temporary QMP socket is
`build/launcher-smoke.qmp`. Framebuffer captures are named `build/launcher-*.ppm`,
including `initial`, `scrolled`, `files-listing`, `files-search`,
`notes-before`, `notes-resumed`, `clock`, `about`, and `final`. The test VM
is cleaned up independently of the interactive GUI.
The launcher test uses known tile positions for the current layout; update those
positions deliberately when changing geometry, and verify the actual screenshots.

## Visual verification

Open `build/wayland-smoke.ppm` in an image viewer. If ImageMagick is installed,
convert it on the host:

```sh
magick build/wayland-smoke.ppm build/wayland-smoke.png
```

Inspect all four gauge labels and units, zero-anchored fills, unavailable states,
command output, text clipping, input focus, and footer placement. A screenshot
with many colors proves only that pixels exist, not that the layout is correct.
For a new interactive behavior, exercise it in `just gui` as well.

## Rust kernel checks (default)

```sh
just check-kernel
just smoke               # or: just smoke-rust-kernel
just smoke-gui           # or: just smoke-rust-gui
just smoke-hid           # or: just smoke-rust-hid
just smoke-ssh           # or: just smoke-rust-ssh
just smoke-audio         # or: just smoke-rust-audio
just smoke-storage       # or: just smoke-rust-storage
just smoke-video         # or: just smoke-rust-video
just smoke-uartboot
```

`just check-kernel` formats, lints (`kernel-core` on the host and the full
`kernel/` workspace for `aarch64-unknown-none-softfloat`), runs `kernel-core`
host unit tests (ABI struct sizes, CPIO, DTB including `/chosen/linux,initrd-*`,
ELF64, frame allocator, ring buffer, and in-memory VFS), and builds kernel
rustdoc with warnings denied.

`just smoke-rust-kernel` builds `build/rust-kernel/Image` with the embedded
HATOS initramfs and runs [scripts/smoke-rust-kernel.py](../scripts/smoke-rust-kernel.py),
verifying Milestone 1 on QEMU `raspi3b`: unmodified `/init` (`hatos-init` PID 1)
activating `console.target`, spawning `hatos-console` → `hatos-shell`,
interactive serial commands (`pid`, `uname`, `cpuinfo`, `meminfo`), four online
CPUs (`processor\t: 0..3`), and `/bin/hatosctl status` communicating with PID 1
over `/run/hatos-init/control.sock`. Logs are saved to
`build/rust-kernel-smoke.log`.

`just smoke-uartboot` verifies the [hatos-uartboot](../kernel/crates/hatos-uartboot)
chainloader, CRC32 upload of `build/rust-kernel/Image-slim`, external DTB
initrd loading, and an 80-byte serial burst check inside QEMU. On a physical
Raspberry Pi 3 B with `uartboot.img` staged on SD and connected through the
XIAO RP2040 bridge, `just smoke-pi3` runs the same verification on real silicon.

`just smoke-rust-ssh` runs [scripts/smoke-rust-ssh.py](../scripts/smoke-rust-ssh.py)
against QEMU (`--target qemu`), verifying `brush` + `coreutils` symlinked
applets, `waitid`/`SIGCHLD` reaping, `uname`, `/proc/self/stat`, pipelines, and
`hatos-sshd` startup on `epoll` + `eventfd2`. `just smoke-pi3-ssh` runs the
same script against a live Raspberry Pi 3 B (`--target pi3`) to validate green
`multi-user.target`/`console.target`, pinned Ed25519 key-only OpenSSH, exit
codes, PTY vs non-PTY `/proc/self/stat` `tty_nr`, interactive PTY `cd`,
pipelines, 3 concurrent SSH sessions, rejected user/key auth, and outbound
TCP/UDP round trips.

`just smoke-rust-gui` runs [scripts/smoke-rust-gui.py](../scripts/smoke-rust-gui.py)
against QEMU (`--target qemu`), booting `graphical.target`, asserting `/dev/fb0`
and Wayland compositor/launcher readiness markers, and verifying a QEMU
`screendump` PPM contains the rendered HATOS Slint launcher palette.
`just smoke-pi3-gui` runs the same script against a live Raspberry Pi 3 B
(`--target pi3 --boards`), verifying active `graphical.target`,
`compositor.service`, `sshd.service`, `/dev/fb0`, `/run/hatos/wayland-0`, and
capturing the physical HDMI output through the Flint capture card (`bench.sh hdmi`)
and bench webcam (`bench.sh boards`).

`just smoke-rust-hid` runs [scripts/smoke-rust-hid.py](../scripts/smoke-rust-hid.py)
against QEMU (`--target qemu`) with `-device usb-kbd`, verifying DWC2 USB
keyboard enumeration, `/dev/input/event0` `evdev` delivery, `Enter` launching
Console, `Super` returning to the launcher, and framebuffer pixel diff.
`just smoke-pi3-hid` runs the same script against a live Raspberry Pi 3 B
(`--target pi3`), verifying `/dev/input/event{0,1}`, ESP32-S3 hotplug
re-enumeration (`STATUS usb=configured`), mouse clicks on Console and System
Monitor, keyboard typing (`uname -sr`), `Super` return, `/run/hatos/running`
state over SSH, and Flint HDMI frame diffs.

`just smoke-rust-audio` runs [scripts/smoke-rust-audio.py](../scripts/smoke-rust-audio.py)
against QEMU (`--target qemu`), verifying `/proc/audio` readiness and PCM writes
to `/dev/audio`. `just smoke-pi3-audio` runs the same script against a live
Raspberry Pi 3 B (`--target pi3`), verifying `/proc/audio` hardware PWM/DMA
state (`gpio40=4`, `gpio41=4`, `hw_ready=true`), recording a Logitech C920
microphone baseline, streaming a real-time 48 kHz 1000 Hz stereo tone to
`/dev/audio` (asserting `>= +8 dB` RMS rise, dominant `1000 Hz`, and real-time
pacing), and verifying clean return to baseline silence once playback stops.

`just smoke-rust-storage` runs [scripts/smoke-rust-storage.py](../scripts/smoke-rust-storage.py)
against QEMU (`--target qemu`) with an attached 64 MiB MBR + FAT32 virtual SD
card, writing nested directories, VFAT long filenames, and a 16 KiB multi-cluster
file, performing rename/unlink, rebooting into a fresh QEMU instance to verify
persistence, and checking filesystem integrity with `fsck.vfat -n`.
`just smoke-pi3-storage` runs the same script against a live Raspberry Pi 3 B
(`--target pi3 --reboot`), writing a timestamped token and 32 KiB binary blob to
`/data/smoke/`, triggering a real BCM2835 watchdog reboot + netboot redeploy,
and verifying both files survive intact.

`just smoke-pi3-wifi` runs [scripts/smoke-rust-wifi.py](../scripts/smoke-rust-wifi.py)
under `sops exec-env "$HOME/secrets/secrets.env"` against a live Raspberry Pi 3 B,
verifying CYW43438 `0xa9a6` readiness, active 2.4 GHz `escan` AP discovery,
WPA2-PSK association (`psk_keyed=true`) via `/dev/wifi` without logging
credentials, `wlan0` DHCPv4 lease acquisition, 5-packet ICMP ping, and a live
OpenSSH command executed directly over the `wlan0` Wi-Fi IPv4 address.

`just smoke-rust-video` runs [scripts/smoke-rust-video.py](../scripts/smoke-rust-video.py)
against QEMU (`--target qemu`), confirming `VCHIQ`/`MMAL` cleanly degrade on
QEMU's stub mailbox (`/proc/vchiq` `ready=false`, `/proc/video` `ready=false`,
no `/dev/video0`). `just smoke-pi3-video` runs the same script against a live
Raspberry Pi 3 B (`--target pi3`), demuxing a 1080p H.264 MP4 clip to Annex-B
H.264 + 48 kHz s16le stereo PCM, streaming both over HTTP to `hatosctl play`,
and verifying animated 1080p hardware decode + pixel-exact HDMI overlay teardown
via Flint captures (`bench.sh hdmi`), audible non-static room audio via the C920
microphone (`bench.sh audio` RMS delta and zero-crossing rate), and zero MMAL
errors in `/proc/video`.

## Before committing

```sh
git diff --check
git -C linux status --short
git status --short
```

The Linux checkout should be clean unless a kernel source change was intentional.
Keep generated artifacts out of the commit. Update relevant wiki pages and
README, then commit on `main` as described in [development workflow](development.md).

For failures, use [troubleshooting](troubleshooting.md).

## Network and SSH

`just smoke-ssh` boots an isolated VM on an ephemeral host port and uses the host
OpenSSH client against the guest Rust server. It checks pinned host identity,
authorized and rejected keys/users, remote command failure status, PTY allocation,
interactive directory state, exact exit status, quoting, redirects, pipelines
with uutils applets, FFF search and invalid-directory handling, concurrent
connections, and outbound TCP/UDP echo
round trips to controlled host fixtures. It saves `build/ssh-smoke.log` and
`build/ssh-smoke-session.txt`, then stops only its own VM. See
[networking and SSH](networking-ssh.md).

## System-manager lifecycle

`just smoke-services` boots an isolated graphical-capable guest and controls PID 1
through real SSH and the serial shell. It proves network-before-SSH readiness,
GUI restart with old-launcher cleanup, target switching, SSH continuity across GUI
changes, persistent stop and explicit start of SSH, invalid-unit rejection,
and filtered journal queries and live follow across a compositor restart.
Artifacts: `build/services-smoke.log` and `build/services-smoke-session.txt`.
Rust tests also cover graph validation, conflicts, readiness, restart policy, and
rate limits. See [services and targets](services.md).

## Forwarded service journal

Run `just journal-install` to provision the development certificates and collector,
then `just smoke-forwarding`. The smoke test uses its own collector port and
temporary SQLite database. It starts the collector after the guest's first failed
send, checks mutual TLS with an independent client, verifies boot and graceful
shutdown records with a shared boot identity, waits for QEMU to power off, and
checks SQLite FTS and gzip archive rotation. Diagnostic logs are
`build/forwarding-qemu.log` and `build/forwarding-collector.log`.

Input tests wait for the compositor to report opening the keyboard event device,
not merely the kernel USB enumeration message. This avoids injecting the first
launcher action before input discovery has completed on a busy host.
