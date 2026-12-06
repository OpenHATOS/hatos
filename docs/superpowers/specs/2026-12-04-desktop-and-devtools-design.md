# Desktop compatibility, SD-card root, and on-device Rust development — design

Status: draft for approval · 2026-12-04

## Intent

HATOS should become a place where you can write Rust apps **on the Raspberry Pi
itself** and run them there. Two kinds of developers must be served:

- a **GUI developer**, who works in the launcher with a graphical editor,
  terminal, and file browser;
- a **CLI/TUI developer**, who works in the Console app or over SSH with
  terminal tools.

Both must be able to write, edit, build, test, benchmark, profile, and run Rust
apps. Apps they build with ordinary, off-the-shelf Rust GUI toolkits must open
on the HATOS desktop. The launcher keeps its current look and behavior.

Source list to start from: <https://github.com/kerryhatcher/rusty-dev/blob/main/tools.md>,
extended with other crates that serve the intent.

## Decisions made with the owner

1. **Build on the Pi.** The compiler runs on HATOS. It is not cross-compile-only.
2. **C/C++ is allowed only when no Rust option exists.** Each use is added
   carefully and recorded in a log, so it can be replaced later.
3. **Approach A: boot from the SD card.** The card has real partitions and a
   standard Linux-like filesystem with persistent storage. A small initramfs
   mounts it and switches root.
4. **GUI editor.** First evaluate existing Rust GUI editors. Build a basic MVP
   text editor crate only if none works. It must stay a plain editor, without
   IDE features.
5. **GUI apps started over SSH appear on screen.** SSH sessions get
   `XDG_RUNTIME_DIR`/`WAYLAND_DISPLAY`, and the compositor admits any client on
   its private socket (mode 0700, root only). This matches the trusted-guest,
   everything-runs-as-root model.
6. **Slow QEMU checks run locally, not in PR CI.** PR CI keeps `just check`
   plus the no-C/ledger check. The new smokes are run locally before merge,
   and the PR notes their results.
7. **Card size: 32 GiB.** The owner has 32 GiB and 64 GiB cards. The 32 GiB
   size gives an 8 GiB system partition with no tight per-tool size limit.

## Goals

- Persistent SD-card root and data storage under QEMU `raspi3b`, with the same
  layout as a physical Pi.
- A Rust toolchain on the device: `cargo`, `rustc`, the musl std, `rustfmt`,
  `clippy`, `rust-analyzer`, and `rust-src`. It builds and runs a hello-world
  CLI crate, a crate with a proc-macro dependency, and a GUI app.
- An MVP desktop protocol layer. Unmodified winit-based apps that draw in
  software (Slint winit+software, iced with tiny-skia, and egui through a
  softbuffer path if one exists) open fullscreen, take keyboard and pointer
  input, and return to the launcher with Super.
- GUI apps launched from a terminal (`cargo run`) appear on the desktop.
- The launcher also lists installed apps from desktop entry files.
- A curated CLI/TUI tool suite covering each development stage (see Tool
  suite).
- A GUI text editor in the launcher.
- A C/C++ ledger, with an automated check that fails on any C/C++ use not in
  the ledger.

## Non-goals

- GPU acceleration, OpenGL, or Vulkan. QEMU `raspi3b` has no GPU, so Zed,
  Lapce, Alacritty, WezTerm, Rio, and wgpu/glow-only apps are out of scope.
- A full desktop environment: no overlapping windows, window decorations,
  panels, multi-monitor setup, or clipboard sharing beyond what the apps strictly
  need.
- IDE features in the GUI editor: LSP, completion, debugging, and project
  build panes.
- Multi-user accounts and privilege separation. Everything stays root, as it is
  today.
- Full physical Pi validation. *Revised (2026-12-04, owner decision D6 in
  plan 1 rev 4):* plan 1 adds a guarded `just sd-flash` that writes the image to
  a physical card, host verification of that card, and an owner-gated boot on
  the Pi 3 B bench. Everything beyond that check (the desktop and toolchain on
  hardware) still comes later.

## Anti-goals (failure even if it "works")

- C/C++ that enters the guest without a ledger entry.
- A changed launcher look, or a launcher that breaks the existing
  `smoke-launcher` behavior.
- Modified upstream code shipped under its upstream name. Follow the AGENTS.md
  vendoring rules.
- A build that wipes the user's `/home` data on every `just build`.
- A Linux submodule changed instead of using config fragments.

