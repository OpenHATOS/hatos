# Rust Kernel Storage 1a.4: Storage Teardown and Clean Shutdown

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Leave every read/write ext4 filesystem either verifiably clean or honestly "not clean" on unmount, lazy unmount, remount read-only, reboot and poweroff, with one filesystem-wide write state shared by every mount, bind alias and detached mount of it, and report every failure (finding 3, rev 5 finding C5).

**Architecture:** `kernel-core/src/ext4/lifecycle.rs` holds the pure state machine (`ReadWrite → ReadOnly | Frozen | Error`, finalization) and the decision of when a filesystem may be marked clean. `hatos-kernel` wires it to `umount2`, both kinds of `MS_REMOUNT`, every write admission, the release path of the last reference, and a `vfs::shutdown_storage()` called in every `REBOOT` arm before the CPU stops.

**Tech Stack:** Rust 2024, `no_std` + `alloc`; host e2fsprogs 1.47.x; QEMU `raspi3b`.

**Plan position:** Plan 1a.4 of 5 (revision 5), PR B4. Requires B3. Plan 1 Task 4 (PID 1 teardown) builds on it.

## Global Constraints

- All shared constraints apply, especially partition ownership and the persistence contract.
- **One write state per filesystem (finding C5):** each ext4 `FsId` has `FsWrite { state: ReadWrite | ReadOnly | Frozen | Error, write_opens, orphans }`, shared by every mount of it: the original mount, every bind alias, and every detached mount still referenced. Per-mount flags (`MS_REMOUNT|MS_BIND|MS_RDONLY`) only refuse writes through that mount; they never change `state` and never mark anything clean.
- **Admission:** every operation that can write the filesystem (open for writing, create, mkdir, symlink, rename, unlink, rmdir, truncate, `set_mode`/`set_times`, and the release of the last reference to an orphan) takes the filesystem lock, checks `state == ReadWrite` and the mount's own flags, and only then proceeds (`EROFS` otherwise); `write_opens` counts files open for writing on any mount of the filesystem. State transitions (remount read-only, freeze, error, finalization) take the same lock, so an admission either completes before a transition or is refused after it. Lock order: VFS state → filesystem lock → `OWNERS` → `DISK`.
- **Clean marking rule:** a filesystem is marked clean (final commit, checkpoint, journal empty, `recover` cleared, `VALID_FS` set, `s_wtime` updated) only when its `state` has left `ReadWrite` (remounted read-only, frozen, or being finalized) **and** `write_opens == 0` **and** `orphans == 0`. Read-only open files, cwds and directory references do not block it: nothing can write once `state` has left `ReadWrite`. Otherwise the kernel commits and checkpoints, leaves `recover` set, and logs `ext4: {label}: left not clean ({files} write-open files, {orphans} orphans)`; the next mount replays an empty log and processes the orphans.
- **Remount read-only (filesystem-wide):** `MS_REMOUNT|MS_RDONLY` without `MS_BIND` gives `EBUSY` while `write_opens > 0` on **any** mount or alias of the filesystem, or `orphans > 0` (Linux refuses pending unlinks the same way); otherwise it sets `state = ReadOnly`, commits, checkpoints and marks clean, and every mount of the filesystem reports `ro` in its super options. Files opened read-only before keep working. `MS_REMOUNT` back to read/write sets `recover` again (an anchor write) and `state = ReadWrite`.
- **Freeze:** `shutdown_storage()` takes each read/write ext4 filesystem's lock (mounted or detached but still referenced), sets `state = Frozen` first (so no admission can follow), commits, checkpoints, applies the clean marking rule, and releases nothing. A frozen filesystem performs no further disk writes: admissions get `EROFS`, and a release after freeze changes only memory (an orphan stays on the on-disk list for the next mount). It runs in the `RESTART`, `RESTART2`, `POWER_OFF` and `HALT` arms, so reboot and poweroff get the same teardown (finding 15).
- **Unmount:** `umount2` without `MNT_DETACH` keeps the 1a.1 busy rules. When the mount was the filesystem's last one (no other mount, alias or detached reference), the filesystem is finalized: `state` leaves `ReadWrite`, the clean marking rule runs (no references remain, so it marks clean), and the partition's ownership is released. If the final commit or the clean-mark write fails it returns `EIO`; the mount stays in place, the filesystem is in `Error` (read-only), ownership is kept, and the volume is never reported clean. When other mounts of the filesystem remain, unmount removes only this mount.
- **Lazy unmount:** `MNT_DETACH` removes the subtree from the namespace at once; the filesystem keeps its partition ownership (so `mount` of that partition and `swapon` on it give `EBUSY`) until its last reference drops, then it is finalized as above and logs `ext4: {label}: finalized after lazy unmount`. Finalization errors are logged with the label and errno and counted in the next `shutdown_storage` report.
- **Separate userspace and kernel results (finding C5):** PID 1's teardown (plan 1 Task 4) reports only what user space saw (`HATOS storage teardown (userspace): clean|{n} errors`); the kernel's final word is `HATOS-kernel: storage frozen ({clean} clean, {dirty} not clean, {errors} errors)`, printed before `powering off` or the reset. A smoke treats teardown as clean only when both say so.

