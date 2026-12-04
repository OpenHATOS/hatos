# SD-Card Root Filesystem Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Boot HATOS from a 32 GiB partitioned SD image (FAT boot, ext4 root, swap, ext4 data). Persistent `/home`, `/var`, `/usr/local`, and `/etc/local` survive rebuilds and reboots, and a minimal initramfs falls back to a recovery console.

**Architecture:** A new host crate, `hatos-image`, writes the MBR, FAT, and swap in pure Rust. It calls host `mke2fs` for ext4, and it rewrites only the boot, root, and swap partitions of an existing image. PID 1 (`hatos-init`) gains a switch-root stage: in the initramfs it mounts `hatos.root=`, moves the virtual filesystems, and `execv`s `/sbin/init --switched-root`, staying PID 1. A new guest crate, `hatos-mount`, applies `/etc/fstab` as the `storage.service` oneshot.

**Tech Stack:** Rust 2024 workspace; `libc` for syscalls; `fatfs` + `tar` crates (host); host `mke2fs` ≥ 1.47.1 (tarball `-d` support); QEMU `raspi3b` `-drive if=sd`.

**Spec:** `docs/superpowers/specs/2026-12-04-desktop-and-devtools-design.md` §1 and §8. This is plan 1 of 6. The later plans (C ledger, toolchain, CLI tools, desktop compatibility, editor) are written when this one lands.

## Global Constraints

- Image: `build/hatos-sd.img`, raw, exactly 32 GiB (power of two, which QEMU requires), sparse on the host, MBR.
- Partitions in order: p1 FAT32 `HATOS-BOOT` 256 MiB (type 0x0C) · p2 ext4 `hatos-root` 8 GiB (0x83) · p3 swap `hatos-swap` 1 GiB (0x82) · p4 ext4 `hatos-data`, the remainder (0x83). First partition at LBA 2048; every partition is 1 MiB aligned.
- `just build` must never rewrite p4 of an existing image whose partition table matches. It recreates p4 only for a new image or `just sd-reset`. On a table mismatch it fails with a message that names `just sd-reset`.
- Boot argument: `hatos.root=/dev/mmcblk0p2`. Without it, or if the device fails to mount, PID 1 continues from the initramfs into `console.target` (recovery).
- Initramfs contains only: `/init` (hatos-init), `/bin/hatos-console`, `/bin/hatos-shell`, `/bin/brush`, `/bin/coreutils` + applet links, and recovery units (`console.target`, `console.service`).
- Root layout: `/usr/bin` holds all binaries, `/bin` → `usr/bin`, `/sbin/init` → `../usr/bin/hatos-init`, `/etc/hatos/units`, `/etc/fstab`, `/root` → `home/root`.
- Persistent mounts (from `/etc/fstab`): p4 at `/data`; binds `/data/home`→`/home`, `/data/var`→`/var`, `/data/usr-local`→`/usr/local`, `/data/etc-local`→`/etc/local`; tmpfs `/tmp` (`mode=1777,size=256m`); p1 at `/boot` (`nofail`); p3 swap.
- `HOME=/root` for Console and SSH sessions (previously `/`). `USER=hatos` is unchanged.
- Guest crates stay C-free and static (`just check-no-c` includes `hatos-mount`). `hatos-image` is host-only and is excluded from the guest build, like `hatos-logd`.
- Unsafe code only inside `#[expect(unsafe_code, reason = "…")]` items with `// SAFETY:` comments (workspace lint).
- Linux submodule untouched. Kernel changes go only in `config/qemu-pi3.config`.

## Review Focus

1. **Unclean shutdown** (QEMU window closed): after `sync`, the next boot mounts p2/p4 and the data is intact. Covered by the `smoke-storage` hard-kill step (Task 5).
2. **SD card missing or slow to appear:** PID 1 waits at most 10 s for the device, then boots recovery instead of hanging. Covered by `wait_for_device_times_out` (Task 3) and the `smoke` boot without a drive (Task 5).
3. **Rebuild with user data present:** files in `/home` survive `hatos-image build`. A changed layout is refused, not silently wiped. Covered by `update_preserves_data_partition` and `mismatched_table_is_refused` (Task 1).
4. **`storage.service` restarted, or fstab applied twice:** already-mounted targets are skipped, not stacked. Covered by `already_mounted_targets_are_skipped` (Task 2).
5. **Fresh or old data partition missing bind sources:** they are created before binding. Covered by `missing_bind_sources_are_created` (Task 2).