## Constraints

- QEMU `raspi3b`: 1 GiB RAM, 4× Cortex-A53, emulated with TCG, so it is slow.
  On-device compiles of small crates take minutes, so tests must use small
  fixtures and generous timeouts.
- No GPU. Rendering is software only, through `wl_shm`, at 1024×768. The
  compositor's native format is RGB565, and XRGB/ARGB8888 is converted.
- HATOS system binaries stay static musl and C-free. Only additions in the
  ledger may break this.
- The QEMU SD image size must be a power of two.

## Approaches considered

| | A. Boot from SD (chosen) | B. RAM system + SD for storage only | C. Pure-Rust-only compatibility |
| --- | --- | --- | --- |
| Root | ext4 on SD via `switch_root` | initramfs; SD at /home, /var, /opt | either |
| Standard layout | Yes | Partial | — |
| System updates | Rewrite root partition | Rebuild kernel/initramfs | — |
| Cost | New boot stage, image builder, test migration | Smaller change, bigger initramfs | Vendor-patch winit/sctk/xkbcommon-dl, so not "off the shelf" |

A was chosen because the owner wants a standard Linux-like filesystem.
C was rejected: real off-the-shelf winit apps load `libwayland-client` and
`libxkbcommon` at runtime, so those libraries ship as ledger entries instead.

## Design

### 1. SD card and boot

**Image** `build/hatos-sd.img`, raw, 32 GiB (QEMU needs a power of two; a sparse file on the host), MBR. The partitions end by 29 GiB, so the same table also fits a retail 32 GB card:

| # | Type | Size | Mount | Contents |
| --- | --- | --- | --- | --- |
| 1 | FAT32 (`HATOS-BOOT`) | 256 MiB | `/boot` | kernel `Image`, DTBs, cmdline (Pi firmware later) |
| 2 | ext4 (`hatos-root`) | 8 GiB | `/` | system: `/usr`, `/etc`, `/opt/rust`, `/lib` |
| 3 | swap (`hatos-swap`) | 1 GiB | — | swap |
| 4 | ext4 (`hatos-data`) | to 29 GiB | `/data` → binds `/home`, `/var`, `/usr/local`, `/etc/local` | user data, cargo home |

*Revised after plan review (2026-12-04):* a swap partition replaces the swap file. A file would need full allocation inside the data filesystem; a partition keeps the host image sparse and needs no first-boot setup. PID 1 and fstab find partitions by **label** (`hatos.root=LABEL=hatos-root`), because Linux's `mmcblkN` numbering depends on which controller probes first.

*Revised for the Rust-kernel default (2026-12-04, plan 1 rev 3):* PR #16 made the bare-metal Rust kernel the default and Linux a fallback. The SD root must work on both. The Rust kernel had only SDHOST, an MBR parser and a FAT32 `/data`, so a prerequisite plan (`plans/2026-12-04-rust-kernel-storage.md`, plan 1a) adds block devices, ext4, a mount table with bind/move/`pivot_root`, `/proc/self/mountinfo`, and a poweroff that ends QEMU. *Revised again (2026-12-04, plan 1 rev 4, owner decisions D1–D6):* plan 1a is now five sub-plans (index `plans/2026-12-04-rust-kernel-storage.md`), each with its own PR and QEMU gate.

- ext4 on p2 and p4 is **journaled, with `metadata_csum`**, on both kernels (D1), from one pinned `mke2fs` profile and positive feature list with exact feature masks. The Rust kernel replays and writes the jbd2 journal; an unclean shutdown is recovered by journal replay at the next mount on either kernel. A volume with recorded errors is repaired on the host with `just sd-fsck`.
- The root (p2) is mounted **read-only** on both kernels (D2).
- **Swap works on both kernels** (D3): the Rust kernel gains swap on p3 with page reclaim and a minimal OOM killer (plan 1a.5). `/boot` (vfat) is mounted on Linux only.
- The embedded initramfs is **minimal** again (D5): PID 1, the recovery console set and `hatos-mount`. A missing or failed `hatos.root=` starts recovery `console.target`. Initramfs-only workflows (QEMU smokes, the physical Pi bench over UART/netboot) boot a separate full **test initramfs** as an external initrd.
- A physical card can be written with the guarded `just sd-flash` and checked with `just sd-verify` (D6).

