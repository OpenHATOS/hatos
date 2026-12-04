# Rust Kernel Storage 1a.3: jbd2 Journal and Writable ext4

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replay and write the ext4 jbd2 journal on the Rust kernel (owner decision D1), make HATOS-format ext4 writable with ordered-data transactions, process the orphan list, and implement `fsync`, `fdatasync`, `syncfs` and `sync`, so that an unclean shutdown is recovered by journal replay on either kernel.

**Architecture:** `kernel-core/src/jbd2/` (on-disk format, three-pass recovery, transaction commit and checkpoint) and the write half of `kernel-core/src/ext4/` (allocator, inode and directory writes, extent growth, orphans) are pure and tested against e2fsprogs as the reference: Rust replays journals written by `debugfs`, and `e2fsck` replays journals written by Rust. A power-cut matrix proves atomicity. `hatos-kernel` turns on read/write mounts and the sync syscalls.

**Tech Stack:** Rust 2024, `no_std` + `alloc`; host e2fsprogs 1.47.x (`debugfs` `jo`/`jw`/`jc` journal commands, `e2fsck`, `dumpe2fs`, `logdump`); QEMU `raspi3b`.

**Plan position:** Plan 1a.3 of 5, PR B3. Shared format, durability contract and rulings: `2026-12-04-rust-kernel-storage.md`. Requires B2. Next: 1a.4.

## Global Constraints

- All shared constraints apply, especially the **durability contract** and Shared Rulings 1–6 and 12.
- **Write ordering inside a commit** (all writes are synchronous single-sector CMD24 writes, completed in issue order; the SDHOST driver never enables a card cache):
  1. Ordered data: file data for newly allocated blocks is already at its home location (written by `write(2)` before the operation finished).
  2. Journal superblock: `s_start = first log block`, `s_sequence = T`.
  3. Descriptor block(s) with v3 tags (block number, flags, `crc32c` of the block), then the metadata block copies (a copy whose first word is the jbd2 magic is escaped).
  4. Commit block with its `CSUM_V3` checksum.
  5. Checkpoint: every metadata block of T to its home location.
  6. Journal superblock: `s_start = 0`, `s_sequence = T + 1`.
  A power cut before 4 completes leaves T invisible; after 4, replay rewrites T's blocks; after 6, the log is empty.
