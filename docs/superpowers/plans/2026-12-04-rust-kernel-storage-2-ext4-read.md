# Rust Kernel Storage 1a.2: Read-Only ext4 and Exec from Any Filesystem

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Mount HATOS-format ext4 volumes read-only on the Rust kernel, verify every `metadata_csum` checksum it reads, enforce the shared feature policy, and `execve` from any mounted filesystem.

**Architecture:** `kernel-core/src/crc32c.rs` and `kernel-core/src/ext4/` (superblock, feature policy, group descriptors, inodes, extents, directories, symlinks, checksums) are pure and tested against images made by host `mke2fs` with the shared profile. `hatos-kernel` adds an `Ext4` backend that accepts only read-only mounts in this plan.

**Tech Stack:** Rust 2024, `no_std` + `alloc`; host e2fsprogs 1.47.x in tests; QEMU `raspi3b`.

**Plan position:** Plan 1a.2 (revision 7), PR B2. Shared format and policy: `2026-12-04-rust-kernel-storage.md`. Requires B1. Next: 1a.3.

## Review fix round 1 (rev 7)

- **Review I4 (read side of DAC):** Task 4 now also checks **search (execute) permission on every directory** the walker passes through on ext4 when `euid != 0` (`EACCES`), as Linux's `may_lookup`, and `dac-check` gains a case for it. Write-side checks (parent write and search, metadata ownership, umask) are 1a.3 Task 5's, because ext4 is read-only here.

## Revised after origin/main merge (fddb32a)

