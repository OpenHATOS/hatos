# Rust Kernel Storage 1a.1: Poweroff, Block Devices and the Mount Table

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give the Rust kernel a guest poweroff that ends QEMU, Linux `kill(-1)`/`kill(0)` semantics, partition block devices with HATOS card detection, and a real mount table (tmpfs anywhere, bind, move, remount, `umount2` with busy rules, `pivot_root`) on stable mount and vnode references, with `/proc/self/mountinfo`. Add the `hatos-kcheck` guest test binary and the shared `hatos_qemu.py` smoke helper that every later gate uses.

**Architecture:** `kernel-core/src/block.rs` (partition views, LRU read cache, card classification) and `kernel-core/src/mount.rs` (mount tree keyed by parent mount and vnode, path walker) are pure and host-tested. `hatos-kernel` moves its VFS onto them without behavior change first, then adds the new mount operations. `crates/hatos-kcheck` runs syscall-level scenarios in the guest and on the host (where Linux validates the checker itself).

**Tech Stack:** Rust 2024, `no_std` + `alloc`; `libc` (`hatos-kcheck`); Python 3 (smokes); QEMU `raspi3b`.

**Plan position:** Plan 1a.1 of 5, PR B1. Shared format, contracts and rulings: `2026-12-04-rust-kernel-storage.md`. Requires plan 1 PR A (`hatos-image` builds the gate's fixture). Next: 1a.2.

## Global Constraints

- All shared constraints in the plan 1a overview apply (poweroff contract, card detection, device numbers, read-only block nodes, ABI constants with first consumers, docs + worklog in every commit, CI host tools).
- **Mount model (finding 8):** a mount is attached to a *parent mount plus a vnode* in the parent's filesystem, never to an absolute path string. Process root, cwd and every directory file descriptor hold a `PathRef { mount: Arc<MountNode>, vnode: VnodeKey }`. `VnodeKey` is `Ino(u64)` for `MemFs` (which gains stable node numbers) and an fs-internal path for synthetic backends (`proc`, `sys`, `dev`, `devpts`, legacy FAT), never an absolute path. Absolute paths exist only for display (`mountinfo`, `getcwd`).
- **Lookup starts at the process root without crossing mounts stacked on that root** (Linux `pivot_root(".", ".")` semantics; the old root stacked on `/` is reached only through `umount2(".", MNT_DETACH)`).
- **Busy rules (finding 3):** `umount2` without `MNT_DETACH` gives `EBUSY` if the mount has child mounts or any `PathRef`/open file references it. `MNT_DETACH` removes the subtree from the namespace at once; each filesystem is finalized when its last reference drops (finalization for ext4 arrives in 1a.4; here it frees `MemFs` memory).
- `hatos-kcheck` is a guest crate: C-free, static musl, added to `just check-no-c` and to the Rust and Linux full initramfs lists, never to the minimal boot initramfs (plan 1 Task 6). Its output lines are `KCHECK {scenario} {step} ok|FAIL {detail}` and a final `KCHECK {scenario} PASS` with exit status 0.
- Before refactoring the VFS, Task 4 records a baseline of every existing Rust QEMU smoke; the same list must pass after Tasks 4, 5 and 6.

## Review Focus

1. **QEMU exits on guest poweroff, and no halt-only fallback hides a failure.** → `pm_rsts_partition_63_is_0x555`, the Task 1 QEMU check, every gate's `expect_guest_poweroff`.
2. **`kill(-1)` reaches every process except PID 1 and the caller.** → `kill_minus_one_targets_all_but_init_and_caller` (`kernel-core`), `KCHECK signals` in the gate.
3. **Legacy cards keep `/data`; only a real HATOS card is claimed.** → `classify_*` tests (Task 2), `just smoke-rust-storage`.
4. **Covered descendants and retained directory fds** behave as on Linux after stacking, move and detach. → `stacked_mount_hides_lower_descendants`, `dir_ref_survives_move_and_detach`, `KCHECK mount-semantics` run on the host (Linux) and in the gate.
5. **No regression from the VFS migration.** → the baseline smoke list before and after Tasks 4–6.

---

### Task 1: Poweroff that ends QEMU, `kill(-1)`/`kill(0)`, `hatos-kcheck`, `hatos_qemu.py`

**Files:**
- Create: `kernel/crates/kernel-core/src/power.rs`, `kernel/crates/kernel-core/src/signal.rs`, `crates/hatos-kcheck/{Cargo.toml,README.md,src/main.rs,src/lib.rs,src/signals.rs,src/report.rs}`, `scripts/hatos_qemu.py`
- Modify: `kernel/crates/kernel-core/src/lib.rs`, `kernel/crates/hatos-kernel/src/drivers/watchdog.rs` (`poweroff()`), `kernel/crates/hatos-kernel/src/syscall/mod.rs` (`REBOOT` arm), `kernel/crates/hatos-kernel/src/sched/mod.rs` (`kill`), `Cargo.toml` (workspace member), `Cargo.lock`, `justfile` (`check-no-c` list), `scripts/build-rust-kernel.sh` (add `-p hatos-kcheck -p hatos-mount` to `guest_packages`; `file /bin/hatos-kcheck` and `file /bin/hatos-mount` in the list; a guest-tools fingerprint, below), `scripts/build-qemu.sh` (same two binaries), `scripts/guest-tools.sh` (write `build/guest-tools/.fingerprint`), `.github/workflows/ci.yml` and `.github/workflows/sonarcloud.yml` (`e2fsprogs`, then `mke2fs -V`), `docs/kernel-build.md`, `docs/testing.md`, `docs/architecture.md` (crate row), `worklog.md`

**Interfaces (Produces):**
- `power::pm_rsts_for_partition(part: u8) -> u32` (partition bits spread over `RSTS` bits 0, 2, 4, 6, 8, 10, as Linux `bcm2835_wdt`); `watchdog::poweroff() -> !` reads `PM_RSTS` and writes it back with `PM_PASSWORD | pm_rsts_for_partition(63)` ORed in (as Linux `bcm2835_power_off` does), then fires the watchdog like `reboot()`. QEMU's `bcm2835_powermgt` turns this into a guest shutdown.
- `REBOOT` arm: `LINUX_REBOOT_CMD_POWER_OFF` → log `HATOS-kernel: powering off`, `watchdog::poweroff()`. `RESTART`/`RESTART2` → `reboot()` as today. `HALT` → `halt_forever` as today. (Storage teardown is added to all three in 1a.4.)
- `signal::kill_targets(target: i32, caller: u32, tasks: &[(pid, pgid, is_zombie)]) -> Result<Vec<u32>, i64>`: `target > 0` that pid; `0` the caller's process group; `-1` every live task except PID 1 and the caller; `< -1` that group; `ESRCH` when empty. `sched::kill` uses it. PID 1 never receives a signal from `kill(-1)`.
- `hatos-kcheck {signals|mount-semantics|fs-semantics DIR|hold-open PATH|mem-stress --mib N|swap-check}` (scenarios beyond `signals` and `mount-semantics` are added by the sub-plan that first needs them). `signals`: forks three children in a new process group and one outside it; `kill(0, SIGTERM)` reaches only the group; `kill(-1, SIGTERM)` reaches the rest and not the caller. Scenario logic sits behind a `Sys` trait so host tests cover it with fakes and, where unprivileged, with real Linux.
- `scripts/hatos_qemu.py`: `ROOT`; `kernel_args(kernel: str, initramfs: str = "test") -> list[str]` (`-kernel`/`-dtb`, and `-initrd` with the full test initramfs: today `build/rust-kernel/initramfs.cpio`, which the Rust kernel prefers over its embedded archive, logging `vfs: using external initrd`); `sd_args(image: str, snapshot: bool) -> list[str]` (`snapshot` has no default, so every caller decides, finding 12); `class GuestShell` (starts `brush` at the prompt, `export HOME=/root PATH=/bin`, then `run(cmd, timeout) -> (rc, output)` by appending `; echo @@rc=$?@@` and stripping the echoed command); `expect_guest_poweroff(proc, log, timeout=10)` (requires the `HATOS-kernel: powering off` line, then QEMU exit status 0 within `timeout`); `build_fixture(out: Path, root_lines: list[str], layout_lines: list[str], boot: Path, data_label: str = "hatos-data") -> None` (writes a fully specified gen_init_cpio root list and a data layout file under `build/fixtures/`, including the source files they name, and runs `cargo run --locked --release -p hatos-image -- build --image out --rootfs-list … --data-layout … --data-label … --boot Image=<boot>`).
- `guest-tools.sh` writes a fingerprint (the sha256 of the pinned tool versions and the `coreutils_applets` list); `build-rust-kernel.sh` reinstalls guest tools when the fingerprint differs, not only when a binary is missing (finding 13).

- [ ] **Step 1: Write the failing tests:** `kernel-core`: `pm_rsts_partition_63_is_0x555`, `kill_minus_one_targets_all_but_init_and_caller`, `kill_zero_targets_callers_group`, `kill_unknown_target_is_esrch`. `hatos-kcheck` (host, `cargo nextest run -p hatos-kcheck`): `report_lines_are_tagged`, `signals_scenario_passes_on_linux` (real fork/kill on the host, unprivileged), `signals_scenario_reports_a_missed_target` (fake `Sys`).
- [ ] **Step 2:** Run `just check-kernel && cargo nextest run -p hatos-kcheck`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `just check && just check-no-c && just build-rust-kernel`. Then boot with `just boot-rust-kernel`, enter `brush`, run `/bin/hatos-kcheck signals` (expected `KCHECK signals PASS`) and `hatosctl poweroff`. Expected: `HATOS-kernel: powering off`, then QEMU exits with status 0 within 10 s; record the time in the worklog. **If QEMU does not exit, stop here**, record the QEMU version and the `PM_RSTS` value written, and report to the owner; do not add a halt-only fallback. Linux fallback: `just build-linux && just smoke-linux` (the initramfs gained two binaries).
- [ ] **Step 5:** Document poweroff on QEMU and on the Pi (partition 63 halts the Pi as before), the `kill` semantics, `hatos-kcheck`, and `hatos_qemu.py` in `docs/kernel-build.md`, `docs/testing.md` and `docs/architecture.md`. Append a worklog entry. Commit: `feat(kernel): power QEMU off, broadcast kill, and add the hatos-kcheck guest checker`.

### Task 2: Block layer, HATOS card detection, block nodes and `/proc`/`/sys` block files

**Files:**
- Create: `kernel/crates/kernel-core/src/block.rs`, `kernel/crates/kernel-core/src/procfs.rs`
- Modify: `kernel/crates/kernel-core/src/{lib.rs,fat32.rs}` (move `BlockDevice`, `SECTOR_SIZE`, `MbrPartition`, `parse_mbr` to `block.rs`; re-export from `fat32`), `kernel/crates/hatos-kernel/src/drivers/sdhost.rs`, `kernel/crates/hatos-kernel/src/vfs/mod.rs` (block nodes, `/proc/partitions`, `/sys/class/block`), `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces):**
- `block::read_bytes`/`write_bytes` (partial-sector read-modify-write); `PartitionDevice<D> { inner, start_lba, sectors }` (`-EIO` past the end, no inner call); `ReadCache<D>`: LRU of clean sectors; a write goes to `inner` first and updates the cached copy only on success. (No write-back: the journal in 1a.3 owns write ordering.)
- `block::classify(parts: &[MbrPartition], p2_label: impl FnOnce() -> Option<String>) -> CardLayout { Hatos, Legacy, Empty }` (overview rule; `p2_label` is read only when the types match).
- `sdhost.rs`: `static DISK: SpinLock<Option<ReadCache<SdHostDevice>>>` (8192 sectors); `SdPartition { index, start_lba, sectors }: BlockDevice`; `whole_disk()`, `partitions()`. `init()` logs `sdhost: HATOS card (MBR 0C/83/82/83, p2 label hatos-root); /data auto-mount skipped` for `Hatos`, and runs today's FAT32 auto-mount for `Legacy`. `/proc/storage` keeps its lines and adds `partitions=N layout={hatos|legacy}`.
- `procfs::partitions_text`, `procfs::sys_block_dev_text`, `procfs::makedev(179, n)`; `/proc/partitions`, `/sys/class/block/{mmcblk0,mmcblk0pN}/{dev,size,partition}`, `/dev/mmcblk0` and `/dev/mmcblk0p1`…`p4` (`S_IFBLK|0600`, `st_rdev` 179:N; read and `lseek` only, `EACCES` for write access). `ENOTBLK = 15` and `EACCES` use land here.

- [ ] **Step 1: Write the failing tests** (`block::tests`, `procfs::tests`, RAM-disk `BlockDevice`): `partition_view_offsets_and_bounds`; `read_bytes_and_write_bytes_span_sectors`; `cache_hits_after_first_read`; `cache_write_goes_to_inner_first`; `failed_write_leaves_cache_unchanged`; `cache_evicts_least_recently_used`; `classify_hatos_card_requires_types_and_label`; `classify_mixed_fat_and_linux_card_is_legacy` (FAT32 p1 plus one unrelated 0x83 partition, finding 18); `classify_hatos_types_with_wrong_label_is_legacy`; `legacy_fat_card_still_auto_mounts` (through `classify` and `Fat32Fs::mount`, not `Fat32Fs::mount` alone); `partitions_text_matches_linux`; `sys_block_dev_and_size_text`; `block_dev_encoding_matches_musl_makedev` (179:2 → `0xB302`).
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement. `SdHostDevice` stays the only type that touches registers.
- [ ] **Step 4:** Run `just check-kernel && just build-rust-kernel && just smoke-rust-storage`. Expected: PASS, and the storage smoke's stable assertion `mounted=true driver=bcm2835-sdhost` in `/proc/storage` still holds (finding 19: no serial-log substring). Linux fallback: `git diff --stat` shows only `kernel/`, `docs/`, `worklog.md`.
- [ ] **Step 5:** Document the block layer, the card rule and the block nodes in `docs/kernel-build.md`; append a worklog entry. Commit: `feat(kernel): add partition block devices and HATOS card detection`.

### Task 3: Mount tree and path walker (`kernel-core`)

**Files:**
- Create: `kernel/crates/kernel-core/src/mount.rs`
- Modify: `kernel/crates/kernel-core/src/lib.rs`, `kernel/crates/kernel-core/src/vfs.rs` (`MemFs` gains `NodeId` and `lookup_child(dir, name)`, `node_kind`, `readlink_node`; path functions become wrappers), `kernel/crates/kernel-core/src/abi.rs` (`MS_RDONLY`, `MS_NOSUID`, `MS_NODEV`, `MS_NOEXEC`, `MS_REMOUNT`, `MS_NOATIME`, `MS_BIND`, `MS_MOVE`, `MS_REC`, `MNT_DETACH`, `MNT_FORCE`; their consumer is this module), `worklog.md`

**Interfaces (Produces):**
- `FsId(u32)`, `MountId(u32)`, `MountFlags` (`RDONLY`, `NOSUID`, `NODEV`, `NOEXEC`, `NOATIME`), `VnodeKey { Ino(u64), Path(String) }`.
- `MountTree`: mounts `{ id, parent: Option<MountId>, at: VnodeKey /* in parent fs */, fs, root: VnodeKey, flags, fstype, source, super_options }`, children indexed by `(parent, at)` with a stack per key. Operations: `new(root_fs, root_vnode, …)`, `attach(parent, at, fs, root, flags, …) -> MountId`, `bind(src: Loc, dst: Loc, recursive: bool, flags) -> MountId`, `move_mount(m, dst: Loc) -> Result` (`EINVAL` if `dst` is inside `m`), `remount(m, flags)`, `umount(m, detach: bool, refs: impl Fn(MountId) -> usize) -> Result<Vec<FsId>, i64>` (busy rules; returns filesystems with no remaining mount), `pivot_dot(new_root: MountId) -> Result` (the new root becomes the namespace root; the old root is stacked on the new root's root vnode), `path_of(m, vnode) -> String`, `mountinfo(dev_of) -> String`, `mounts() -> String` (escapes `\040 \011 \012 \134`).
- `Loc { mount: MountId, vnode: VnodeKey }`; `pub trait FsQuery { fn lookup(&mut self, fs, dir: &VnodeKey, name) -> Result<VnodeKey, i64>; fn kind(&mut self, fs, v: &VnodeKey) -> Result<NodeKind, i64>; fn readlink(&mut self, fs, v: &VnodeKey) -> Result<String, i64>; fn parent(&mut self, fs, v: &VnodeKey) -> Result<VnodeKey, i64>; }`.
- `walk(tree, root: &Loc, cwd: &Loc, path, follow_last, q) -> Result<Loc, i64>`: component walk; entering a vnode that has mounts attached enters the top of the stack; the starting root is never crossed; `..` at a mount root goes to the parent mount's `at`; `..` at the process root stays; more than 40 symlinks gives `ELOOP`, a non-directory in the middle `ENOTDIR`, empty path `ENOENT`.

- [ ] **Step 1: Write the failing tests** (`mount::tests`, fake `FsQuery`): `walk_enters_the_top_mount`; `stacked_mount_hides_lower_descendants` (a tmpfs stacked on `/a` hides a mount attached at `/a/b` of the lower filesystem); `bind_resolves_into_the_source_subtree`; `bind_of_a_path_inside_a_bind_translates_root`; `recursive_bind_copies_child_mounts`; `move_mount_carries_children`; `move_into_itself_is_einval`; `umount_with_children_is_ebusy`; `umount_with_references_is_ebusy`; `detach_removes_subtree_and_returns_unreferenced_fs`; `dir_ref_survives_move_and_detach` (a `Loc` taken before resolves `x` relative to the same vnode afterwards); `pivot_then_detach_releases_old_root`; `walk_from_root_ignores_mount_stacked_on_root`; `walk_follows_symlinks_across_mounts`; `walk_dotdot_leaves_a_mount`; `symlink_loop_is_eloop`; `file_in_the_middle_is_enotdir`; `mountinfo_matches_linux_format`; `mountinfo_escapes_spaces`; `proc_mounts_format`; and in `vfs::tests` `memfs_node_ids_are_stable_across_rename`.
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement (pure data structures; no locking inside `kernel-core`).
- [ ] **Step 4:** Run `just check-kernel && just build-rust-kernel && just smoke-rust-kernel` (not wired in yet). Linux fallback: `git diff --stat` shows only `kernel/`, `worklog.md`.
- [ ] **Step 5:** Append a worklog entry. Commit: `feat(kernel): add a host-tested mount tree and path walker`.

### Task 4: VFS on the mount tree, no behavior change

**Files:**
- Modify: `kernel/crates/hatos-kernel/src/vfs/mod.rs` (split into `vfs/{mod.rs,backend.rs,proc.rs,sys.rs,dev.rs}`), `kernel/crates/hatos-kernel/src/syscall/fs.rs`, `kernel/crates/hatos-kernel/src/sched/mod.rs` (root and cwd become `PathRef`), `kernel/crates/hatos-kernel/src/drivers/sdhost.rs` (legacy `/data` becomes a mount record), `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces):**
- `enum Backend { Mem(MemFs), LegacyFat, Proc, Sys, Dev, DevPts }` in `BTreeMap<FsId, Arc<BackendCell>>` beside `MountTree` in `VfsState`; `classify`, `MountPoint`, `MountedFs` and `strip_data_path` are removed.
- `PathRef { mount: Arc<MountNode>, vnode }`; tasks hold `root: PathRef`, `cwd: PathRef`; `FileObject::{MemFile, FatFile, Dir}` hold a `PathRef` (the `Arc` keeps the mount and filesystem alive, finding 8); `getcwd` uses `path_of`.
- `read_file_bytes` (exec and Wi-Fi firmware) resolves through the walker.