- **Superblock state:** a read/write mount sets `recover` and clears `VALID_FS` (written directly, before any transaction); a clean unmount (1a.4) commits, checkpoints, then clears `recover` and sets `VALID_FS`. After a hard stop the volume shows `needs_recovery`, and every later mount replays.
- **Recovery** (on every mount with `recover`, read-only included, unless `ro,norecovery`): scan (find the last valid commit, checking descriptor-tag and commit checksums, sequence numbers and log wrap), revoke (collect `(block, seq)`), replay (write each block whose newest revoke is older than its transaction), then write the empty journal superblock, then run orphan processing (below), then continue the mount. Journal superblock incompat outside {`revoke`, `csum_v3`} gives `EINVAL`. The log line is `ext4: {label}: journal replayed ({n} transactions)` or `ext4: {label}: journal clean`.
- **Transactions:** one VFS operation is inside one transaction; before an operation starts, the running transaction commits if it holds more than 256 − (the operation's credit) blocks. Each operation type has a fixed credit (for example rename 12, create 8, a write allocating one extent 6, truncate per batch of 64 freed extents 16). Commit also on `fsync`/`fdatasync`/`syncfs`/`sync` and when the transaction is 5 s old (checked at each operation on that filesystem and by `vfs::poll_periodic()` from the idle loop, beside the existing `net`, `hid` and `audio` polls). `commit=N` from the mount options changes the age.
- **Orphans:** an unlink that leaves an inode open, and a truncate that spans transactions, put the inode on the superblock orphan list (`s_last_orphan`, chained through `i_dtime`) in the same transaction. The last release, or the final truncate batch, removes it. Orphan processing at mount frees inodes with `i_links_count == 0` and truncates the others to `i_size`, each in its own transaction, logging `ext4: {label}: orphan inode {ino} freed|truncated`.
- **Error state:** an I/O error during commit or checkpoint sets the in-memory error state, tries to write `ERROR_FS`, and makes the mount read-only (`EROFS` for later modifications, `EIO` from `fsync`/`syncfs`). `errors=continue` and `errors=panic` behave as `remount-ro` (Ruling 3 below).
- **No user memory under fs or disk locks:** `write(2)` copies user data into a kernel bounce buffer before taking the filesystem lock, and `read(2)` copies out after releasing it, so a page fault (1a.5 swap-in) never happens while a filesystem or `DISK` lock is held.
- `hatos.ext4.defer_checkpoint=1` on the kernel command line skips steps 5–6 until unmount, leaving committed transactions in the log so `e2fsck` and Linux can be checked replaying Rust-written journals. Smokes use it; normal boots never do.

## Review Focus

1. **Power cut anywhere is atomic and repair-free** (finding 1, re-derived for a journal). → `power_cut_matrix_is_atomic_and_fsck_clean`, `torn_journal_block_is_not_replayed`, `torn_commit_block_discards_the_transaction`.
2. **Interoperability with the reference implementation.** → `replays_e2fsprogs_written_transactions`, `revoked_blocks_are_not_replayed`, `log_wrap_is_replayed`, `e2fsck_replays_rust_written_transactions`.
3. **Freed blocks are not reused before commit.** → `freed_block_is_not_reused_before_commit`.
4. **Syscall-level behavior on ext4** (finding 9): truncate, append, offsets through `dup`/`fork`, `chmod`/`utimensat`, cross-filesystem rename, read-only errors. → `hatos-kcheck fs-semantics` on ext4 in the gate.
5. **Linux artifacts:** files with link count > 1 and xattr blocks written by Linux are handled on delete. → `unlink_of_linux_hard_link_decrements_count`, `deleting_inode_drops_xattr_block_refcount`.

---

### Task 1: jbd2 format and recovery

**Files:**
- Create: `kernel/crates/kernel-core/src/jbd2/{mod.rs,format.rs,recovery.rs}`, `kernel/crates/kernel-core/tests/jbd2_recovery.rs`
- Modify: `kernel/crates/kernel-core/src/lib.rs`, `kernel/crates/kernel-core/src/ext4/mod.rs` (journal inode access, `recover` handling replaces the 1a.2 refusal), `kernel/crates/kernel-core/tests/common/mod.rs` (`debugfs_script(img, lines)`), `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces):** `JournalSuperblock::parse/encode` (v2, checksummed); `DescriptorBlock`, `Tag3`, `RevokeBlock`, `CommitBlock` encode and decode; `recover(dev, journal: &JournalMap) -> Result<RecoveryReport { transactions, blocks_replayed, revoked }, i64>` where `JournalMap` maps log blocks to device blocks through the journal inode's extents.

- [ ] **Step 1: Write the failing tests** (images from `mkfs`, journals written with `debugfs -w` scripts using `jo -c`, `jw -b <blocks> <file>`, `jw -r <blocks>`, `jc`): `replays_e2fsprogs_written_transactions` (Rust replay on one copy, `e2fsck -fy` on another: every block equal, and `e2fsck -fn` exit 0 on both); `revoked_blocks_are_not_replayed`; `log_wrap_is_replayed` (enough transactions to wrap a 4 MiB journal); `torn_journal_block_is_not_replayed` (one sector of a logged block overwritten: the transaction fails its tag checksum and is not replayed, earlier ones are); `torn_commit_block_discards_the_transaction`; `stale_transaction_with_old_sequence_is_ignored`; `unsupported_journal_feature_is_einval` (`CSUM_V2`, `ASYNC_COMMIT`, `64BIT`); `ro_norecovery_mount_skips_replay`; `clean_journal_mounts_without_writes` (a write-counting device sees zero writes).
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `just check-kernel`. Expected: PASS. Linux fallback: `git diff --stat` shows only `kernel/`, `docs/`, `worklog.md`.
- [ ] **Step 5:** Document recovery in `docs/kernel-build.md`; append a worklog entry. Commit: `feat(kernel): replay ext4 jbd2 journals`.

### Task 2: Transactions, commit and checkpoint

**Files:**
- Create: `kernel/crates/kernel-core/src/jbd2/txn.rs`, `kernel/crates/kernel-core/tests/jbd2_commit.rs`
- Modify: `kernel/crates/kernel-core/src/ext4/mod.rs` (metadata reads consult the running transaction first), `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces):** `Journal::begin(credits) -> Handle`; `Handle::get_write(block) -> &mut [u8; 4096]` (copies the block into the transaction once); `Journal::commit(dev) -> Result<(), i64>` with the six-step order from Global Constraints; `Journal::checkpoint_deferred(bool)`; `CommitPolicy { max_blocks: 256, max_age_ns }`; `Journal::needs_commit(now, next_credits) -> bool`.