---

### Task 1: `hatos-image` host crate (layout, MBR, FAT, swap, ext4, update)

**Files:**
- Create: `crates/hatos-image/{Cargo.toml,README.md,src/lib.rs,src/mbr.rs,src/swap.rs,src/fat.rs,src/rootfs.rs,src/main.rs}`
- Modify: `scripts/build-qemu.sh` (add `--exclude hatos-image` to the guest `cargo build`), `justfile` (`check` is workspace-wide, so no change is needed there)

**Interfaces:**
- Produces (lib):
  - `pub enum PartKind { Fat32Lba, Linux, LinuxSwap }` (MBR types 0x0C, 0x83, 0x82)
  - `pub struct Partition { pub start_lba: u64, pub sectors: u64, pub kind: PartKind }`
  - `pub fn layout(image_bytes: u64) -> io::Result<[Partition; 4]>`: errors if the image is not a power of two or is smaller than boot+root+swap+1 GiB
  - `pub fn encode_mbr(parts: &[Partition; 4], disk_id: u32) -> [u8; 512]`, `pub fn decode_mbr(sector: &[u8; 512]) -> Option<[Partition; 4]>`
  - `pub fn swap_header(bytes: u64, label: &str, uuid: [u8; 16]) -> Vec<u8>`: the first 4096 bytes. Version 1, `last_page = bytes/4096 - 1`, `SWAPSPACE2` at offset 4086, label at 1052.
  - `pub fn write_fat(out: &Path, bytes: u64, label: &str, files: &[(String, PathBuf)]) -> io::Result<()>` (via the `fatfs` crate)
  - `pub fn list_to_tar(list: &Path, out: &Path) -> io::Result<()>`: converts gen_init_cpio list lines (`dir`, `file`, `slink`; `nod` is skipped) to a tar with each line's mode and uid/gid
  - `pub fn make_ext4(tar: &Path, out: &Path, bytes: u64, label: &str) -> io::Result<()>`: runs `mke2fs -q -F -t ext4 -L label -d tar out <size>k`. It first checks the `mke2fs -V` version is ≥ 1.47.1, and otherwise returns an error naming that requirement.
  - `pub enum Outcome { Created, Updated }`
  - `pub fn install(image: &Path, size: u64, boot: &Path, root: &Path, swap: &Path, data: Option<&Path>, reset: bool) -> io::Result<Outcome>`: for each partition image, punch a hole over the partition range (`fallocate(PUNCH_HOLE|KEEP_SIZE)`), then copy only its nonzero 64 KiB blocks. When `data` is `None` and the table matches, p4 is untouched.
- Produces (CLI): `hatos-image build --image PATH --rootfs-list PATH --data-list PATH --boot NAME=PATH... [--reset]`. It prints `HATOS image created` or `HATOS image updated (data partition kept)`.

- [ ] **Step 1: Write the failing tests** in `src/lib.rs` `#[cfg(test)]`, using the repo's `positive`/`negative`/`robustness` modules:
  - `layout_of_32_gib_matches_spec`: p1 start 2048 and 256 MiB long; p2 8 GiB; p3 1 GiB; p4 ends at the last 1 MiB boundary ≤ 32 GiB; kinds are 0x0C/0x83/0x82/0x83.
  - `mbr_round_trips` (`decode(encode(x)) == x`, bytes 510..512 == `55 AA`); `garbage_sector_decodes_to_none`.
  - `non_power_of_two_size_is_rejected`; `too_small_image_is_rejected`.
  - `swap_header_has_signature_and_last_page` (for 1 GiB: `last_page == 262143`, bytes 4086..4096 == `b"SWAPSPACE2"`).
  - `list_to_tar_sets_root_ownership_and_modes` (a list with `dir /etc 755 0 0`, `file /etc/x <tmp> 600 0 0`, `slink /bin usr/bin 777 0 0`, `nod /dev/console …`; the tar has 3 entries, uid 0, mode 0o600 on x, symlink target `usr/bin`).
  - `fat_contains_files` (read back with `fatfs`).
  - `update_preserves_data_partition`: use a small test layout through a `#[cfg(test)]`-visible `install_with_layout(..)` that `install` wraps. Fill p4 with `0xAB`, run an update with `data: None`, and p4 is still `0xAB` while p2 equals the new content.
  - `mismatched_table_is_refused`: an existing image with a different table and `reset=false` gives an error whose text contains `just sd-reset`, and the file is unchanged.
  - `stale_bytes_in_rewritten_partition_are_zeroed`: p2 previously held `0xFF`, and the new p2 image is all zero except block 0, so every byte after block 0 reads zero.