## Review Focus

1. **Never "clean" while anything can still write, through any alias.** → `clean_mark_requires_fs_read_only_no_writers_no_orphans`, `remount_ro_with_writer_on_bind_alias_is_ebusy`, `remount_ro_with_detached_writer_is_ebusy`, `per_mount_ro_bind_never_marks_clean`, `admission_and_transitions_are_serialized`.
2. **Failures reach the caller or the final report.** → `final_commit_failure_returns_eio_and_stays_mounted`, `finalization_error_is_counted_at_shutdown`.
3. **A detached filesystem keeps its partition.** → `detached_filesystem_keeps_ownership_until_finalized`, gate boot 1.
4. **Reboot and poweroff behave alike.** → the gate's reboot and poweroff boots.
5. **Unlinked open file at shutdown.** → `shutdown_with_unlinked_open_file_leaves_orphan_for_next_mount`, gate boot 2.

---

### Task 1: Lifecycle state machine (`kernel-core`)

**Files:**
- Create: `kernel/crates/kernel-core/src/ext4/lifecycle.rs`, `kernel/crates/kernel-core/tests/ext4_lifecycle.rs`
- Modify: `kernel/crates/kernel-core/src/ext4/mod.rs` (`FsWrite`, `Ext4Fs::admit_write`, `Ext4Fs::remount_ro`, `Ext4Fs::freeze`, `Ext4Fs::finish_unmount`), `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces):** `FsWrite { state, write_opens, orphans }`; `Ext4Fs::admit_write(&mut self, kind) -> Result<Admission, i64>` (`EROFS` unless `ReadWrite`; the `Admission` guard decrements `write_opens` for opens on drop); `Ext4Fs::remount_ro(&mut self) -> Result<(), i64>` (`EBUSY` with writers or orphans); `Ext4Fs::remount_rw(&mut self) -> Result<(), i64>`; `Ext4Fs::freeze(&mut self) -> Result<CleanState { Clean, LeftDirty { files, orphans } }, i64>`; `Ext4Fs::finish_unmount(self) -> Result<(), (Self, i64)>` (gives the filesystem back on failure, read-only and in `Error`).

- [ ] **Step 1: Write the failing tests:** `clean_mark_requires_fs_read_only_no_writers_no_orphans`; `readers_do_not_block_clean_mark_after_remount_ro`; `remount_ro_with_writer_on_bind_alias_is_ebusy` (the counter is per filesystem: a write-open from a second mount id blocks it); `remount_ro_with_detached_writer_is_ebusy`; `remount_ro_with_orphan_is_ebusy`; `per_mount_ro_bind_never_marks_clean`; `admission_after_freeze_is_erofs`; `admission_and_transitions_are_serialized` (a model checker enumerates every interleaving of two admissions, a last-close orphan release, `remount_ro` and `freeze` over the lock: no admission succeeds after a clean mark, and a clean mark never happens with `write_opens > 0` or `orphans > 0`); `clean_unmount_clears_recover_and_sets_valid_fs` (`dumpe2fs -h`: `clean`, no `needs_recovery`; `e2fsck -fn` exit 0); `release_after_freeze_writes_nothing` (write-counting device); `shutdown_with_unlinked_open_file_leaves_orphan_for_next_mount` (freeze with a held unlinked inode: `LeftDirty`; a new mount frees the orphan; `e2fsck -fn` exit 0 after a clean unmount); `final_commit_failure_returns_eio_and_stays_mounted` (`FaultDevice::FailAt`); `clean_mark_tear_is_detected_and_repairable` (C3: every cut and in-model tear of the clean-mark write; a tear between sectors 2 and 3 gives `EUCLEAN` at the next mount, `e2fsck -fy` repairs it, every committed step is present, `e2fsck -fn` exits 0; other cuts leave a volume that mounts clean or replays); `remount_rw_sets_recover_again`.
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `just check-kernel`. Expected: PASS. Linux fallback: `git diff --stat` shows only `kernel/`, `docs/`, `worklog.md`.
- [ ] **Step 5:** Document the write state, admission, the clean marking rule and the torn clean-mark case; append a worklog entry. Commit: `feat(kernel): add the ext4 filesystem-wide write state and clean-marking lifecycle`.

### Task 2: Kernel wiring for unmount, lazy unmount, remount, ownership and reboot

**Files:**
- Modify: `kernel/crates/hatos-kernel/src/vfs/{mod.rs,backend.rs}` (`shutdown_storage`, admission calls in every modifying path, finalize-on-last-release list, ownership release at finalization), `kernel/crates/hatos-kernel/src/syscall/{mod.rs,fs.rs}` (`REBOOT` arms, `umount2`, both remount kinds), `crates/hatos-kcheck/src/teardown.rs` (`hatos-kcheck teardown-busy DIR`, `hatos-kcheck hold-open PATH [--write]`, `hatos-kcheck mount-busy SRC TARGET`), `scripts/smoke-rust-ext4-rw.py` (finding I11: its Boot 2 now expects `Filesystem state: clean` and no `needs_recovery` after the clean poweroff, and Boot 3's mount logs `journal clean`), `README.md` (kernel feature list: clean ext4 teardown on reboot and poweroff; finding M2), `docs/kernel-build.md`, `docs/architecture.md`, `worklog.md`

**Interfaces (Produces):** `vfs::shutdown_storage() -> ShutdownReport { clean, left_dirty, errors }` (errors include finalization errors logged since boot), logged per filesystem and as `HATOS-kernel: storage frozen ({clean} clean, {dirty} not clean, {errors} errors)` before `powering off` or the reset. `hatos-kcheck teardown-busy DIR`: `umount2` with an open fd → `EBUSY`; with a cwd inside → `EBUSY`; with a write fd through a bind alias of `DIR` (it creates the alias at `DIR.alias`), `MS_REMOUNT|MS_RDONLY` on `DIR` → `EBUSY`; a per-mount read-only bind remount succeeds but the filesystem stays writable through the other mount; after closing, remount read-only succeeds and a read-only fd still reads. `hatos-kcheck hold-open PATH [--write]`: creates, unlinks (unless `--write`, which keeps the name and holds a write fd) and holds the file, printing `KCHECK hold-open phase=ready` and sleeping until killed. `hatos-kcheck mount-busy SRC TARGET` expects `mount(SRC, TARGET, "ext4")` to give `EBUSY` and prints `ok`.

- [ ] **Step 1: Write the failing tests:** host `hatos-kcheck`: `teardown_busy_logic_with_fake_sys` (each branch, including the alias writer), `hold_open_creates_unlinks_and_waits` (host tmpdir, killed by the test), `hold_open_write_keeps_the_name`, `mount_busy_reports_unexpected_success_with_fake_sys`; `kernel-core`: `detached_filesystem_keeps_ownership_until_finalized` (a `MountTree` plus `OwnerRegistry` model: detach with a writer, `claim_fs` and `begin_swap` → `EBUSY`; release → finalized, then both succeed), `finalization_error_is_counted_at_shutdown`.
- [ ] **Step 2:** Run `just check-kernel && cargo nextest run --locked -p hatos-kcheck`. Expected: FAIL.
- [ ] **Step 3:** Implement, and update `smoke-rust-ext4-rw.py` to the new clean expectations in this same commit.
- [ ] **Step 4:** Run `just check && just check-kernel && just build-rust-kernel && just smoke-rust-ext4-rw` (the updated smoke). Expected: PASS. Linux fallback: `just build-linux && just smoke-linux`.
- [ ] **Step 5:** Document teardown, the write state and ownership at finalization in `docs/kernel-build.md`, `docs/architecture.md` and the README feature list; append a worklog entry. Commit: `feat(kernel): freeze and mark ext4 clean on unmount, reboot and poweroff`.

### Task 3: QEMU gate `smoke-rust-storage-shutdown`, PR B4

**Files:**
- Create: `scripts/smoke-rust-storage-shutdown.py`
- Modify: `justfile` (`smoke-rust-storage-shutdown: build-rust-kernel` plus the `hatos-image` build), `docs/testing.md`, `docs/commands.md`, `worklog.md`

- [ ] **Step 1:** Write the smoke (fixture, `snapshot=False`, a QMP socket, each QEMU reaped before the next step; background holders use `GuestShell.start_bg` and wait for `phase=ready`).
  - **Boot 1:** mount p4 at `/mnt/d`; `hatos-kcheck teardown-busy /mnt/d` PASS; start `hold-open /mnt/d/x --write` and wait for ready; `umount2(MNT_DETACH)` of `/mnt/d` through `hatos-kcheck`; `hatos-kcheck mount-busy /dev/mmcblk0p4 /mnt/e` prints `ok` (the detached filesystem still owns p4); kill the holder; the log has `finalized after lazy unmount`; mount p4 at `/mnt/d` again (succeeds); `hatosctl reboot`; `expect_guest_reset(qmp)`; the log has `marked clean` and `storage frozen (… 0 errors)` before the reset line.
  - **Boot 2** (the same QEMU process, after the watchdog reset): mount p4 (the log has `journal clean`, no replay); start `hold-open /mnt/d/y` (unlinked) and wait for ready; `hatosctl poweroff`; `expect_guest_poweroff(proc, qmp, serial=log, kernel="rust")`; the log has `left not clean (1 write-open files, 1 orphans)` (the holder keeps its read/write fd) and `storage frozen (0 clean, 1 not clean, 0 errors)`.
  - **Boot 3:** mount p4; the log has `orphan inode … freed`; `hatosctl poweroff` with no holder; the log has `marked clean` and `storage frozen (… 0 not clean, 0 errors)`. Host: `hatos-image extract --part 4`, then `dumpe2fs -h` shows `clean` and no `needs_recovery`, and `e2fsck -fn` exits 0.
  It prints `PASS [qemu]: busy and lazy unmount, partition ownership, remount read-only, clean reboot and poweroff, orphan at shutdown`.
- [ ] **Step 2:** Run `just smoke-rust-storage-shutdown`. Expected: the PASS line.
- [ ] **Step 3:** Run `just check && just check-no-c && just coverage`, `just smoke-rust-vfs && just smoke-rust-ext4-ro && just smoke-rust-ext4-rw`, and the 1a.1 baseline list; Linux fallback `just build-linux && just smoke-linux`.
- [ ] **Step 4:** Update `docs/testing.md` and `docs/commands.md` (the gate); append a worklog entry with the results. Commit: `test(kernel): add the QEMU storage teardown gate`.
- [ ] **Step 5:** Push and open PR B4 "Rust kernel: clean ext4 teardown on unmount, reboot and poweroff". Merge once the required checks pass; quote the SonarCloud result from `gh pr checks`.

## Rulings

1. **Ruling:** a failed `umount2` final commit leaves the mount in place, read-only, and returns `EIO` — Linux detaches anyway, but HATOS's PID 1 must be able to see and count the failure, and a detached volume could not be reported — **cost if wrong:** a broken card keeps one read-only mount until poweroff, which is harmless.
2. **Ruling:** the kernel's `shutdown_storage` is a safety net, not the normal path — PID 1 (plan 1 Task 4) kills, reaps and unmounts first, so the kernel normally finds nothing mounted read/write — **cost if wrong:** none; a missed volume is still committed and honestly marked, and the kernel's line reports it.
3. **Ruling (rev 5, C5):** read-only open files and directory references do not prevent a clean mark once the filesystem is read-only for every mount — nothing can write through them, and requiring zero references would make a remount read-only of `/` or `/data` impossible while a shell sits in it — **cost if wrong:** none known; a reader that later needs write access must remount, as on Linux.
4. **Ruling (rev 5, C5):** a filesystem-wide remount read-only refuses while orphans exist — Linux refuses pending unlinks the same way, and processing orphans during a remount would mean freeing blocks while switching to read-only — **cost if wrong:** PID 1 must close every unlinked file (it kills all processes first) before the root's remount succeeds.
