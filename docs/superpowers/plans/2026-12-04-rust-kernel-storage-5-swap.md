# Rust Kernel Storage 1a.5: Swap, Page Reclaim and a Minimal OOM Killer

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Use the swap partition on the Rust kernel (owner decision D3): `swapon`/`swapoff`, page-out of anonymous user pages under memory pressure, page-in on fault, `/proc/swaps` and the swap lines of `/proc/meminfo`, plus the minimum reclaim and OOM handling that makes it safe.

**Architecture:** `kernel-core/src/swap.rs` (swap header parsing, a slot map with per-slot reference counts, and a clock victim selector) is pure and host-tested. `hatos-kernel/src/mm/swap.rs` owns the active swap area, and `mm/vm.rs` gains a `Swapped { slot }` page state, swap-out and swap-in, and slot sharing across `fork`. Reclaim runs synchronously on user-page allocation when free memory falls below a watermark; the kernel heap never reclaims.

**Tech Stack:** Rust 2024, `no_std` + `alloc`; QEMU `raspi3b` with 1 GiB RAM.

**Plan position:** Plan 1a.5 of 5, PR B5. Requires B1 (block devices). It may be developed in parallel with B2–B4 and must merge before plan 1 PR C, whose smoke requires active swap on both kernels.

## Global Constraints

- All shared constraints apply; Shared Ruling 13 (one swap area, partitions only).
- **Eligible pages:** user pages that are `owned`, not `cow`, with frame reference count 1, not device or framebuffer mappings (`owned == false` today), and not pinned by an in-progress kernel access. ELF text and data pages count as anonymous (they are copies today).
- **Swap-out order** (per victim, under that `VmSpace`'s lock, taken with `try_lock` so reclaim never waits on a busy address space and never touches the allocating task's own space): clear the PTE and broadcast `tlbi vmalle1is`; write the frame to its slot (8 sectors); on success record `Swapped { slot }` and free the frame; on a write error restore the PTE, mark the slot bad, and try another victim.
- **Swap-in:** an EL0 translation fault (DFSC `0x04`–`0x07`) or an EL1 `uaccess` translation fault on a `Swapped` page allocates a frame (which may reclaim from other spaces), reads the slot, maps the page with its recorded flags, and drops one slot reference. The `uaccess` fixup to `EFAULT` happens only when the page is not swapped.
- **fork:** `clone_cow` copies `Swapped { slot }` entries and increments the slot's reference count; whichever process swaps in first reads into a private frame, so copy-on-write semantics hold. `exit`, `execve` and `munmap` drop slot references.
- **Watermarks:** reclaim starts when free frames fall below 4 MiB (`LOW`) on a user-page allocation and frees 32 pages per call; kernel heap allocations use the reserve below `LOW` and never reclaim.
- **OOM:** if reclaim frees nothing and a user-page allocation still fails, the kernel sends `SIGKILL` to the live process with the largest resident set, excluding PID 1, logs `HATOS-kernel: out of memory: killed pid {pid} ({name}) rss={kib} KiB`, and the faulting task retries for up to 1 s; if it still fails, the faulting task itself gets `SIGKILL`. PID 1 is never chosen.
- **No user memory under fs or disk locks** (1a.3 Global Constraints) is what makes page-in from the same SD card deadlock-free; swap I/O takes only the `DISK` lock.
- `swapon(path, flags)`: the path must be a `/dev/mmcblk0pN` block node (`ENOTBLK`; a regular file gives `EINVAL`), not mounted (`EBUSY`), with a valid v1 `SWAPSPACE2` header (`EINVAL`); a second area gives `EBUSY`. Priority flags are accepted and reported. `swapoff(path)` swaps every page in first; if memory is short it returns `ENOMEM` and the area stays active.
- `/proc/swaps`: `Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority`, then `/dev/mmcblk0p3\t\t\t\tpartition\t1048572\t\t{used}\t\t-2` for p3 (size in KiB is `last_page × 4`, matching Linux). `/proc/meminfo` gains `SwapTotal:` and `SwapFree:`.

## Review Focus

