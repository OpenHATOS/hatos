# SD-Card Root Filesystem Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Boot HATOS from a partitioned SD image (FAT boot, ext4 root, swap, ext4 data). Persistent `/home`, `/var`, `/usr/local`, and `/etc/local` survive rebuilds and reboots, and a minimal initramfs falls back to a recovery console.

**Architecture:** A new host crate, `hatos-image`, writes the MBR, FAT32, and swap in pure Rust. It builds ext4 with host `mke2fs -d` plus `debugfs` for root ownership. It refuses to touch an image a VM holds open, and it never rewrites the data partition of a matching image. A new guest library and binary, `hatos-mount`, resolves `LABEL=` specs and applies `/etc/fstab`. PID 1 (`hatos-init`) uses that library to find `hatos.root=`. It does a checked, reversible switch root and `execv`s `/sbin/init --switched-root`. A QEMU-only DTB pins the SD card to `mmc0`.

**Tech Stack:** Rust 2024; `libc`; host crates `fatfs`; host tools `mke2fs`/`debugfs` (e2fsprogs, any 1.4x), `fdtput` (dtc); QEMU `raspi3b` `-drive if=sd`.

**Spec:** `docs/superpowers/specs/2026-12-04-desktop-and-devtools-design.md` §1 and §8, as revised 2026-12-04 to four partitions and label lookup. This is plan 1 of 6. Revision 2 incorporates the Codex (gpt-6.2-astra) and Antigravity (gemini-4-neon-high) plan reviews.

## Global Constraints

- Image: `build/hatos-sd.img`, raw, exactly 32 GiB (34,359,738,368 bytes; a power of two for QEMU), sparse on the host, MBR. Every MBR LBA and sector count must fit in a `u32`.
- Partitions, in order, starting at LBA 2048, each 1 MiB aligned: p1 FAT32 `HATOS-BOOT` 256 MiB (type 0x0C) · p2 ext4 `hatos-root` 8 GiB (0x83) · p3 swap `hatos-swap` 1 GiB (0x82) · p4 ext4 `hatos-data` (0x83), ending exactly at 29 GiB (60,817,408 sectors), so the table fits a retail 32 GB card. Bytes past 29 GiB are unused.
- `just build` rewrites only p1–p3 of an existing image whose MBR matches and whose length is exactly 32 GiB. p4 is formatted only when the image is created, or with `just sd-reset`. A mismatch fails before any write, with a message naming `just sd-reset`, which erases `/home`, `/var`, `/usr/local` and `/etc/local`.
- Any write to an image that QEMU or another `hatos-image` holds open is refused: `HATOS image build/hatos-sd.img is in use by a running VM; stop it first`.
- Root selection: `hatos.root=LABEL=hatos-root` (a `/dev/...` path is also accepted, and is polled like a label until the block device node exists). fstab uses `LABEL=` specs. Labels are read from on-disk superblocks (ext4, FAT32, swap), since there is no udev.
- Without `hatos.root=`, or if the root is missing after 10 s or fails preflight, PID 1 stays in the initramfs and **always** activates `console.target`, whatever `hatos.target=` or `hatos.gui=` says.
- Initramfs contents: `/init` (hatos-init), `/bin/{hatos-console,hatos-shell,brush,coreutils}` + applet links, `dir /dev /proc /sys /run /tmp /sysroot /etc /etc/hatos /etc/hatos/units`, `nod /dev/console 600 0 0 c 5 1`, recovery units from `config/units-initramfs/`, `/etc/hatos/licenses/*`.
- Root layout: parents before children; `/usr/bin/*` holds every binary, including `/usr/bin/hatos-init` and `/usr/bin/hatos-mount`. Links: `/bin` → `usr/bin`, `/sbin/init` → `../usr/bin/hatos-init`, `/root` → `home/root`. Directories: `/boot /data /home /var /tmp /usr/local /etc/local /proc /sys /dev /run /lib /opt/rust /usr/share/hatos/apps /usr/share/applications`.
- `config/fstab` (exactly these 8 entries, in this order):
  ```
  LABEL=HATOS-BOOT          /boot       vfat   defaults,nofail      0 2
  LABEL=hatos-data          /data       ext4   defaults,noatime     0 2
  /data/home                /home       none   bind                 0 0
  /data/var                 /var        none   bind                 0 0
  /var/lib/hatos/usr-local  /usr/local  none   bind                 0 0
  /var/lib/hatos/etc-local  /etc/local  none   bind                 0 0
  tmpfs                     /tmp        tmpfs  mode=1777,size=256m  0 0
  LABEL=hatos-swap          none        swap   defaults,nofail      0 0
  ```
- `HOME=/root` for Console and SSH sessions (previously `/`), falling back to `/` when `/root` does not resolve (data partition not mounted). `USER=hatos` is unchanged.
- **A storage failure must never lock the user out.** `console.service` and `sshd.service` only order `after` `storage.service`; they don't `require` it. `compositor.service` requires it, because GUI apps need `/home`. `network.service` has no storage dependency.
- Guest crates stay C-free and static (`just check-no-c` includes `hatos-mount`). `hatos-image` is host-only and is excluded from the guest build, like `hatos-logd`.
- Unsafe code only inside `#[expect(unsafe_code, reason = "…")]` items, with `// SAFETY:` comments.
- Linux submodule untouched. Kernel changes go in `config/qemu-pi3.config`, and DT changes go in generated build DTBs.
- **Each task's commit includes the docs it affects** (AGENTS.md). Task 7 is only a final audit.
- **Accepted trade-off: in-place update.** An interrupted or failed `just build` (ENOSPC, crash) can leave p1–p3 unbootable. p4 is never in the write set, so data is safe. Recovery: fix the host problem and rerun `just build`, which regenerates p1–p3 against the matching table. A staged copy of a 32 GiB image on every build was rejected as too costly. `docs/storage.md` states this.
- Stopping a running VM is always a **guest poweroff** (SSH `hatosctl poweroff`, then wait for exit), in both `restart-gui.py` modes, never a bare SIGTERM to QEMU. SIGTERM is only a last resort, with the warning `guest did not power off; writes since the last sync may be lost`.
- `/etc/local` *unit* overrides are out of scope (deferred in the spec). Cargo config overrides belong to the toolchain plan.