*Revised (2026-12-04, plan 1 rev 5, owner decision D7 and the second Sol review):* the physical card self-boots the HATOS kernel as `kernel8.img` (D7). `just sd-fsck` repairs a staged clone of the image and publishes it atomically; `sd-flash` checks and writes through the opened device fd against an identity token the owner approved. A storage failure after the switch keeps the requested session running without persistent storage, with a launcher banner, instead of isolating a text console; the initramfs recovery console is on `tty1` on Linux and on the serial console on the Rust kernel. `hatos-mount` refuses read/write mounts of volumes with recorded errors or bad superblock checksums on both kernels.

- The host builds the image with a Rust host tool (MBR, FAT32, swap header) plus
  host `mke2fs -d` and `debugfs` for ext4. Host-side C tools are fine; the
  ledger covers only C/C++ that enters the guest.
- **Data survives rebuilds.** `just build` recreates partitions 1–3 inside
  the existing image. It creates partition 4 only when the image is new or
  `just sd-reset` is run.
- Kernel: on the Rust kernel (default), plan 1a adds the block, ext4 and mount
  support. On the Linux fallback, a config fragment enables bcm2835 SD host/MMC,
  ext4, vfat, and swap, and the Linux checkout stays clean.
- QEMU gets `-drive if=sd,format=raw,file=build/hatos-sd.img`. The kernel still
  comes from `-kernel` under QEMU, but the same `Image` is also copied to the
  boot partition.
- **Early boot:** the embedded initramfs keeps `hatos-init`. When the command
  line has `hatos.root=LABEL=hatos-root` (or a device path), PID 1 waits for the
  device, mounts it, moves `/dev`, `/proc`, `/sys`, and `/run` onto it, and calls
  `switch_root` in Rust. It then reloads units from the new root's
  `/etc/hatos/units` and continues as PID 1. If `hatos.root=` is missing or the root is unavailable, it boots the recovery console (`console.target`) from the initramfs, regardless of `hatos.target=`. *Revised (rev 4):* the switch commits at a successful `pivot_root`; a boot-critical manifest (init, units, console binaries, fstab) is validated before it, so every earlier failure returns to the initramfs console. The full test initramfs carries a `full-system` marker and keeps today's behavior without `hatos.root=`, so tests and the Pi bench keep working (rev 3's full boot initramfs is withdrawn).
  Mounting the root is a core mount, so it fits AGENTS.md's PID 1 scope.
- `/etc/fstab` mounts for `/data`, its binds, `/tmp`, swap and `/boot` come
  from `storage.service`, a oneshot running `hatos-mount`. If it fails for good,
  the session keeps running degraded (sessions only order after it) and the
  launcher shows a banner, so a GUI boot never ends at a dead screen (rev 5).
  Core mounts stay inside PID 1.
- **Swap:** the 1 GiB swap partition (p3), enabled by `storage.service` on
  both kernels. Linking rustc output on 1 GiB RAM needs it.
- Filesystem layout on root: `/bin` → `/usr/bin`, `/lib` (musl loader and
  ledger `.so` files), `/usr/share/hatos/apps`, `/usr/share/applications`,
  `/opt/rust`, `/etc/hatos`, `/tmp` (tmpfs), and `/root` → `/home/root`.

### 2. On-device Rust toolchain

- Official `rust-lang` prebuilt **aarch64-unknown-linux-musl host** toolchain,
  pinned to the repo's Rust version. It is installed to `/opt/rust` with the
  components rustc, cargo, rust-std (musl), rust-src, rustfmt, clippy, and
  rust-analyzer. The builder verifies whether these binaries are dynamically
  linked to musl. Proc-macros need dynamic loading, so the musl dynamic loader
  `/lib/ld-musl-aarch64.so.1` ships as a ledger entry.
- **Linker:** `rust-lld`, with self-contained musl crt objects, configured in
  the system-wide `/etc/cargo/config.toml` (`CARGO_HOME` default config). No
  gcc goes in the guest.
- `CARGO_HOME=/home/root/.cargo`, `RUSTUP` not used. The `PATH` includes
  `/opt/rust/bin` and `~/.cargo/bin`.
- Default linking stays static musl. GUI apps that load Wayland libraries must
  be dynamic. The global cargo config sets `-C target-feature=-crt-static` for
  the native target, so on-device builds link dynamically against
  `/lib/ld-musl`. This is the builder's call to confirm. The alternative is a
  documented `cargo hatos-gui` alias.