- [ ] **Step 2:** Run `cargo nextest run -p hatos-image`. Expected: compile failure, then FAIL.
- [ ] **Step 3:** Implement the interfaces above. Add the `hatos-image` dependencies `fatfs`, `tar`, and `libc` (for `fallocate`), with `publish = false` and the workspace lints.
- [ ] **Step 4:** Run `cargo nextest run -p hatos-image && cargo clippy -p hatos-image --all-targets -- -D warnings`. Expected: PASS, with no warnings.
- [ ] **Step 5:** Write `crates/hatos-image/README.md` (purpose, CLI, host requirement `mke2fs ≥ 1.47.1`), then commit: `feat(image): add host SD image builder with data-preserving updates`.

### Task 2: `hatos-mount` guest crate (fstab → mounts and swap)

**Files:**
- Create: `crates/hatos-mount/{Cargo.toml,README.md,src/lib.rs,src/platform.rs,src/main.rs}`
- Modify: `justfile` (`check-no-c` list: add `hatos-mount`)

**Interfaces:**
- Produces:
  - `pub struct Entry { pub spec: String, pub target: PathBuf, pub fstype: String, pub flags: libc::c_ulong, pub data: String, pub nofail: bool }`: `fstype == "swap"` means swapon `spec`; `flags & MS_BIND` means a bind mount.
  - `pub struct ParseError { pub line: usize, pub message: String }` (Display: `fstab line {line}: {message}`)
  - `pub fn parse(text: &str) -> Result<Vec<Entry>, ParseError>`: whitespace-separated fields, 4 to 6 per line; `#` comments and blank lines ignored. Options map as follows: `defaults` and `rw` set no flag; `ro`→`MS_RDONLY`, `noatime`→`MS_NOATIME`, `nosuid`, `nodev`, `noexec`, `bind`→`MS_BIND`, and `nofail` sets `nofail`. Any other option is appended to `data`, comma-joined, in order.
  - `pub trait Platform { fn is_mounted(&self, target: &Path) -> bool; fn mkdir_all(&mut self, path: &Path) -> io::Result<()>; fn mount(&mut self, entry: &Entry) -> io::Result<()>; fn swapon(&mut self, device: &Path) -> io::Result<()>; fn swap_active(&self, device: &Path) -> bool; }`
  - `pub fn apply(entries: &[Entry], platform: &mut impl Platform, log: &mut impl io::Write) -> io::Result<()>`: processes entries in order. A skipped entry logs `HATOS mount: {target} already mounted`. Before a bind it creates the source and target directories; before other mounts it creates the target. A `nofail` failure logs `HATOS mount: {target} skipped: {error}` and continues. Any other failure returns `Err` immediately.
  - `platform.rs`: `LinuxPlatform`, using `/proc/self/mountinfo` field 5 for `is_mounted`, `/proc/swaps` for `swap_active`, and `libc::mount`/`libc::swapon` with `SAFETY` comments.
  - Binary: `hatos-mount [FSTAB]` (default `/etc/fstab`). It exits 1 and prints the error on a parse or required-mount failure, and exits 0 otherwise.

- [ ] **Step 1: Write the failing tests** (fake `Platform` recording calls):
  - `parses_the_shipped_fstab`: parse `config/fstab` (created in Task 4; write it now with the Global Constraints entries). It yields 8 entries in order. `/boot` has `nofail`, `/tmp` has data `mode=1777,size=256m`, and `/home` has `MS_BIND`.
  - `comments_blank_lines_and_tabs_are_ignored`; `unknown_options_become_mount_data`.
  - `malformed_line_reports_its_number` (a line with 2 fields at line 3 gives `line == 3`).
  - `already_mounted_targets_are_skipped` (no mount call; a log line is present). `active_swap_is_not_enabled_again`.
  - `missing_bind_sources_are_created` (mkdir is called for the source and the target before the mount).
  - `nofail_failure_continues_required_failure_stops` (the failing `/boot` is skipped and the later entries are mounted; a failing `/data` returns `Err` and the later entries are not attempted).
