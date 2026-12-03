# Architecture

[Wiki home](README.md) · [Development workflow](development.md)

## Scope

HATOS uses Linux as its current production kernel and builds Rust applications
and services above it. An experimental Linux-ABI AArch64 Rust kernel workspace
also lives under `kernel/` (tested through **Milestone 1**: higher-half MMU,
`TTBR0` page tables, physical frame allocator, 16 MiB kernel heap, exception
vectors, 100 Hz ARM Generic Timer IRQs, BCM2835 RNG, 4-core SMP, static ELF64
loading, `.ex_table`-protected `uaccess`, preemptive multitasking with eager
`fork()`/`execve()`/NEON save, mounted VFS with `/proc`/`/sys`/`/dev`/64 MiB
`/run` tmpfs, pipes, and `AF_UNIX` IPC—booting unmodified `/init` (`hatos-init`
PID 1) through `console.target`, `hatos-console`, interactive `hatos-shell`,
and `hatosctl status` on QEMU `raspi3b`; framebuffer/Wayland GUI, DWC2 USB,
PTYs, and TCP/IP networking remain Linux-only for now). Native libraries may be linked statically. The current target is ARM64 QEMU `raspi3b`;
physical Pi support has not been validated. It is a bootable proof of concept
with a small system service manager, not a complete distribution or desktop.

## Boot and process ownership

```mermaid
flowchart TD
    Q[QEMU raspi3b] --> K[Linux Image + device tree]
    K --> I[Embedded /init: hatos-init PID 1]
    I --> M[Mount procfs, sysfs, devtmpfs, /run tmpfs]
    M --> T[Load unit graph and select target]
    T --> N[network.service: one-shot IPv4]
    N --> D[sshd.service: SSH readiness]
    D --> X
    T --> C[compositor.service: graphical session]
    T --> S[console.service: text session]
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

[PID 1](../crates/hatos-init/src/main.rs) mounts kernel filesystems, devpts,
and a 64 MiB `/run` tmpfs, then loads declarative units from `/etc/hatos/units`.
Its manager handles targets, dependencies, readiness, service restart/stop,
process-group cleanup, and adopted-child reaping. The compositor and text console
are separate services; GUI app lifecycle remains owned by the compositor.

`hatos.target=` selects an explicit boot target. The legacy `hatos.gui=1` selects
`graphical.target`; otherwise the default is `console.target`. SSH depends on
successful one-shot network configuration. Daemons explicitly notify readiness.
Mount or configuration failure keeps PID 1 alive without partial service startup.
See [services and targets](services.md) for state transitions and limits.

There is no account database, privilege separation, cgroup containment, or graceful
system-wide shutdown yet. Applications inherit root privileges, including SSH
sessions. See [networking and SSH](networking-ssh.md).

## Crate boundaries

| Crate | Kind | Owns |
| --- | --- | --- |
| `hatos-net` | Binary | IPv4 interface/route configuration and TCP/UDP probes |
| `hatos-sshd` | Binary | Key generation, public-key SSH authentication, exec and PTY sessions |
| `hatos-init` | Binary | Core mounts, unit/target lifecycle, orphan reaping |
| `hatos-service` | Library | Unit definitions, readiness helper, local control protocol |
| `hatosctl` | Binary | Administration client for PID 1 |
| `hatos-console` | Binary | VT text/keyboard setup, then exec diagnostic shell |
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
| `/etc/hatos/units` | Unit definitions embedded from `config/units/` |
| `/run/hatos-init` | System-manager control and readiness sockets, mode 0700 |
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
