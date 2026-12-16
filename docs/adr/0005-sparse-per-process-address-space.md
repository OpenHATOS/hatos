---
number: 5
title: Sparse per-process address space
status: accepted
date: 2026-12-15
---

# Sparse per-process address space

## Context and Problem Statement

The x86-64 kernel gives every process one fixed user window of 768 MiB at 4 GiB (64 MiB in the
default profile). The window is one contiguous backing array per process, plus a flat table with
one rights word per 4 KiB page, and the kernel rewrites every page-table entry of the window
when it switches process. A process cannot reserve more address space than the window, and
`mmap(PROT_NONE)` of 8 GiB fails. Firefox reserves about 2 GiB of JIT code in every process,
WebAssembly reserves about 6 GiB per memory, and the on-device build needs several GiB per
compiler run (research R3). Contract K3 requires that a process reserve at least 8 GiB without
consuming memory, hold several reservations, commit by `mprotect` or `MAP_FIXED`, and get
`ENOMEM` at its limit while the system stays responsive.

How should the kernel represent an address space that is much larger than RAM, so that a
reservation costs nothing and a page costs memory only once it is touched, and what must change
when the kernel switches between processes?

## Decision Drivers

* A `PROT_NONE` or `MAP_NORESERVE` reservation must cost no frame and no page table (K3).
* A committed page must cost one frame, taken when it is first written (K3, research R3).
* Address-space bookkeeping (reservations, protections, commit charge) must be host-testable
  and must not depend on the page-table format (`kernel-core/src/vmspace.rs`, task T046).