1. **Data integrity under pressure:** every page reads back exactly after page-out and page-in, including across `fork`. → `swap_slot_refcounts_follow_fork`, gate `mem-stress`.
2. **Concurrency:** a CPU running the victim cannot write to a page while it is written out. → the PTE-first order, `swap_out_order_is_unmap_then_write_then_free` (state machine test), gate run with four CPUs.
3. **Safe failure:** `swapoff` under use, no swap at all, and the OOM path keep PID 1 and the console alive. → gate steps 4–6.

---

### Task 1: Swap format, slot map and victim selection (`kernel-core`)

**Files:**
- Create: `kernel/crates/kernel-core/src/swap.rs`
- Modify: `kernel/crates/kernel-core/src/lib.rs`, `kernel/crates/kernel-core/src/procfs.rs` (`swaps_text`, `meminfo_swap_lines`), `docs/kernel-build.md`, `worklog.md`

**Interfaces (Produces):** `SwapHeader::parse(page: &[u8; 4096]) -> Result<SwapHeader { last_page, nr_badpages, badpages, label, uuid }, i64>`; `SlotMap::new(header) -> SlotMap` (slot 0 and bad pages reserved); `alloc() -> Option<Slot>`, `inc(slot)`, `dec(slot) -> bool /* freed */`, `mark_bad(slot)`, `used() -> u32`; `Clock::next_victim(spaces: &mut impl Iterator<Item = (SpaceId, &mut dyn PageScan)>) -> Option<(SpaceId, Va)>`; `SwapOutStep` state machine (`Unmapped → Written → Freed`, or `Unmapped → WriteFailed → Restored`).