## Review Focus

1. **Rebuild while a VM is running** (`just gui` twice, or `just build` beside `just boot`): no byte of the image changes, and the user gets the "in use" message. → `locked_image_is_refused_and_unchanged` (Task 1), and `just gui` powers the old guest off before building (Task 5). A GUI restart right after an unsynced write keeps that write (Task 6 boot 4).
2. **Unclean shutdown** (QEMU window closed): after a successful `sync`, the next boot mounts p2/p4 with data intact. → `smoke-storage` hard-kill step (Task 6).
3. **SD card missing or failing during a GUI boot:** recovery console prompt within 10 s plus boot time, never a parked PID 1. → `recovery_always_uses_console_target` (Task 4), `smoke` missing-drive graphical case (Task 6).
4. **`storage.service` restarted, or a wrong filesystem already mounted at a target:** a correct existing mount is skipped, and a conflicting one fails the service, so dependents never write to the wrong place. → `correct_existing_mount_is_skipped`, `conflicting_existing_mount_is_an_error` (Task 2).
5. **Oversized or truncated inputs during an update:** a partition image larger than its slot, or an existing image shorter than 32 GiB, is rejected before any write. → `oversized_input_is_rejected_before_writing`, `truncated_image_is_refused` (Task 1).

---

### Task 1: `hatos-image` host crate

**Files:**
- Create: `crates/hatos-image/{Cargo.toml,README.md,src/lib.rs,src/mbr.rs,src/swap.rs,src/fat.rs,src/ext4.rs,src/lock.rs,src/main.rs}`
- Modify: `scripts/build-qemu.sh` (add `--exclude hatos-image` to the guest `cargo build`), `README.md` (install list: add `e2fsprogs`, which provides `mke2fs` and `debugfs`; `dtc` is already listed)

**Interfaces (Produces):**
- `pub enum PartKind { Fat32Lba, Linux, LinuxSwap }` (0x0C, 0x83, 0x82)
- `pub struct Partition { pub start_lba: u32, pub sectors: u32, pub kind: PartKind }`
- `pub fn layout(image_bytes: u64) -> io::Result<[Partition; 4]>`: requires a power of two, at least 32 GiB, and a sector count that fits in a `u32`; p4 ends at 29 GiB.
- `pub fn encode_mbr(parts: &[Partition; 4], disk_id: u32) -> [u8; 512]`; `pub fn decode_mbr(sector: &[u8; 512]) -> Option<[Partition; 4]>`
- `pub fn swap_header(bytes: u64, label: &str, uuid: [u8; 16]) -> [u8; 4096]` (version 1, `last_page = bytes/4096 - 1`, label at 1052, `SWAPSPACE2` at 4086)
- `pub fn write_fat32(out: &Path, bytes: u64, label: &str, files: &[(String, PathBuf)]) -> io::Result<()>`: sets the file length first, uses `FormatVolumeOptions::fat_type(FatType::Fat32)` and an 11-byte space-padded label, and flushes and unmounts.
- `pub struct Entry { path: PathBuf /* relative, no leading / */, kind: EntryKind, mode: u32 }` with `EntryKind::{Dir, File(PathBuf), Symlink(String)}`; `pub fn parse_list(text: &str) -> io::Result<Vec<Entry>>`: gen_init_cpio syntax. It skips `nod` and `pipe`/`sock`, rejects other unknown kinds and `..` components, and inserts any missing parent directories as mode 0755 ahead of their children.
- `pub fn make_ext4(entries: &[Entry], out: &Path, bytes: u64, label: &str) -> io::Result<()>`: stages a temporary directory next to `out` (`tempfile::Builder::tempdir_in(out.parent())`, never `/tmp`; the CLI writes all partition images under `build/`) with the exact modes, refusing any entry whose path passes through an already-staged symlink, then runs `mke2fs -q -F -t ext4 -L label -E root_owner=0:0 -d stage out <KiB>k`. It then runs `debugfs -w -f <script> out`, with `sif /<path> uid 0` and `sif /<path> gid 0` for every entry. Because `debugfs` exits 0 even when a command fails, it then **verifies** every entry with one `debugfs -f` script of `stat` commands, parsing the combined output (type, uid 0, gid 0, mode, and symlink target), and errors on any mismatch before the image is used. A missing tool gives an error naming the `e2fsprogs` package.
- `lock.rs`: `pub struct ImageLock(File)`; `pub fn lock_image(path: &Path) -> io::Result<ImageLock>`. It first uses `F_OFD_GETLK` with a write lock over the whole file, which detects QEMU's raw-image byte locks; any conflict gives the in-use error. It then holds an `F_OFD_SETLK` write lock over the whole file for its lifetime.
- `pub enum Outcome { Created, Updated, Reset }`; `pub enum Plan { Create, Update, Reset, Refuse(String) }`; `pub fn decide(existing: Option<(u64, [u8; 512])>, size: u64, reset: bool) -> Plan`. A missing image gives `Create`. With `reset`, any existing image gives `Reset`. A matching table and exact length give `Update`. Anything else gives `Refuse` with the sd-reset message, which says reset erases `/home`, `/var`, `/usr/local` and `/etc/local`.
- `pub fn install(image: &Path, size: u64, reset: bool, inputs: &Inputs, make_data: impl FnOnce() -> io::Result<PathBuf>) -> io::Result<Outcome>`. `Inputs { boot: PathBuf, root: PathBuf, swap: PathBuf }`. The order of operations is fixed: lock; read existing; `decide`; for `Create`/`Reset`, call `make_data()` (the data ext4 is built only then, under the lock); validate every input length against its slot; then write. For an update it punches each p1–p3 range (`fallocate(PUNCH_HOLE|KEEP_SIZE)`, or zero-fill on `EOPNOTSUPP`) and copies the nonzero 64 KiB blocks. In `Update`, the write loop receives only the p1–p3 slots, so p4 cannot be reached. `Create`/`Reset` truncate the file to 0, resize it to `size`, and write the MBR and all four partitions.
- CLI: `hatos-image build --image PATH --rootfs-list PATH --data-list PATH --boot NAME=PATH... [--reset]`. The data list is always required and is parsed up front; the data ext4 is built only through `make_data`. Output is `HATOS image created`, `HATOS image updated (data partition kept)`, or `HATOS image reset (data partition erased)`.

