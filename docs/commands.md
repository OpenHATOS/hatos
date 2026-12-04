# Command reference

[Wiki home](README.md) · [User guide](user-guide.md)

## Host recipes

Run these from the repository root. The [justfile](../justfile) is authoritative;
`just --list` lists the recipes available in your checkout.

| Command | Builds first? | Result |
| --- | --- | --- |
| `just build` | Yes | Builds default Rust kernel (`HATOS_KERNEL=rust`), musl apps, initramfs, and DTB (set `HATOS_KERNEL=linux` for Linux) |
| `just gui` | Yes | Builds and replaces the graphical QEMU session for the active kernel |
| `just boot-gui` | No | Replaces the graphical QEMU session using existing artifacts for the active kernel |
| `just run` | Yes | Starts interactive headless serial shell for the active kernel |
| `just boot` | No | Starts serial shell using existing artifacts for the active kernel |
| `just check` | No guest image | Rust format, Clippy, unit tests, and rustdoc for both userspace and Rust kernel |
| `just smoke` | Yes | Boots and verifies the headless guest (`HATOS_KERNEL=rust` default, or `linux`) |
| `just smoke-gui` | Yes | Verifies graphical.target + Slint rendering (`smoke-rust-gui` default, or `smoke-wayland` on Linux) |
| `just smoke-hid` | Yes | Verifies Rust kernel DWC2 USB HID keyboard -> evdev -> compositor in QEMU |
| `just smoke-ssh` | Yes | Verifies SSH/brush/coreutils (`smoke-rust-ssh` default, or `smoke-ssh-linux` on Linux) |
| `just smoke-audio` | Yes | Verifies `/dev/audio` + `/proc/audio` in QEMU |
| `just smoke-storage` | Yes | Verifies BCM2835 SDHOST + FAT32 `/data` persistence across two QEMU boots |
| `just smoke-video` | Yes | Verifies VCHIQ/MMAL clean degradation in QEMU |
| `just build-linux` / `just gui-linux` / `just run-linux` | Yes | Explicit upstream Linux v7.3.7 fallback recipes |
| `just smoke-wayland` / `just smoke-launcher` / `just smoke-services` / `just bench-ui` | Yes (Linux) | Linux QEMU Wayland, launcher, service lifecycle, and UI benchmark suites |
| `just deploy-pi3` / `just smoke-pi3-*` / `just ssh-pi3` | Varies | Physical Raspberry Pi 3 B UART/HTTP deploy, bench smoke suites, and OpenSSH |

Set `HATOS_KERNEL=linux` to swap `build`, `run`, `boot`, `gui`, `boot-gui`,
`smoke`, `smoke-gui`, and `smoke-ssh` back to the pinned Linux submodule at any
time. For Linux fallback builds, `JOBS=8 just build-linux` limits kernel make
parallelism and `CROSS_COMPILE=aarch64-linux-gnu-` selects the kernel tool
prefix; Cargo uses the linker from [.cargo/config.toml](../.cargo/config.toml)
separately.

The GUI recipes require a graphical host session. Headless tests use QEMU's
`-display none`; they do not need a host display server. The GUI PID is written
to `build/qemu-gui.pid`. Both GUI recipes stop the QEMU process that owns this
checkout’s PID file before launching a replacement. Guest state in RAM is lost
on replacement. See [troubleshooting](troubleshooting.md).

## Fuzzy file search

