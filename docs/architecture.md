# Architecture

[Wiki home](README.md) · [Development workflow](development.md)

## Scope

HATOS defaults to its bare-metal AArch64 Linux-ABI Rust kernel (`kernel/`,
selected by `HATOS_KERNEL=rust`) and boots the unmodified static musl Rust
userspace starting at PID 1 on both QEMU `raspi3b` and physical Raspberry Pi 3
Model B Rev 1.2 hardware. The pinned upstream Linux v7.3.7 submodule (`linux/`)
stays clean and can be swapped back in at any time via `HATOS_KERNEL=linux` or
`just *-linux` for A/B comparison.

The Rust kernel implements higher-half `TTBR1_EL1` MMU + `TTBR0` user address
spaces, CoW `fork()`, 4-core SMP, static ELF64 loading, `.ex_table`-protected
`uaccess`, `epoll`/`eventfd2`, Unix98 PTYs, signals, VFS (`/proc`, `/sys`,
`/dev`, `/run`, persistent FAT32 `/data`), `AF_UNIX` (`SCM_RIGHTS`) + `AF_INET`
(`smoltcp` IPv4/DHCPv4), VideoCore Property Mailbox (1.2 GHz ARM boost, HDMI
`/dev/fb0`, thermal/clock queries), DWC2 USB 2.0 host + split transactions +
LAN9514 hub hotplug + SMSC9514 Ethernet + Boot Protocol HID, BCM2835 PWM+DMA
stereo audio (`/dev/audio`), BCM2835 SDHOST microSD, Arasan SDIO + CYW43438
WPA2-PSK Wi-Fi (`wlan0`), and VideoCore IV VCHIQ + MMAL 1080p H.264 hardware
video decode (`/dev/video0`). Native libraries may be linked statically. It is a
purpose-built OS and compositor, not a full desktop distribution.

## Boot and process ownership

```mermaid
flowchart TD
    Q[QEMU raspi3b / Pi 3 B] --> K[HATOS Rust Kernel Image or Linux fallback + DTB]
    K --> I[Embedded /init: hatos-init PID 1]
    I --> M[Mount procfs, sysfs, devtmpfs, /run tmpfs]
    M --> RQ{SD root requested?}
    RQ -->|No, full archive| T[Load unit graph and select target]
    RQ -->|Yes| P[Mount and validate read-only SD root]
    P -->|Success| V[Move virtual mounts and pivot root]
    V --> T
    RQ -->|No, boot archive| RC[Recovery console]
    P -->|Failure| RC
    T --> ST[storage.service: fstab and swap]
    T --> N[network.service: one-shot IPv4]
    N --> D[sshd.service: SSH readiness]
    D --> X[Brush on SSH]
    T --> C[compositor.service: graphical session]
    T --> S[console.service: text session]
    C --> L[hatos-ui: launcher role]
    C --> U[hatos-ui: independent app roles]
    U --> R[hatos-telemetry library]
    U --> B[Console: Brush on a local PTY]
    C --> F[/dev/fb0]
    C --> E[/dev/input/event*]
```

QEMU loads the kernel and DTB directly; on a physical Pi 3 B, firmware runs
`hatos-uartboot` (`kernel8.img`), which streams `Image-slim` over UART and
fetches `initramfs-pi3.cpio` over HTTP. Either kernel unpacks the initramfs and
executes `/init` (`hatos-init`, not a script).

[PID 1](../crates/hatos-init/src/main.rs) mounts kernel filesystems, devpts,
and a 64 MiB `/run` tmpfs, then loads declarative units from `/etc/hatos/units`.
On the SD root, the storage unit applies fstab before the session services
start. Its retry limit allows a session to continue after a failed mount.
The manager handles targets, dependencies, readiness, service restart/stop,
process-group cleanup, and adopted-child reaping. The compositor and text console
are separate services. The compositor owns GUI app lifecycle. PID 1 drains
service output through nonblocking sockets into a bounded in-memory journal
and serves paginated log queries over the private control socket. An optional
background worker reads the retained journal and sends syslog over TLS.
`hatos-logd` runs on the host and owns SQLite indexing and gzip archives.
The opt-in guest OTLP collector reads the journal over the control socket,
accepts app telemetry over a Unix socket, and forwards to the configured
HTTPS receiver.