- Network: cargo reaches crates.io through QEMU user networking, using the
  existing DNS config. An offline fallback is documented: `cargo vendor` on the
  host, then copy the result to `/home`.
- Ledger entries this adds: the LLVM inside rustc, rust-lld (LLVM), cargo's
  bundled C (curl/OpenSSL/libgit2/zlib, as present in the official build), and
  the musl dynamic loader/libc.so.

### 3. Desktop compatibility (compositor + launcher)

The compositor's limited protocol surface grows into an MVP that stock
winit/smithay-client-toolkit clients accept. Every toplevel stays fullscreen.

- `wl_seat` keyboard sends a real **xkb_v1 keymap** fd: a static US keymap text
  file in `/usr/share/hatos/keymap.xkb`, generated at build time. Add
  modifiers, repeat info, and enter/leave with pressed keys.
- `xdg_wm_base` v2+: `xdg_toplevel` configure with the fullscreen size and
  states (fullscreen/activated), `set_title`, `set_app_id`, min/max size,
  `set_window_geometry`, `close` on exit requests, and ping/pong.
- `wl_output` global: a 1024×768 mode, scale 1, and `done`.
- `wl_shm`: any buffer size up to the screen, drawn at the top-left of a
  cleared background. Pool resize is supported. ARGB is blended over black.
- Frame callbacks fire after presentation.
- Pointer: `set_cursor` is accepted and ignored. The compositor keeps its own
  cursor.
- `wl_subcompositor`, `wl_data_device_manager`, and `xdg_popup` are supported to
  the degree the target apps need. Popups are composited over their parent. The
  builder decides how far to go, driven by what the acceptance apps request.
  Each global must have tests.
- **Client admission:** today only PIDs the compositor spawned may connect.
  This changes to **any client on the private socket** (decision 5), so it
  includes `cargo run` from Console and from SSH. `hatos-sshd` and Console
  export `XDG_RUNTIME_DIR=/run/hatos` and `WAYLAND_DISPLAY=wayland-0`. An
  unlaunched client becomes a running "ad-hoc" app, takes
  focus when its first frame is ready, appears as a running tile, and Super
  still returns to the launcher.
- **Launcher catalog:** the built-in roles stay first and unchanged. Installed
  apps come from freedesktop `.desktop` files in `/usr/share/applications` and
  `~/.local/share/applications` (Name, Exec, Icon as SVG/PNG, with a fallback
  icon). The compositor launches only `Exec` values read from those files, not
  arbitrary strings sent through the socket. The launch request names a desktop
  entry ID. The grid grows past six apps with the same two-column tile look and
  scrolling. This removes today's fixed six-app layout assumption, and the
  visible design stays the same.
- **Wayland client libraries in the guest (ledger):** `libwayland-client.so`
  and `libxkbcommon.so` (with the minimal xkb data needed for the US keymap),
  built for aarch64 musl. The source is either Alpine aarch64 packages
  (pinned version and checksum) or a host cross-build, at the builder's choice.
  The choice is recorded in the ledger.

**Acceptance apps** are built on the device and launched both from the
launcher (`.desktop`) and from Console:
1. A Slint app using `backend-winit` with the software renderer.
2. An iced app using the tiny-skia renderer.
3. If one exists, an egui app using a software/softbuffer integration. If none
   is viable, the docs record that egui needs GL.

### 4. GUI text editor

1. Evaluate in this order: **cosmic-edit** (pop-os), **Pinel** (iced), and
   **Rode** (egui). An editor passes if it builds for the guest with no C beyond
   ledger entries, starts and renders in software at 1024×768 within the 1 GiB
   RAM budget, and can open, edit, and save a `.rs` file using the keyboard.
2. If one passes, ship it unmodified under its upstream name with a `.desktop`
   entry and a license file. If it needs patches, vendor it under a HATOS name
   following AGENTS.md.
3. If none passes, create **`hatos-edit`**, a new Slint crate (built in, so it
   stays C-free and static). MVP scope: open a file (path field plus an FFF
   picker from the existing library), edit multiline text, save and save-as,
   undo/redo, line numbers, a dirty marker, find, and a monospace font. No
   syntax highlighting, LSP, or project features. It becomes a launcher role or
   a separate binary with a desktop entry, at the builder's choice; a separate
   binary is preferred.
4. Record the evaluation results (pass/fail and why) in `docs/`.