- [ ] **Step 1: Write the failing tests:** `commit_writes_in_the_documented_order` (a recording device: the sequence of written blocks matches steps 2–6); `e2fsck_replays_rust_written_transactions` (commit with deferred checkpoint, then `e2fsck -fy` on a copy: the home blocks hold the new contents, `e2fsck -fn` exit 0); `escaped_block_round_trips` (a metadata block starting with `0xC03B3998`); `commit_policy_by_size_and_age`; `transaction_never_exceeds_the_journal` (a 4 MiB journal and a 256-block cap: commit happens before overflow).
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `just check-kernel`. Expected: PASS. Linux fallback: as in Task 1.
- [ ] **Step 5:** Document the commit order and policy; append a worklog entry. Commit: `feat(kernel): commit and checkpoint jbd2 transactions`.

### Task 3: Writable ext4 operations

**Files:**
- Create: `kernel/crates/kernel-core/src/ext4/{alloc.rs,write.rs,orphan.rs}`, `kernel/crates/kernel-core/tests/ext4_write.rs`
- Modify: `kernel/crates/kernel-core/src/ext4/*` (checksums written for every changed structure), `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces)**, each `Result<_, i64>`, `EROFS` on a read-only mount, one transaction per call: `create`, `mkdir` (`.`, `..`, parent link count, `dir_nlink` above 64,999 links, `bg_used_dirs_count`), `symlink`, `write` (allocation near the inode's group, extending the last extent when contiguous; depth ≤ 1, Shared Ruling 4), `truncate` (multi-transaction with the orphan list when large; zeroes the tail of the last partial block), `unlink` (honors `i_links_count > 1`; drops the xattr block reference, Shared Ruling 6), `rmdir` (`ENOTEMPTY`), `rename` (same and cross directory; replacing an existing file or empty directory; a directory move updates `..` and both parents' link counts; moving into its own subtree is `EINVAL`), `set_mode`, `set_times`, `hold(ino)`/`release(ino)` (orphan on unlink while held). New directory blocks carry the `metadata_csum` tail entry; directories are linear (no `dir_index`).

- [ ] **Step 1: Write the failing tests** (`ext4_write.rs`; after every test the image is unmounted through the 1a.4-independent `Ext4Fs::unmount_for_test`, then `e2fsck -fn` must exit 0 and `debugfs` checks contents): `create_write_read_back`; `append_extends_last_extent`; `write_past_end_leaves_a_hole`; `truncate_frees_blocks_and_counts_match`; `large_truncate_spans_transactions_with_orphan`; `mkdir_rmdir_and_link_counts`; `rmdir_non_empty_is_enotempty`; `rename_same_dir_cross_dir_and_replace`; `rename_directory_updates_dotdot`; `rename_into_own_subtree_is_einval`; `symlink_fast_and_slow`; `set_mode_and_times_persist`; `directory_grows_past_one_block`; `file_grows_to_depth_one_extent_tree`; `depth_two_growth_is_efbig`; `enospc_leaves_fs_consistent`; `unlinked_open_file_stays_readable_until_release`; `freed_block_is_not_reused_before_commit`; `unlink_of_linux_hard_link_decrements_count`; `deleting_inode_drops_xattr_block_refcount`; `orphans_are_processed_at_mount` (an image with two orphans left by a cut: one freed, one truncated); `io_error_during_commit_remounts_read_only` (a device failing the Nth write: later writes `EROFS`, `fsync` `EIO`, and a fresh mount replays to a consistent state); `write_scenarios_match_the_model` (500 random operations from a fixed seed with an in-test xorshift, mirrored by an in-memory model; model and image agree; fsck clean).
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `just check-kernel`. Expected: PASS. Linux fallback: as in Task 1.
- [ ] **Step 5:** Document the write path, transactions per operation, orphans and the error state in `docs/kernel-build.md`; append a worklog entry with the fsck results. Commit: `feat(kernel): write ext4 through the journal`.

### Task 4: Power-cut matrix

**Files:**
- Create: `kernel/crates/kernel-core/tests/ext4_power_cut.rs`, `kernel/crates/kernel-core/tests/common/fault.rs`
- Modify: `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces):** `FaultDevice<D>` with modes `CutAfter(n)` (later writes are dropped), `TearAt(n)` (write n stores only its first 256 bytes, then the device is cut), `FailAt(n)` (`EIO`).

