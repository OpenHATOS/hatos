# Rust Kernel Storage 1a.5: Swap, Page Reclaim and a Minimal OOM Killer

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Use the swap partition on the Rust kernel (owner decision D3): demand-zero anonymous memory, `swapon`/`swapoff`, page-out of anonymous user pages under memory pressure (including from the allocating process's own address space), page-in on fault, `/proc/swaps` and the swap lines of `/proc/meminfo`, plus the minimum reclaim and OOM handling that makes it safe.

**Architecture:** `kernel-core/src/swap.rs` (swap header parsing, a slot map with per-slot reference counts, a clock victim selector, and the page state machines for swap-out, swap-in and fault retry) is pure and host-tested. `hatos-kernel/src/mm/swap.rs` owns the active swap area, and `mm/vm.rs` gains lazy anonymous pages, a `Swapped { slot, flags }` page state, swap-out and swap-in, and slot sharing across `fork`. Reclaim runs synchronously on user-page allocation, outside every address-space lock, when free memory falls below a watermark; the kernel heap never reclaims.

**Tech Stack:** Rust 2024, `no_std` + `alloc`; QEMU `raspi3b` with 1 GiB RAM.

**Plan position:** Plan 1a.5 of 5 (revision 5), PR B5. Requires B1 (block devices, ownership registry). It may be developed in parallel with B2–B4, merges after B2 (its gate mounts ext4 read-only to check partition ownership) and before plan 1 PR C1; plan 1's smokes require active swap on both kernels.

## Global Constraints

- All shared constraints apply; Shared Ruling 13 (one swap area, partitions only) and partition ownership.
- **Demand-zero anonymous memory (rev 5, finding I12):** `mmap(MAP_ANONYMOUS)` and `brk` growth reserve virtual addresses and record `Lazy { flags }` entries; the first touch allocates and zeroes a frame. Today's eager allocation inside `mmap_anon` (`mm/vm.rs`) goes away, so one process can map more than physical memory and fill it page by page.
- **Allocation outside the address-space lock (I12):** the fault path and every user-page allocation take a frame **before** taking the `VmSpace` lock: allocate (which may reclaim) → lock the space → re-check the entry → install, or, if another thread already resolved the entry (installed or swapped it in), free the new frame and return success (fault retry). No `VmSpace` lock is held while reclaim runs, so reclaim may choose victims from **any** space, including the allocating task's own.
- **Eligible pages:** user pages that are `owned`, not `cow`, with frame reference count 1, not device or framebuffer mappings (`owned == false` today), and not pinned by an in-progress kernel access. ELF text and data pages count as anonymous (they are copies today).
- **Lock order (I12):** scheduler lock → (released) → `VmSpace` lock (`try_lock` only, from reclaim) → `DISK`. Reclaim collects `Arc<VmSpace>` handles under the scheduler lock, releases it, then tries each space. A dying task's `Arc<VmSpace>` is moved out under the scheduler lock and dropped after it is released (today `sched/mod.rs` drops VM references under its lock). The frame allocator lock is a leaf.
- **Swap-out order** (per victim page, under that space's lock, taken with `try_lock` so reclaim never waits on a busy space): clear the PTE and broadcast `tlbi vmalle1is`; write the frame to its slot (8 sectors); on success record `Swapped { slot, flags }` and free the frame; on a write error restore the PTE, mark the slot bad, and try another victim.
- **Swap-in:** an EL0 translation fault (DFSC `0x04`–`0x07`) or an EL1 `uaccess` translation fault on a `Swapped` page allocates a frame first (as above), reads the slot with no `VmSpace` lock held, then locks the space and re-checks: if the entry is still `Swapped` with the same slot, it maps the page with its recorded flags and drops one slot reference; otherwise (another thread restored it) it frees the frame and retries the access. Executable mappings get instruction-cache maintenance (`dc cvau`/`ic ivau` over the page, `dsb ish`, `isb`) after the read, as the existing executable-page copy does. The `uaccess` fixup to `EFAULT` happens only when the page is not swapped.
- **Page-in I/O error (I12):** the slot is kept (it holds the only copy), the entry stays `Swapped`, the frame is freed, and the faulting task gets `SIGBUS` (an EL1 `uaccess` returns `EFAULT`); `HATOS-kernel: swap read error slot {n}` is logged. The slot is marked bad when its last reference drops.
- **`mprotect` and `munmap` on swapped entries (I12):** `mprotect` updates the recorded `flags` of `Swapped` and `Lazy` entries; `munmap`, `exit` and `execve` drop slot references.
- **fork:** `clone_cow` copies `Swapped { slot, flags }` entries and increments the slot's reference count; whichever process swaps in first reads into a private frame, so copy-on-write semantics hold. `Lazy` entries are copied as `Lazy`.
- **Watermarks:** reclaim starts when free frames fall below 4 MiB (`LOW`) on a user-page allocation and frees 32 pages per call; kernel heap allocations use the reserve below `LOW` and never reclaim.
- **OOM:** if reclaim frees nothing and a user-page allocation still fails, the kernel sends `SIGKILL` to the live process with the largest resident set, **excluding PID 1**, logs `HATOS-kernel: out of memory: killed pid {pid} ({name}) rss={kib} KiB`, and the faulting task retries for up to 1 s; if it still fails, the faulting task itself gets `SIGKILL` — **unless it is PID 1**, which instead keeps retrying reclaim and OOM selection every 100 ms, logging `HATOS-kernel: PID 1 waiting for memory` every 5 s. PID 1 is never killed by the OOM path.
- **No user memory under fs or disk locks** (1a.3 Global Constraints) is what makes page-in from the same SD card deadlock-free; swap I/O takes only the `DISK` lock.
- `swapon(path, flags)`: the path must be a `/dev/mmcblk0pN` block node (`ENOTBLK`; a regular file gives `EINVAL`); it claims the partition through `OwnerRegistry::begin_swap` (`EBUSY` if a filesystem owns it, including a detached one still referenced, or another activation is in flight), validates the v1 `SWAPSPACE2` header (`EINVAL`, aborting the claim), then commits the claim; a second area gives `EBUSY`. Priority flags are accepted and reported. `swapoff(path)` swaps every page in first; if memory is short it returns `ENOMEM` and the area stays active; on success it calls `end_swap`.
- `/proc/swaps`: `Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority`, then `/dev/mmcblk0p3\t\t\t\tpartition\t1048572\t\t{used}\t\t-2` for p3 (size in KiB is `last_page × 4`, matching Linux). `/proc/meminfo` gains `SwapTotal:` and `SwapFree:`.

## Review Focus

1. **Data integrity under pressure in one process:** every page of a 1.25× RAM working set in a single process reads back exactly after page-out and page-in, including across `fork`. → `swap_slot_refcounts_follow_fork`, `fault_retry_frees_the_spare_frame`, gate `mem-stress`.
2. **Concurrency:** a CPU running the victim cannot write to a page while it is written out; two threads faulting one swapped page get one frame. → `swap_out_order_is_unmap_then_write_then_free`, `fault_retry_frees_the_spare_frame`, gate run with four CPUs.
3. **Safe failure:** `swapoff` under use, page-in errors, no swap at all, and the OOM path keep PID 1 and the console alive. → `page_in_error_keeps_the_slot_and_signals_sigbus`, `pid1_is_never_an_oom_victim_or_fallback`, gate steps 4–6.
4. **One owner per partition.** → gate step 6 (`swapon` on a mounted partition gives `EBUSY`).

---

### Task 1: Swap format, slot map, victim selection and page state machines (`kernel-core`)

**Files:**
- Create: `kernel/crates/kernel-core/src/swap.rs`
- Modify: `kernel/crates/kernel-core/src/lib.rs`, `kernel/crates/kernel-core/src/procfs.rs` (`swaps_text`, `meminfo_swap_lines`), `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces):** `SwapHeader::parse(page: &[u8; 4096]) -> Result<SwapHeader { last_page, nr_badpages, badpages, label, uuid }, i64>`; `SlotMap::new(header) -> SlotMap` (slot 0 and bad pages reserved); `alloc() -> Option<Slot>`, `inc(slot)`, `dec(slot) -> bool /* freed */`, `mark_bad(slot)`, `used() -> u32`; `Clock::next_victim(spaces: &mut impl Iterator<Item = (SpaceId, &mut dyn PageScan)>) -> Option<(SpaceId, Va)>`; `PageEntry { Present { frame, flags }, Lazy { flags }, Swapped { slot, flags } }`; `SwapOutStep` (`Unmapped → Written → Freed`, or `Unmapped → WriteFailed → Restored`); `swap_in_install(entry_now, slot_read, frame) -> InstallOutcome { Installed, Retry { free_frame } }`; `page_in_error(entry) -> FaultAction::SigBus` (entry unchanged); `oom_choice(tasks: &[(pid, rss)], faulting: pid) -> OomAction { Kill(pid), KillFaulting, Wait }` (never PID 1).

- [ ] **Step 1: Write the failing tests:** `swap_header_parses_mkswap_layout` (a header from plan 1's `hatos_image::swap_header`: copy its known bytes into the test); `bad_header_is_einval`; `slot_map_reserves_header_and_bad_pages`; `swap_slot_refcounts_follow_fork` (inc on fork, the first swap-in decrements, the slot is freed after the second); `slot_map_exhaustion_returns_none`; `clock_skips_ineligible_and_recently_used_pages`; `clock_may_choose_the_allocating_space` (no space is excluded); `swap_out_order_is_unmap_then_write_then_free`; `failed_write_restores_mapping_and_marks_bad`; `fault_retry_frees_the_spare_frame` (the entry became `Present` while the slot was read: `Retry`, frame freed, slot reference unchanged); `mprotect_updates_swapped_and_lazy_flags`; `page_in_error_keeps_the_slot_and_signals_sigbus`; `pid1_is_never_an_oom_victim_or_fallback` (PID 1 largest: another victim; PID 1 faulting with nothing else to kill: `Wait`); `swaps_text_matches_linux_for_p3`; `meminfo_swap_lines`.
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `just check-kernel`. Expected: PASS. Linux fallback: `git diff --stat` shows only `kernel/`, `docs/`, `worklog.md`.
- [ ] **Step 5:** Document the swap design and the page state machines; append a worklog entry. Commit: `feat(kernel): add host-tested swap slots, victim selection and page states`.

### Task 2: Demand-zero memory, swap-out, swap-in, reclaim and OOM in the kernel

**Files:**
- Create: `kernel/crates/hatos-kernel/src/mm/swap.rs`
- Modify: `kernel/crates/hatos-kernel/src/mm/{mod.rs,vm.rs}` (lazy anonymous entries; allocation before locking; `Swapped` entries in `clone_cow`, `mprotect`, `munmap`), `kernel/crates/hatos-kernel/src/arch/exceptions.rs` (translation-fault path before the `uaccess` fixup), `kernel/crates/hatos-kernel/src/sched/mod.rs` (OOM victim choice, RSS per task, `Arc<VmSpace>` handles collected under the lock and dropped after it), `kernel/crates/kernel-core/src/abi.rs` (`SWAPON = 224`, `SWAPOFF = 225`; first consumers here), `kernel/crates/hatos-kernel/src/syscall/mod.rs`, `kernel/crates/hatos-kernel/src/vfs/proc.rs`, `crates/hatos-kcheck/src/memory.rs` (`mem-stress`, `swap-check`, `swapon`, `swapoff`), `README.md` (kernel feature list: swap on a partition, reclaim, OOM; remove "no swap" from Limits; finding M2), `todo.txt` (remove the swap and OOM item, keep page cache), `docs/kernel-build.md`, `docs/architecture.md`, `worklog.md`

**Interfaces (Produces):** `swapon`/`swapoff` as in Global Constraints, logging `swap: activated /dev/mmcblk0p3 ({kib} KiB)` and `swap: deactivated`; `hatos-kcheck mem-stress --mib N [--fork] [--hold]`: maps N MiB anonymous memory, writes a per-page pattern (pid, page index, pass), verifies it twice, printing `KCHECK mem-stress phase=written`, `phase=verified-1`, `phase=verified-2`; with `--fork` it forks after `verified-2`, parent and child synchronize through a pipe (`phase=forked`), both verify, then each writes its own pass and verifies again (`phase=fork-verified`), the parent reaps the child and checks its status; prints `KCHECK mem-stress PASS`; `--hold` prints `phase=holding` after verifying and waits for SIGTERM. `hatos-kcheck swap-check`: parses `/proc/swaps` and `/proc/meminfo` and prints `used_kib` and `total_kib`. `hatos-kcheck swapon PATH` and `hatos-kcheck swapoff PATH` call the syscall and print `ok` or the errno name.

- [ ] **Step 1: Write the failing tests:** host `hatos-kcheck`: `mem_stress_small_passes_on_host` (8 MiB, with `--fork`), `mem_stress_prints_phases_in_order`, `mem_stress_detects_a_corrupted_page` (fake memory), `mem_stress_fork_barrier_with_fake_sys` (the child does not verify before the parent's `phase=forked`), `swap_check_parses_linux_proc_files` (fixtures of host-format text).
- [ ] **Step 2:** Run `cargo nextest run --locked -p hatos-kcheck`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `just check && just check-kernel && just build-rust-kernel` and the 1a.1 baseline list. Expected: PASS (no swap active; demand-zero memory changes no smoke result). Linux fallback: `just build-linux && just smoke-linux`.
- [ ] **Step 5:** Document demand-zero memory, swap, reclaim, watermarks, the lock order and OOM in `docs/kernel-build.md`, `docs/architecture.md`, the README feature list and Limits, and `todo.txt`; append a worklog entry. Commit: `feat(kernel): swap anonymous pages to a swap partition with reclaim and OOM`.

### Task 3: QEMU gate `smoke-rust-swap`, PR B5

**Files:**
- Create: `scripts/smoke-rust-swap.py`
- Modify: `justfile` (`smoke-rust-swap: build-rust-kernel` plus the `hatos-image` build), `docs/testing.md`, `docs/commands.md`, `worklog.md`

- [ ] **Step 1:** Write the smoke (fixture, `snapshot=True`, `-smp 4 -m 1G`, a QMP socket). With `GuestShell`, using `start_bg`/`wait_for_line`/`wait_bg` for every concurrent step (finding I11):
  1. `MemTotal` from `/proc/meminfo`, in MiB, gives `M`.
  2. `printf 'LABEL=hatos-swap none swap defaults 0 0\n' > /run/s.fstab; hatos-mount /run/s.fstab` rc 0; `/proc/swaps` shows `/dev/mmcblk0p3` `partition` `1048572`.
  3. `start_bg("hatos-kcheck mem-stress --mib <1.25 × M> --fork", "/run/ms.log")`; `wait_for_line("/run/ms.log", "phase=verified-1", 600)`; then `hatos-kcheck swap-check` reports `used_kib > 0`; `wait_bg(pid, 600)` returns 0 and the log has `KCHECK mem-stress PASS`. (A single process exceeds RAM, so its own pages must be reclaimed.)
  4. `start_bg("hatos-kcheck mem-stress --mib <1.1 × M> --hold", "/run/h.log")`, wait for `phase=holding`; `hatos-kcheck swapoff /dev/mmcblk0p3` gives `ENOMEM` and `/proc/swaps` still lists p3; `kill {pid}`, `wait_bg`; `swapoff` then prints `ok` and `/proc/swaps` is header-only.
  5. With no swap, `mem-stress --mib <1.25 × M>` exits with SIGKILL status: the log has `out of memory: killed pid`, and the shell still answers `echo alive`.
  6. `hatos-kcheck swapon /dev/mmcblk0p2` (ext4, no swap header) gives `EINVAL`; `printf 'LABEL=hatos-data /mnt/d ext4 ro 0 0\n' > /run/d.fstab; hatos-mount /run/d.fstab` rc 0, then `hatos-kcheck swapon /dev/mmcblk0p4` gives `EBUSY` (partition ownership).
  7. `hatosctl poweroff`, `expect_guest_poweroff(proc, qmp, serial=log, kernel="rust")`.
  It prints `PASS [qemu]: swap on a partition, single-process reclaim, page-in after fork, swapoff under use, OOM without swap, partition ownership`.
- [ ] **Step 2:** Run `just smoke-rust-swap`. Expected: the PASS line; record the stress runtime in the worklog.
- [ ] **Step 3:** Run `just check && just check-no-c && just coverage`, every 1a gate merged so far, and the 1a.1 baseline list; Linux fallback `just build-linux && just smoke-linux`.
- [ ] **Step 4:** Update `docs/testing.md` and `docs/commands.md` (the gate); append a worklog entry. Commit: `test(kernel): add the QEMU swap gate`.
- [ ] **Step 5:** Push and open PR B5 "Rust kernel: swap, reclaim and OOM". Merge once the required checks pass; quote the SonarCloud result from `gh pr checks`.

## Rulings

1. **Ruling:** reclaim is synchronous on user-page allocation, with no background kswapd thread — the kernel has no kernel threads, and allocation is the only moment memory runs short — **cost if wrong:** allocation latency spikes under pressure; a background reclaimer can be added later.
2. **Ruling:** the OOM victim is the largest resident set, excluding PID 1, with no tuning knobs; PID 1 is never killed, even as the faulting task — it is the smallest policy that keeps the system alive — **cost if wrong:** the compositor, as a large process, may be chosen; PID 1 then restarts it (`restart = "always"`); a PID 1 that itself needs memory waits instead of dying.
3. **Ruling:** shared copy-on-write frames (reference count > 1) are not swapped — slot sharing covers the common fork case, and unsharing is rare — **cost if wrong:** less memory is reclaimable while many forked children share pages.
4. **Ruling (rev 5, I12):** anonymous memory becomes demand-zero instead of keeping eager allocation and reclaiming around it — eager allocation inside `mmap` holds the address-space lock for the whole mapping, which is exactly what stops a single process from exceeding RAM — **cost if wrong:** a later first touch can fail with OOM instead of `mmap` returning `ENOMEM`, as on Linux with overcommit.
