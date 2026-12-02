# Architecture

[Wiki home](README.md) · [Development workflow](development.md)

## Scope

HATOS keeps Linux as the kernel and builds Rust applications and services above
it. Native libraries may be linked statically. The current target is ARM64
QEMU `raspi3b`; physical Pi support has not been validated. It is a bootable
proof of concept, not a complete distribution, desktop, or service manager.

## Boot and process ownership

```mermaid
flowchart TD
    Q[QEMU raspi3b] --> K[Linux Image + device tree]
    K --> I[Embedded /init: hatos-init PID 1]
    I --> M[Mount procfs, sysfs, devtmpfs, /run tmpfs]
    M --> G{hatos.gui=1?}
    G -->|yes| C[hatos-compositor]
    G -->|no| S[hatos-shell interactive]
    C --> L[hatos-ui: launcher role]
    C --> U[hatos-ui: independent app roles]
    U --> R[hatos-telemetry library]
    U --> X[hatos-shell --command]
    C --> F[/dev/fb0]
    C --> E[/dev/input/event*]
```

QEMU loads the kernel and DTB directly. This bypasses the physical Pi firmware
boot sequence. Linux unpacks the built-in initramfs and executes `/init` using
`rdinit=/init`. The executable is a copy of `hatos-init`, not a script.

[PID 1](../crates/hatos-init/src/main.rs) mounts kernel filesystems and a 64 MiB
`/run` tmpfs. It checks `/proc/cmdline` for the exact token `hatos.gui=1`, starts
one initial child, waits for it, and starts it again after a one-second delay
if it exits. Mount failures are reported; init currently continues to its
application loop rather than entering a dedicated recovery mode.

This supervisor does not yet implement a service graph, readiness protocol,
general adopted-child reaping, user accounts, or graceful system-wide shutdown.
Applications inherit the guest's initial privileges. Separate processes do not
yet imply privilege isolation.

## Crate boundaries

| Crate | Kind | Owns |
| --- | --- | --- |
| `hatos-init` | Binary | Mounts and initial application supervision |
| `hatos-compositor` | Binary | Wayland socket, app lifecycle, fullscreen focus, evdev input |
| `hatos-graphics` | Library | Clipped damage geometry and blocking descriptor waits |
| `hatos-apps` | Library | Application metadata and allowed launch IDs |
| `hatos-ui` | Binary + build script | Slint view, client rendering loop, command submission, sampling timer |
| `hatos-shell` | Binary | Built-in commands and external command execution |
| `hatos-telemetry` | Library | Reading and interpreting guest kernel measurements |

Build scripts, kernel configuration, and launch recipes remain outside Cargo.
The [crate tutorial](creating-crates.md) explains when to add a library, binary,
or startup integration.

## Graphics and IPC

The compositor creates `/run/hatos/wayland-0`, starts the launcher role of
`hatos-ui`, and accepts connections from the processes it launches. Each app
gets independent protocol state and a cached fullscreen frame. Only the active
surface is displayed, and only its client receives normal input. Super is a
global compositor action that focuses the launcher.

The launcher requests allowed app IDs through `/run/hatos/launch`, a private
Unix datagram endpoint. Existing processes resume; missing ones are spawned.
`/run/hatos/running` reports process IDs for launcher badges. Six built-in roles
share one Slint binary but run as separate processes. They are not separate
windows simulated within a single launcher process.

Slint renders into client-owned memory and passes a file descriptor through
`wl_shm`. Native clients supply RGB565, so the server updates its cache without color
conversion. It presents only damaged regions of the active cache through a
mapped framebuffer. XRGB/ARGB clients retain a compatibility conversion path.
Input flows from USB keyboard/tablet → evdev → compositor → Wayland → active
Slint client. See [launcher lifecycle](launcher.md) and [GUI and Wayland](gui-wayland.md).

The UI starts `/bin/hatos-shell --command` for each command and captures stdout
and stderr. This is not a PTY connection. The shell's working directory and
other state disappear when that command process exits.

## Filesystem ownership

| Path | Source and lifetime |
| --- | --- |
| `/init`, `/bin/*` | Files embedded in the kernel initramfs; rebuilt on the host |
| `/proc` | Live kernel/process information |
| `/sys` | Kernel device and subsystem interfaces |
| `/dev` | devtmpfs device nodes created by Linux |
| `/run` | 64 MiB tmpfs mounted by PID 1; recreated each boot |
| `/run/hatos` | Compositor's private runtime directory, mode 0700 |

There is no persistent guest disk or host-directory mount. The [filesystem gauge](telemetry.md)
measures `/run`, not the host checkout or a virtual SD card.

## Change boundaries

Keep reusable parsing and policy code in libraries. Keep Linux device access in
platform modules. Keep UI declarations separate from process launch and protocol
handling. Extend the registered multi-app proof of concept deliberately before
adding multiple surfaces per app, general session services, or XKB.

Related: [kernel build](kernel-build.md) · [creating crates](creating-crates.md) ·
[testing](testing.md)