- [ ] **Step 2:** Run `cargo nextest run -p hatos-mount`. Expected: FAIL.
- [ ] **Step 3:** Implement. Dependencies: `libc` only.
- [ ] **Step 4:** Run `cargo nextest run -p hatos-mount && just check-no-c`. Expected: PASS. The no-C output lists `hatos-mount`.
- [ ] **Step 5:** Write the README, then commit: `feat(mount): add fstab mounter for persistent storage`.

### Task 3: PID 1 switch-root stage and clean unmount at poweroff

**Files:**
- Modify: `crates/hatos-init/src/main.rs` (boot flow), `crates/hatos-init/src/process.rs` (poweroff)
- Create: `crates/hatos-init/src/root.rs`

**Interfaces:**
- Produces (in `root.rs`):
  - `pub enum Stage { Initramfs, SwitchedRoot }`; `pub fn stage(args: impl IntoIterator<Item = String>) -> Stage`: `SwitchedRoot` if any argument is `--switched-root`.
  - `pub fn root_device(cmdline: &str) -> Option<&str>`: the value of `hatos.root=` (reuses `boot_option`, which moves into `root.rs` or stays `pub(crate)` in main).
  - `pub fn wait_for_device(path: &Path, timeout: Duration, exists: impl Fn(&Path) -> bool, sleep: impl FnMut(Duration)) -> bool`: polls every 100 ms.
  - `pub fn switch_root(device: &Path) -> io::Error` (platform, never returns on success): `mkdir /sysroot`; mount `device` at `/sysroot` as ext4 with `MS_NOATIME`; `MS_MOVE` each of `/dev`, `/proc`, `/sys`, `/run` to `/sysroot/…`; `chdir("/sysroot")`; `mount(".", "/", MS_MOVE)`; `chroot(".")`; `chdir("/")`; `execv("/sbin/init", ["/sbin/init", "--switched-root"])`.
  - `pub fn unmount_order(mountinfo: &str) -> Vec<PathBuf>`: mount points in reverse order, excluding `/`, `/proc`, `/sys`, `/dev`, `/dev/pts`, `/run`, and anything below `/proc` or `/sys`.
- Boot flow in `run()`: if `stage == Initramfs`, mount the virtual filesystems. Then, if a `root_device` is set, wait up to 10 s and call `switch_root`. On a timeout or error, print `HATOS root {device} unavailable: {reason}; starting recovery` and continue with the initramfs units. If `stage == SwitchedRoot`, skip the virtual mounts and switch. Then continue as today: bind the control socket and load `/etc/hatos/units`.
- `process::poweroff`: `sync`, then (best effort, errors ignored) unmount each path in `unmount_order(/proc/self/mountinfo)`, remount `/` read-only (`MS_REMOUNT|MS_RDONLY`), `sync`, then `reboot`. Extend `poweroff_with` with a closure for the unmount phase, so the existing test style still applies.

- [ ] **Step 1: Write the failing tests:**
  - `switched_root_flag_selects_stage` (`["/sbin/init","--switched-root"]` → `SwitchedRoot`; `["/init"]` → `Initramfs`).
  - `root_device_is_read_from_cmdline`; `lookalike_root_option_is_ignored` (`xhatos.root=/dev/x` → `None`).
  - `wait_for_device_returns_when_it_appears` (it appears on the 3rd poll, so `true` after 2 sleeps).
  - `wait_for_device_times_out` (never appears within 10 s: `false`, total slept ≥ 10 s, and the poll count is bounded at about 100).
  - `unmount_order_is_reverse_and_skips_kernel_mounts` (sample mountinfo containing `/`, `/proc`, `/data`, `/home`, `/tmp`, `/sys/kernel/debug` gives `[/tmp, /home, /data]`).
  - `poweroff_unmounts_between_syncs` (call order `sync, unmount, sync, reboot`).