- [ ] **Step 1: Record the baseline:** run `just build-rust-kernel && just smoke-rust-kernel && just smoke-rust-ssh && just smoke-rust-gui && just smoke-rust-hid && just smoke-rust-audio && just smoke-rust-video && just smoke-rust-storage && just smoke-uartboot` and save the PASS lines in the worklog entry. Write the failing host test `fs_identity_is_kept_by_open_files` (`mount::tests`: a fake reference count keeps a detached filesystem in the returned set until released).
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Refactor with the existing mounts only (`/`, `/run`, `/proc`, `/sys`, `/dev`, `/dev/pts`, legacy `/data`).
- [ ] **Step 4:** Run `just check-kernel && just build-rust-kernel` and the baseline list again. Expected: the same PASS lines. Linux fallback: `git diff --stat` shows only `kernel/`, `docs/`, `worklog.md`.
- [ ] **Step 5:** Document the VFS model in `docs/kernel-build.md`; append a worklog entry with both baseline runs. Commit: `refactor(kernel): move the VFS onto the mount tree`.

### Task 5: New mount operations, `umount2`, `pivot_root`, `mountinfo`

**Files:**
- Modify: `kernel/crates/kernel-core/src/abi.rs` (`UMOUNT2 = 39`, `PIVOT_ROOT = 41`, `CHROOT = 51`, `EROFS = 30`; first consumers here), `kernel/crates/hatos-kernel/src/syscall/{mod.rs,fs.rs}` (dispatch arms for these three syscalls start here), `kernel/crates/hatos-kernel/src/vfs/*`, `crates/hatos-kcheck/src/{mount_semantics.rs,fs_semantics.rs}`, `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces):**
- `mount(2)`: `proc`, `sysfs`, `devtmpfs`, `devpts` as records (one shared backend each); `tmpfs` at any directory (`size=` cap, default 64 MiB; `mode=`); `MS_BIND` (with `MS_REC` copying child mounts); `MS_MOVE`; `MS_REMOUNT` (flags; `MS_REMOUNT|MS_BIND` per-mount flags); any other fstype `ENODEV` (ext4 arrives in 1a.2; `vfat` stays refused).
- `umount2(target, flags)`: busy rules from Global Constraints; `MNT_FORCE` is treated as plain.
- `pivot_root(new, put_old)`: only `new == put_old == "."` with cwd the root of a mount (`EINVAL` otherwise); every task whose root or cwd is the old root's root moves to the new root (Linux `chroot_fs_refs`).
- `chroot`: `ENOSYS` without the `unimplemented` log line.
- `EROFS` for every modifying operation through a read-only mount; `MS_NOEXEC` makes `execve` give `EACCES`.
- `/proc/self/mountinfo`, `/proc/<own pid>/mountinfo`, `/proc/mounts`, `/proc/self/mounts`.
- `hatos-kcheck mount-semantics`: under a scratch tmpfs, checks stacking hides lower descendants, bind and recursive bind, move with children, `EBUSY` with an open fd and with a cwd inside, detach then relative access through a directory fd retained from before, remount read-only giving `EROFS`, `MS_NOEXEC`, and moving a tmpfs that holds a devpts instance while `/dev/ptmx` opens still work. `hatos-kcheck fs-semantics DIR`: truncate, append, offsets shared through `dup` and `fork`, `chmod`, `utimensat` (when available, else reported `skip`), rename within and across directories, `EXDEV` across filesystems, `EROFS` on a read-only path given by `--ro`.

- [ ] **Step 1: Write the failing tests:** host `hatos-kcheck`: `mount_semantics_logic_with_fake_sys` (every step's pass and fail branch), `fs_semantics_pass_on_host_tmpdir` (real Linux on the host, so the checker is validated against the reference kernel), `fs_semantics_reports_wrong_offset_with_fake_sys`. `kernel-core`: covered by Task 3.
- [ ] **Step 2:** Run `cargo nextest run -p hatos-kcheck`. Expected: FAIL.
- [ ] **Step 3:** Implement the kernel side and the scenarios.
- [ ] **Step 4:** Run `just check && just check-kernel && just build-rust-kernel`, then the baseline list from Task 4. Expected: all PASS. Linux fallback: `just build-linux && just smoke-linux`.
- [ ] **Step 5:** Document mount types, flags, busy rules, `pivot_root`, `chroot` in `docs/kernel-build.md`; append a worklog entry. Commit: `feat(kernel): add tmpfs, bind, move, remount, umount2 and pivot_root`.

### Task 6: QEMU gate `smoke-rust-vfs`, docs, PR B1

**Files:**
- Create: `scripts/smoke-rust-vfs.py`
- Modify: `justfile` (`smoke-rust-vfs: build-rust-kernel` plus `cargo build --locked --release -p hatos-image`), `docs/testing.md`, `docs/commands.md`, `README.md` (kernel feature list), `worklog.md`

- [ ] **Step 1:** Write `smoke-rust-vfs.py`. It builds a fixture with `hatos_qemu.build_fixture(build/fixtures/vfs-<pid>.img, …)` (root list: `dir /etc 755 0 0`, `file /etc/marker build/fixtures/marker 644 0 0`; data layout: `version 1`, `dir /home 755`; boot `build/rust-kernel/Image`), boots `kernel_args("rust") + sd_args(fixture, snapshot=True) + -append "console=ttyAMA0,115200 rdinit=/init hatos.target=console.target"`, and with `GuestShell` checks: `/proc/partitions` lists `mmcblk0` and p1–p4; `/sys/class/block/mmcblk0p2/dev` is `179:2`; the boot log has `HATOS card`; `/proc/storage` has `layout=hatos` and `mounted=false`; `hatos-kcheck signals`, `hatos-kcheck mount-semantics`, `hatos-kcheck fs-semantics /tmp/kc` (on a fresh tmpfs) each print `PASS` with rc 0; opening `/dev/mmcblk0p2` for write fails with `EACCES`; then `hatosctl poweroff` and `expect_guest_poweroff`. It deletes the fixture, pass or fail, and prints `PASS [qemu]: block devices, HATOS card detection, mount tree, pivot-ready VFS, poweroff`.
- [ ] **Step 2:** Run `just smoke-rust-vfs`. Expected: the PASS line.
- [ ] **Step 3:** Run `just check && just check-no-c && just coverage` (quote the `hatos-kcheck` new-line coverage) and the Task 4 baseline list. Linux fallback: `just build-linux && just smoke-linux`. If the Pi bench is available, `just smoke-pi3` and `just smoke-pi3-storage`; otherwise say so in the PR body.
- [ ] **Step 4:** Update `docs/testing.md`, `docs/commands.md` and `README.md`. Append a worklog entry with every result. Commit: `test(kernel): add the QEMU VFS and block-device gate`.
- [ ] **Step 5:** Push and open PR B1 "Rust kernel: poweroff, block devices and a real mount table". The body lists the results, the coverage figure, and that `kernel/` is outside SonarCloud's gate. Merge once the required checks pass.