`hatos.target=` selects an explicit boot target. The legacy `hatos.gui=1` selects
`graphical.target`; otherwise the default is `console.target`. SSH depends on
successful one-shot network configuration. Daemons explicitly notify readiness.
An unavailable or invalid SD root starts the recovery console. If the manager cannot start, PID 1 runs a recovery shell directly on the console.
See [services and targets](services.md) for state transitions and limits.

There is no account database, privilege separation, or cgroup containment yet. Applications inherit root privileges, including SSH
sessions. See [networking and SSH](networking-ssh.md).

## Crate boundaries

| Crate | Kind | Owns |
| --- | --- | --- |
| `hatos-net` | Binary | IPv4 interface/route configuration and TCP/UDP probes |
| `hatos-sshd` | Binary | Key generation, public-key SSH authentication, exec and PTY sessions |
| `hatos-init` | Binary | Core mounts, unit/target lifecycle, orphan reaping |
| `hatos-service` | Library | Unit definitions, readiness helper, local control protocol |
| `hatosctl` | Binary | Service control, poweroff/reboot, journal client, and `play` H.264/PCM media player |
| `hatos-syslog` | Library | TLS identity loading and octet-counted framing |
| `hatos-gap-line` | Host library | Parser for the Firefox gap-list serial line written with `hatos.syscall-log=1` |
| `hatos-logd` | Host binary | Local TLS syslog listener, SQLite FTS, and compressed retention |
| `hatos-otel-collector` | Guest binary | OTLP/HTTP input, journal export, and HTTPS forwarding |
| `hatos-console` | Binary | VT text/keyboard setup, then exec diagnostic shell |
| `hatos-compositor` | Binary | Wayland socket, app lifecycle, fullscreen focus, evdev input |
| `hatos-graphics` | Library | Clipped damage geometry and blocking descriptor waits |
| `hatos-apps` | Library | Application metadata and allowed launch IDs |
| `hatos-ui` | Binary | Iced views, software rendering loop, PTY terminal, telemetry sampling |
| `hatos-shell` | Binary | Built-in commands and external command execution |
| `hatos-telemetry` | Library | Reading and interpreting guest kernel measurements |
| `hatos-fsprobe` | Library | Dependency-free ext4/FAT32/swap superblock probes (labels, geometry, feature masks, checksums) for the host builder and the guest mounter |
| `hatos-mount` | Binary + library | Label-aware fstab mounter (`LABEL=` through `hatos-fsprobe`, ext4 superblock checks before mount, bind/tmpfs/swap matching, dependent-entry skipping, `/data` layout upkeep); C-free, exercised by the Linux SD smoke from the full initramfs |
| `hatos-image` | Host binary | SD image layout, `mke2fs`-built partitions, locked data-preserving updates, staged `fsck` with atomic publish; excluded from guest builds |
| `hatos-boot` | Kernel workspace binary + library | Pure-Rust AArch64 second-stage bootloader (`kernel/crates/hatos-boot`): EL1 + identity MMU/caches, BCM2835 SDHOST, MBR/ext4/FAT32 loaders, redundant CRC32 MMC `saveenv`, `FDT_NOP`-safe FDT editor, `booti`/`go`, autoboot A/B slot selector with BCM2837 watchdog rollback, FIT SHA-256 `bootm`, and `HBT1` UART `loadhbt` |
| `hatos-imager-core` | Host library | Shared multi-target media creation engine (`rpi3b-sd` first, TOML/JSON catalogs, HTTPS SHA-256 cache, gzip streaming writer, NDJSON helper protocol); excluded from guest builds |
| `hatos-imager-cli` | Host binary (`hatos-imager`) | `clap` CLI frontend and `internal-write-helper` over `hatos-imager-core`; excluded from guest builds |
| `hatos-imager-gui` | Host library + binary | Iced 0.14 Elm-architecture desktop wizard (`state`, `view`, `elevation`, `worker`) over `hatos-imager-core`; excluded from guest builds |