- [ ] **Step 2:** Run `cargo nextest run -p hatos-init`. Expected: FAIL.
- [ ] **Step 3:** Implement `root.rs` and the flow changes. Unsafe syscalls go in one `#[expect(unsafe_code)]` platform module, matching the style in `main.rs`.
- [ ] **Step 4:** Run `cargo nextest run -p hatos-init && cargo clippy -p hatos-init --all-targets -- -D warnings`. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(init): switch root to the SD card and unmount cleanly at poweroff`.

### Task 4: Image build integration, units, fstab, kernel config, HOME

**Files:**
- Modify: `config/qemu-pi3.config` (replace `# CONFIG_BLOCK is not set` with `CONFIG_BLOCK=y`; add `CONFIG_MMC=y CONFIG_MMC_BLOCK=y CONFIG_MMC_BCM2835=y CONFIG_MMC_SDHCI=y CONFIG_MMC_SDHCI_PLTFM=y CONFIG_MMC_SDHCI_IPROC=y CONFIG_DMADEVICES=y CONFIG_DMA_BCM2835=y CONFIG_PINCTRL_BCM2835=y CONFIG_MSDOS_PARTITION=y CONFIG_PARTITION_ADVANCED=y CONFIG_EXT4_FS=y CONFIG_VFAT_FS=y CONFIG_FAT_DEFAULT_UTF8=y CONFIG_NLS_CODEPAGE_437=y CONFIG_NLS_ISO8859_1=y CONFIG_NLS_UTF8=y CONFIG_SWAP=y`)
- Create: `config/fstab`, `config/cmdline.txt` (`console=tty1 rdinit=/init hatos.root=/dev/mmcblk0p2 hatos.target=graphical.target`, for the later physical-Pi boot), `config/units/storage.service`, `config/units-initramfs/{console.target,console.service}`
- Modify: `config/units/multi-user.target`, `config/units/{compositor,console,sshd,network}.service`; `crates/hatos-service/src/unit.rs` tests; `scripts/build-qemu.sh`; `justfile`; `crates/hatos-sshd/src/process.rs:23,195`; `crates/hatos-ui/src/terminal.rs:77`
- Create: `scripts/hatos_qemu.py` (shared QEMU SD arguments)

**Interfaces:**
- `storage.service`: `kind = "oneshot"`, `restart = "on-failure"`, `exec = ["/usr/bin/hatos-mount", "/etc/fstab"]`. `multi-user.target` requires it. `compositor`, `console`, `sshd`, and `network` gain `requires`/`after = ["storage.service"]`.
- `config/units-initramfs/console.target` requires only `console.service` (the same exec as today).
- `build-qemu.sh` writes `build/initramfs.list` (the minimal set from Global Constraints, units from `config/units-initramfs`), `build/rootfs.list` (every current initramfs entry, with paths moved to `/usr/bin` plus the `bin`/`sbin/init`/`root` links, `/etc/fstab`, mount points `/boot /data /home /var /tmp /usr/local /etc/local /proc /sys /dev /run`, and `/usr/bin/hatos-mount`), and `build/data.list` (at the data partition root: `home/root` mode 700, `var/lib/hatos`, `var/log`, `usr-local`, `etc-local`). It then runs `cargo run --release -p hatos-image -- build --image build/hatos-sd.img --rootfs-list build/rootfs.list --data-list build/data.list --boot Image=… --boot bcm2837-rpi-3-b.dtb=… --boot cmdline.txt=config/cmdline.txt` and passes `--reset` when `HATOS_SD_RESET=1`.
- `scripts/hatos_qemu.py`: `SD_IMAGE = 'build/hatos-sd.img'`; `def sd_args(image=SD_IMAGE, snapshot=True) -> list[str]` returns `['-drive', f'if=sd,format=raw,file={image}' + (',snapshot=on' if snapshot else '')]`; `ROOT_APPEND = 'hatos.root=/dev/mmcblk0p2'`.
- justfile: `boot` and `boot-gui` add `-drive if=sd,format=raw,file=build/hatos-sd.img` (persistent, no snapshot) and `hatos.root=/dev/mmcblk0p2`. A new recipe `sd-reset` runs `HATOS_SD_RESET=1 bash scripts/build-qemu.sh`.
- HOME: `"/root"` in sshd and terminal, with their tests updated.

- [ ] **Step 1: Write the failing tests** in `crates/hatos-service/src/unit.rs`:
  - Update `shipped_units_have_expected_graph`: `multi-user.target` requires `storage.service`, and `storage.service` is a oneshot.
  - `initramfs_units_are_recovery_only` (loading `config/units-initramfs` gives exactly `console.target` + `console.service`).
  - `every_shipped_exec_names_a_workspace_crate` must accept `/usr/bin/` paths.
  - sshd/terminal env tests expect `HOME=/root`.
