# Rust Kernel Storage 1a.4: Storage Teardown and Clean Shutdown

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Leave every read/write ext4 volume either verifiably clean or honestly "not clean" on unmount, lazy unmount, remount read-only, reboot and poweroff, and report every failure to the caller (finding 3).

**Architecture:** `kernel-core/src/ext4/lifecycle.rs` holds the pure state machine (`Mounted → Frozen → Clean | LeftDirty`) and the decision of when a volume may be marked clean. `hatos-kernel` wires it to `umount2`, `MS_REMOUNT|MS_RDONLY`, the release path of the last reference after `MNT_DETACH`, and a `vfs::shutdown_storage()` called in every `REBOOT` arm before the CPU stops.

**Tech Stack:** Rust 2024, `no_std` + `alloc`; host e2fsprogs 1.47.x; QEMU `raspi3b`.

**Plan position:** Plan 1a.4 of 5, PR B4. Requires B3. Plan 1 Task 4 (PID 1 teardown) builds on it.

## Global Constraints

- All shared constraints apply.
- **Clean marking rule:** a volume is marked clean (final commit, checkpoint, journal empty, `recover` cleared, `VALID_FS` set, `s_wtime` updated) only when it has no open file, no `PathRef` (cwd, root, directory fd), and an empty orphan list. Otherwise the kernel commits and checkpoints, leaves `recover` set, and logs `ext4: {label}: left not clean ({files} open files, {orphans} orphans)`; the next mount replays an empty log and processes the orphans.
- **Freeze:** `shutdown_storage()` takes each read/write ext4 filesystem's lock (mounted or detached but still referenced), commits, checkpoints, applies the clean marking rule, and sets `Frozen`. A frozen filesystem performs no further disk writes: modifying operations get `EROFS`, and a release after freeze changes only memory. It runs in the `RESTART`, `RESTART2`, `POWER_OFF` and `HALT` arms, so reboot and poweroff get the same teardown (finding 15).
- **Unmount:** `umount2` without `MNT_DETACH` keeps the 1a.1 busy rules; on success it applies the clean marking rule (which then always marks clean, since nothing references the volume) and returns `EIO` if the final commit or the clean-mark write fails. In that case the mount stays in place, read-only and in the error state, so PID 1 can count the failure and the volume is never reported clean.
- **Lazy unmount:** `MNT_DETACH` removes the subtree from the namespace at once; when the last reference drops, the filesystem is finalized with the clean marking rule and logs `ext4: {label}: finalized after lazy unmount`. Finalization errors are logged with the label and errno (there is no caller left to return them to).
- **Remount read-only:** `MS_REMOUNT|MS_RDONLY` gives `EBUSY` while any file on that mount is open for writing (Linux semantics); otherwise it commits, checkpoints and marks clean while staying mounted read-only. Files opened read-only before the remount keep working.

## Review Focus

1. **Never "clean" while something can still write or an orphan exists.** → `clean_mark_requires_no_refs_and_no_orphans`, `release_after_freeze_writes_nothing`.
2. **Failures reach the caller.** → `final_commit_failure_returns_eio_and_stays_mounted`.
3. **Reboot and poweroff behave alike.** → the gate's reboot and poweroff boots.
4. **Unlinked open file at shutdown.** → `shutdown_with_unlinked_open_file_leaves_orphan_for_next_mount`, gate boot 2.

---

### Task 1: Lifecycle state machine (`kernel-core`)