The SSH server starts `/bin/brush` for interactive and remote commands.
The guest image packages Brush and the uutils multicall binary alongside the
workspace binaries. See [networking and SSH](networking-ssh.md) for their versions
and behavior.

Build scripts, kernel configuration, and launch recipes remain outside Cargo.
The [crate tutorial](creating-crates.md) explains when to add a library, binary,
or startup integration.

## Graphics and IPC

The compositor creates `wayland-0` inside `XDG_RUNTIME_DIR` (`/run/user/0/wayland-0`, mode `0700`), starts the launcher role of
`hatos-ui`, and accepts connections from the processes it launches. Each app
gets independent protocol state and a cached fullscreen frame. Only the active
surface is displayed, and only its client receives normal input. Super is a
global compositor action that focuses the launcher.

The launcher requests allowed app IDs through `$XDG_RUNTIME_DIR/launch` (`/run/user/0/launch`), a private
Unix datagram endpoint. Existing processes resume; missing ones are spawned.
`$XDG_RUNTIME_DIR/running` reports process IDs for launcher badges. Six built-in roles
share one Iced binary but run as separate processes. They are not separate
windows simulated within a single launcher process.

Iced renders into client-owned memory and passes a file descriptor through
`wl_shm`. Native clients supply RGB565, so the server updates its cache without color
conversion. It presents only damaged regions of the active cache through a
mapped framebuffer. XRGB/ARGB clients retain a compatibility conversion path.
Input flows from USB keyboard/tablet → evdev → compositor → Wayland → active
Iced client. See [launcher lifecycle](launcher.md) and [GUI and Wayland](gui-wayland.md).

The Console role starts one Brush process on a controlling Linux PTY.
Wayland keyboard events become terminal input. The Console polls the PTY
alongside its Wayland socket and uses the `vt100` parser to turn output into
screen rows and a cursor for Iced. Output is drained while the app is hidden,
so foreground jobs can keep running without blocking the GUI.

Files runs each fuzzy query on a worker thread through the search library
shared with the `fff` CLI. The UI shell polls for results while the
app is active.

## Filesystem ownership

| Path | Source and lifetime |
| --- | --- |
| `/init`, `/bin/*` | Files embedded in the kernel initramfs; rebuilt on the host |
| `/proc` | Live kernel/process information |
| `/sys` | Kernel device and subsystem interfaces |
| `/dev` | devtmpfs device nodes created by Linux |
| `/run` | 64 MiB tmpfs mounted by PID 1; recreated each boot |
| `/etc/hatos/units` | Unit definitions embedded from `config/units/` |
| `/etc/xdg` | System-wide XDG configuration directory (`XDG_CONFIG_DIRS=/etc/xdg`) on the read-only rootfs |
| `/run/hatos-init` | System-manager control and readiness sockets, mode 0700 |
| `/run/hatos` | System-level runtime markers (`degraded`, `stage1.log`, `resolv.conf`) |
| `/run/user/0` | Per-user `XDG_RUNTIME_DIR` (mode 0700) for Wayland and session IPC (`wayland-0`, `launch`, `running`, `rejected`) |

There is no persistent guest disk or host-directory mount. The [filesystem gauge](telemetry.md)
measures `/run`, not the host checkout or a virtual SD card.

## Change boundaries

Keep reusable parsing and policy code in libraries. Keep Linux device access in
platform modules. Keep UI declarations separate from process launch and protocol
handling. Extend the registered multi-app proof of concept deliberately before
adding multiple surfaces per app, general session services, or XKB.

Related: [kernel build](kernel-build.md) · [creating crates](creating-crates.md) ·
[testing](testing.md)