- [ ] **Step 1: Write the failing test** `power_cut_matrix_is_atomic_and_fsck_clean`. Scenarios, each preceded by a committed baseline: cross-directory rename replacing a file; directory rename across parents; mkdir then rmdir; truncate of a 2,000-extent file; growth into a depth-1 extent tree; a write that hits `ENOSPC`; unlink of a held inode then release; 20 mixed operations under the batching policy. For every write index n of each scenario and each mode, the test remounts with a clean device (Rust replay) and asserts: the namespace and every committed file's contents equal the model either before or after each operation (single-operation scenarios), or after some committed prefix (the batched scenario); `e2fsck -fn` exits 0 after a Rust unmount; and on a second copy `e2fsck -fy` alone (reference replay) gives an `e2fsck -fn` exit 0 and the same namespace. Runtime is kept under 3 minutes by stepping n by 1 for metadata writes and by 8 inside data runs.
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL until any bug it finds is fixed; record each such bug in the worklog.
- [ ] **Step 3:** Fix what the matrix finds.
- [ ] **Step 4:** Run `just check-kernel`. Expected: PASS. Linux fallback: as in Task 1.
- [ ] **Step 5:** Document the matrix and its runtime; append a worklog entry. Commit: `test(kernel): prove ext4 journal atomicity under power cuts`.

### Task 5: Read/write mounts and sync syscalls in the kernel

**Files:**
- Modify: `kernel/crates/kernel-core/src/abi.rs` (`FSYNC = 82`, `FDATASYNC = 83`, `SYNCFS = 267`, `UTIMENSAT = 88`; first consumers here), `kernel/crates/hatos-kernel/src/syscall/{mod.rs,fs.rs}`, `kernel/crates/hatos-kernel/src/vfs/{backend.rs,mod.rs}`, `kernel/crates/hatos-kernel/src/sched/mod.rs` (idle-loop `vfs::poll_periodic()`), `kernel/crates/hatos-kernel/src/main.rs` (`hatos.ext4.defer_checkpoint=`), `crates/hatos-kcheck/src/{fs_semantics.rs,durability.rs}`, `docs/kernel-build.md`, `docs/architecture.md`, `worklog.md`

**Interfaces (Produces):** read/write ext4 mounts; `fsync`/`fdatasync`/`syncfs` commit the file's filesystem and return its error; `sync` commits every filesystem and returns 0; `utimensat`, `fchmod`, `fchmodat` take effect on ext4 and `MemFs`; `unlinkat`, `renameat2` (`RENAME_NOREPLACE` only), `ftruncate` and `O_APPEND` reach the ext4 operations. `hatos-kcheck durability write --dir D --tag T` writes a manifest of files with known contents and `fsync`s each; `hatos-kcheck durability verify --dir D --tag T` checks that each manifest file is either absent or complete and that every fsynced one is present.

- [ ] **Step 1: Write the failing tests:** host `hatos-kcheck`: `durability_write_then_verify_on_host`, `durability_verify_reports_partial_file`, `fs_semantics_covers_fsync_and_utimensat_on_host`.
- [ ] **Step 2:** Run `cargo nextest run -p hatos-kcheck`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `just check && just check-kernel && just build-rust-kernel && just smoke-rust-vfs && just smoke-rust-ext4-ro`. Expected: PASS. Linux fallback: `just build-linux && just smoke-linux`.
- [ ] **Step 5:** Document read/write mounts, the durability contract and the sync syscalls in `docs/kernel-build.md` and `docs/architecture.md`; append a worklog entry. Commit: `feat(kernel): mount ext4 read/write with journaled durability`.