- [ ] **Step 2:** Run `cargo nextest run -p hatos-service -p hatos-sshd -p hatos-ui`. Expected: FAIL.
- [ ] **Step 3:** Make the unit, config, env, script, and justfile changes listed above.
- [ ] **Step 4:** Run `just check && just build`. Expected: PASS. `build/hatos-sd.img` exists, `ls -ls` shows it as 32 GiB but sparse, and a second `just build` prints `HATOS image updated (data partition kept)`.
- [ ] **Step 5:** Run `just gui`, open Console, and run `cat /proc/mounts; ls /home; echo $HOME`. Expected: `/dev/mmcblk0p2 /`, `/data`, `/home`, `/tmp`, `/boot`, and `/root`. Close the window, run `just boot-gui`, and confirm a file created in `/root` is still there.
- [ ] **Step 6:** Commit: `feat: boot from a partitioned SD image with persistent data`.

### Task 5: Move the smokes to SD boot and add `smoke-storage`

**Files:**
- Modify: `scripts/smoke-{wayland,launcher,ssh,services,hgit,forwarding}.py`, `scripts/restart-gui.py` if it builds args, `scripts/smoke-qemu.py`
- Create: `scripts/smoke-storage.py`; justfile recipe `smoke-storage: build`

**Interfaces:**
- Consumes: `hatos_qemu.sd_args`, `ROOT_APPEND`, `SD_IMAGE` (Task 4); the `hatos-image` CLI (Task 1).
- Each graphical/SSH smoke appends `sd_args()` (snapshot on, so the developer's image is never changed) and adds `ROOT_APPEND` to `-append`.
- `smoke-qemu.py` boots twice. The first boot has no drive and no `hatos.root`, as today. The second has `hatos.root=/dev/mmcblk0p2` but no drive, and must show `starting recovery` and the `hatos> ` prompt within 45 s.
- `smoke-storage.py`:
  1. Copy the image to `build/storage-smoke.img` (`cp --sparse=always`).
  2. Boot it persistent (snapshot off) with SSH. Check that `/proc/mounts` lists `/`, `/data`, `/home`, `/var`, `/usr/local`, `/etc/local`, `/tmp`, and `/boot`, that `/proc/swaps` lists `mmcblk0p3`, and that `$HOME` is `/root`. Write `/root/marker`, write `/usr/local/marker2`, run `hatosctl poweroff`, and wait for QEMU to exit.
  3. Run `hatos-image build` against the copy, without `--reset`.
  4. Boot again. Both markers exist. Write `/root/marker3`, run `sync`, then kill QEMU (SIGKILL).
  5. Boot again. `marker3` exists, and the log contains no `EXT4-fs error`.
  6. Print `PASS: storage layout, swap, persistence across rebuild, poweroff and hard stop`.

- [ ] **Step 1:** Write `smoke-storage.py` and the justfile recipe.
- [ ] **Step 2:** Run `just smoke-storage`. Expected: PASS line.
- [ ] **Step 3:** Update the other smokes. Run `just smoke smoke-wayland smoke-launcher smoke-ssh smoke-services smoke-hgit`. Expected: every one prints PASS. Record the results for the PR body.
- [ ] **Step 4:** Commit: `test: boot smokes from the SD image and verify persistent storage`.

### Task 6: Documentation

**Files:**
- Create: `docs/storage.md` (layout table, boot sequence, recovery, `just sd-reset`, what survives a rebuild and what doesn't, unclean shutdown, no fsck in the guest, the rule that a future layout change must keep or migrate p4, and the physical Pi card size)
- Modify: `README.md` (features, install list: add `e2fsprogs ≥ 1.47.1`; usage: `sd-reset`, `smoke-storage`; "no disk image" line), `docs/architecture.md` (boot diagram, filesystem table, crate table: `hatos-image`, `hatos-mount`), `docs/services.md` (`storage.service`, recovery units), `docs/testing.md` (`smoke-storage`, snapshot smokes), `docs/kernel-build.md` (block/MMC/ext4 config), `docs/getting-started.md`, `docs/troubleshooting.md` (a locked image when two VMs run; the layout-mismatch message), `docs/user-guide.md` (persistent home), `docs/README.md` (index link)

- [ ] **Step 1:** Write and update the docs above. Remove the stale statements: "no persistent guest disk", "initramfs only", and `HOME=/`.
- [ ] **Step 2:** Run `grep -rn "no persistent\|no disk image\|HOME=/\b" README.md docs/`. Expected: no stale hits. Run `just check`. Expected: PASS.
- [ ] **Step 3:** Commit: `docs: document SD card storage, boot, and recovery`.
- [ ] **Step 4:** Push the branch, then open a PR titled "Boot from a partitioned SD card with persistent storage". The body lists the local smoke results from Task 5. Merge once CI passes.
