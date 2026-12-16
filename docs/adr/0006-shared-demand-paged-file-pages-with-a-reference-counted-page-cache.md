---
number: 6
title: Shared, demand-paged file pages with a reference-counted page cache
status: accepted
date: 2026-12-15
---

# Shared, demand-paged file pages with a reference-counted page cache

## Context and Problem Statement

The x86-64 kernel maps a boot-archive file in place, and every other regular file is copied whole
into the process on `mmap`. Firefox lives outside the base image (ADR 0004), so its libraries are
never in the boot archive. Every Firefox process would copy a 158 MB library and two archives of
43 MB and 54 MB, and the on-device build would copy its compiler libraries on every run (research
R4, issue #409). How should the kernel share the pages of a file that several processes map
read-only, fill a page only when it is touched, and give a process its own copy when it writes?

## Decision Drivers

* Several mappings of one file must use one copy of its pages (issue #409).
* A mapping must cost no frame until a page is touched, so reservations and large libraries stay cheap.
* A private write must copy its page, and the write must not reach the file or other mappings.
* The boot-archive path must keep its in-place mapping and its shared kernel-image frames.
* Memory must stay bounded: the kernel must not keep file pages that no process maps (ADR 0005).
* The bookkeeping must be testable on the host, as the region map is (ADR 0005).

## Considered Options

* A page cache keyed by file and page index, with a reference count per frame, that holds a page
  only while a mapping uses it (chosen)
* The same cache, but keeping pages after their last mapping goes away, until an eviction policy
  reclaims them
* Reuse the boot-archive software bit for file pages, so that file frames are never freed
* Copy the whole file into each process on `mmap`, as before

## Decision Outcome

Chosen option: "A page cache keyed by file and page index, with a reference count per frame, that
holds a page only while a mapping uses it", because it gives one copy per file for every mapping
that is live, touches only the pages a process reads, and bounds memory without an eviction
policy. Keeping pages after their last mapping would make the cache useful across process starts,
but it needs an eviction policy first, and that is a separate decision.

The rules that follow:

1. **Records.** `kernel-core/src/filemap.rs` records, per address space, which ranges are file pages
   and the file byte that each starts at. It holds no frames, as the region map does (ADR 0005).
2. **Cache.** `x86_64/lazy.rs` maps a file and a page index to one frame. The first request reads the
   page into a zeroed frame. Each entry that maps the frame holds one reference, and the last
   reference returns the frame to the pool and removes the cache entry.
3. **Entries.** A file page is mapped read-only with the software bit `CACHED`. A write to a private
   mapping copies the page and drops the reference. A shared mapping cannot become writable, so a
   write to it fails.
4. **Fork and exit.** Fork adds a reference for each cached page that the child shares. Exit and
   `munmap` drop references. Every place that frees an entry's frame goes through one function, so
   a cached frame is never freed while another entry maps it.
5. **Boot archive.** Archive files keep their existing paths, and the archive's kernel-image frames
   keep the `SHARED` bit with no reference count.

### Consequences

* Good, because mappings of one file share its frames, measured by the fixture as one copy, and a
  forked child shares them with its parent.
* Good, because a mapping costs no frame until a page is touched, and the cache keeps nothing once
  a file has no mapping, so memory is bounded by the live mappings.
* Good, because the region bookkeeping is host-tested, and the frame and reference logic is tested
  by the UEFI fixture `tests/x86-shared-file-map.rs`.
* Bad, because a file is read again each time it is mapped after its last mapping goes away.
* Bad, because the cache is not coherent with `write(2)`: a live mapping keeps the bytes it cached.
* Bad, because the cache is keyed by inode number. A file unlinked while mapped whose inode number
  is reused can show the old file's pages to a new mapping. An inode generation would fix this.
* Bad, because a file mapping is charged to the process's commit limit for its whole length.
* Bad, because a read error on first touch ends the process with SIGSEGV, not SIGBUS.

### Confirmation

* `kernel-core` unit tests in `filemap.rs` check the record: lookup, insert, clear, splitting,
  taking clipped pieces, overlap and shared-range queries (`just check-kernel`).
* `tests/x86-shared-file-map.rs` runs under `just smoke-x86-rust-uefi`. It checks demand paging,
  sharing between two processes, private copy-on-write, the read-only rule, `mprotect`,
  `madvise(MADV_DONTNEED)` and `mremap`.
* Two mutation checks were run on the fixture. With the cache never hit, the fixture fails with
  "two shared mappings of one file took more than one copy". With copy-on-write skipped, it fails
  with "private write reached the shared mapping".
* Review: a change to the cache key, the reference rules, or the `CACHED` bit must be checked
  against this record.

## Pros and Cons of the Options

### A page cache that holds a page while it is mapped

* Good, because memory follows the live mappings, with no eviction policy needed.
* Good, because the frame rules are small: one reference per entry, and one free at zero.
* Bad, because a short gap between two mappings reads the file again.

### The same cache, keeping pages after their last mapping

* Good, because a later mapping reads from memory.
* Bad, because the cache grows with every file ever mapped until an eviction policy exists, and
  that policy is a separate decision with its own costs.

### Reuse the boot-archive software bit for file pages

* Good, because it needs no reference count.
* Bad, because a frame that is never freed would leak with each file page read, which breaks the
  bound in ADR 0005.

### Copy the whole file into each process on `mmap`

* Good, because it is simple and has no cache.
* Bad, because every process copies the file, which is the cost issue #409 must remove, and it
  makes a reservation over a large file expensive.

## More Information

* Research: [R4](../../specs/001-firefox-on-hatos/research.md#r4-shared-demand-paged-file-mappings-and-a-page-cache-existing-409).
* Tasks: T043 (fixture) and T049 (implementation) in
  [tasks.md](../../specs/001-firefox-on-hatos/tasks.md).
* Earlier record: [ADR 0005](0005-sparse-per-process-address-space.md), which fixes the per-process
  address space that these mappings live in.
* Behaviour and limits: [kernel build notes, K3](../kernel-build.md#address-space-region-map-contract-k3).