Verdict: **partial**. origin/main added `kernel-core/src/ext2.rs` (read/write ext2, `0916ee9`) and POSIX credentials. Changes in revision 6:
- **New module, not an extension of `ext2.rs`** (overview Shared Ruling 16): `ext4/` is written as planned; it reuses only `ext2::EXT2_SUPER_MAGIC` for the magic check and `statfs` `f_type`. `ext2.rs` stays the legacy `/data` backend with 1a.1's feature guard. A legacy ext2 `/data` partition is owned by `Fs(LEGACY_DATA_FS)` (1a.1 Task 2), so `mount(2)` of it as ext4 gives `EBUSY`.
- **Credentials (overview Shared Ruling 10, rev 7):** Task 3's `stat` reports the on-disk `uid`/`gid` (32-bit, from `i_uid`/`i_uid_high`); Task 4 applies `Credentials::can_access` to ext4 opens and `execve` when `euid != 0`, as `vfs::open_path` does for `MemFs`, and `mount` of ext4 needs `CAP_SYS_ADMIN` (1a.1 Task 5).
- **`flock`** (1a.1 Task 5) works on ext4 files through the same `(FsId, VnodeKey)` lock-table key; no ext4-specific code is needed (1a.3's gate exercises it on a writable ext4 volume).
- **DAC check tool:** Task 4 adds `hatos-kcheck dac-check PATH` (a forked child drops to uid/gid 1000 with `setresgid`/`setresuid`, then `open(PATH, O_RDONLY)` must give `EACCES`; prints `ok`; refuses with exit 2 when not run as root), used by the gate.
- Tasks 1–3 and 5 are otherwise unaffected.

## Global Constraints

- All shared constraints in the plan 1a overview apply; this plan implements the feature policy and the geometry checks exactly as written there.
- A read/write `mount(2)` of ext4 gives `EROFS` in this plan (log `ext4: {label}: read/write needs the journal driver`); a volume with `recover` set gives `EUCLEAN` (`needs journal recovery`). Both change in 1a.3.
- Every checksum the reader depends on is verified on read: superblock, group descriptor, inode (`i_checksum_lo/hi`), extent block tail, directory leaf tail (`det_checksum`), and the journal superblock when the journal is inspected. A mismatch gives `EUCLEAN` and the log line `ext4: {label}: checksum mismatch in {structure} {number}`; it never panics and never reads outside the partition.
- The checksum seed is `crc32c(!0, s_uuid)` (`csum_seed` is not in the format).
- A primary superblock whose checksum fails gives `EUCLEAN` and `ext4: {label}: primary superblock checksum mismatch; run just sd-fsck` (overview persistence contract, Shared Ruling 14). The Rust kernel does not fall back to a backup superblock by itself.
- **Partition ownership (rev 5, finding C5):** an ext4 `mount` claims its partition in the 1a.1 `OwnerRegistry` (`Free → Fs(FsId)`) before reading anything else; a partition owned by swap or by another filesystem gives `EBUSY`. The claim is released when the filesystem is finalized (1a.4; in this plan, when its last mount and reference are gone).
- Test fixtures come from the shared helper `kernel-core/tests/common/mod.rs::mkfs(dir, size, label)`, which runs the exact `mke2fs` command line from the overview with `-J size=4` and fails (never skips) when e2fsprogs 1.47.x is missing.

## Review Focus

1. **Hostile images:** bad magic, out-of-range descriptors, extents past the end, a `rec_len` that runs off the block, inode 0 or past `s_inodes_count`, a wrong checksum: each gives an errno, never a panic. → `corrupt_images_return_errors`, `checksum_mismatch_is_euclean`.
2. **Policy is exact:** every bit outside the readable sets is refused by name. → `feature_policy_table` (Task 2).
3. **Exec from ext4 through a symlinked directory works** and `MS_NOEXEC` still blocks it. → the gate.

---

### Task 1: crc32c and ext4 checksums

**Files:**
- Create: `kernel/crates/kernel-core/src/crc32c.rs`, `kernel/crates/kernel-core/src/ext4/{mod.rs,csum.rs}`, `kernel/crates/kernel-core/tests/common/mod.rs`, `kernel/crates/kernel-core/tests/ext4_csum.rs`
- Modify: `kernel/crates/kernel-core/src/lib.rs`, `kernel/crates/kernel-core/Cargo.toml` (`[dev-dependencies] tempfile`), `kernel/Cargo.lock`, `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces):** `crc32c::update(crc: u32, data: &[u8]) -> u32` (Castagnoli, reflected, table-driven); `csum::{superblock, group_desc, inode, extent_tail, dir_tail, bitmap}` functions returning the on-disk value for a given seed and buffer, used for verification here and for writing in 1a.3.

- [ ] **Step 1: Write the failing tests:** `crc32c_known_vectors` (`"123456789"` → `0xE3069283`; 32 zero bytes → `0x8A9136AA`); `superblock_csum_matches_mke2fs`; `group_desc_csums_match_mke2fs`; `inode_csums_match_mke2fs` (the root inode and a file inode); `dir_tail_csum_matches_mke2fs`; `extent_tail_csum_matches_debugfs_written_tree`; `bitmap_csums_match_mke2fs`.
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `just check-kernel`. Expected: PASS. Rust default: `just build-rust-kernel && just smoke-rust-kernel` (not wired in). Linux fallback: `git diff --stat` shows only `kernel/`, `docs/`, `worklog.md`.
- [ ] **Step 5:** Document the checksum coverage in `docs/kernel-build.md`; append a worklog entry. Commit: `feat(kernel): add crc32c and ext4 metadata checksums`.

### Task 2: Superblock, feature policy and group descriptors

**Files:**
- Create: `kernel/crates/kernel-core/src/ext4/{superblock.rs,features.rs,group.rs}`, `kernel/crates/kernel-core/tests/ext4_mount.rs`
- Modify: `kernel/crates/kernel-core/src/abi.rs` (`EUCLEAN = 117`; first consumer here), `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces):**
- `Superblock::parse(&[u8; 1024]) -> Result<Superblock, i64>`; `features::check(sb, MountMode { read_only, norecovery }) -> Result<Access { ReadOnly, ReadWrite }, FeatureError { errno, feature: &'static str }>` implementing the overview policy table.
- `Ext4Fs<D: BlockDevice>::mount(dev, opts: MountOpts) -> Result<Self, i64>`; `label()`, `uuid()`, `statfs()` (`f_type = 0xEF53`); group descriptors (32 bytes; no `64bit`) read once, checksummed and bounds-checked.
- `MountOpts::parse(data: &str)` accepts `ro`, `norecovery`, `noload`, `errors=remount-ro|continue|panic` (stored; behavior in 1a.3) and `commit=N` (stored), and gives `EINVAL` for anything else.

- [ ] **Step 1: Write the failing tests:** `fixture_masks_match_the_shared_format` (compat `0x0C`, incompat `0x242`, ro_compat `0x46B`, fresh journal incompat `0x0`, overview finding I3); `mounts_image_built_with_the_shared_format`; `label_and_uuid_are_read`; `feature_policy_table` (a table of one image per case, made by `mke2fs` options or `debugfs -w -R "feature …"`/`ssv`: `64bit`, `meta_bg`, `inline_data`, `bigalloc`, `quota`, `fast_commit`, `orphan_file`, `gdt_csum` instead of `metadata_csum` → `EINVAL` naming the feature; `dir_index` and `resize_inode` → read-only `Ok`, read/write `EROFS`); `recover_flag_is_euclean_until_journal_support`; `error_state_allows_read_only_only`; `filesystem_larger_than_partition_is_euclean`; `primary_superblock_checksum_mismatch_is_euclean_with_fsck_hint` (one byte of sector 2 flipped, and separately sector 3 rewritten from an older superblock: `EUCLEAN` and the log line); `descriptor_pointing_past_the_end_is_euclean`; `unknown_mount_option_is_einval`.
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `just check-kernel`. Expected: PASS. Linux fallback: `git diff --stat` as in Task 1.
- [ ] **Step 5:** Document the policy table and mount options in `docs/kernel-build.md`; append a worklog entry. Commit: `feat(kernel): parse ext4 superblocks and enforce the HATOS feature policy`.