* A context switch must not cost time proportional to the size of the window.
* Kernel mappings written at boot and after boot (device apertures, the framebuffer aperture,
  the frame pool's identity map) must stay visible to every process.
* Forking must copy only the pages that have frames.
* The memory limit must give `ENOMEM` and must never halt the machine (K3).

## Considered Options

* A four-level page table per process, built on demand under one PML4 slot that the kernel does
  not use otherwise, with reservations kept in the region map (chosen)
* A larger fixed window with flat leaf tables and a flat rights table, sized to 128 GiB
* Software reservations only, with the existing window as the only place that can be mapped
* A complete PML4 per process, with the kernel half copied when the process is created

## Decision Outcome

Chosen option: "A four-level page table per process, built on demand under one PML4 slot", because
it is the only option that satisfies K3 without a per-process cost that grows with the window, and
because it keeps the kernel's shared mappings in the slots that every process sees.

The rules that follow:

1. **Layout.** The user window moves to PML4 slot 2 (`USER_BASE` = 1 TiB) and spans 128 GiB
   (`USER_SIZE`). The identity map keeps its own bound, `IDENTITY_END` (4 GiB in the default
   profile, 256 GiB in the desktop profile), which bounds the frame pool and the kernel's own
   static structures. The framebuffer aperture follows the window at `USER_BASE + USER_SIZE`.
2. **Per-process tables.** Each process owns one PDPT, one PD for each 1 GiB of the window it
   uses and one page table for each 2 MiB it touches, all taken from the frame pool on demand.
   Its PML4 slot 2 points at its PDPT. Every other PML4 slot is shared by all processes, so
   kernel mappings written at any time (device apertures, the lazy heap region in slot 1) are
   visible everywhere.
3. **Switching.** A context switch writes PML4 slot 2 and reloads CR3. It does not rewrite page
   tables. Other CPUs reload CR3 when they receive their next address space, as they do today.
4. **Reservations and commit.** The region map (`kernel-core/src/vmspace.rs`) holds the regions
   and their protections, and is the source of truth for what a process may touch. A reservation
   has no frame and no page-table entry. A committed page is mapped only when it is first touched,
   and its frame is zeroed.
5. **Accounting.** Each process has a commit limit of 4 GiB (`COMMIT_LIMIT` in
   `x86_64/vm.rs`). A commit beyond the limit returns `ENOMEM`. When the frame pool is empty, a
   fault in user memory is refused and the process receives SIGSEGV, and a system call that
   needs a frame fails. The machine does not halt for a user-driven shortage. A kernel-mode
   shortage still halts, as before.
6. **Fork and exit.** Fork copies the parent's region map and the frames of the resident pages.
   A shared file page stays shared. Exit returns every frame of the process's tables to the pool.
7. **Layering.** Region bookkeeping stays pure and host-tested in `kernel-core`. Page-table
   writes and frame handling stay in `hatos-kernel/src/x86_64/vm.rs`. `user.rs` calls `vm.rs`
   and holds no page-table state.

### Consequences

* Good, because a reservation costs nothing, and K3's 8 GiB reservations and `ENOMEM` at the
  limit can be tested with a UEFI fixture (`tests/x86-k3-address-space.rs`).
* Good, because a context switch costs one PML4 write and one CR3 reload, not a rewrite of
  196,608 entries.
* Good, because fork copies only resident pages, and the process's memory is returned to the
  pool when it exits.
* Good, because the region map is shared with the address-space fuzz target and host tests.
* Bad, because the user window is no longer reachable at 4 GiB. Code that assumed addresses
  below 4 GiB for user memory must use `USER_BASE` and `IDENTITY_END` by name.
* Bad, because kernel code reads and writes user memory through the user address. That works
  only while the process's PML4 slot is installed, so a kernel path that touches another
  process's memory must install that process first or go through its frames.
* Bad, because one commit limit per process does not model the system's frame pool. A system
  that is nearly out of frames can still reach a kernel-mode allocation failure. K3 requires
  the process limit, not a system-wide limit; a system-wide budget is future work.
* Bad, because the layout constants of the window (brk, mmap and stack placement) change. The
  default profile's brk limit and mmap area are larger, and the desktop profile keeps its 256 GiB
  identity map.

### Confirmation

* `kernel-core` unit tests and the fuzz target `fuzz/fuzz_targets/vmspace_regions.rs` check the
  region map (task T039).
* `tests/x86-k3-address-space.rs` runs under `HATOS_X86_SMOKE_CONTRACT=k3` and in the plain
  `scripts/smoke-x86-rust-uefi.py` run once the pending-fixture skip is removed (task T040).
* The base boot and the contract fixtures K1, K2, K5 and K7 must keep passing on the Rust
  kernel (`just smoke-x86-rust-uefi`).
* Review: a change to `USER_BASE`, `USER_SIZE`, `IDENTITY_END`, the PML4 slot, or the process
  switch must be checked against this record.

## Pros and Cons of the Options

### A four-level page table per process, built on demand under one PML4 slot

* Good, because it satisfies K3 at any window size, and a reservation costs no page table.
* Good, because the switch cost is independent of the window size.
* Good, because the kernel half of the PML4 is shared, so later boot-time mappings are visible.
* Bad, because the page-table walk and its frame bookkeeping are new code that the fixtures must
  exercise.

### A larger fixed window with flat leaf tables and a flat rights table

* Good, because it keeps the existing structure and the existing switch code.
* Bad, because 128 GiB of leaf tables costs 256 MiB of page tables in the kernel image.
* Bad, because a flat rights table of 32 million words costs 256 MiB per process.
* Bad, because the switch still rewrites every entry, which research R3 rejects.

### Software reservations only

* Good, because it needs no change to the page tables.
* Bad, because a reservation above the window cannot be touched, so K3's commit and first-touch
  behaviour cannot be met.

### A complete PML4 per process

* Good, because each process has a fully separate root.
* Bad, because the kernel half must be copied at each creation, and the boot-time device
  apertures are written after the first process is loaded, so the copies would go stale.

## More Information

* Contract clauses: [K3](../../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k3-address-space).
* Research: [R3](../../specs/001-firefox-on-hatos/research.md#r3-replace-the-fixed-768-mib-window-with-a-sparse-per-process-address-space-adr).
* Plan: [plan.md](../../specs/001-firefox-on-hatos/plan.md), milestone M2, and the list of ADRs
  there. The "ADR 2" label in that list and in `tasks.md` is the working name for this record.
* Earlier record: [ADR 0003](0003-x86-64-fault-delivery-and-the-linux-signal-frame-abi.md), which
  fixes the signal frame that delivers the K3 fault.