**Files:**
- Create: `kernel/crates/kernel-core/src/ext4/lifecycle.rs`, `kernel/crates/kernel-core/tests/ext4_lifecycle.rs`
- Modify: `kernel/crates/kernel-core/src/ext4/mod.rs` (`Ext4Fs::freeze`, `Ext4Fs::finish_unmount`, ref and orphan counters), `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces):** `Lifecycle { state, open_files, path_refs }`; `Ext4Fs::freeze(&mut self) -> Result<CleanState { Clean, LeftDirty { files, orphans } }, i64>`; `Ext4Fs::finish_unmount(self) -> Result<(), (Self, i64)>` (gives the filesystem back on failure, read-only and in the error state); `Ext4Fs::remount_ro(&mut self, writers: usize) -> Result<(), i64>`.

- [ ] **Step 1: Write the failing tests:** `clean_mark_requires_no_refs_and_no_orphans`; `clean_unmount_clears_recover_and_sets_valid_fs` (`dumpe2fs -h`: `clean`, no `needs_recovery`; `e2fsck -fn` exit 0); `release_after_freeze_writes_nothing` (write-counting device); `shutdown_with_unlinked_open_file_leaves_orphan_for_next_mount` (freeze with a held unlinked inode: `LeftDirty`; a new mount frees the orphan; `e2fsck -fn` exit 0 after a clean unmount); `final_commit_failure_returns_eio_and_stays_mounted` (`FaultDevice::FailAt`); `remount_ro_with_writer_is_ebusy`; `remount_ro_marks_clean_and_rejects_writes`.
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `just check-kernel`. Expected: PASS. Linux fallback: `git diff --stat` shows only `kernel/`, `docs/`, `worklog.md`.
- [ ] **Step 5:** Document the clean marking rule; append a worklog entry. Commit: `feat(kernel): add the ext4 unmount and freeze lifecycle`.

### Task 2: Kernel wiring for unmount, lazy unmount, remount and reboot

**Files:**
- Modify: `kernel/crates/hatos-kernel/src/vfs/{mod.rs,backend.rs}` (`shutdown_storage`, finalize-on-last-release list), `kernel/crates/hatos-kernel/src/syscall/{mod.rs,fs.rs}` (`REBOOT` arms, `umount2`, remount), `crates/hatos-kcheck/src/teardown.rs` (`hatos-kcheck teardown-busy DIR`, `hatos-kcheck hold-open PATH`), `docs/kernel-build.md`, `docs/architecture.md`, `worklog.md`

**Interfaces (Produces):** `vfs::shutdown_storage() -> ShutdownReport { clean, left_dirty, errors }`, logged per volume and as `HATOS-kernel: storage frozen ({clean} clean, {dirty} not clean, {errors} errors)` before `powering off` or the reset. `hatos-kcheck teardown-busy DIR`: `umount2` with an open fd → `EBUSY`; with a cwd inside → `EBUSY`; with a write fd, `MS_REMOUNT|MS_RDONLY` → `EBUSY`; after closing, remount read-only succeeds and a read-only fd still reads. `hatos-kcheck hold-open PATH`: creates, unlinks and holds the file, printing `KCHECK hold-open ready` and sleeping until killed.

- [ ] **Step 1: Write the failing tests:** host `hatos-kcheck`: `teardown_busy_logic_with_fake_sys` (each branch), `hold_open_creates_unlinks_and_waits` (host tmpdir, killed by the test).
- [ ] **Step 2:** Run `cargo nextest run -p hatos-kcheck`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `just check && just check-kernel && just build-rust-kernel && just smoke-rust-ext4-rw`. Expected: PASS. Linux fallback: `just build-linux && just smoke-linux`.
- [ ] **Step 5:** Document teardown in `docs/kernel-build.md` and `docs/architecture.md`; append a worklog entry. Commit: `feat(kernel): freeze and mark ext4 clean on unmount, reboot and poweroff`.

### Task 3: QEMU gate `smoke-rust-storage-shutdown`, PR B4

**Files:**
- Create: `scripts/smoke-rust-storage-shutdown.py`
- Modify: `justfile` (`smoke-rust-storage-shutdown: build-rust-kernel` plus the `hatos-image` build), `scripts/smoke-rust-ext4-rw.py` (now expects `Filesystem state: clean` after its clean poweroff), `docs/testing.md`, `docs/commands.md`, `README.md`, `worklog.md`

- [ ] **Step 1:** Write the smoke (fixture, `snapshot=False`, each QEMU reaped before the next step). Boot 1: mount p4 at `/mnt/d`; `hatos-kcheck teardown-busy /mnt/d` PASS; `umount -l` equivalent through `hatos-kcheck` (`umount2(MNT_DETACH)`) while `hold-open /mnt/d/x` runs; kill the holder; the log has `finalized after lazy unmount`; remount p4; `hatosctl reboot`. The log has `marked clean` before the reset line. Boot 2 (same QEMU process, after the watchdog reset): mount p4 (the log has `journal clean`, no replay); start `hold-open /mnt/d/y`; `hatosctl poweroff`; `expect_guest_poweroff`; the log has `left not clean (1 open files, 1 orphans)`. Boot 3: mount p4; the log has `orphan inode … freed`; `hatosctl poweroff` with no holder; the log has `marked clean`. Host: `hatos-image extract --part 4`, then `dumpe2fs -h` shows `clean` and no `needs_recovery`, and `e2fsck -fn` exits 0. It prints `PASS [qemu]: busy and lazy unmount, remount read-only, clean reboot and poweroff, orphan at shutdown`.
- [ ] **Step 2:** Run `just smoke-rust-storage-shutdown`. Expected: the PASS line.
- [ ] **Step 3:** Run `just check && just check-no-c && just coverage`, `just smoke-rust-vfs && just smoke-rust-ext4-ro && just smoke-rust-ext4-rw`, and the 1a.1 baseline list; Linux fallback `just build-linux && just smoke-linux`.
- [ ] **Step 4:** Update the docs; append a worklog entry with the results. Commit: `test(kernel): add the QEMU storage teardown gate`.
- [ ] **Step 5:** Push and open PR B4 "Rust kernel: clean ext4 teardown on unmount, reboot and poweroff". Merge once the required checks pass.

## Rulings

1. **Ruling:** a failed `umount2` final commit leaves the mount in place, read-only, and returns `EIO` — Linux detaches anyway, but HATOS's PID 1 must be able to see and count the failure, and a detached volume could not be reported — **cost if wrong:** a broken card keeps one read-only mount until poweroff, which is harmless.
2. **Ruling:** the kernel's `shutdown_storage` is a safety net, not the normal path — PID 1 (plan 1 Task 4) kills, reaps and unmounts first, so the kernel normally finds nothing mounted read/write — **cost if wrong:** none; a missed volume is still committed and honestly marked.