Console and SSH include `fff QUERY [DIRECTORY]`, a one-shot CLI built on the
[upstream FFF search engine](https://github.com/dmtrKovalenko/fff). For example:

```sh
fff hatos /bin
cd /etc
fff resolv
```

Matches are ranked by FFF and printed as paths relative to the search
directory, up to 100 per invocation. Quote a query containing spaces. The
directory defaults to the current directory. From the initial guest prompt at
`/`, supply a narrower directory explicitly. The CLI scans on each run and
does not keep a background index or history.

The graphical [Files app](user-guide.md#files-search) uses the same FFF engine.

## Serial diagnostic commands

For the graphical Brush terminal, see the [user guide](user-guide.md). For SSH
and the bundled utilities, see [networking and SSH](networking-ssh.md).

The diagnostic interpreter implementation is [hatos-shell](../crates/hatos-shell/src/main.rs).

| Command | Behavior |
| --- | --- |
| `help` | Lists built-ins and basic limitations |
| `uname` | Prints `/proc/version`; it does not accept ordinary GNU uname flags |
| `cpuinfo` | Prints `/proc/cpuinfo` |
| `meminfo` | Prints `/proc/meminfo` |
| `pid` | Prints this shell process's PID |
| `pwd` | Prints the process's working directory |
| `cd PATH` | Changes that process's working directory; defaults to `/` |
| `ls PATH` | Lists sorted paths in one directory; defaults to `.` |
| `cat PATH` | Reads a UTF-8 text file; no multi-file or binary mode |
| `echo WORDS` | Prints whitespace-separated words joined by spaces |
| `exit` | Exits an interactive non-PID-1 shell; init then restarts it |
| `reboot`, `poweroff` | Refused unless this shell is PID 1; unavailable in normal boot |
| `/bin/PROGRAM ARGS` | Spawns and waits for an embedded executable |

These built-ins are intentionally small, not GNU coreutils replacements.
Unsupported flags are not interpreted as they would be on Fedora. Use one
command per line. There is no `sh`, Bash, BusyBox, Cargo, or compiler in the
default guest image.

## One-command mode

Run `/bin/hatos-shell --command "echo hello"` to invoke the diagnostic
interpreter for a single command. The surrounding quotes pass the command as
one process argument.

In a host terminal you can exercise the native executable with:

```sh
cargo run --locked -p hatos-shell -- --command 'echo hello'
```

This is a host process: `uname`, memory, and filesystem reads refer to the host
when run this way. It is not evidence about the VM.

One-command mode reports execution errors on stderr and returns a failure
status. The diagnostic interpreter handles `exit` only in its interactive loop.

Related: [testing](testing.md) · [crate tutorial](creating-crates.md)

## SSH commands (host)

- `just ssh-pi3`: log into the live physical Raspberry Pi 3 B (`192.168.1.91`) over OpenSSH.
- `just ssh`: log into a running Linux QEMU VM over forwarded localhost port `2222`.
- `HATOS_SSH_PORT=2223 just gui-linux`: forward an alternative localhost port on Linux QEMU.
- `HATOS_SSH_PORT=2223 just ssh`: connect to that Linux QEMU port.
- `just smoke-ssh` / `just smoke-ssh-linux` / `just smoke-pi3-ssh`: run SSH verification suites.

See [networking and SSH](networking-ssh.md) for remote command syntax.

## System administration & media playback (guest)

Use `/bin/hatosctl status [UNIT]`, `start UNIT`, `stop UNIT`, `restart UNIT`, or
`isolate TARGET`. Commands queue changes; inspect status for completion.
Use `/bin/hatosctl logs [UNIT] [--follow]` to read or follow the current boot’s
service journal. Run `/bin/hatosctl poweroff` or `/bin/hatosctl reboot` to shut
down or reboot cleanly. On a physical Pi 3 B, run `/bin/hatosctl play --video
<path-or-http-url> [--audio <path-or-http-url>] [--fps 30]` to stream Annex-B
H.264 to `/dev/video0` in sync with 48 kHz stereo PCM on `/dev/audio`.
On the host, `just journal-install` installs the systemd user collector, and
`just run-forwarding` or `just gui-forwarding` opts a Linux QEMU guest into TLS
syslog. See [services and targets](services.md) for retention, dependencies, and
shutdown effects. `just smoke-services` verifies the lifecycle in Linux QEMU.