- [ ] **Step 1: Write the failing tests** (`positive`/`negative`/`robustness` modules):
  - `layout_matches_spec` (p1 starts at 2048 and is 524,288 sectors; p2 is 16,777,216; p3 is 2,097,152; p4 ends at 60,817,408; kinds as specified); `mbr_round_trips` (+ `55 AA`); `garbage_sector_decodes_to_none`
  - `non_power_of_two_size_is_rejected`, `too_small_image_is_rejected`, `size_beyond_u32_sectors_is_rejected` (4 TiB)
  - `swap_header_has_signature_label_and_last_page` (1 GiB → `last_page == 262_143`)
  - `fat32_volume_has_type_label_and_files` (reopen: `fat_type() == Fat32`, `volume_label() == "HATOS-BOOT"`, the raw boot-sector bytes 71..82 are `b"HATOS-BOOT "`, and the file bytes are equal)
  - `parse_list_inserts_parents_and_skips_nodes`; `parse_list_rejects_dotdot`
  - `staging_refuses_paths_through_symlinks` (`slink /a /tmp` then `file /a/x` gives an error)
  - `ext4_verification_detects_a_wrong_owner` (corrupt one inode's uid with `debugfs` after the build: the verify step returns an error)
  - `ext4_has_root_ownership_modes_and_links` (build a 16 MiB image from `dir /etc/ssh 700`, `file /etc/ssh/host_key … 600`, `slink /bin usr/bin`; `debugfs -R "stat …"` shows `User: 0 Group: 0`, mode 0600, and a symlink to `usr/bin`). It requires host e2fsprogs, which is present on Fedora and ubuntu-latest.
  - `update_preserves_data_partition` (through a `#[cfg(test)]` `install_with_layout` using a small layout: p4 filled with `0xAB` survives; p2 equals the new content)
  - `stale_bytes_in_rewritten_partition_are_zeroed`
  - `mismatched_table_is_refused` (the error contains `just sd-reset`; the file hash is unchanged; `make_data` is not called)
  - `decide_cases` (missing → Create; matching → Update; matching+reset → Reset; mismatched+reset → Reset; truncated → Refuse)
  - `reset_rebuilds_data_and_update_keeps_it` (through `run_build(args, layout_fn)`, the function `main` calls with `layout`, here injected with a small layout and the same data list: create, write a marker into p4, update (marker kept), reset (marker gone))
  - `truncated_image_is_refused` (valid MBR but shorter file: error, and unchanged)
  - `oversized_input_is_rejected_before_writing` (the swap input is 1 block larger than p3: error, and the whole image hash is unchanged)
  - `locked_image_is_refused_and_unchanged` (another OFD read lock held on byte 100, as QEMU does: in-use error, and unchanged)
- [ ] **Step 2:** Run `cargo nextest run -p hatos-image`. Expected: FAIL (does not compile).
- [ ] **Step 3:** Implement. Dependencies: `fatfs`, `libc`, `tempfile`; `publish = false`; workspace lints.
- [ ] **Step 4:** Run `cargo nextest run -p hatos-image && cargo clippy -p hatos-image --all-targets -- -D warnings`. Expected: PASS.
- [ ] **Step 5:** Write `crates/hatos-image/README.md` (purpose, CLI, safety rules, host tools) and the README install-list update, then commit: `feat(image): add host SD image builder with locked, data-preserving updates`.

### Task 2: `hatos-mount` guest crate (labels, fstab, swap)

**Files:**
- Create: `crates/hatos-mount/{Cargo.toml,README.md,src/lib.rs,src/label.rs,src/platform.rs,src/main.rs}`, `config/fstab` (contents in Global Constraints)
- Modify: `justfile` (add `hatos-mount` to the `check-no-c` list)

**Interfaces (Produces):**
- `label.rs`: `pub fn read_label(dev: &mut (impl Read + Seek)) -> io::Result<Option<String>>`. It checks ext4 (magic `0xEF53` at 1024+56, label at 1024+120, 16 bytes), FAT32 (`FAT32   ` at 82, label at 71, 11 bytes, trimmed), and swap (`SWAPSPACE2` at 4086, label at 1052, 16 bytes).
- `pub fn resolve_spec(spec: &str, sys_block: &Path, dev: &Path) -> io::Result<PathBuf>`. `/dev/...` is returned as is. `LABEL=x` scans the partitions listed under `sys_block` (`/sys/class/block/*/partition` exists) and opens `dev/<name>`. It is `NotFound` when nothing matches, and an error naming both devices when two match.
- `pub struct Entry { pub spec: String, pub target: PathBuf, pub fstype: String, pub flags: libc::c_ulong, pub data: String, pub nofail: bool }`; `pub fn parse(text: &str) -> Result<Vec<Entry>, ParseError>` (`ParseError { line, message }`, displayed as `fstab line {line}: {message}`). Fields: 4–6 per line; `#` and blank lines are ignored. Option mapping: `defaults`/`rw` → none; `ro`, `noatime`, `nosuid`, `nodev`, `noexec`, `bind` → the matching `MS_*`; `nofail` → the flag. Any other option is appended to `data`.
- `pub struct MountState { pub source_dev: (u32, u32), pub root: PathBuf, pub fstype: String, pub options: Vec<String> }`
- Matching is **per entry type** (`pub fn matches(entry: &Entry, state: &MountState, p: &impl Platform) -> io::Result<bool>`):
  - block filesystem: `source_dev` equals the resolved device's `st_rdev`, and the type matches
  - tmpfs: the type is `tmpfs` and every `data` option (`mode`, `size`) is present in the mount's super options (the kernel shows `size=262144k` and `mode=1777`, so compare normalized values)
  - bind: `source_dev` equals the device backing the source path, and the mount root equals the source's path within that filesystem. Example: source `/var/lib/hatos/usr-local` while `/var` is the bind of `/data/var` gives root `/var/lib/hatos/usr-local`; compute it as the source's mountinfo root joined with its path below that mount point
  - swap: there is no mount; active in `/proc/swaps` by the resolved device
  - Only block specs (`LABEL=`/`/dev/`) go through `resolve_spec`. `tmpfs` and directory bind sources are used literally. Swap entries have target `none` and are never created as directories.
- `pub trait Platform { fn mounted(&self, target: &Path) -> io::Result<Option<MountState>>; fn path_backing(&self, path: &Path) -> io::Result<MountState>; fn rdev(&self, dev: &Path) -> io::Result<(u32, u32)>; fn mkdir_all(&mut self, p: &Path) -> io::Result<()>; fn mount(&mut self, source: &Path, entry: &Entry) -> io::Result<()>; fn swap_active(&self, dev: &Path) -> io::Result<bool>; fn swapon(&mut self, dev: &Path) -> io::Result<()>; fn resolve(&self, spec: &str) -> io::Result<PathBuf>; }`
- `pub fn apply(entries: &[Entry], p: &mut impl Platform, log: &mut impl Write) -> io::Result<()>`, in order. If `matches`, it logs `HATOS mount: {target} already mounted` and skips. If something else is mounted there, that is an error: `HATOS mount: {target} has {fstype} from {dev}, expected …`. Bind entries get `mkdir_all` on the source and the target; other entries get it on the target. A `nofail` failure logs `skipped: {error}` and continues. Any other failure returns `Err` at once. Inspection errors propagate.
- `LinuxPlatform`: `/proc/self/mountinfo` fields 3 (major:minor), 4 (root), 5 (mount point), and after `-` the fstype, source, and super options; `/proc/swaps`; `libc::mount`/`libc::swapon` (`SAFETY` comments).
- Binary: `hatos-mount [FSTAB]` (default `/etc/fstab`); exits 1 with the error, else 0.

- [ ] **Step 1: Write the failing tests:** `ext4_fat32_and_swap_labels_are_read` (synthetic buffers); `unlabeled_device_reads_none`; `label_resolves_through_sys_block` (tempdir fake `sys/class/block/mmcblk0p2/partition` + `dev/mmcblk0p2`); `missing_label_is_not_found`; `duplicate_label_is_an_error`; `parses_the_shipped_fstab` (8 entries in order; `/boot` nofail; `/tmp` data `mode=1777,size=256m`; `/home` `MS_BIND`); `comments_blank_lines_and_tabs_are_ignored`; `unknown_options_become_mount_data`; `malformed_line_reports_its_number`; `correct_existing_mount_is_skipped`; `conflicting_existing_mount_is_an_error` (tmpfs at `/data` → `Err`, no later mounts); `active_swap_is_not_enabled_again`; `missing_bind_sources_are_created`; `nofail_failure_continues_required_failure_stops`; `inspection_error_propagates`; `tmpfs_matches_by_type_and_options`; `bind_matches_by_backing_device_and_translated_root` (`/usr/local` from `/var/lib/hatos/usr-local` under the `/var` bind); `applying_the_shipped_fstab_twice_is_a_no_op` (a fake platform with the state from the first run: the second run makes no mount or swapon calls and succeeds).
- [ ] **Step 2:** Run `cargo nextest run -p hatos-mount`. Expected: FAIL.
- [ ] **Step 3:** Implement (dependency: `libc` only).
- [ ] **Step 4:** Run `cargo nextest run -p hatos-mount && just check-no-c`. Expected: PASS, and the output lists `hatos-mount`.
- [ ] **Step 5:** Write the README, and add the crate row in `docs/architecture.md`. Commit: `feat(mount): add label-aware fstab mounter for persistent storage`.

### Task 3: Kernel block support and QEMU DTB that pins the card to mmc0

**Files:**
- Modify: `config/qemu-pi3.config` (replace `# CONFIG_BLOCK is not set` with `CONFIG_BLOCK=y`; add `CONFIG_MMC=y CONFIG_MMC_BLOCK=y CONFIG_MMC_BCM2835=y CONFIG_MMC_SDHCI=y CONFIG_MMC_SDHCI_PLTFM=y CONFIG_MMC_SDHCI_IPROC=y CONFIG_DMADEVICES=y CONFIG_DMA_BCM2835=y CONFIG_PINCTRL_BCM2835=y CONFIG_MSDOS_PARTITION=y CONFIG_PARTITION_ADVANCED=y CONFIG_EXT4_FS=y CONFIG_VFAT_FS=y CONFIG_FAT_DEFAULT_UTF8=y CONFIG_NLS_CODEPAGE_437=y CONFIG_NLS_ISO8859_1=y CONFIG_NLS_UTF8=y CONFIG_SWAP=y`), `scripts/prepare-display.py`, `docs/kernel-build.md`

**Interfaces (Produces):**
- `build/qemu-pi3.dtb`: a copy of `bcm2837-rpi-3-b.dtb`. QEMU attaches `-drive if=sd` to sdhci at reset, but its GPIO model moves the card to whichever controller the guest muxes GPIO 48–53 to. The stock sdhost probe muxes them to sdhost, which is the same path as a physical Pi. **Preferred edit:** set `/soc/mmc@7e300000` (sdhci, Wi-Fi) to `status = "disabled"` and leave sdhost alone, so the card is on `bcm2835-sdhost` as `mmc0` and the sdhci pwrseq never blocks. **Fallback**, used only if Step 2 shows no `mmcblk0`: disable `/soc/mmc@7e202000` (sdhost), delete `mmc-pwrseq` and the `wifi@1` child from sdhci, and keep `MMC_SDHCI*`. Record which one was used and why. `build/qemu-pi3-display.dtb` is derived from `build/qemu-pi3.dtb`, not from the stock DTB.
- The stock `bcm2837-rpi-3-b.dtb` is left unmodified for the boot partition (physical Pi).

- [ ] **Step 1:** Update the config and `prepare-display.py` with the preferred edit (`fdtput -t s … status disabled`).
- [ ] **Step 2:** Run `just build`, then make a blank test image: `truncate -s 64M build/blank-sd.img`. Boot it on the serial console with `-dtb build/qemu-pi3.dtb -drive if=sd,format=raw,file=build/blank-sd.img` and today's initramfs. At the `hatos>` prompt run `ls /dev`. Expected: `mmcblk0` is present, and `mmcblk1` is not, and `cat /sys/class/block/mmcblk0/device/../../uevent` or `dmesg` names `bcm2835-sdhost`. If not, switch to the fallback edit and repeat. Repeat with `build/qemu-pi3-display.dtb`. If the preferred edit works, drop `MMC_SDHCI*` from the config. Delete `build/blank-sd.img`.
- [ ] **Step 3:** Document the block/MMC config and the DTB edits (including why sdhost is disabled only for QEMU) in `docs/kernel-build.md`. Commit: `feat(kernel): enable SD, ext4, vfat, swap and pin the QEMU card to mmc0`.

### Task 4: PID 1 switch root, recovery, forwarding credentials, clean poweroff

**Files:**
- Create: `crates/hatos-init/src/root.rs`
- Modify: `crates/hatos-init/src/main.rs`, `crates/hatos-init/src/process.rs`, `crates/hatos-init/src/forward.rs:25`, `crates/hatos-init/Cargo.toml` (depend on `hatos-mount` for `resolve_spec`), `docs/services.md`, `docs/architecture.md` (boot diagram)

**Interfaces (Produces):**
- `pub enum Stage { Initramfs, SwitchedRoot }`; `pub fn stage(args: impl IntoIterator<Item = String>) -> Stage` (any `--switched-root` argument)
- `pub fn root_spec(cmdline: &str) -> Option<&str>` (`hatos.root=`)
- `pub fn effective_target(cmdline: &str, in_recovery: bool) -> &str`: returns `"console.target"` when `in_recovery`, and otherwise the existing `boot_target`. **In this task, `in_recovery` is true only when `hatos.root=` was given and failed.** Boots without `hatos.root=` keep honoring `hatos.target=`, so graphical boots and smokes still work at this commit. Task 5 makes a missing `hatos.root=` count as recovery too, in the same commit that adds `hatos.root=` to every boot.
- `pub enum RootWait { Found(PathBuf), TimedOut, Failed(io::Error) }`; `pub fn wait_for_root(spec: &str, timeout: Duration, resolve: impl Fn(&str) -> io::Result<PathBuf>, is_block: impl Fn(&Path) -> bool, sleep: impl FnMut(Duration)) -> RootWait`. It polls every 100 ms. `NotFound` (and a literal path that is not yet a block device) keeps polling. Any other error, such as a duplicate label, gives `Failed` at once.
- `pub trait RootOps { fn mount_root(&mut self, dev: &Path) -> io::Result<()>; fn check_new_root(&self) -> io::Result<()>; fn stash_credentials(&mut self) -> io::Result<()>; fn unstash_credentials(&mut self); fn move_mount(&mut self, from: &Path, to: &Path) -> io::Result<()>; fn umount_new_root(&mut self) -> io::Result<()>; fn pivot(&mut self) -> io::Result<()>; fn open_old_root(&mut self) -> io::Result<OwnedFd>; fn move_root(&mut self) -> io::Result<()>; fn free_old_root(&mut self, old: OwnedFd); fn exec_init(&mut self) -> io::Error; }`
- `pub enum SwitchResult { Recovery(io::Error), EnteredWithoutExec(io::Error) }`; `pub fn switch_root(dev: &Path, ops: &mut impl RootOps) -> SwitchResult`. Recovery files stay intact until the root transition commits. The order is fixed:
  1. `mount_root` at `/sysroot` (in the initramfs manifest; ext4, `MS_NOATIME`). Failure → `Recovery`.
  2. `check_new_root`: `/sysroot/{dev,proc,sys,run}` are directories, and `/sysroot/sbin/init` resolves *inside* `/sysroot` to an executable regular file. Failure → `umount_new_root`, `Recovery`.
  3. `stash_credentials`: if `/etc/hatos/syslog` exists, copy it to `/run/hatos-syslog` (dir 0700, files 0600). Failure → `unstash_credentials`, `umount_new_root`, `Recovery`.
  4. Move `/dev`, `/proc`, `/sys`, `/run` in order. Failure → move the completed ones back in reverse, `unstash_credentials`, `umount_new_root`, `Recovery`.
  5. **Default: `pivot`.** `chdir("/sysroot")`, `pivot_root(".", ".")`, `umount2(".", MNT_DETACH)`, `chdir("/")`. This is the method the pinned kernel's `Documentation/filesystems/ramfs-rootfs-initramfs.rst` prefers, since Linux 7.3 mounts rootfs on nullfs. The kernel frees the old rootfs. If `pivot_root` returns `EINVAL` before changing anything → step 6. Any other failure → full rollback, `Recovery`.
  6. **Fallback, only on `EINVAL`:** `open_old_root` (`O_RDONLY|O_DIRECTORY`, not `O_PATH`, because `getdents` needs it; failure → full rollback). Then `move_root`: `mount(".", "/", MS_MOVE)`, `chroot(".")`, `chdir("/")`. A failure before the `MS_MOVE` → full rollback; a failure after it → `EnteredWithoutExec`. Then `free_old_root(fd)`: walk with `getdents`, `unlinkat` only entries whose `st_dev` matches the old root; errors logged only.
  8. `exec_init` (`/sbin/init --switched-root`). If exec fails, return `EnteredWithoutExec`: PID 1 continues in-process as `SwitchedRoot`.
- `run()` flow: in `Initramfs`, mount the virtual filesystems, then handle `root_spec`. `Recovery` prints `HATOS root {spec} unavailable: {reason}; starting recovery` and uses `effective_target(.., true)`. In `SwitchedRoot` or `EnteredWithoutExec`, skip the virtual mounts and use the normal target. Then bind control and load the units, as today.
- `forward.rs`: read credentials from `/run/hatos-syslog` when it exists, else from `/etc/hatos/syslog`.
- `process::poweroff` order: `sync`; `kill(-1, SIGTERM)`; reap for up to 2 s; `kill(-1, SIGKILL)`; then reap in a loop until `waitpid` returns `ECHILD` (bounded at 5 s); `swapoff` every device in `/proc/swaps`; unmount `unmount_order(mountinfo, fstab)`. Each failure is logged as `HATOS shutdown: umount {path}: {errno}`. Then remount `/` read-only (failure logged), `sync`, and print exactly `HATOS storage teardown: clean` when nothing failed, or `HATOS storage teardown: {n} errors` otherwise, then `reboot`. (The existing serial line is lowercase: `HATOS system shutdown complete`.) `poweroff_with` takes `mut sync: impl FnMut()` plus closures for the kill, swapoff, and unmount phases.
- `pub fn unmount_order(mountinfo: &str, fstab: &str) -> Vec<PathBuf>`: first the fstab mount targets that are currently mounted, in reverse fstab order (this handles bind dependencies, which mountinfo parent IDs don't show). Then any other mounts, children before parents, by mount ID and parent ID. Mount-point paths are octal-unescaped (`\040`). A missing or unparsable fstab (recovery stage) counts as empty. It excludes `/`, `/proc`, `/sys`, `/dev`, `/dev/pts`, `/run`, and anything below `/proc`, `/sys`, or `/dev`.

- [ ] **Step 1: Write the failing tests** (fake `RootOps` recording calls):
  - `switched_root_flag_selects_stage`; `root_spec_is_read`; `lookalike_root_option_is_ignored`
  - `recovery_always_uses_console_target` (`hatos.target=graphical.target` and `hatos.gui=1` give `console.target` in recovery and are unchanged otherwise)
  - `wait_for_root_returns_when_it_appears`; `wait_for_root_times_out_after_ten_seconds` (about 100 polls, at least 10 s slept, `TimedOut`); `literal_path_waits_for_block_device`; `duplicate_label_fails_immediately` (`Failed` after 1 poll)
  - `bad_new_root_unmounts_and_recovers` (`check_new_root` errors: no moves, `umount_new_root` called, `Recovery`)
  - `failed_move_is_rolled_back` (moving `/proc` fails: `/dev` moved back, umount, `Recovery`)
  - `credentials_are_stashed_before_run_moves`; `stash_failure_rolls_back`
  - `pivot_is_the_default_and_skips_the_fallback` (no `open_old_root`/`move_root`/`free_old_root` calls)
  - `pivot_einval_uses_move_fallback`; `move_failure_recovers_with_initramfs_intact` (`free_old_root` never called); `old_root_is_freed_only_after_moving`
  - `exec_failure_continues_on_new_root` (gives `EnteredWithoutExec`)
  - `unmount_order_follows_reverse_fstab` (realistic mountinfo where `/data`, `/home`, `/var`, `/usr/local`, `/etc/local`, `/tmp`, `/boot` are all siblings under `/` with arbitrary IDs, plus `/sys/kernel/debug`; with the shipped fstab the result is `/tmp, /etc/local, /usr/local, /var, /home, /data, /boot`, kernel mounts excluded); `unmount_order_unescapes_spaces`; `unmount_order_without_fstab_uses_mount_tree`; `poweroff_reaps_until_no_children` (the fake reap returns children 3 times, then `ECHILD`)
  - `poweroff_sequence_order` (sync, term, kill, swapoff, unmount, remount-ro, sync, reboot)
  - `forwarder_prefers_run_credentials` (tempdir paths injected through a `credentials_dir<'a>(run: &'a Path, etc: &'a Path) -> &'a Path` helper)
- [ ] **Step 2:** Run `cargo nextest run -p hatos-init`. Expected: FAIL.
- [ ] **Step 3:** Implement. All syscalls go in one `#[expect(unsafe_code)]` `LinuxRootOps`/platform module.
- [ ] **Step 4:** Run `cargo nextest run -p hatos-init && cargo clippy -p hatos-init --all-targets -- -D warnings && just check-no-c`. Expected: PASS.
- [ ] **Step 5:** Update `docs/services.md` (boot stages, recovery rule, poweroff sequence) and the boot diagram in `docs/architecture.md`. Commit: `feat(init): switch root to the SD card with rollback, recovery and clean poweroff`.

### Task 5: Image build integration, units, HOME, recipes

**Files:**
- Create: `config/units/storage.service`, `config/units-initramfs/{console.target,console.service}`, `config/cmdline.txt`, `scripts/hatos_qemu.py`, `docs/storage.md`
- Modify: `config/units/{multi-user.target,compositor.service,console.service,sshd.service,network.service}`, `crates/hatos-service/src/unit.rs` (tests), `crates/hatos-init/src/services.rs` (tests at about lines 676 and 1061), `scripts/build-qemu.sh`, `scripts/guest-tools.sh` (add the `sync` applet), `scripts/restart-gui.py`: `stop_previous` itself, used by both the normal mode and the new `--stop-only`, powers the guest off gracefully. It reads the SSH port from the owned QEMU's `hostfwd=` argument in `/proc/<pid>/cmdline`. It retries `ssh … hatosctl poweroff` (with `build/ssh` keys) about once a second until the command exits 0, the QEMU PID exits, or 30 s pass. Exit 255 counts as success only if the QEMU PID then exits. On success it prints `HATOS GUI VM powered off`. Otherwise it sends SIGTERM, prints the Global Constraints warning, and exits with status 3 after the VM is gone. If the VM is still alive after SIGTERM, it exits 1 and leaves the image untouched. `--stop-only` is a no-op that succeeds when `build/` does not exist., `justfile`, `crates/hatos-sshd/src/process.rs:23,195`, `crates/hatos-ui/src/terminal.rs` (extract `fn shell_command(pty_slave: …) -> Command` with the env, and test it), `README.md`, `docs/getting-started.md`, `docs/user-guide.md`, `docs/README.md`

**Interfaces:**
- `storage.service`: `kind = "oneshot"`, `restart = "on-failure"`, `exec = ["/usr/bin/hatos-mount", "/etc/fstab"]`. `multi-user.target` requires it. `compositor` adds `storage.service` to `requires` and `after`. `console` and `sshd` add it to `after` only. `network` is unchanged. Existing entries are kept (sshd keeps `network.service`).
- `config/units-initramfs/console.service`: the same exec as today, `console = true`, `restart = "always"`, and **no** `conflicts`. `console.target` requires only it.
- `build-qemu.sh` writes `build/initramfs.list` (Global Constraints), `build/rootfs.list` (Global Constraints root layout; the existing `/etc/*` files, units from `config/units`, `/etc/fstab`; `file /usr/bin/hatos-init …`), and `build/data.list` (full gen_init_cpio lines with uid and gid 0, e.g. `dir /home 755 0 0`: `/home`, `/home/root` 700, `/var`, `/var/lib`, `/var/lib/hatos`, `/var/lib/hatos/usr-local`, `/var/lib/hatos/etc-local`, `/var/log`; the rest 755). It runs `cargo run --release -p hatos-image -- build --image build/hatos-sd.img --rootfs-list build/rootfs.list --data-list build/data.list --boot Image=build/linux-qemu/arch/arm64/boot/Image --boot bcm2837-rpi-3-b.dtb=<stock dtb> --boot cmdline.txt=config/cmdline.txt`, adding `--reset` when `HATOS_SD_RESET=1`.
- `config/cmdline.txt`: `console=tty1 rdinit=/init hatos.root=LABEL=hatos-root hatos.target=graphical.target`
- `scripts/hatos_qemu.py`: `SD_IMAGE = 'build/hatos-sd.img'`; `QEMU_DTB = 'build/qemu-pi3.dtb'`; `DISPLAY_DTB = 'build/qemu-pi3-display.dtb'`; `ROOT_APPEND = 'hatos.root=LABEL=hatos-root'`; `def sd_args(image: str = SD_IMAGE, snapshot: bool = True) -> list[str]`
- justfile: `gui:` runs `python3 scripts/restart-gui.py --stop-only`, then `just build`, then `just boot-gui`. `boot` uses `build/qemu-pi3.dtb`. `boot` and `boot-gui` add `-drive if=sd,format=raw,file=build/hatos-sd.img` and `hatos.root=LABEL=hatos-root`. New: `sd-reset:` runs `HATOS_SD_RESET=1 bash scripts/build-qemu.sh`.
- `docs/storage.md`: layout table (bytes and sectors), what survives `just build`, `just sd-reset` (erases `/home`, `/var`, `/usr/local` and `/etc/local`), the in-place update trade-off and its recovery (rerun `just build`), that `just gui` powers the guest off cleanly before rebuilding, recovery, labels, the "in use" message, unclean shutdown, no guest fsck, keeping p4 across future layout changes, and physical-card notes (the table fits a 32 GB card).

- [ ] **Step 1: Write the failing tests:**
  - `shipped_units_have_expected_graph` (updated: storage is a oneshot required by `multi-user.target`)
  - `storage_failure_still_starts_console_and_sshd` (in `services.rs`: mark `storage.service` Failed and `network.service` Active; `console.service` and `sshd.service` become eligible, `compositor.service` does not)
  - `initramfs_units_are_recovery_only` (exactly `console.target` + `console.service`, validated, no conflicts)
  - `services.rs`: the status test expects 8 units; `graphical_and_headless_targets_have_separate_sessions` marks `storage.service` and `network.service` active before checking sshd
  - sshd env test expects `HOME=/root`; new `shell_command_sets_root_home` and `home_falls_back_to_slash_when_root_is_dangling` in `hatos-ui` (the same helper logic is used in sshd and tested there too)
- [ ] **Step 2:** Run `cargo nextest run -p hatos-service -p hatos-init -p hatos-sshd -p hatos-ui`. Expected: FAIL.
- [ ] **Step 3:** Make the changes above.
- [ ] **Step 4:** Run `just check && just check-no-c && just build`. Expected: PASS. `ls -ls build/hatos-sd.img` shows 34,359,738,368 bytes with far fewer blocks used, and the build prints `HATOS image created`. A second `just build` prints `HATOS image updated (data partition kept)`.
- [ ] **Step 5:** Run `just gui`. In Console: `cat /proc/mounts; swapon -s 2>/dev/null || cat /proc/swaps; echo $HOME; echo hi > /root/t; sync`. Expected: `/` is ext4 on `mmcblk0p2`, plus `/data` and binds, `/tmp` tmpfs, `/boot` vfat, `mmcblk0p3` swap, and `/root`. Run `just gui` again (it stops the VM, rebuilds, and boots). `/root/t` still contains `hi`.
- [ ] **Step 6:** In `crates/hatos-init`, make a missing `hatos.root=` count as recovery (Global Constraints), and update `recovery_always_uses_console_target`. Run `just smoke smoke-wayland` (they boot from SD now; Task 6 updates the rest). Commit: `feat: boot from a partitioned SD image with persistent data`.

### Task 6: Move the smokes to SD boot; recovery and storage smokes

**Files:**
- Modify: `scripts/smoke-{qemu,wayland,launcher,ssh,services,hgit,forwarding}.py`, `scripts/qemu-journal.sh` if it builds DTB args, `docs/testing.md`, `docs/troubleshooting.md`
- Create: `scripts/smoke-storage.py`; justfile `smoke-storage: build`

**Interfaces:** consumes `hatos_qemu` (Task 5) and the `hatos-image` CLI (Task 1).

- [ ] **Step 1:** Update the existing smokes to use `sd_args()` (snapshot on), `QEMU_DTB`/`DISPLAY_DTB`, and `ROOT_APPEND`. `smoke-qemu.py` runs three boots:
  1. The normal SD serial boot keeps all of today's checks (`pid`, `uname`, `cpuinfo` with processor 3, `meminfo`, `Linux version`, and the `PID 1` and `Rust shell` markers). It adds: `/proc/mounts` shows `/` as ext4 from `mmcblk0p2`, and `/proc/1/exe` resolves to `/usr/bin/hatos-init` (proving the exec happened, not the in-process fallback).
  2. No drive and no `hatos.root`: the recovery prompt appears.
  3. No drive with `hatos.root=LABEL=hatos-root hatos.target=graphical.target`: the output contains `starting recovery`, and a typed `pid` command gets a reply.
  4. A fixture image built from a root list **without** the `/sbin/init` link: the output contains `starting recovery` (from preflight), and the prompt answers.

  Each boot has a 60 s limit.
- [ ] **Step 2:** Write `smoke-storage.py`. It builds its own fixture with `hatos-image build --image build/storage-smoke-<pid>.img` from the same lists (never copying the shared image), boots it persistent over SSH, and deletes it at the end.
  - **Boot 1:** from `/proc/self/mountinfo`, check `/` is ext4 on `mmcblk0p2`; `/data` is ext4 on `mmcblk0p4`; `/home` and `/var` are binds of p4 with roots `/home` and `/var`; `/usr/local` and `/etc/local` are binds with roots `/var/lib/hatos/...`; `/tmp` is tmpfs; `/boot` is vfat on `mmcblk0p1`. `/proc/swaps` shows `mmcblk0p3` with size `1048572`. `$HOME` is `/root`. Write a random token to `/root/m1` and `/usr/local/m2` **without** running `sync`, then `hatosctl poweroff` (an exit status of 0 or 255 is accepted). QEMU must exit 0 within 30 s, and the serial log must contain `HATOS storage teardown: clean`. Extract p2 and p4 sparsely (`dd conv=sparse` with skip and count) and require `dumpe2fs -h` to show `Filesystem state: clean` with no `needs_recovery` feature. Only then run `e2fsck -fn` (exit 0).
  - **Rebuild:** run `hatos-image build` on the fixture, without `--reset`.
  - **Boot 2:** the tokens match. Write a new token to `/root/m3`, `sync` (checked), then SIGKILL the exact QEMU PID and reap it.
  - **Boot 3:** the `m3` token matches, and the log has no `EXT4-fs error`. Write a token to `/root/m4` without `sync`, then run `python3 scripts/restart-gui.py --stop-only` pointed at this VM (parameterized PID file). Require exit 0, the output `HATOS GUI VM powered off`, and `HATOS storage teardown: clean` in boot 3's serial log.
  - **Boot 4:** `m4` matches.
  - Print `PASS: storage layout, swap, persistence across rebuild, clean poweroff and hard stop`.
- [ ] **Step 3:** Run `just smoke-storage`. Expected: the PASS line.
- [ ] **Step 4:** Run `just smoke smoke-wayland smoke-launcher smoke-ssh smoke-services smoke-hgit`, then `just journal-install && just smoke-forwarding`. Expected: every one prints PASS. Record the output for the PR body.
- [ ] **Step 5:** Update `docs/testing.md` (smokes use a snapshot copy of the SD image; the new cases) and `docs/troubleshooting.md` (the in-use message, layout mismatch and `sd-reset`, recovery prompt causes). Commit: `test: boot smokes from the SD image; add recovery and storage checks`.

### Task 7: Documentation audit and pull request

- [ ] **Step 1:** Run `grep -rn "no persistent\|no disk image\|initramfs only\|HOME=/[^r]\|swap file" README.md docs/ --include=*.md | grep -v superpowers`. Expected: no stale statements. Check that every command in README, `docs/commands.md`, and `docs/getting-started.md` exists in the justfile.
- [ ] **Step 2:** Run `just check`. Expected: PASS. Commit any fixes: `docs: audit SD card storage documentation`.
- [ ] **Step 3:** Push the branch and open a PR titled "Boot from a partitioned SD card with persistent storage". The body includes the local smoke results from Task 6 and the reviewer pairs. Merge once CI passes.