### Task 3: Inodes, extents, directories and symlinks (read)

**Files:**
- Create: `kernel/crates/kernel-core/src/ext4/{inode.rs,extent.rs,dir.rs}`, `kernel/crates/kernel-core/tests/ext4_read.rs`
- Modify: `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces):** `Ino = u32`, `ROOT_INO = 2`; `lookup(dir, name) -> Result<Ino, i64>` (linear scan, which also reads htree directories made elsewhere); `stat(ino, dev) -> Stat` (mode, uid, gid as 32-bit values from the low and high fields, nlink, size, blocks honoring `huge_file`, times with nanoseconds from the extra fields); `read(ino, offset, dst) -> usize` (extent trees of any depth, legacy block maps, holes and uninitialized extents read as zero); `readdir(ino) -> Vec<DirEntry>` (skips the checksum tail); `readlink(ino)` (fast and block symlinks); `parent(dir) -> Ino` (through `..`, for the walker).

- [ ] **Step 1: Write the failing tests:** `reads_small_and_multi_extent_files` (5 MiB, bytes `i % 251`); `reads_sparse_file_holes_as_zero`; `reads_legacy_block_mapped_file` (a file whose inode `debugfs` converts with `set_inode_field … flags 0` and block pointers); `deep_extent_tree_is_read` (2,000 extents via `debugfs` `write`/`punch`, depth ≥ 1); `readdir_lists_entries_with_types_and_skips_tail`; `lookup_does_not_follow_symlinks`; `fast_and_slow_symlinks_read_back` (59- and 200-byte targets); `stat_reports_mode_owner_size_times_and_dev` (rev 6: includes a file whose owner `debugfs sif … uid 70000` sets above 65,535); `huge_file_block_count_is_scaled`; `corrupt_images_return_errors` (bad magic, extent past the end, `rec_len` 0 and past the block, inode 0 and past `s_inodes_count`: `EUCLEAN`/`EINVAL`/`EIO`, no panic); `checksum_mismatch_is_euclean` (flip one byte of an inode, an extent block, a directory block).
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement. No caching beyond the B1 read cache and the per-mount descriptor table.
- [ ] **Step 4:** Run `just check-kernel`. Expected: PASS. Linux fallback: `git diff --stat` as in Task 1.
- [ ] **Step 5:** Document the read path in `docs/kernel-build.md`; append a worklog entry. Commit: `feat(kernel): read ext4 files, directories and symlinks`.

### Task 4: Read-only ext4 backend, exec from any filesystem

**Files:**
- Modify: `kernel/crates/hatos-kernel/src/vfs/{backend.rs,mod.rs}` (`Backend::Ext4(SpinLock<Ext4Fs<SdPartition>>)`, `FileObject::Ext4File { pathref, ino, offset }`), `kernel/crates/hatos-kernel/src/syscall/fs.rs` (`mount` of `ext4`, ownership claim), `kernel/crates/hatos-kernel/src/sched/mod.rs` (exec through `read_file_bytes` on any backend), `crates/hatos-kcheck/{Cargo.toml,src/exec_check.rs,src/sha256.rs,src/dac_check.rs}` (dependency `sha2`, pure Rust; `dac_check.rs` rev 6), `Cargo.lock`, `README.md` (kernel feature list: read-only ext4 and exec from any filesystem; Limits: ext4 is read-only until 1a.3, finding M2), `docs/kernel-build.md`, `docs/architecture.md`, `worklog.md`

**Interfaces (Produces):** `mount(source, target, "ext4", MS_RDONLY|…, data)` (rev 6: `CAP_SYS_ADMIN` required, 1a.1 Task 5): the source must resolve to a `/dev/mmcblk0pN` block node (`ENOTBLK` otherwise); opening or executing an ext4 file applies `Credentials::can_access` with the inode's `uid`/`gid`/mode when `euid != 0` (`EACCES`; rev 6, as `MemFs` since `0916ee9`); rev 7 (review I4): every ext4 directory the walker looks a name up in must grant search (`X_OK`) to the caller when `euid != 0`, checked in the walker's `FsQuery::lookup` for the ext4 backend before the name is read (`EACCES`), so a file below a `0700` root-owned directory is unreachable for uid 1000 even if the file itself is `0644`; a partition already owned (the same partition mounted twice, or swap) gives `EBUSY` through the ownership registry; without `MS_RDONLY` the result is `EROFS` in this plan. `statfs` per backend. `execve` and the Wi-Fi firmware loader read through any backend; `MS_NOEXEC` gives `EACCES`.

- [ ] **Step 1: Write the failing tests:** the logic is covered by Tasks 1–3; add `hatos-kcheck exec-check PATH` (host test `exec_check_reports_missing_and_non_elf` with a fake `Sys`), which `execve`s a given binary with `--version`-like arguments and reports the exit status, and `hatos-kcheck sha256 PATH` (rev 5, finding I11: the guest has no `sha256sum` applet; host tests `sha256_matches_known_vectors` and `sha256_of_a_file_matches_the_host_sha256sum`), which prints the hex digest; rev 6: `hatos-kcheck dac-check PATH` (host tests `dac_check_sequence_with_fake_sys`, which records `fork`, `setresgid(1000,…)`, `setresuid(1000,…)` and the `open`, and `dac_check_refuses_when_not_root`); rev 7: `dac-check --expect ok|eacces PATH` (the gate checks a `0600` root file → `eacces`, a `0644` file below a `0700` root directory → `eacces`, and a `0644` file below a `0755` directory → `ok`; host test `dac_check_expectation_with_fake_sys`).
- [ ] **Step 2:** Run `cargo nextest run --locked -p hatos-kcheck`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `just check && just check-kernel && just build-rust-kernel && just smoke-rust-vfs`. Expected: PASS. Linux fallback: `just build-linux && just smoke-linux`.
- [ ] **Step 5:** Document read-only ext4 mounts and exec from any filesystem in `docs/kernel-build.md`, the kernel row of `docs/architecture.md`, and the README feature list and Limits; append a worklog entry. Commit: `feat(kernel): mount ext4 read-only and exec from any filesystem`.

### Task 5: QEMU gate `smoke-rust-ext4-ro`, docs, PR B2

**Files:**
- Create: `scripts/smoke-rust-ext4-ro.py`
- Modify: `justfile` (`smoke-rust-ext4-ro: build-rust-kernel` plus the `hatos-image` build), `docs/testing.md`, `docs/commands.md`, `worklog.md`

- [ ] **Step 1:** Write the smoke. Fixture root list: `dir /usr 755 0 0`, `dir /usr/bin 755 0 0`, `file /usr/bin/coreutils build/guest-tools/bin/coreutils 755 0 0`, `slink /bin usr/bin 777 0 0`, `file /etc/marker build/fixtures/marker 644 0 0`, and a 3 MiB `file /big build/fixtures/big 644 0 0` whose bytes are `i % 251`; data layout `version 1`, `dir /home 755`; `snapshot=True`. Checks with `GuestShell`: `printf 'LABEL=hatos-root /mnt/r ext4 ro 0 0\n' > /run/t.fstab; hatos-mount /run/t.fstab` rc 0 (brush does the redirection; there is no `mount` applet); `/proc/self/mountinfo` shows `179:2 / /mnt/r ro`; `/mnt/r/bin/coreutils echo exec-from-ext4` prints it; `hatos-kcheck sha256 /mnt/r/big` equals the host value; `cat /mnt/r/etc/marker` matches; `touch /mnt/r/x` fails with `Read-only file system`; (rev 6) `hatos-kcheck dac-check /mnt/r/etc/secret` prints `ok` (the fixture root list adds `file /etc/secret build/fixtures/marker 600 0 0`); rev 7: `hatos-kcheck dac-check --expect eacces /mnt/r/priv/open` and `hatos-kcheck dac-check --expect ok /mnt/r/etc/marker` each print `ok` (the root list adds `dir /priv 700 0 0` and `file /priv/open build/fixtures/marker 644 0 0`, so search permission on `/priv` is what refuses); a read/write mount of p4 fails with `EROFS`; `hatos-kcheck exec-check /mnt/r/bin/coreutils` passes; remount of a tmpfs with `noexec` then exec gives `Permission denied`; `hatosctl poweroff` with `expect_guest_poweroff(proc, qmp, serial=log, kernel="rust")`. It prints `PASS [qemu]: read-only ext4, checksums, exec from ext4`.
- [ ] **Step 2:** Run `just smoke-rust-ext4-ro`. Expected: the PASS line.
- [ ] **Step 3:** Run `just check && just check-no-c`, `just smoke-rust-vfs`, and the 1a.1 baseline list; Linux fallback `just build-linux && just smoke-linux`.
- [ ] **Step 4:** Update `docs/testing.md` and `docs/commands.md` (the gate); append a worklog entry with the results. Commit: `test(kernel): add the QEMU read-only ext4 gate`.
- [ ] **Step 5:** Push and open PR B2 "Rust kernel: read-only ext4 and exec from any filesystem". Merge once the required checks pass; quote the SonarCloud result from `gh pr checks`.
