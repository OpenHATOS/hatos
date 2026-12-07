# HATOS Imager: Research & Architecture Design

[Wiki home](README.md) · Related: [SD storage](storage.md), [architecture](architecture.md), [creating crates](creating-crates.md)

`hatos-imager` is a host-side Rust media creation tool (CLI and planned desktop GUI) inspired by [Raspberry Pi Imager](https://github.com/raspberrypi/rpi-imager) and [BeagleBoard `bb-imager-rs`](https://github.com/beagleboard/bb-imager-rs). Its goal is to make creating bootable HATOS media safe and straightforward, starting with Raspberry Pi 3 B SD cards while keeping the architecture extensible to additional boards and media targets.

## 1. Prior Art & Design Lessons

### Raspberry Pi Imager (`raspberrypi/rpi-imager`)

Raspberry Pi Imager defines the UX standard for board media creation:

- **Three-step wizard flow:** Choose Device (target board) -> Choose OS / Image -> Choose Storage -> Optional OS Customization -> Review & Write -> Verify.
- **Declarative image catalog (`os_list.json`):** Remote or local JSON manifests declare supported devices, image URLs, uncompressed/compressed sizes, SHA-256 hashes, sublists, and customization capabilities. Users can override the catalog via `--repo <url-or-path>` or pick a local `.img` file.
- **First-boot customization:** Hostname, SSH authorized keys, Wi-Fi SSID/PSK, locale/timezone, and boot options are injected before ejection.
  - *Security lesson (CVE-2025-60892 class):* Never silently read or persist local SSH keys (`~/.ssh/id_*.pub`) or Wi-Fi passphrases without explicit user opt-in, and never store secrets in plaintext config files.
- **Privilege separation (v2.1+):** Early `rpi-imager` versions ran the entire Qt GUI as root (`sudo`/`pkexec`/UAC). Modern `rpi-imager` keeps the UI, catalog parser, downloader, and customization wizard unprivileged, delegating raw block-device writes strictly to a small privileged helper spawned only at write time.

### BeagleBoard Imager (`bb-imager-rs`)

`bb-imager-rs` is the closest Rust precedent and validates several choices that fit HATOS directly:

- **Layered workspace structure:** Separates front-ends (GUI and CLI) from a common flasher façade (`BBFlasher` trait) and per-target backends (SD cards, USB DFU, UART/MCU bootloaders).
- **GUI built on Iced 0.14:** Uses the Elm architecture (`State` enum for wizard pages, typed `Message` events, non-blocking `iced::Task` for I/O and downloads).
- **CLI built on `clap`:** Exposes `flash`, `list-destinations`, and shell completions against the exact same core library.
- **Drive enumeration (`bb-drivelist`):** Filters out host system disks and presents human-readable removable media metadata across Linux, macOS, and Windows.

### Caligula (`ifd3f/caligula`)

Caligula is a Rust disk-imaging TUI with a clean contextual privilege-escalation model:

- `--root ask | always | never` selects whether to elevate only for the raw write step.
- Supports `sudo`, `doas`, and `run0` (and `pkexec` for graphical prompts on Linux) while communicating progress over stdio pipes rather than running the UI as root.

## 2. GUI Framework Evaluation for HATOS

| Framework | License | System Deps (Linux CI) | Fit for HATOS |
| --- | --- | --- | --- |
| **Iced 0.14** | MIT | Minimal; supports `tiny-skia` software renderer | **Recommended.** Already used in `crates/hatos-ui`; passes `deny.toml`; pure Rust; Elm architecture maps cleanly to the imager wizard and `bb-imager-rs` precedent. |
| **egui (`eframe`)** | MIT / Apache-2.0 | X11/Wayland + OpenGL/wgpu | Good for internal tools, but immediate-mode layout and accessibility are less structured for a consumer wizard than Iced. |
| **Tauri v2** | MIT / Apache-2.0 | WebKitGTK, GTK3, Node/JS toolchain | Heavy C/system-library footprint on Linux CI and adds a JavaScript frontend stack to an otherwise pure-Rust repo. |
| **Slint** | GPLv3 / Commercial | Minimal | **Disqualified** by HATOS's `deny.toml` license policy (GPLv3 family is excluded). |
| **GPUI** | Apache-2.0 | Vulkan/Metal/DX12 | Fast, but smaller general widget ecosystem and heavier GPU requirements. |

### Separate crates for core, CLI, and GUI

HATOS CI (`ubuntu-latest`) installs only `device-tree-compiler`, `e2fsprogs`, and `dosfstools`. Separating the imager into three focused crates avoids Cargo feature-unification bleed and keeps privilege boundaries explicit:

- **`crates/hatos-imager-core` (lib):** UI-free domain logic (targets, catalogs, device safety, planning, verified writer).
- **`crates/hatos-imager-cli` (bin: `hatos-imager`):** Lightweight `clap` CLI and future scoped privileged write helper, depending only on `hatos-imager-core`.
- **`crates/hatos-imager-gui` (bin: `hatos-imager-gui`, planned):** Iced 0.14 desktop wizard depending on `hatos-imager-core` and spawning `hatos-imager` only when elevating for physical media writes.

## 3. Relationship to `hatos-image`

HATOS already has `crates/hatos-image`, which builds `build/hatos-sd.img` (MBR + FAT32 boot + ext4 root + swap + ext4 `/data`) and implements hardened Linux SD card flashing:

- Whole-disk `/dev/disk/by-id/` validation (`card_sys`)
- Removable USB/MMC transport verification and host root-disk rejection
- Active mount, swap, and kernel holder rejection
- On-disk partition fingerprint (`card_fingerprint`) and attachment-bound token (`name:disk_sequence:size_bytes`)
- Sparse-hole zeroing write, MBR disk-ID randomization, and full readback verification (`card_image`)

`hatos-imager` builds **on top of** `hatos-image` rather than duplicating its safety invariants:

- **`hatos-image`** remains the low-level image builder, filesystem formatter, and hardened Linux block-device verifier/flasher.
- **`hatos-imager`** provides the user-facing multi-target catalog, target registry, device discovery, customization model, CLI, and (next phase) Iced desktop GUI, delegating Linux Pi SD card verification and guarded flashing to `hatos-image`'s safety model.

## 4. Multi-Target Architecture

To support Raspberry Pi SD cards first and add future targets without rewriting the UI or CLI, `hatos-imager` separates four concepts:

1. **Target (`TargetId`, `TargetProfile`, `MediaKind`):**
   - Describes *what* hardware or environment is being provisioned (architecture, media kind, minimum capacity, supported image formats, supported customization options, and status: implemented vs planned).
   - **Implemented first:**
     - `rpi3b-sd`: Raspberry Pi 3 Model B Rev 1.2 microSD card (AArch64, 512-byte sectors, removable USB/MMC reader, HATOS 4-partition MBR image).
     - `local-image`: Local raw disk image file (for QEMU testing, dry runs, and CI verification without physical media).
   - **Planned future targets:**
     - `rpi4-sd` / `rpi5-sd`: Newer Raspberry Pi boards (SD and USB mass-storage boot).
     - `usb-disk`: Generic removable USB mass-storage drives (ARM64 / x86_64).
     - `xiao-rp2040-uf2`: Seeed XIAO RP2040 UART bridge UF2 target (mass-storage BOOTSEL volume).
     - `esp32s3-serial`: ESP32-S3 HID injector firmware over USB serial.

2. **Image Catalog (`Catalog`, `ImageEntry`, `ImageSource`):**
   - TOML (native to HATOS) and JSON (`os_list.json`-compatible subset) manifests listing curated images per target, with version, release date, SHA-256 checksum, byte size, compression format (`raw`, `gzip`, `xz`, `zstd`), and source (`local` path or `https` URL).
   - Built-in default catalog automatically discovers local `build/hatos-sd.img` when run inside a HATOS checkout.

3. **Device Discovery (`DeviceCandidate`, `DeviceFilter`):**
   - Enumerates candidate destinations for the selected `TargetProfile`.
   - Enforces safety invariants before a device is even selectable in the UI:
     - Rejects non-removable/internal disks and any disk backing host system mounts (`/`, `/boot`, `/home`, swap).
     - Rejects devices smaller than the target's minimum capacity or larger than the configured safety ceiling (2 TiB).
     - Surfaces clear, actionable reasons when a device is ineligible (e.g., mounted partitions, read-only switch, wrong transport).

4. **Flash Plan, Progress, and Writer (`FlashPlan`, `FlashProgress`, `Writer`):**
   - Produces an explicit, inspectable `FlashPlan` (target, source image + SHA-256, destination device, byte count, verification mode, customization summary) before any destructive I/O.
   - Emits structured progress events (`Hashing`, `Writing`, `Syncing`, `Verifying`, `Done`) suitable for both terminal progress bars and Iced `Subscription`/`Task` updates.
   - Supports streaming write + readback SHA-256 verification.

## 5. Security & Privilege Elevation Model

1. **Unprivileged by default:** Target selection, catalog loading, image downloading/caching, SHA-256 verification, and customization editing always run as the normal user.
2. **Scoped privileged helper (planned for physical block writes in GUI):**
   - Linux: spawn `hatos-imager --internal-write-helper` via `pkexec` (GUI) or `sudo`/`run0` (CLI), passing the validated plan and attachment token over stdin and reading JSON-line progress events from stdout.
   - macOS (future): `diskutil unmountDisk` + `authopen` / `osascript` privileged helper.
   - Windows (future): UAC-elevated helper opening `\\.\PhysicalDriveN` with `FSCTL_LOCK_VOLUME` / `FSCTL_DISMOUNT_VOLUME`.
3. **TOCTOU protection:** On Linux, retain `hatos-image`'s `disk_sequence` + `/dev/disk/by-id/` re-validation after opening the block device exclusively (`O_EXCL`), preventing a swapped card from being overwritten between plan and write.
4. **Workspace rules:** `unsafe_code = "deny"`, `clippy::pedantic` `-D warnings`, pure-Rust TLS (`ureq` + `rustls`) for remote catalogs, and strict `deny.toml` license compliance.

## 6. Phased Implementation Roadmap

- **Phase 1 (Implemented in `crates/hatos-imager-core` + `crates/hatos-imager-cli`):**
  - Shared core library (`hatos-imager-core`: `targets`, `catalog`, `device`, `plan`, `writer`) with zero CLI or GUI dependencies.
  - Multi-target registry with `rpi3b-sd` (first-class) and `local-image` (file target for end-to-end write/verify testing), plus planned target metadata.
  - Linux removable SD/USB device discovery reading `/sys/block` and `/dev/disk/by-id/` with host-disk filtering (reusing `hatos-image::card_sys` on Linux).
  - Separate `hatos-imager-cli` crate (binary `hatos-imager`: `targets`, `catalog`, `devices`, `plan`, `write`, `verify`) built with `clap`, supporting human-readable and `--json` output.
  - Verified raw file write + readback SHA-256 verification with progress callbacks and high test coverage.
- **Phase 2 (Implemented in `crates/hatos-imager-gui` + `internal-write-helper`):**
  - Dedicated `hatos-imager-gui` crate sharing `hatos-imager-core` with Iced 0.14 widgets (`iced_core`, `iced_widget`, `iced_renderer/tiny-skia`).
  - Elm-architecture wizard (`ChooseTarget` -> `ChooseImage` -> `ChooseDevice` -> `Customize` -> `Review` -> `Flashing` -> `Complete` / `Failed`).
  - Privilege-separated `elevation` bridge (`pkexec` / `sudo` / `run0` / `doas` / `direct`) streaming NDJSON `HelperEvent` lines from `hatos-imager internal-write-helper`.
  - Next desktop step: wire the OS windowing shell (`iced` / `winit` desktop runner binary) and native file picker around `hatos_imager_gui::{state, view, elevation}`.
- **Phase 3 (Core implemented in `crates/hatos-imager-core` + `crates/hatos-imager-cli`):**
  - Pure-Rust HTTPS catalog fetch & SHA-256-verified atomic download cache (`ureq` + `rustls-rustcrypto` in `cache.rs`).
  - Streaming `.img.gz` decompression & verification (`flate2` in `writer.rs`; `.xz`/`.zst` reserved for future crates).
  - Pure-Rust FAT32 first-boot customization injector (`customize.rs` via `fatfs` + `hatos-image::mbr`): updates `cmdline.txt` (`hatos.target=`, `hatos.hostname=`) and writes `hatos-imager.toml` with opt-in SSH public key validation (rejecting private keys).
  - Physical SD approval-token verification (`inspect-card` CLI + TOCTOU check in `internal-write-helper`).
- **Phase 4 (Cross-Platform & Additional Targets):**
  - macOS and Windows drive enumeration and raw disk writers.
  - Additional board targets (`rpi4-sd`, `rpi5-sd`, `usb-disk`, `xiao-rp2040-uf2`, `esp32s3-serial`).