- [ ] **Step 1: Write the failing tests:** `swap_header_parses_mkswap_layout` (a header from plan 1's `hatos_image::swap_header`: copy its known bytes into the test); `bad_header_is_einval`; `slot_map_reserves_header_and_bad_pages`; `swap_slot_refcounts_follow_fork` (inc on fork, the first swap-in decrements, the slot is freed after the second); `slot_map_exhaustion_returns_none`; `clock_skips_ineligible_and_recently_used_pages`; `swap_out_order_is_unmap_then_write_then_free`; `failed_write_restores_mapping_and_marks_bad`; `swaps_text_matches_linux_for_p3`; `meminfo_swap_lines`.
- [ ] **Step 2:** Run `just check-kernel`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `just check-kernel`. Expected: PASS. Linux fallback: `git diff --stat` shows only `kernel/`, `docs/`, `worklog.md`.
- [ ] **Step 5:** Document the swap design; append a worklog entry. Commit: `feat(kernel): add host-tested swap slots and victim selection`.

### Task 2: Swap-out, swap-in, reclaim and OOM in the kernel

**Files:**
- Create: `kernel/crates/hatos-kernel/src/mm/swap.rs`
- Modify: `kernel/crates/hatos-kernel/src/mm/{mod.rs,vm.rs}`, `kernel/crates/hatos-kernel/src/arch/exceptions.rs` (translation-fault path before the `uaccess` fixup), `kernel/crates/hatos-kernel/src/sched/mod.rs` (OOM victim choice, RSS per task), `kernel/crates/kernel-core/src/abi.rs` (`SWAPON = 224`, `SWAPOFF = 225`; first consumers here), `kernel/crates/hatos-kernel/src/syscall/mod.rs`, `kernel/crates/hatos-kernel/src/vfs/proc.rs`, `crates/hatos-kcheck/src/memory.rs` (`mem-stress`, `swap-check`), `docs/kernel-build.md`, `docs/architecture.md`, `worklog.md`

**Interfaces (Produces):** `swapon`/`swapoff` as in Global Constraints, logging `swap: activated /dev/mmcblk0p3 ({kib} KiB)` and `swap: deactivated`; `hatos-kcheck mem-stress --mib N [--fork] [--hold]`: maps N MiB anonymous memory, writes a per-page pattern (pid, page index, pass), verifies it twice, optionally forks and has both sides verify and then write, and prints `KCHECK mem-stress PASS`; `--hold` waits for SIGTERM after verifying. `hatos-kcheck swap-check`: parses `/proc/swaps` and `/proc/meminfo` and prints `used_kib` and `total_kib`. `hatos-kcheck swapon PATH` and `hatos-kcheck swapoff PATH` call the syscall and print `ok` or the errno name.

- [ ] **Step 1: Write the failing tests:** host `hatos-kcheck`: `mem_stress_small_passes_on_host` (8 MiB, with `--fork`), `mem_stress_detects_a_corrupted_page` (fake memory), `swap_check_parses_linux_proc_files` (fixtures of host-format text).
- [ ] **Step 2:** Run `cargo nextest run -p hatos-kcheck`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `just check && just check-kernel && just build-rust-kernel` and the 1a.1 baseline list. Expected: PASS (no swap active: behavior unchanged). Linux fallback: `just build-linux && just smoke-linux`.
- [ ] **Step 5:** Document swap, reclaim, watermarks and OOM in `docs/kernel-build.md` and `docs/architecture.md`; append a worklog entry. Commit: `feat(kernel): swap anonymous pages to a swap partition with reclaim and OOM`.

### Task 3: QEMU gate `smoke-rust-swap`, PR B5

**Files:**
- Create: `scripts/smoke-rust-swap.py`
- Modify: `justfile` (`smoke-rust-swap: build-rust-kernel` plus the `hatos-image` build), `docs/testing.md`, `docs/commands.md`, `README.md` (kernel features; remove "no swap" from Limits), `todo.txt` (remove the swap and OOM item, keep page cache), `worklog.md`

- [ ] **Step 1:** Write the smoke (fixture, `snapshot=True`, `-smp 4 -m 1G`). With `GuestShell`: (1) `MemTotal` from `/proc/meminfo`, in MiB, gives `M`. (2) `printf 'LABEL=hatos-swap none swap defaults 0 0\n' > /run/s.fstab; hatos-mount /run/s.fstab` rc 0; `/proc/swaps` shows `/dev/mmcblk0p3` `partition` `1048572`. (3) `hatos-kcheck mem-stress --mib <1.25 × M> --fork` PASS within 600 s, and a concurrent `hatos-kcheck swap-check` reports `used_kib > 0`. (4) Start `mem-stress --mib <1.1 × M> --hold` in the background; `swapoff /dev/mmcblk0p3` (through `hatos-kcheck swapoff`) gives `ENOMEM` and `/proc/swaps` still lists p3; kill the holder; `swapoff` then succeeds and `/proc/swaps` is header-only. (5) With no swap, `mem-stress --mib <1.25 × M>` is killed: the log has `out of memory: killed pid`, and the shell still answers `echo alive`. (6) `hatos-kcheck swapon /dev/mmcblk0p2` (ext4, no swap header) gives `EINVAL`. (7) `hatosctl poweroff`, `expect_guest_poweroff`. It prints `PASS [qemu]: swap on a partition, page-in after fork, swapoff under use, OOM without swap`.
- [ ] **Step 2:** Run `just smoke-rust-swap`. Expected: the PASS line; record the stress runtime in the worklog.
- [ ] **Step 3:** Run `just check && just check-no-c && just coverage`, every 1a gate merged so far, and the 1a.1 baseline list; Linux fallback `just build-linux && just smoke-linux`.
- [ ] **Step 4:** Update the docs; append a worklog entry. Commit: `test(kernel): add the QEMU swap gate`.
- [ ] **Step 5:** Push and open PR B5 "Rust kernel: swap, reclaim and OOM". Merge once the required checks pass.

## Rulings

1. **Ruling:** reclaim is synchronous on user-page allocation, with no background kswapd thread — the kernel has no kernel threads, and allocation is the only moment memory runs short — **cost if wrong:** allocation latency spikes under pressure; a background reclaimer can be added later.
2. **Ruling:** the OOM victim is the largest resident set, excluding PID 1, with no tuning knobs — it is the smallest policy that keeps the system alive — **cost if wrong:** the compositor, as a large process, may be chosen; PID 1 then restarts it (`restart = "always"`).
3. **Ruling:** shared copy-on-write frames (reference count > 1) are not swapped — slot sharing covers the common fork case, and unsharing is rare — **cost if wrong:** less memory is reclaimable while many forked children share pages.