### 5. CLI/TUI and dev tool suite

Install each tool from crates.io with `--locked` at a pinned version, built with
the existing `guest-tools.sh` pattern for static musl. Each tool goes through
`check-no-c`. A tool that compiles C is either built with a pure-Rust feature
set, added to the ledger with a reason, or dropped. Starting candidates follow;
the builder adds and drops tools based on what builds and on value per MB:

| Stage | Tools |
| --- | --- |
| Edit (TUI) | helix (grammars are C: prebuild a small set (rust, toml, markdown, json) as ledger `.so` files, or ship without grammars), kibi (pure, fallback) |
| Terminal workspace | zellij (if pure), Console app upgrades to host full-screen TUIs: 256/truecolor, alternate screen, mouse, resize |
| Build / iterate | cargo, bacon, cargo-watch, cargo-edit features built into cargo, sccache (optional) |
| Test | cargo-nextest, cargo-insta, cargo-llvm-cov (needs llvm-tools: ledger) |
| Bench | criterion/divan (crates used by projects: docs + template), hyperfine, cargo-criterion |
| Profile / perf | samply (perf_event, pure Rust if it builds), inferno (flamegraphs), dhat (heap), bytehound if feasible, tokio-console, cargo-bloat, cargo-llvm-lines, cargo-show-asm, lurk (Rust strace) |
| Debug | gdb or lldb is C/C++ with no Rust replacement. Decision: ship **gdb** (Alpine aarch64 musl) as a ledger entry with `rust-gdb`; the builder may defer if it cannot fit |
| Quality / deps | clippy, rustfmt, cargo-deny, cargo-audit, cargo-outdated, cargo-machete, cargo-expand (needs nightly; drop if unusable) |
| VCS | hgit (existing), gitoxide `gix`/`ein`, jj, delta, gitui (only if a gix backend builds without libgit2) |
| Files / text | fd, eza, bat, dust, dua, tokei, sd, xh, procs, bottom, zoxide, ouch, kondo |
| Docs | `cargo doc` and a static file server for local viewing (miniserve) |

A `just devtools` recipe and a `scripts/dev-tools.sh` list hold the pinned
versions. Tools install to `/usr/bin` on the root partition, not the
initramfs.

### 6. C/C++ ledger

- `docs/c-dependencies.md` is human-readable. Each entry gives: the item,
  version/source, the C/C++ code it carries, where it is installed, why no Rust
  option exists today, the replacement candidate(s), and the date added.
- `config/c-allowlist.toml` is machine-readable, with one entry per package or
  file. `check-no-c.py` grows a mode that checks the SD root contents and fails
  on any guest binary or `.so` that is not built by the C-free path and not in
  the allowlist.
- AGENTS.md and README get a short rule: new C/C++ needs a ledger entry in the
  same commit.

### 7. Documentation and tests

- New docs: `docs/storage.md` (partitions, boot, reset), `docs/rust-on-hatos.md`
  (both developer workflows, from end to end), `docs/desktop-apps.md` (making an
  app appear in the launcher, toolkit support matrix), and `docs/c-dependencies.md`.
  Update README, architecture, launcher, gui-wayland, testing, commands, and
  troubleshooting.