### Task 6: QEMU gate `smoke-rust-ext4-rw`, docs, PR B3

**Files:**
- Create: `scripts/smoke-rust-ext4-rw.py`
- Modify: `justfile` (`smoke-rust-ext4-rw: build-rust-kernel` plus the `hatos-image` build; the smoke uses `hatos-image extract` from plan 1 Task 1), `docs/testing.md`, `docs/commands.md`, `README.md` (kernel features; Limits: depth-1 extent writes, no hard-link creation, no xattr writes), `worklog.md`

- [ ] **Step 1:** Write the smoke. One fixture per run (`build_fixture`), every boot with `snapshot=False` (finding 12), each QEMU stopped and reaped before the next boot or any host access to the fixture. Boot 1: mount p4 read/write at `/mnt/d` through `hatos-mount`; `hatos-kcheck fs-semantics /mnt/d/t` PASS; `hatos-kcheck durability write --dir /mnt/d/a --tag A` (fsynced); start `hatos-kcheck durability write --dir /mnt/d/b --tag B` in the background and SIGKILL the QEMU process after 2 s. Host: `hatos-image extract --part 4` shows `needs_recovery` in `dumpe2fs -h`. Boot 2: mount; the log has `ext4: hatos-data: journal replayed`; `durability verify` passes for A and for B; write tag C, `sync`, `hatosctl poweroff`, `expect_guest_poweroff`. Clean marking arrives in 1a.4, so here the host still sees `needs_recovery` after this poweroff, and boot 3 replays an empty log (`journal clean` is not yet expected; 1a.4 Task 3 tightens this smoke to expect `Filesystem state: clean`). Boot 3 with `hatos.ext4.defer_checkpoint=1`: mount, write tag D, `sync`, SIGKILL. Host: on an extracted copy `e2fsck -fy` (reference replay) then `e2fsck -fn` exit 0 and `debugfs -R "cat /d/…"` matches D's manifest. It prints `PASS [qemu]: journaled ext4 read/write, replay after hard stop, reference replay of Rust journals`.
- [ ] **Step 2:** Run `just smoke-rust-ext4-rw`. Expected: the PASS line.
- [ ] **Step 3:** Run `just check && just check-no-c && just coverage` (quote `hatos-kcheck` coverage), `just smoke-rust-vfs && just smoke-rust-ext4-ro`, and the 1a.1 baseline list; Linux fallback `just build-linux && just smoke-linux`.
- [ ] **Step 4:** Update the docs; file issues labelled `limitation` for extent depth > 1 writes, hard-link creation, xattr writes, and a sleeping filesystem lock (Shared Ruling 12). Append a worklog entry. Commit: `test(kernel): add the QEMU journaled ext4 gate`.
- [ ] **Step 5:** Push and open PR B3 "Rust kernel: journaled read/write ext4". The body lists results, issues, and the power-cut matrix size and runtime. Merge once the required checks pass.

## Rulings

1. **Ruling:** ordered-data mode only (no `data=journal`, no `data=writeback`) — it is Linux's default, so both kernels give the same guarantee — **cost if wrong:** in-place overwrites of file data are not atomic, as on Linux.
2. **Ruling:** the Rust writer never emits revoke records (Shared Ruling 2 makes them unnecessary) but recovery honors them — **cost if wrong:** none while the log holds one transaction at most.
3. **Ruling:** `errors=continue` and `errors=panic` are accepted and treated as `remount-ro` — continuing after a metadata I/O error risks the data the journal protects, and a kernel panic would strand the GUI — **cost if wrong:** a user who asked for `continue` gets a read-only volume.
4. **Ruling:** the power-cut model is "writes complete in order, a cut drops all later writes, and the write in flight may be torn" — synchronous CMD24 with the card cache off gives this order; the checksums detect the torn write — **cost if wrong:** a card that reorders internally can still lose the last transaction, which the v3 checksums then discard rather than replay.
