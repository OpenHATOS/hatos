# Rust Kernel Block Storage, ext4 and Mounts Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give the default bare-metal Rust kernel what the SD-card root needs: MBR partitions as block devices, a read/write ext4 driver for the HATOS feature set, a real mount table (block filesystems, tmpfs, bind, move, remount, `umount2`, `pivot_root`), `/proc/self/mountinfo`, `/proc/mounts`, `/proc/swaps`, `/proc/partitions`, `/sys/class/block`, `execve` from any filesystem, `fsync`, and a guest poweroff that ends QEMU.

**Architecture:** Hardware-independent logic goes in `kernel-core` and is host-tested: `block.rs` (partition views, write-through sector cache), `ext4/` (filesystem), and `mount.rs` (mount table and path walker). `hatos-kernel` wires them to SDHOST, the VFS, and the syscall table. Writes stay synchronous and write-through, so `sync` needs no flush and a filesystem is consistent between operations.

**Tech Stack:** Rust 2024, `no_std` + `alloc` (`kernel-core`), host `e2fsprogs` (`mke2fs`, `e2fsck`, `debugfs`, `dumpe2fs`) in `kernel-core` tests, QEMU `raspi3b` `-drive if=sd`.

**Plan position:** Plan 1a, a prerequisite of `2026-12-04-sd-card-root.md` (plan 1, rev 3). It exists because the Rust kernel became the project default (PR #16). Evidence for every gap it closes, with file:line citations, is in the findings note `hatos.worktrees/plans/sd-card-root-kernel-findings.md` (kept beside the worktree, outside the repository; the summary in plan 1's Revision 3 note is the record).

**Execution order across plans 1 and 1a:**
1. Plan 1 Tasks 1–2 (`hatos-image`, `hatos-mount`; no boot change), PR A.
2. This plan, Tasks 1–8, PR B. Task 8's QEMU smoke uses the Task 1–2 binaries from plan 1.
3. Plan 1 Tasks 3–9, PR C.

## Global Constraints

- **ext4 feature set (both kernels):** `config/ext4-features.conf` holds the exact `mke2fs` options, on one line:
  `-t ext4 -b 4096 -I 256 -O ^has_journal,^metadata_csum,^metadata_csum_seed,^orphan_file,^uninit_bg,^resize_inode,^dir_index,^64bit -E lazy_itable_init=0`
  The host builder (plan 1 Task 1) and the `kernel-core` tests read this file (`include_str!`), so one file defines what the kernel must handle. Ruling 1 explains the choice.
- **Mount-time feature check:** incompat must be a subset of {`filetype`, `extents`, `flex_bg`}, or `EINVAL`. `needs_recovery`, `journal_dev`, `inline_data`, `encrypt`, `casefold`, `64bit` and `meta_bg` are refused by name in the error log. For a read/write mount, ro_compat must be a subset of {`sparse_super`, `large_file`, `huge_file`, `dir_nlink`, `extra_isize`}; otherwise only a read-only mount is allowed, and a read/write request gets `EROFS`. Reads ignore unknown compat features.
- **Durability model:** SDHOST writes stay synchronous. The sector cache is **write-through**: it caches reads and updates cached copies on write. `sync`, `fsync` and `fdatasync` return 0 without I/O. A read/write ext4 mount clears `EXT2_VALID_FS` in `s_state` on mount and sets it again on unmount, on remount read-only, and in the kernel's reboot/poweroff path. Metadata updates are ordered so an interrupted operation leaves only leaks that `e2fsck -p` repairs: allocate (bitmap, then group and superblock counts), then write the inode, then link the directory entry. Unlink does the reverse.
- **No legacy `/data` auto-mount on HATOS cards:** if the MBR has any type 0x83 partition, `sdhost::init` registers the block devices and mounts nothing. The legacy rule (`fat32.rs` partition ≥ 2, else `part1:/DATA`) applies only when there is no 0x83 partition. This keeps `just smoke-rust-storage` and `just smoke-pi3-storage` unchanged.
- **Device names and numbers match Linux:** `mmcblk0` is 179:0 and `mmcblk0pN` is 179:N, as block nodes (`S_IFBLK`, mode 0600) in `/dev`. `st_dev` of every file on a block filesystem is that partition's dev_t, encoded as `(major << 8) | minor`, which is what musl's `major()`/`minor()` decode for these values. Each memory filesystem gets its own anonymous dev `0:N`, N ≥ 16.
- **Block nodes are read-only:** opening `/dev/mmcblk0*` with write access gives `EACCES`. Reads go through the sector cache. Raw writes would bypass the mounted filesystem.
- Unsafe code only inside `#[expect(unsafe_code, reason = "…")]` items, with `// SAFETY:` comments. `kernel-core` stays `#![deny(unsafe_code)]`.
- Linux submodule untouched. Tasks 1–7 change only `kernel/`, so their Linux-variant check is that nothing outside `kernel/`, `docs/` and `worklog.md` changed (`git diff --stat`); Task 8 touches shared scripts and runs `just build-linux && just smoke-linux`.
- **Each task's commit includes the docs it affects and a new dated `worklog.md` entry** (append-only; never edit earlier entries). Kernel docs live in `docs/kernel-build.md`; userspace-visible behavior also goes in `docs/architecture.md`.
- `kernel/` is outside SonarCloud's analysed sources (`sonar-project.properties:5`). Coverage for this plan comes from `kernel-core` host tests run by `just check-kernel`, and every task adds them before the code.

## Review Focus

1. **Data-partition corruption by the new write path:** after every `kernel-core` write test, the image passes `e2fsck -fn` with exit 0. → `write_scenarios_leave_fsck_clean` (Task 3), and Task 8's host `e2fsck -fn` after a guest poweroff.
2. **Interrupted write:** a crash between two metadata writes leaves only leaks `e2fsck -p` can fix, never a cross-linked block or a directory entry for a free inode. → `crash_after_each_write_is_repairable` (Task 3).
3. **Root switch correctness:** after `pivot_root(".", ".")` and `umount2(".", MNT_DETACH)`, the old RAM root's memory is released, and every task's cwd is valid. → `pivot_then_detach_releases_old_root`, `pivot_rewrites_cwds` (Task 4).
4. **Legacy storage regressions:** an old FAT32 card still mounts at `/data` exactly as before. → `legacy_fat_card_still_auto_mounts` (Task 1), `just smoke-rust-storage` (Task 8).
5. **The kernel trusting a hostile or corrupt image:** a bad superblock, an extent past the end of the partition, a directory `rec_len` that runs off the block, or a symlink loop gives an errno, never a panic or a read outside the partition. → `corrupt_images_return_errors` (Task 2), `symlink_loop_is_eloop` (Task 4).

---

### Task 1: Block layer, partitions and the legacy `/data` rule

**Files:**
- Create: `kernel/crates/kernel-core/src/block.rs`
- Modify: `kernel/crates/kernel-core/src/lib.rs`, `kernel/crates/kernel-core/src/fat32.rs` (move `BlockDevice`, `SECTOR_SIZE`, `MbrPartition`, `parse_mbr` to `block.rs`; re-export them from `fat32`, so callers keep compiling), `kernel/crates/hatos-kernel/src/drivers/sdhost.rs`, `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces):**
- `block.rs`: `pub trait BlockDevice` (moved unchanged); `pub fn read_bytes(dev: &mut impl BlockDevice, offset: u64, buf: &mut [u8]) -> Result<(), i64>` and `pub fn write_bytes(…, buf: &[u8])`, which read-modify-write partial sectors.
- `pub struct PartitionDevice<D> { inner: D, start_lba: u32, sectors: u32 }`: implements `BlockDevice`. An LBA at or past `sectors` gives `-EIO`, without touching `inner`.
- `pub struct SectorCache<D> { … }`; `pub fn new(inner: D, capacity: usize) -> Self`. It implements `BlockDevice`. Reads are served from an LRU map. Writes go to `inner` first, and the cached copy is updated only if that write succeeded. `pub fn stats(&self) -> CacheStats { hits, misses }`.
- `pub fn has_linux_partition(parts: &[MbrPartition]) -> bool` (type 0x83).
- `sdhost.rs`: `static DISK: SpinLock<Option<SectorCache<SdHostDevice>>>` with capacity 8192 sectors (4 MiB). `pub struct SdPartition { index: u8, start_lba: u32, sectors: u32 }` implements `BlockDevice` by locking `DISK` for each sector. `pub fn whole_disk() -> Option<SdPartition>` (index 0). `pub fn partitions() -> Vec<SdPartition>` (from the MBR, in index order). `init()` probes, reads the MBR, and registers the partitions. If `has_linux_partition` is true, it logs `sdhost: HATOS layout (Linux partitions present); /data auto-mount skipped` and stops. Otherwise it runs today's FAT32 mount through a `SdPartition` view of the whole disk. `/proc/storage` keeps its current lines and adds `partitions=N layout={hatos|legacy}`.

- [ ] **Step 1: Write the failing tests** (`kernel-core`, module `block::tests`, RAM-disk `BlockDevice`):
  - `partition_view_offsets_and_bounds` (LBA 0 maps to `start_lba`; LBA `sectors` gives `-EIO` and makes no inner call)
  - `read_bytes_and_write_bytes_span_sectors` (offset 1000, length 2000)
  - `cache_hits_after_first_read`; `cache_write_is_write_through` (the inner device holds the new bytes before `write_sector` returns); `failed_write_leaves_cache_unchanged`; `cache_evicts_least_recently_used`
  - `has_linux_partition_detects_type_83`
  - `legacy_fat_card_still_auto_mounts` (moved here: a one-partition FAT32 image still gives `part1:/DATA` through `Fat32Fs::mount(PartitionDevice …)`), and the existing `fat32` tests keep passing unchanged
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL (the `block` module does not exist).
- [ ] **Step 3:** Implement. `SdHostDevice` stays the only type that touches registers.
- [ ] **Step 4:** Run `just check-kernel`, then `just build && just smoke-rust-storage`. Expected: PASS, and the storage smoke's serial log still shows `sdhost: mounted /data (part1:/DATA (boot-safe)`. Linux fallback: `git diff --stat` shows only `kernel/`, `docs/` and `worklog.md`.
- [ ] **Step 5:** Document the block layer, the cache, and the HATOS-versus-legacy rule in `docs/kernel-build.md` (storage section), and append a worklog entry. Commit: `feat(kernel): add partition block devices and a write-through sector cache`.

### Task 2: ext4 read support

**Files:**
- Create: `kernel/crates/kernel-core/src/ext4/{mod.rs,superblock.rs,group.rs,inode.rs,extent.rs,dir.rs}`, `kernel/crates/kernel-core/tests/ext4_fixtures.rs` (a test helper that builds images with host `mke2fs -d`)
- Modify: `kernel/crates/kernel-core/src/lib.rs`, `kernel/crates/kernel-core/Cargo.toml` (`[dev-dependencies] tempfile`), `docs/kernel-build.md`, `worklog.md`
- Read: `config/ext4-features.conf` (created by plan 1 Task 1, which runs first)

**Interfaces (Produces):**
- `pub type Ino = u32`; `pub const ROOT_INO: Ino = 2`.
- `pub struct Ext4Fs<D: BlockDevice>`; `pub fn mount(dev: D, read_only: bool) -> Result<Self, i64>`: magic `0xEF53`, block size 1024–65536, the feature check from Global Constraints, and group descriptors read and bounds-checked (every bitmap, inode table and data block must lie inside the partition, or `EUCLEAN`, which `abi::errno` gains as 117).
- `pub fn label(&self) -> &str`; `pub fn uuid(&self) -> [u8; 16]`; `pub fn statfs(&self) -> StatFs` (`f_type = 0xEF53`).
- `pub fn lookup(&mut self, dir: Ino, name: &str) -> Result<Ino, i64>` (linear scan; also works on htree directories); `pub fn lookup_path(&mut self, path: &str) -> Result<Ino, i64>`, which does **not** follow symlinks (the VFS walker in Task 4 does that); `pub fn stat(&mut self, ino: Ino, dev: u64) -> Result<Stat, i64>` (mode, uid, gid, nlink, size, blocks, and atime/mtime/ctime in seconds and nanoseconds); `pub fn read(&mut self, ino: Ino, offset: u64, dst: &mut [u8]) -> Result<usize, i64>` (extents of any depth, legacy block maps, sparse holes read as zero, uninitialized extents read as zero); `pub fn readdir(&mut self, ino: Ino) -> Result<Vec<DirEntry>, i64>`; `pub fn readlink(&mut self, ino: Ino) -> Result<String, i64>` (fast symlinks under 60 bytes and block symlinks).
- The fixture helper runs `mke2fs -q -F <conf options> -L <label> -d <dir> <file> <size>` and panics with a message naming `e2fsprogs` when `mke2fs` is missing. A missing tool must fail the test, never skip it. `ubuntu-latest` CI and Fedora both ship e2fsprogs.

- [ ] **Step 1: Write the failing tests** (`kernel-core/tests/ext4_read.rs`, images from the fixture helper):
  - `mounts_image_built_with_the_shipped_feature_set`; `label_and_uuid_are_read`
  - `reads_small_and_multi_extent_files` (a 5 MiB file whose bytes are `i % 251`); `reads_sparse_file_holes_as_zero`; `reads_legacy_block_mapped_file` (an image made with `-O ^extents`)
  - `deep_extent_tree_is_read` (a file written in 2,000 separate extents with `debugfs` `write`/`punch`, so the tree depth is at least 1)
  - `readdir_lists_entries_with_types`; `lookup_path_does_not_follow_symlinks`; `fast_and_slow_symlinks_read_back` (60- and 200-byte targets)
  - `stat_reports_mode_owner_size_and_dev` (`dev` passed in is echoed as `st_dev`)
  - `journal_or_needs_recovery_is_refused` (images made with `has_journal`, and with the `needs_recovery` bit set through `debugfs -w -R "feature needs_recovery"`, give `EINVAL`); `unsupported_ro_compat_is_read_only` (`metadata_csum`: read-only mount OK, read/write gives `EROFS`)
  - `corrupt_images_return_errors` (bad magic, a group descriptor pointing past the end, an extent past the end, `rec_len` 0 or running past the block, an inode number 0 or greater than `s_inodes_count`: each gives `EUCLEAN`/`EINVAL`/`EIO`, with no panic)
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement the read path. No caching beyond Task 1's sector cache, except a per-mount copy of the group descriptor table.
- [ ] **Step 4:** Run `just check-kernel`. Expected: PASS. Rust default boot: `just build && just smoke` still passes (the new code is not wired in yet). Linux fallback: not affected (`git diff --stat` shows only `kernel/`, `config/`, `docs/` and `worklog.md`).
- [ ] **Step 5:** Document the supported feature set and the refusal rules in `docs/kernel-build.md`, append a worklog entry, and commit: `feat(kernel): read ext4 volumes built with the HATOS feature set`.

### Task 3: ext4 write support

**Files:**
- Create: `kernel/crates/kernel-core/src/ext4/{alloc.rs,write.rs}`, `kernel/crates/kernel-core/tests/ext4_write.rs`
- Modify: `kernel/crates/kernel-core/src/ext4/*`, `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces)**, each returning `Result<_, i64>` and `EROFS` on a read-only mount:
- `create(dir, name, mode, now) -> Ino`; `mkdir(dir, name, mode, now) -> Ino` (`.` and `..`, the parent's link count, `bg_used_dirs_count`); `symlink(dir, name, target, now) -> Ino`; `write(ino, offset, src, now) -> usize` (allocates near the inode's group, preferring blocks right after the last extent; extends the last extent when it is contiguous); `truncate(ino, len, now)` (frees whole blocks and zeroes the tail of the last partial block); `unlink(dir, name, now)`; `rmdir(dir, name, now)` (`ENOTEMPTY`); `rename(odir, oname, ndir, nname, now)` (same and cross directory; an existing target file is replaced atomically from the directory's point of view; moving a directory updates `..` and both parents' link counts; a directory cannot move inside itself, `EINVAL`); `set_mode(ino, mode, now)`; `set_times(ino, atime, mtime, now)`.
- `now` is `(secs: i64, nsecs: u32)` from the kernel's realtime clock.
- `pub fn sync_state(&mut self, clean: bool) -> Result<(), i64>` sets or clears `EXT2_VALID_FS` and updates `s_wtime`. `mount(…, false)` calls `sync_state(false)` and increments `s_mnt_count`; `unmount(self)` calls `sync_state(true)`.
- `pub fn hold(&mut self, ino)` / `pub fn release(&mut self, ino)`: open-file references. An unlinked inode with references keeps its blocks until the last `release`; one left over by a crash is a leak that `e2fsck -p` frees.
- Extent writing supports trees of depth 0 and 1 (4 inline extents, then one index block, up to 340 leaves of 340 extents at 4 KiB blocks). Growing past depth 1 gives `EFBIG` (Ruling 4). Directories are linear: a new entry goes into the slack of an existing `rec_len`, or into a new directory block; removing an entry merges it into the previous one.
- Hard links (`link`) are not provided (Ruling 5).

- [ ] **Step 1: Write the failing tests** (`kernel-core/tests/ext4_write.rs`; after every test the helper runs `e2fsck -fn` on the image and asserts exit 0, then `debugfs` checks contents):
  - `create_write_read_back`; `append_extends_last_extent`; `write_past_end_leaves_a_hole`; `truncate_frees_blocks_and_counts_match` (`dumpe2fs -h` free-block count before and after)
  - `mkdir_rmdir_and_link_counts`; `rmdir_non_empty_is_enotempty`
  - `rename_same_dir_cross_dir_and_replace`; `rename_directory_updates_dotdot`; `rename_into_own_subtree_is_einval`
  - `symlink_fast_and_slow`; `set_mode_and_times_persist`
  - `directory_grows_past_one_block` (300 entries with 40-byte names)
  - `file_grows_to_depth_one_extent_tree` (writes 1 block, skips 1, 600 times); `depth_two_growth_is_efbig`
  - `enospc_leaves_fs_consistent` (fill a 4 MiB image: `ENOSPC`, then fsck is clean)
  - `unlinked_open_file_stays_readable_until_release`
  - `mount_rw_clears_valid_fs_and_unmount_sets_it` (`dumpe2fs -h` shows `not clean` while mounted and `clean` after `unmount`)
  - `write_scenarios_leave_fsck_clean` (a scripted mix of 500 operations from a fixed seed, using a small in-test xorshift generator, not a new dependency, mirrored against an in-memory model: the model and the image agree, and fsck is clean)
  - `crash_after_each_write_is_repairable` (a `BlockDevice` wrapper that stops accepting writes after N sector writes, for every N during `create`+`write`, `rename` and `unlink`: `e2fsck -fp` then `e2fsck -fn` both exit with status 0 or 1, never 4 or more)
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement, in the metadata order from Global Constraints.
- [ ] **Step 4:** Run `just check-kernel`. Expected: PASS. Rust default boot: `just build && just smoke` still passes (the new code is not wired in yet). Linux fallback: not affected (`git diff --stat` shows only `kernel/`, `config/`, `docs/` and `worklog.md`).
- [ ] **Step 5:** Document the write path, the durability model, `EFBIG`, and the absence of hard links in `docs/kernel-build.md`. Append a worklog entry with the fsck results. Commit: `feat(kernel): write ext4 data volumes with fsck-clean metadata ordering`.

### Task 4: Mount table and path walker (`kernel-core`)

**Files:**
- Create: `kernel/crates/kernel-core/src/mount.rs`
- Modify: `kernel/crates/kernel-core/src/lib.rs`, `kernel/crates/kernel-core/src/abi.rs` (`MS_RDONLY`, `MS_NOSUID`, `MS_NODEV`, `MS_NOEXEC`, `MS_REMOUNT`, `MS_NOATIME`, `MS_BIND`, `MS_MOVE`, `MS_REC`, `MNT_DETACH`, `MNT_FORCE`), `worklog.md`

**Interfaces (Produces):**
- `pub struct FsId(pub u32)`; `pub struct MountId(pub u32)`; `pub struct MountFlags` (bitflags: `RDONLY`, `NOSUID`, `NODEV`, `NOEXEC`, `NOATIME`).
- `pub struct Mount { pub id: MountId, pub parent: MountId, pub mountpoint: String /* absolute */, pub fs: FsId, pub root: String /* path inside fs; "/" unless a bind */, pub flags: MountFlags, pub fstype: String, pub source: String, pub super_options: String }`
- `pub struct MountTable`: `new(root_fs, fstype, source) -> Self`; `mount(&mut self, mountpoint, fs, root, flags, fstype, source, super_options) -> MountId` (a new mount stacks on top of an existing one at the same path); `bind(&mut self, source: &Resolved, target, flags) -> Result<MountId, i64>` (root = the source's mount root joined with its path inside that mount); `move_mount(&mut self, from, to) -> Result<(), i64>` (moves the mount and every mount below it, rewriting their mountpoints; `EINVAL` if `from` is not a mountpoint or `to` is inside `from`); `remount(&mut self, path, flags) -> Result<FsId, i64>`; `umount(&mut self, path, detach: bool) -> Result<Vec<FsId>, i64>` (`EINVAL` if not a mountpoint; `EBUSY` if it has child mounts and `detach` is false; `detach` also removes the child mounts; returns the filesystems no longer referenced by any mount, for the caller to drop); `pivot_root_dot(&mut self, new_root: &str) -> Result<(), i64>` (the `pivot_root(".", ".")` form: `new_root` must be a mountpoint other than `/`; mounts under `new_root` lose that prefix; the old root mount is stacked on `/` above the new root, so a following `umount("/", true)` removes it and its remaining children); `find(&self, path) -> (MountId, String /* path inside fs, root applied */)` (the deepest, topmost mount); `mountinfo(&self, dev_of: impl Fn(FsId) -> (u32, u32)) -> String` (Linux format: `id parent major:minor root mountpoint options - fstype source super_options`, with space, tab, newline and backslash escaped as `\040`, `\011`, `\012`, `\134`); `mounts(&self) -> String` (`/proc/mounts` format).
- `pub trait FsQuery { fn kind(&mut self, fs: FsId, path: &str) -> Result<NodeKind, i64>; fn readlink(&mut self, fs: FsId, path: &str) -> Result<String, i64>; }` with `NodeKind { Dir, Symlink, Other }`.
- `pub struct Resolved { pub mount: MountId, pub fs: FsId, pub fs_path: String, pub abs_path: String }`; `pub fn walk(table: &MountTable, cwd: &str, path: &str, follow_last: bool, q: &mut impl FsQuery) -> Result<Resolved, i64>`: walks component by component, enters the topmost mount at each mountpoint, splices symlink targets (absolute targets restart at `/`; relative ones are resolved against the link's directory), and applies `..` across mount boundaries. More than 40 symlinks gives `ELOOP`, a non-directory in the middle gives `ENOTDIR`, and an empty path gives `ENOENT`.

- [ ] **Step 1: Write the failing tests** (`mount::tests`, fake `FsQuery` built from a map):
  - `find_picks_the_deepest_mount`; `stacked_mount_hides_the_lower_one`
  - `bind_resolves_into_the_source_subtree`; `bind_of_a_path_inside_a_bind_translates_root` (`/usr/local` from `/var/lib/hatos/usr-local` under a `/var` bind of `/data/var` gives root `/var/lib/hatos/usr-local`)
  - `move_mount_carries_children`; `move_into_itself_is_einval`
  - `umount_with_children_is_ebusy`; `detach_removes_subtree_and_returns_unreferenced_fs` (a filesystem still bound elsewhere is not returned)
  - `pivot_then_detach_releases_old_root` (the initramfs `FsId` is returned by the detach; `/dev`, `/proc`, `/sys` and `/run`, moved under `/sysroot` before the pivot, end up at `/dev` and so on)
  - `walk_follows_symlinks_across_mounts` (`/root` → `home/root`, with `/home` a bind mount); `walk_dotdot_leaves_a_mount`; `symlink_loop_is_eloop`; `file_in_the_middle_is_enotdir`
  - `mountinfo_matches_linux_format`; `mountinfo_escapes_spaces`; `proc_mounts_format`
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement (pure data structures; no locking inside `kernel-core`).
- [ ] **Step 4:** Run `just check-kernel`. Expected: PASS. Rust default boot: `just build && just smoke` still passes (the new code is not wired in yet). Linux fallback: not affected (`git diff --stat` shows only `kernel/`, `config/`, `docs/` and `worklog.md`).
- [ ] **Step 5:** Append a worklog entry. Commit: `feat(kernel): add a host-tested mount table and path walker`.

### Task 5: VFS on the mount table

**Files:**
- Modify: `kernel/crates/hatos-kernel/src/vfs/mod.rs` (split into `vfs/{mod.rs,backend.rs,proc.rs,sys.rs,dev.rs}` to keep each file reviewable), `kernel/crates/hatos-kernel/src/syscall/fs.rs`, `kernel/crates/hatos-kernel/src/sched/mod.rs` (cwd rewrite helper), `kernel/crates/hatos-kernel/src/drivers/sdhost.rs` (legacy `/data` becomes a mount record), `docs/kernel-build.md`, `docs/architecture.md`, `worklog.md`

**Interfaces (Produces):**
- `enum Backend { Mem(MemFs), Ext4(SpinLock<Ext4Fs<SdPartition>>), LegacyFat, Proc, Sys, Dev, DevPts }`, held in `BTreeMap<FsId, Arc<Backend>>` next to `MountTable` in `VfsState`. `classify`, `MountPoint`, `MountedFs` and `strip_data_path` are removed; every path operation calls `mount::walk` with a `FsQuery` implemented over the backends.
- Boot state: `/` is the initramfs `MemFs` (`rootfs`, source `rootfs`). A legacy FAT `/data` becomes a `LegacyFat` mount at `/data` (fstype `vfat`, source `/dev/mmcblk0p{N}`).
- `FileObject::MemFile` and `FatFile` gain `fs: FsId` (so an open file keeps its filesystem alive through an `Arc<Backend>`). New `FileObject::Ext4File { fs, ino, offset }` and `FileObject::BlockDev { part: SdPartition, offset }` (read and lseek only).
- `vfs::mount(source, target, fstype, flags, data)`:
  - `proc`, `sysfs`, `devtmpfs`, `devpts`: as today, now as mount records (proc, sys and dev are single shared backends; mounting one twice stacks the same backend).
  - `tmpfs` at **any** directory: a new `MemFs` with the `size=` cap (default 64 MiB), plus `mode=` applied to its root.
  - `ext4`: the source must be a `/dev/mmcblk0pN` block node (otherwise `ENOTBLK`); the same partition mounted twice gives `EBUSY`; `MS_RDONLY` gives a read-only mount; any other fstype gives `ENODEV`.
  - `vfat`: only the legacy auto-mount uses it; a `mount(2)` call gets `ENODEV` (Ruling 6).
  - `MS_BIND` (with or without `MS_REC`, treated alike: child mounts are not copied, Ruling 7), `MS_MOVE`, and `MS_REMOUNT` (with or without `MS_BIND`; flags only; going from read/write to read-only on ext4 calls `sync_state(true)`).
- `umount2(target, flags)` (`MNT_DETACH`; `MNT_FORCE` is treated as plain), with filesystems that are no longer referenced dropped. Unmounting a read/write ext4 calls `unmount()`, which marks it clean.
- `pivot_root(new, put_old)`: only `new == put_old == "."`, with the caller's cwd a mountpoint (`EINVAL` otherwise). After the table update, `sched::rewrite_cwds(old_prefix)` strips the new-root prefix from every task's cwd and sets cwds outside it to `/`.
- `chroot` gives `ENOSYS` (Ruling 8).
- `EROFS` for every modifying operation on a read-only mount or backend. `MS_NOEXEC` makes `execve` fail with `EACCES`.
- `statfs` per backend (ext4 `0xEF53`). `fchmod`, `fchmodat` and `utimensat` (88) take effect on ext4 and `MemFs`; `fchown`/`fchownat` stay accepted no-ops (Ruling 9).
- `read_file_bytes` (used by `execve` and the Wi-Fi firmware loader) reads through any backend.

- [ ] **Step 1: Write the failing tests:** the new behavior is covered by the `kernel-core` tests from Tasks 2–4 and by Task 8's QEMU smoke. For the glue code, add `hatos-kernel` `#[cfg(test)]`-free compile checks only (the crate has no host test target). Before refactoring, record today's QEMU baseline: run `just build && just smoke && just smoke-rust-ssh && just smoke-rust-gui && just smoke-rust-hid && just smoke-rust-audio && just smoke-rust-video && just smoke-rust-storage && just smoke-uartboot` and save the PASS lines in the worklog entry.
- [ ] **Step 2:** Refactor `vfs` onto `MountTable` with no behavior change first (rootfs, `/run`, `/proc`, `/sys`, `/dev`, `/dev/pts`, legacy `/data`). Run the baseline smokes again. Expected: the same PASS lines.
- [ ] **Step 3:** Add the new mount types, `umount2`, `pivot_root` and `EROFS`, and the ext4 and block-device file objects.
- [ ] **Step 4:** Run `just check-kernel && just build`, then the baseline smoke list again. Expected: all PASS. Linux fallback: not affected (`git diff --stat` shows only `kernel/`, `docs/` and `worklog.md`).
- [ ] **Step 5:** Document the VFS model (mount table, supported mount types and flags, what `chroot` and `MS_REC` do) in `docs/kernel-build.md` and the kernel row in `docs/architecture.md`. Append a worklog entry. Commit: `feat(kernel): move the VFS onto a mount table with ext4, tmpfs, bind, move and pivot_root`.

### Task 6: Syscalls and the `/proc`, `/sys` and `/dev` files the SD root reads

**Files:**
- Modify: `kernel/crates/kernel-core/src/abi.rs` (`UMOUNT2 = 39`, `PIVOT_ROOT = 41`, `CHROOT = 51`, `FSYNC = 82`, `FDATASYNC = 83`, `UTIMENSAT = 88`, `SWAPON = 224`, `SWAPOFF = 225`, `ENOTBLK = 15`, `EROFS = 30`, `EUCLEAN = 117`), `kernel/crates/hatos-kernel/src/syscall/{mod.rs,fs.rs}`, `kernel/crates/hatos-kernel/src/vfs/{proc.rs,sys.rs,dev.rs}`, `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces):**
- Syscalls: `umount2`, `pivot_root`, `chroot` (`ENOSYS`), `fsync` and `fdatasync` (0 for a valid fd, else `EBADF`), `utimensat`, and `swapon`/`swapoff`, which return `ENOSYS` **without** the `unimplemented` log line (Ruling 2).
- `/proc/self/mountinfo` and `/proc/<pid>/mountinfo` for the caller's own pid (one namespace, so both show the same table), `/proc/mounts` (`/proc/self/mounts` too), `/proc/swaps` (header line only: `Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority`), and `/proc/partitions` (`major minor  #blocks  name`, with sizes in KiB).
- `/sys/class/block/{mmcblk0,mmcblk0pN}/` each with `dev` (`179:N\n`) and `size` (in 512-byte sectors), plus `partition` (`N\n`) for the partitions.
- `/dev/mmcblk0` and `/dev/mmcblk0p1`…`p4` as block nodes (`S_IFBLK|0600`, `st_rdev` 179:N); `readdir("/dev")` lists them.

- [ ] **Step 1: Write the failing tests** (`kernel-core`): the `/proc` and `/sys` text is produced by pure functions in `kernel-core/src/procfs.rs` (new): `partitions_text_matches_linux`, `swaps_text_is_header_only`, `sys_block_dev_and_size_text`, `block_dev_encoding_matches_musl_makedev` (179:2 → `0xB302`).
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement and wire the files and syscalls.
- [ ] **Step 4:** Run `just check-kernel && just build && just smoke && just smoke-rust-storage`. Expected: PASS. Linux fallback: not affected (`git diff --stat` shows only `kernel/`, `docs/` and `worklog.md`).
- [ ] **Step 5:** Update the syscall and procfs lists in `docs/kernel-build.md`, append a worklog entry, and commit: `feat(kernel): add umount2, pivot_root, fsync, mountinfo, partitions and block nodes`.

### Task 7: Poweroff that ends QEMU, and clean ext4 on shutdown

**Files:**
- Modify: `kernel/crates/hatos-kernel/src/drivers/watchdog.rs` (add `poweroff()`), `kernel/crates/hatos-kernel/src/syscall/mod.rs` (`REBOOT` arm), `kernel/crates/hatos-kernel/src/vfs/mod.rs` (`quiesce()`), `kernel/crates/kernel-core/src/` (pure `pm_rsts_for_partition(63)` helper), `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces):**
- `vfs::quiesce()`: for every read/write ext4 backend, take its lock (which waits for any operation in progress) and call `sync_state(true)`. It logs `HATOS-kernel: {label} marked clean` per filesystem. It runs in the `REBOOT` arm before the restart and the poweroff paths.
- `watchdog::poweroff() -> !`: writes `PM_RSTS` with the "halt" partition 63, encoded as Linux's `bcm2835_wdt` power-off does (partition bits spread over `RSTS` bits 0, 2, 4, 6, 8, 10: value `0x555`, keeping the other bits, with the `PM_PASSWORD`), then triggers the watchdog like `reboot()`. QEMU's `bcm2835_powermgt` turns this into a guest shutdown, so QEMU exits with status 0. On a physical Pi the firmware sees partition 63 and stays halted, which is the same as `halt_forever` today.
- `REBOOT` arm: `LINUX_REBOOT_CMD_POWER_OFF` (`0x4321_fedc`) → `quiesce`, log `HATOS-kernel: powering off`, `watchdog::poweroff()`. `RESTART`/`RESTART2` → `quiesce`, then `reboot()` as today. `HALT` and anything else → `quiesce`, then `halt_forever` as today.

- [ ] **Step 1: Write the failing test:** `pm_rsts_partition_63_is_0x555` (`kernel-core`).
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `just check-kernel && just build`, then boot `just boot` (serial console) and type `hatosctl poweroff`. Expected: the serial log ends with `HATOS-kernel: powering off`, and QEMU exits within 5 s with status 0. If QEMU does not exit, stop and record the QEMU version and the `PM_RSTS` value in the worklog, and fall back to `halt_forever` (smokes then stop QEMU themselves). Plan 1 Task 6 reads this result. Linux fallback: not affected (`git diff --stat` shows only `kernel/`, `docs/` and `worklog.md`).
- [ ] **Step 5:** Document the poweroff behavior on QEMU and on the Pi in `docs/kernel-build.md`, append a worklog entry with the measured exit time, and commit: `feat(kernel): power QEMU off through the PM watchdog and mark ext4 clean on shutdown`.

### Task 8: QEMU block and filesystem smoke, docs audit, pull request

**Files:**
- Create: `scripts/smoke-rust-blockfs.py`
- Modify: `justfile` (`smoke-rust-blockfs: build-rust-kernel`), `scripts/build-rust-kernel.sh` (add `/bin/hatos-mount` and `dir /sysroot 755 0 0` to the Rust initramfs list), `docs/testing.md`, `docs/kernel-build.md`, `docs/commands.md`, `README.md` (kernel feature row; Limits), `todo.txt` (remove "Filesystem Persistence Beyond FAT32"; keep swap and OOM), `worklog.md`

**Interfaces:** consumes plan 1's `hatos-image` CLI (Task 1) and `hatos-mount` binary (Task 2).

- [ ] **Step 1:** Write `smoke-rust-blockfs.py`. It builds a fixture image `build/blockfs-smoke-<pid>.img` with `cargo run --release -p hatos-image -- build` from small fixture lists it writes under `build/` (a root list with `slink /bin usr/bin`, `file /usr/bin/coreutils <guest coreutils>`, and `file /etc/marker`; a data list with `/home`). Then it boots the Rust kernel on the serial console (`hatos.target=console.target`, no `hatos.root=`) with `-drive if=sd,format=raw,file=<fixture>` and checks:
  1. `cat /proc/partitions` lists `mmcblk0` and `mmcblk0p1`–`p4` with the layout's sizes; `cat /sys/class/block/mmcblk0p2/dev` gives `179:2`; the boot log has `HATOS layout` and no `mounted /data`.
  2. It writes an fstab to `/run/t.fstab` (`LABEL=hatos-root /sysroot ext4 ro`, `LABEL=hatos-data /mnt/data ext4 defaults`, `/mnt/data/home /mnt/home none bind`, `tmpfs /mnt/tmp tmpfs size=1m`, `LABEL=hatos-swap none swap defaults,nofail`), then runs `/bin/hatos-mount /run/t.fstab`. Expected: exit 0, and a `skipped` line for the swap entry.
  3. `cat /proc/self/mountinfo` shows `179:2 / /sysroot ro`, `179:4 / /mnt/data rw`, `179:4 /home /mnt/home`, and a `tmpfs` at `/mnt/tmp`.
  4. `/sysroot/bin/coreutils echo exec-from-ext4` prints `exec-from-ext4` (execve from ext4 through a symlinked directory).
  5. `touch /sysroot/x` fails with `Read-only file system`.
  6. `echo <token> > /mnt/home/t; cat /mnt/data/home/t` prints the token.
  7. Running `/bin/hatos-mount /run/t.fstab` again exits 0 and prints `already mounted` for every entry.
  8. `hatosctl poweroff`: QEMU exits 0 within 30 s, and the log has `hatos-data marked clean`.
  9. On the host, the script extracts p4 sparsely (`dd conv=sparse`), and `dumpe2fs -h` shows `Filesystem state: clean`, `e2fsck -fn` exits 0, and `debugfs -R "cat /home/t"` prints the token. It deletes the fixture image at the end, pass or fail.
  It prints `PASS [qemu]: partitions, ext4 ro root and rw data, bind, tmpfs, exec from ext4, clean poweroff`.
- [ ] **Step 2:** Run `just smoke-rust-blockfs`. Expected: the PASS line.
- [ ] **Step 3:** Run the full no-regression list: `just check && just build && just smoke && just smoke-rust-ssh && just smoke-rust-gui && just smoke-rust-hid && just smoke-rust-audio && just smoke-rust-video && just smoke-rust-storage && just smoke-uartboot`, and for the Linux fallback `just build-linux && just smoke-linux`. Expected: all PASS. If the physical Pi rig is available, also run `just smoke-pi3-storage` and `just smoke-pi3`; otherwise say so in the PR body.
- [ ] **Step 4:** Update `docs/testing.md` (the new smoke), `docs/commands.md` (the recipe), `README.md` (the kernel feature list and Limits: no swap, no hard links, ext4 without journal, depth-1 extent writes, `chroot` unsupported), and `todo.txt`. File GitHub issues labelled `limitation` for: Rust-kernel swap, hard links (`linkat`), ext4 journal, extent trees deeper than 1 on write, SDHOST multi-block/DMA transfers. Append a worklog entry with all smoke results. Commit: `test(kernel): add the QEMU block and ext4 smoke; document storage limits`.
- [ ] **Step 5:** Push the branch and open a PR titled "Rust kernel: block devices, ext4 and a real mount table". The body lists the smoke results from Step 3, the issues filed, and that `kernel/` is outside the SonarCloud coverage gate (coverage comes from `just check-kernel`). Merge once the required checks pass.

## Rulings

1. **Ruling:** ext4 without a journal and without metadata checksums, with `^dir_index`, `^resize_inode` and `^64bit` too, defined once in `config/ext4-features.conf` — jbd2 and crc32c on every structure would roughly double the driver, and synchronous write-through plus ordered metadata keeps damage repairable — **cost if wrong:** an unclean stop on a busy filesystem needs `e2fsck`, which the host does on update (plan 1 Task 1); adding a journal later is a format change of p2 (rewritten every build anyway) and p4 (needs migration). *Owner decision D1 in plan 1.*
2. **Ruling:** no swap on the Rust kernel in this plan; `swapon` returns `ENOSYS` quietly and `/proc/swaps` is empty — swap needs page reclaim, which the kernel does not have — **cost if wrong:** the toolchain plan cannot link large crates in 1 GiB on the Rust kernel. *Owner decision D3 in plan 1.*
3. **Ruling:** write-through sector cache, no write-back — `sync` stays trivially correct and a hard stop loses at most the operation in progress — **cost if wrong:** slow writes on large builds; a write-back cache with real `sync`/`fsync` can be added behind the same `BlockDevice` trait.
4. **Ruling:** extent-tree writes up to depth 1, `EFBIG` beyond — depth 1 already covers 115,600 extents per file, and the allocator keeps files contiguous — **cost if wrong:** a heavily fragmented, very large file cannot grow; tracked by an issue.
5. **Ruling:** no hard links (`linkat` stays `ENOSYS`) — nothing in plan 1 needs them, and cargo falls back to copying — **cost if wrong:** tools that require hard links fail on the Rust kernel; tracked by an issue.
6. **Ruling:** `mount(2)` of `vfat` is refused; FAT stays the legacy kernel auto-mount only, and on a HATOS card `/boot` (p1) is mounted only on Linux — the FAT driver is tied to the `/data` scope logic, and nothing on the Rust kernel needs `/boot` at run time — **cost if wrong:** `/boot` is not mounted on the Rust kernel (its fstab entry is `nofail`, so it is skipped with a log line).
7. **Ruling:** `MS_REC` is accepted and treated like a plain bind — the HATOS fstab never binds a tree that has mounts under it — **cost if wrong:** a recursive bind misses nested mounts.
8. **Ruling:** `chroot` returns `ENOSYS`; only `pivot_root(".", ".")` is supported — plan 1 uses pivot by default, and its `MS_MOVE`+`chroot` fallback is for Linux — **cost if wrong:** none for plan 1; a future tool that needs `chroot` gets `ENOSYS`.
9. **Ruling:** `chown` stays a no-op and every file is owned by 0:0 — HATOS runs everything as root and the image builder writes 0:0 — **cost if wrong:** none until users exist.
10. **Ruling:** `mke2fs` comes from host e2fsprogs in `kernel-core` tests, and a missing tool fails the test — real images catch layout mistakes that hand-built fixtures would share with the driver — **cost if wrong:** contributors without e2fsprogs cannot run `just check-kernel`; the README install list names the package.