- New checks: `just smoke-sdroot` with `-rust` and `-linux` variants (data persists across rebuilds, reboots and hard stops through journal replay, swap on both kernels, recovery and the console after a storage failure; `just smoke-storage` already names the Rust FAT32 `/data` smoke), `just smoke-sdroot-interchange` (each kernel replays the other's journal), `just smoke-image-lock`, `just smoke-forwarding-sdroot`, the five plan 1a kernel gates,
  `just smoke-toolchain` (on-device `cargo new && cargo run`, plus a proc-macro
  crate), `just smoke-desktop` (a prebuilt winit acceptance app shows through
  `.desktop` and through Console, and Super returns), `just smoke-editor`
  (open/edit/save). *Revised (plan 1 rev 4):* no existing smoke moves to SD
  boot in plan 1. They all boot the full test initramfs as an external initrd
  and never touch the SD image; the SD root is covered by the new smokes above.
- Prebuilt acceptance artifacts may be cross-built on the host to keep CI time
  sane. One smoke test still proves the on-device build.

### 8. Builder's calls (made while writing the design; the owner can override)

- **Initramfs becomes a minimal boot stage** (confirmed by the owner as D5,
  after rev 3 had briefly withdrawn it): PID 1, the recovery console and shell,
  coreutils applets and `hatos-mount`. The full system lives only on the SD
  root. `just run` and `just gui` boot from the SD image; QEMU smokes and the
  physical Pi bench boot a separate full test initramfs as an external initrd.
  If `hatos.root=` is missing or cannot be mounted, PID 1 starts a recovery
  shell on the console instead of the GUI. After the root switch the unpacked
  initramfs files (its RAM-filesystem allocations) are freed; on the Rust kernel
  the compressed archive linked into the kernel image stays in memory, which is
  why the boot archive is kept small (plan 1 records both sizes).
- **Rebuilds and on-device changes:** `just build` rewrites the boot and root
  partitions, and the root is mounted read-only (D2), so `/etc` and `/usr` cannot
  be edited on the device at all, like an immutable system image. Persistent local state goes to the data partition:
  `/usr/local` and `/etc/local` (bind-mounted from `/var/lib/hatos`), `~/.cargo`,
  and `/home`. Cargo config overrides in `/etc/local` belong to the toolchain plan. *Unit*
  overrides from `/etc/local` are deferred: PID 1 loads units before the data
  partition is mounted, so this needs a separate design. A future
  partition layout change must keep partition 4 (data) or migrate it; `docs/storage.md`
  says this.
- **Licensing:** HATOS is GPL-3.0, so GPLv3 gdb is compatible. Each ledger item
  ships its license in `config/licenses/` and `/usr/share/licenses`. SD images
  are not published as release artifacts yet. Before they are, a source-offer
  process for the GPL and LGPL items must be added. The ledger flags which
  items carry that obligation.
- **Home and user:** `HOME=/root` (→ `/home/root`) for both Console and SSH
  (SSH currently sets `HOME=/`). The `USER=hatos` name is kept.

## Order of work

1. SD image + switch_root + mounts + swap (everything else depends on it).
   Revised for the Rust-kernel default: 1a. host image builder and fstab mounter
   (plan 1 Tasks 1–2) · 1b. Rust kernel block devices, ext4 and mount table
   (plan 1a) · 1c. SD-root boot on both kernels (plan 1 Tasks 3–7).
   *Revised (plan 1 rev 4):* 1a. host image builder and fstab mounter (plan 1
   Tasks 1–2, PR A) · 1b. Rust kernel storage in five PRs: 1a.1 poweroff, block
   devices and mount table · 1a.2 read-only ext4 · 1a.3 jbd2 journal and writable
   ext4 · 1a.4 storage teardown · 1a.5 swap, reclaim and OOM · 1c. SD-root boot on
   both kernels, physical card flashing (plan 1 Tasks 3–9, PR C).
   *Revised (plan 1 rev 5):* PR C is split: C1 (plan 1 Tasks 3–5: Linux SD
   support, switch root with recovery, degraded sessions), C2 (Tasks 6–8: SD-root
   boot, smokes, documentation audit), D (Task 9: physical card flashing).
   **1d. Rust-kernel userland compatibility (prerequisite of step 3, D4):**
   dynamic loading (`PT_INTERP`, `/lib/ld-musl-aarch64.so.1`) and file-backed
   `mmap`. Planned in [2026-12-06-rust-kernel-dynamic-userspace.md](../plans/2026-12-06-rust-kernel-dynamic-userspace.md) ([#72](https://github.com/kerryhatcher/hatos/issues/72), building on [#47](https://github.com/kerryhatcher/hatos/issues/47) and [#50](https://github.com/kerryhatcher/hatos/issues/50), unblocking [#95](https://github.com/kerryhatcher/hatos/issues/95)).
2. C ledger + allowlist check (before any C enters)
3. On-device toolchain
4. CLI/TUI tool suite + Console terminal upgrades
5. Compositor protocol MVP + descendant admission + `.desktop` catalog
6. GUI editor evaluation → ship or build `hatos-edit`

Each step lands as its own PR with docs and passing checks.

## Left to the builder

- ~~Exact mount mechanism after `switch_root`~~ decided in plan 1: `storage.service` running `hatos-mount`
- Source of guest C libraries (Alpine packages vs cross-build), recorded in the ledger
- Which Wayland globals beyond the listed core are needed, driven by the acceptance apps
- Final tool list after no-C and size probing
- Whether `hatos-edit` (if needed) is a separate binary (preferred) or a hatos-ui role
