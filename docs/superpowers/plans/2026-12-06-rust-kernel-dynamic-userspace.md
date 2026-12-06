# Rust Kernel Dynamic Userspace Compatibility (Plan D4)

> **Plan position:** Design step **1d (D4)** in [docs/superpowers/specs/2026-12-04-desktop-and-devtools-design.md](../specs/2026-12-04-desktop-and-devtools-design.md).
> **Status:** Planning deliverable for [#72](https://github.com/kerryhatcher/hatos/issues/72) only; no kernel implementation in this commit.
> **Issue graph:** Closes [#72](https://github.com/kerryhatcher/hatos/issues/72) (plan), builds on [#50](https://github.com/kerryhatcher/hatos/issues/50) (VM lock ordering / fallible metadata) and [#47](https://github.com/kerryhatcher/hatos/issues/47) (regular-file `mmap`), and unblocks [#95](https://github.com/kerryhatcher/hatos/issues/95) (dynamically linked AArch64 musl executables) and desktop/devtools step 3 (on-device Rust toolchain).

**Goal:** Define the exact ABI, ELF interpreter (`PT_INTERP`) handoff, user stack / auxiliary vector (`auxv`) contract, regular-file `mmap` mapping/permission/identity/error boundaries, implementation phases, and A/B verification plan needed to run unmodified dynamically linked `aarch64-unknown-linux-musl` executables (and file-mapped tools such as `hgit` and `rustc`) on the bare-metal Rust kernel while preserving existing static ELF64 startup.

---

## 1. Baseline Separation: Current Tested Reality vs. Planned Behavior

Do not conflate what runs today with what D4 specifies for future Rust-kernel implementation.

### 1.1 Linux v7.3.7 Fallback Baseline (`HATOS_KERNEL=linux`)

The pinned upstream Linux v7.3.7 submodule (`linux/`) supports AArch64 ELF `PT_INTERP` loading, `/lib/ld-musl-aarch64.so.1` dynamic linking, and POSIX regular-file `mmap` (`MAP_PRIVATE`, `MAP_SHARED`, `mprotect`, `msync`, `SIGBUS` past EOF) **when matching userspace libraries and binaries are installed**. Current HATOS guest image packaging ships statically linked Rust userspace; packaging dynamic libraries or compatibility fixtures into the guest image is separate from kernel capability. Linux v7.3.7 serves as the A/B behavioral oracle for both file-backed mappings (`just smoke-hgit` runs `hgit restore` / index commands on Linux today) and future dynamic musl execution (`[planned] just smoke-linux-dynamic`).

### 1.2 Current Rust Kernel Static Baseline (`HATOS_KERNEL=rust`)

As verified in the current `kernel/` tree:

| Component | Current implementation | Current limitation / boundary |
| --- | --- | --- |
| ELF parser (`kernel/crates/kernel-core/src/elf.rs`) | Zero-allocation static AArch64 ELF64 parser (`ELFCLASS64`, `ELFDATA2LSB`, `EM_AARCH64`). Accepts `ET_EXEC` (load bias `0`) and `ET_DYN` (`PIE_LOAD_BASE = 0x4000_0000`). Enforces `MAX_LOAD_SEGMENTS = 16`, `MAX_LOAD_BYTES = 128 MiB`, `USER_VA_LIMIT = 0x0080_0000_0000`. | Skips every non-`PT_LOAD` program header (`PT_INTERP`, `PT_PHDR`, `PT_DYNAMIC`, `PT_TLS`). Computes `phdr_vaddr` only when `e_phoff` falls inside a `PT_LOAD` segment. |
| Address space (`kernel/crates/hatos-kernel/src/mm/vm.rs`) | `VmSpace` maps 4 KiB pages in `BTreeMap<u64, VmPage>` with `Backing::{Resident(u64), Lazy, Swapped(Slot)}` and `MMAP_BASE = 0x0010_0000_0000`. `load_elf` stages a new `VmSpace`, writes `PT_LOAD` segments eagerly, cleans D-cache to PoU + broadcasts `ic ialluis`, and sets `brk_start` / `brk_current` to `align_up(highest_vaddr)`. | No VMA region table and no file-backed `Backing` variant. `mprotect` updates `MapFlags` without cleaning D-cache / invalidating I-cache when `MapFlags::EXEC` is added to resident pages, and silently skips unmapped holes. `mmap_anon` advances `mmap_cursor` via `find_vacant` (`kernel_core::pmap::find_vacant_range`) without wrap-around recovery. |
| User stack & `auxv` (`VmSpace::setup_user_stack`) | Allocates `USER_STACK_SIZE = 256 KiB` below `USER_STACK_TOP = 0x007f_fff0_0000` and maps `SIGRETURN_TRAMPOLINE_VA = 0x007f_fff8_0000`. Pushes 16 random bytes, `envp`/`argv` strings, and 12 `auxv` pairs at 16-byte aligned `SP_EL0`. | Emits only `AT_PHDR`, `AT_PHENT`, `AT_PHNUM`, `AT_PAGESZ`, `AT_ENTRY`, hardcoded `0` for `AT_UID`/`AT_EUID`/`AT_GID`/`AT_EGID`/`AT_SECURE`, `AT_RANDOM`, and `AT_NULL`. Missing `AT_BASE`, `AT_FLAGS`, `AT_HWCAP`, and `AT_EXECFN`. |
| `execve` & `clone` (`kernel/crates/hatos-kernel/src/syscall/mod.rs`, `sched/mod.rs`, `arch/context.rs`) | `sys_execve` reads `path` (max 4096 B) and `argv`/`envp` (max 64 strings × 4096 B). `exec_current` loads bytes via `vfs::read_exec`, stages `VmSpace`, closes `FD_CLOEXEC`, resets `clear_child_tid`, `sig_frames`, non-default `sig_actions`, and `TPIDR_EL0 = 0`, and enters `loaded.entry` at `EL0t`. `arch/context.rs` preserves `TPIDR_EL0` across context switches; `clone_current` honors `CLONE_SETTLS`. | Maps every `ElfError` to `-EINVAL` instead of `-ENOEXEC` (and `kernel_core::abi::errno` does not yet define `ENOEXEC`). `vfs::read_backing_file` (`vfs/mod.rs:325-332`) reads only Ext4 and `MemFs` (FAT returns `-ENOENT`), and its `MemFs` branch does not validate execute mode bits (`Ext4Volume::read_exec` does). |
| `mmap` syscall (`sys_mmap`) | Dispatches `MAP_ANONYMOUS` to `VmSpace::mmap_anon` and `FileObject::Framebuffer` to `VmSpace::mmap_device(..., nocache = true)`. | All other `FileObject` descriptors return `-ENOSYS` (`#47`), causing `hgit status`, `hgit commit`, and `hgit restore` (`gix-index` / `memmap2`) to fail on the Rust kernel. |
| VFS identities (`kernel/crates/hatos-kernel/src/vfs/mod.rs`) | `MemFile { mount: FsId, ino: InodeId, .. }` and `Ext4File { volume: Arc<Ext4Volume>, ino: u32, .. }` use inode-based identities. | Retaining the backing inode and mount lease across `close(fd)`, `unlink`, and inode-number reuse for the lifetime of an active mapping is a requirement to implement and test in `#47`; today `VFS` only holds `MemFile` / `Ext4File` references while an `OpenFile` is alive (and `MemFs` / `Ext4` open-inode lifetime must be wired into mapping objects). `FatFile { rel_path: String, .. }` resolves paths on every operation (`O(N*C)` cluster-chain rebuilds and vulnerable to rename/replace). `EventFd` and `Epoll` report `file_mode::S_IFREG \| 0o600` in `fstat`. |
| Fault handling (`kernel/crates/hatos-kernel/src/arch/exceptions.rs`) | `handle_el0_sync` calls `sched::handle_user_fault`; `Err(-ENOMEM)` calls `exit_group(9)`, other `Err` calls `exit_group(7)` (`SIGBUS`), and `Ok(false)` calls `exit_group(11)` (`SIGSEGV`). | Terminates the process group directly via `exit_group` rather than delivering a catchable `SIGBUS` / `SIGSEGV` signal when a user handler is installed. |
| VM lock ordering (`kernel/crates/hatos-kernel/src/mm/mod.rs`, `#50`) | `alloc_user_frame` reclaims outside `VmSpace` lock on page faults (`handle_user_fault`). | `VmSpace::ensure_page`, `resolve_cow_fault`, `map_zeroed_range`, and page-table allocations inside `VmSpace` still call `mm::alloc_zeroed_frame()` (which can invoke `try_reclaim_or_oom`) and infallible `BTreeMap` inserts while holding the `VmSpace` spinlock (`#50`). |

Everything in Sections 2–6 below specifies **planned** Rust kernel behavior to close these gaps.

---

## 2. Supported ABI & Scope Boundaries

### 2.1 In Scope (D4 / `#95` / `#47`)

- **Target architecture & ELF format:** Native AArch64 little-endian ELF64 (`ELFCLASS64`, `ELFDATA2LSB`, `EM_AARCH64`).
- **Executable types:**
  - Static `ET_EXEC` and static PIE `ET_DYN` (existing behavior, preserved without regression).
  - Dynamically linked `ET_EXEC` and PIE `ET_DYN` carrying `PT_INTERP` targeting the AArch64 musl dynamic linker (`/lib/ld-musl-aarch64.so.1`, or an explicit test interpreter path). Interpreter fixtures use **Ext4** initially; `MemFs`-hosted interpreters remain disabled until the shared execute-mode check required by §3.2 is implemented.
- **Dynamic userspace runtime mechanisms:**
  - Interpreter loading (`PT_INTERP`) and process-start `auxv` handoff.
  - Thread-local storage (`TPIDR_EL0` initialization by musl `ld.so` / `libc.so`, `CLONE_SETTLS`, context-switch preservation).
  - Linked shared libraries (`.so`), runtime `dlopen`, `mmap` / `mprotect` on shared-library segments (including `PROT_EXEC` and `RELRO` read-only transitions).
  - Regular-file `mmap` (`MAP_PRIVATE` copy-on-write snapshot / private pages, and `MAP_SHARED` / `MAP_SHARED_VALIDATE` coordinated with `#88`).

### 2.2 Explicitly Out of Scope (Cross-Referenced)

- **VM lock ordering & infallible metadata fix ([#50](https://github.com/kerryhatcher/hatos/issues/50)):** Prerequisite tracked separately; file-backed `mmap` and dynamic loading must respect its lock-ordering rules rather than inventing a parallel workaround.
- **Stock AArch64 glibc binaries ([#96](https://github.com/kerryhatcher/hatos/issues/96)):** Deferred until after musl dynamic executables (`#95`) pass.
- **Set-UID / set-GID exec transitions & full DAC ([#84](https://github.com/kerryhatcher/hatos/issues/84)):** `AT_SECURE` remains `0` until `#84` implements credential transitions on `execve`, at which point D4's `AT_UID`/`AT_EUID`/`AT_GID`/`AT_EGID`/`AT_SECURE` plumbing automatically carries the resulting privilege boundary.
- **POSIX shared memory, message queues, and XSI IPC ([#88](https://github.com/kerryhatcher/hatos/issues/88)):** `shm_open` / SysV shm are out of scope for D4, while regular-file `MAP_SHARED` and `msync` semantics are coordinated with `#88`.
- **Guest C/C++ ledger, production `/lib/ld-musl-aarch64.so.1` shipping, and on-device Rust toolchain:** Handled in desktop/devtools design steps 2 and 3; D4 tests only against a compatibility test image/fixture.
- **32-bit AArch32 (`ELFCLASS32`), big-endian ELF, `#!` shebang scripts (unless separately added), and demand-paged ELF `PT_LOAD` optimization:** Not required for D4 acceptance.

---

## 3. `PT_INTERP` Handoff Contract (`kernel-core::elf` + `mm/vm.rs` + `sched`)

### 3.1 Program Header Parsing (`kernel-core::elf`)

Extend `kernel_core::elf::parse` (preserving static binary parsing) to record:

1. **`PT_INTERP` (`p_type = 3`):**
   - **Deliberate D4 limits (stricter than general Linux ELF acceptance):**
     - At most one `PT_INTERP` header is allowed; a second `PT_INTERP` is rejected (`ElfError::InvalidSegment` → `-ENOEXEC`).
     - `p_offset..p_offset + p_filesz` must lie within the file (`2 <= p_filesz <= 4096`), end with a NUL byte, and contain no embedded NUL before the final byte (rejecting empty path `""` or missing/early NUL).
     - Retain the existing `MAX_LOAD_SEGMENTS = 16` and `MAX_LOAD_BYTES = 128 MiB` per-image limits as deliberate D4 bounds.
   - Return `interp_path: Option<(usize, usize)>` (byte span in the executable image) or `Option<&str>` alongside `ElfImage`.
2. **`PT_PHDR` (`p_type = 6`):**
   - When `PT_PHDR` is present, compute `phdr_vaddr = p_vaddr + load_bias` (and validate `p_vaddr` + `p_memsz` stays within `USER_VA_LIMIT`).
   - When `PT_PHDR` is absent, retain the existing `e_phoff`-within-`PT_LOAD` fallback.
   - If neither yields a mapped `phdr_vaddr`, set `phdr_vaddr = 0` (matching current static behavior when headers are unmapped).

### 3.2 Interpreter Resolution & Validation

When the main executable has `PT_INTERP`:

1. Read the interpreter bytes via `vfs::read_exec(&PathRequest::absolute(interp_path))` (or `vfs::read_exec` with namespace root), which resolves paths across mounts/symlinks and enforces `MS_NOEXEC` rejection. **Current `MemFs` execute-mode boundary (`vfs/mod.rs:325-332`):** `Ext4Volume::read_exec` checks file execute mode bits (`EACCES`), whereas the `MemFs` branch of `vfs::read_backing_file` currently skips execute-mode validation. Keep the first dynamic compatibility fixture's `/lib/ld-musl-aarch64.so.1` on **Ext4** so real execute-mode enforcement (`EACCES` on a non-executable `0644` interpreter) applies out of the box, and require adding a shared execute-mode check to the `MemFs` branch before enabling `MemFs`-hosted interpreters. Where path-traversal or open-failure errnos on `PT_INTERP` could vary on edge cases, match the pinned Linux v7.3.7 oracle in QEMU.
2. Parse the interpreter image with a dedicated `elf::parse_interpreter` (or option flag on `parse`):
   - **Deliberate D4 interpreter limits:**
     - Must be `ELFCLASS64`, `ELFDATA2LSB`, `EM_AARCH64`.
     - Must be `ET_DYN` (matching musl `ld-musl-aarch64.so.1`; non-`ET_DYN` interpreters are rejected under D4).
     - Must have at least one `PT_LOAD` segment (within `MAX_LOAD_SEGMENTS = 16` / `MAX_LOAD_BYTES = 128 MiB`) and **must not** contain its own `PT_INTERP` (nested interpreters are rejected unconditionally).
   - Return `-ELIBBAD` (80) for an existing executable interpreter that fails ELF validation, or whichever exact errno the pinned Linux v7.3.7 oracle produces for each probed malformed-interpreter case.

### 3.3 Virtual Address Placement & Atomic Staging

| Region | Static `ET_EXEC` | Static PIE `ET_DYN` | Dynamic `ET_EXEC` + `PT_INTERP` | Dynamic PIE `ET_DYN` + `PT_INTERP` |
| --- | --- | --- | --- | --- |
| Main executable bias | `0` | `PIE_LOAD_BASE` (`0x4000_0000`) | `0` | `PIE_LOAD_BASE` (`0x4000_0000`) |
| `brk_start` / `brk_current` | `align_up(main.highest_vaddr)` | `align_up(main.highest_vaddr)` | `align_up(main.highest_vaddr)` | `align_up(main.highest_vaddr)` |
| Interpreter bias | N/A | N/A | Candidate base (e.g. `MMAP_BASE` vacancy above `brk` or high base) validated against all staged ranges | Candidate base (e.g. `MMAP_BASE` vacancy above `brk` or high base) validated against all staged ranges |
| `AT_BASE` | `0` | `0` | `interp_load_bias` | `interp_load_bias` |
| `AT_ENTRY` | `main.entry` | `main.entry` | `main.entry` | `main.entry` |
| Initial `ELR_EL1` | `main.entry` | `main.entry` | `interp.entry` | `interp.entry` |

Requirements:
- **Mandatory collision checks against all staged ranges (preserving same-image page-rounded boundary overlap):** An `ET_EXEC` main binary can place `PT_LOAD` segments at arbitrary user virtual addresses, so no fixed interpreter bias can be assumed collision-free. Before staging or mapping any page, compute the page-aligned range `[align_down(vaddr), align_up(vaddr + memsz))` for every `PT_LOAD` segment of both images and enforce:
  - **Same-image page-rounded boundary overlap (preserved):** Static and dynamic AArch64 musl binaries routinely place adjacent `PT_LOAD` segments (for example, `.rodata` and `.text`, or `.data.rel.ro` and `.bss`) within the same 4 KiB page boundary. `load_elf_inner` / `VmSpace::ensure_page` already handles same-image shared boundary pages by merging permissions (`existing.flags | flags`) without failing, and D4 must preserve this exact behavior so existing static ELF64 binaries continue to boot. (Overlapping `PT_LOAD` segments within one image still count separately toward `MAX_LOAD_BYTES`, matching `elf::checked_load_bytes` today.)
  - **Cross-image and reserved-region collisions (rejected):** Explicitly reject any page-range overlap between:
    - any main executable `PT_LOAD` segment and any interpreter `PT_LOAD` segment,
    - any main or interpreter `PT_LOAD` segment and the initial user stack `[USER_STACK_TOP - USER_STACK_SIZE, USER_STACK_TOP)`,
    - any segment and `SIGRETURN_TRAMPOLINE_VA..SIGRETURN_TRAMPOLINE_VA + PAGE_SIZE`, or
    - any segment and `>= USER_VA_LIMIT`.
  When placing an `ET_DYN` interpreter dynamically via `find_vacant` (or probing a preferred candidate base and falling back to `find_vacant`), verify the resulting segment set passes this cross-image and reserved-region collision check.
- **No `brk` pollution:** `brk_start` and `brk_current` are computed solely from the main executable's `highest_vaddr`, never from the interpreter's segments.
- **Atomic staging:** Both the main executable and the interpreter are loaded into the same fresh staged `VmSpace` before `exec_current` swaps `task.vm` and `task.ttbr0`. Any failure (missing interpreter, `ELIBBAD`, `ENOMEM`, colliding segments) drops the staged `VmSpace` and returns the errno to the caller with the previous process address space and file descriptors untouched.
- **Cache coherency:** Every executable `PT_LOAD` page of both the main executable and the interpreter undergoes `arch::cache::clean_dcache_pou(phys_to_virt(pa), PAGE_SIZE)` followed by `arch::cache::invalidate_icache_all_is()` before returning to EL0.

### 3.4 `execve` Error Mapping & Linux v7.3.7 Oracle

Add missing errnos to `kernel-core/src/abi.rs` (`ENOEXEC = 8`, `ELIBBAD = 80`) and replace `exec_current`'s blanket `.map_err(|_| -errno::EINVAL)`. Where exact `execve` errno behavior for path resolution, directory targets, or malformed headers/interpreters could be uncertain, **the pinned upstream Linux v7.3.7 kernel (`linux/`) booted in QEMU is the authoritative oracle** — implementation PRs must probe Linux v7.3.7 first and match its observed errno rather than guessing:

| Condition | Contract / Oracle |
| --- | --- |
| Main executable or interpreter path / permission / directory failure | Match the pinned Linux v7.3.7 oracle (`ENOENT`, `ENOTDIR`, `ELOOP`, `ENAMETOOLONG`, `EACCES` including `MS_NOEXEC`) |
| Main executable bad magic, non-AArch64, non-ELF64, truncated, or violates D4 `PT_LOAD` / `PT_INTERP` limits | `-ENOEXEC` (strict D4 malformed-ELF limits scoped in §3.1) |
| Interpreter exists and is readable/executable, but fails ELF validation or violates D4 interpreter limits | `-ELIBBAD` (verified against the pinned Linux v7.3.7 oracle; nested-`PT_INTERP` / non-`ET_DYN` rejections scoped in §3.2) |
| Executable/interpreter or reserved-region address collision | `-ENOEXEC` for invalid/colliding fixed addresses, `-ENOMEM` if dynamic placement is exhausted (verify exact collision cases against the pinned Linux v7.3.7 oracle) |
| Page/frame allocation failure during staging | `-ENOMEM` |
| Hardware RNG unavailable | `-EAGAIN` (existing Rust kernel behavior) |

---

## 4. User Stack, `auxv`, and Process-Start Contract

On entry to EL0 (`ELR_EL1` = initial entry point, `SPSR_EL1 = 0` for `EL0t` with DAIF unmasked):
- `x0..x30 = 0`, `TPIDR_EL0 = 0`.
- `SP_EL0` is strictly 16-byte aligned and points to `argc`:

```text
High address: USER_STACK_TOP (0x0000_007f_fff0_0000)
  [16 bytes]  AT_RANDOM seed bytes
  [NUL str]   execfn string (path passed to execve)
  [NUL strs]  envp[0..n-1] strings
  [NUL strs]  argv[0..argc-1] strings
  [padding]   alignment padding so final SP_EL0 % 16 == 0
  (0, 0)      AT_NULL
  (type, val) auxv entries ...
  NULL        envp terminator (0u64)
  u64[]       envp pointers
  NULL        argv terminator (0u64)
  u64[]       argv pointers
SP_EL0 ->     argc (u64)
Low address:  USER_STACK_TOP - USER_STACK_SIZE
```

### 4.1 Auxiliary Vector (`auxv`) Entries

Add the missing constants to `kernel_core::abi::auxv`: `AT_BASE = 7`, `AT_FLAGS = 8`, `AT_HWCAP = 16`, `AT_EXECFN = 31`. Populate all entries dynamically from the loaded images and task credentials:

| `auxv` key | ID | Value |
| --- | --- | --- |
| `AT_PHDR` | 3 | Virtual address of **main** executable program headers (`main.phdr_vaddr`) |
| `AT_PHENT` | 4 | `main.phentsize` |
| `AT_PHNUM` | 5 | `main.phnum` |
| `AT_PAGESZ` | 6 | `4096` |
| `AT_BASE` | 7 | Interpreter load base (`interp_base`), or `0` for static executables |
| `AT_FLAGS` | 8 | `0` |
| `AT_ENTRY` | 9 | Virtual address of **main** executable entry point (`main.entry`) |
| `AT_UID` | 11 | `u64::from(task.cred.uid)` |
| `AT_EUID` | 12 | `u64::from(task.cred.euid)` |
| `AT_GID` | 13 | `u64::from(task.cred.gid)` |
| `AT_EGID` | 14 | `u64::from(task.cred.egid)` |
| `AT_HWCAP` | 16 | AArch64 baseline feature mask matching Cortex-A53 (`HWCAP_FP \| HWCAP_ASIMD \| ...` read from `ID_AA64ISAR0_EL1`/`ID_AA64PFR0_EL1` or safe static baseline; at minimum `FP | ASIMD`) |
| `AT_SECURE` | 23 | `0` for standard exec; `1` once `#84` sets `AT_SECURE` on privilege-gaining `execve` |
| `AT_RANDOM` | 25 | User VA of the 16 hardware-RNG bytes on the stack |
| `AT_EXECFN` | 31 | User VA of the NUL-terminated executed pathname string on the stack |
| `AT_NULL` | 0 | `0` |

**Boundary note for toolchain workloads (`rustc` / `cargo`):** Current `sys_execve` bounds `argv` and `envp` to 64 strings × 4096 bytes (`uaccess::read_cstr_array(va, 64, 4096)`) and `USER_STACK_SIZE` to `256 KiB`. Large compiler invocations (`rustc` command lines and link arguments) exceed 64 `argv` entries; expanding those limits (e.g., matching Linux `MAX_ARG_STRINGS` / `ARG_MAX` bounds and multi-megabyte stack reservation) is noted for step 3 once demand-paged anonymous memory is available, and is safe to keep bounded during D4/#95 bring-up as long as the boundary is documented.

---

## 5. File-Backed `mmap`, Permissions, File Identity, and Error Semantics (`#47`, `#50`, `#88`)

### 5.1 Lock Ordering & Atomic Staging (`#50` Prerequisite)

The failed `#47` prototype exposed critical concurrency and lock-inversion hazards that the production implementation must eliminate:

1. **Never allocate frames or perform filesystem/block I/O while holding the `VmSpace` spinlock.**
   - `mm::alloc_user_frame()` can trigger swap reclaim or OOM kill, which acquires `SCHEDULER` and inspects other tasks. Acquiring frames or running `ext4`/`fat32` I/O inside `vm.lock()` causes lock-order inversion and self-deadlock with sibling threads sharing `VmSpace`.
2. **Stage outside the VM lock, publish atomically inside it:**
   - Validate `fd`, `flags`, `prot`, `offset`, `len`, and file backing type first.
   - Read file contents into newly allocated, kernel-owned staging frames **outside** `vm.lock()` (or populate lazily on page fault via `handle_user_fault` using the same lock-free read + `install_page` pattern).
   - Acquire `vm.lock()` only to select/revalidate the destination VA range (`find_vacant`, `MAP_FIXED`, `MAP_FIXED_NOREPLACE`), perform break-before-make replacement of any overwritten `MAP_FIXED` pages, insert `VmPage` metadata, and update `PageTable` entries with fallible error handling.
   - Sibling threads in a `CLONE_VM` process must never observe half-populated or transiently writable pages before D-cache/I-cache maintenance and final `MapFlags` are set.

### 5.2 Backing Object Dispatch & File Identity

Dispatch strictly on `FileObject` variants in `sys_mmap`, **never** on `st_mode` (`S_IFREG`):
- `FileObject::EventFd(_)` and `FileObject::Epoll(_)` report `S_IFREG | 0o600` in `fstat` (`vfs/mod.rs:1722`) and **must return `-ENODEV`** on `mmap`.
- `FileObject::Framebuffer { .. }` retains its existing `nocache` physical device mapping path (checking alignment, bounds, and `MAP_FIXED_NOREPLACE`).
- Pipes, sockets, PTYs, directories, character/block devices (other than `/dev/fb0`), and synthetic procfs/sysfs files without backing support return `-ENODEV` or the exact errno observed from the pinned Linux v7.3.7 oracle in QEMU (probe directories and synthetic nodes on Linux v7.3.7 before locking their exact codes).
- Regular-file backends and **inode-identity retention requirements**:
  - **`FileObject::Ext4File { volume: Arc<Ext4Volume>, ino: u32, .. }` and `FileObject::MemFile { mount: FsId, ino: InodeId, .. }`:** Both use inode-based identities (`(Arc<Ext4Volume>, u32)` and `(FsId, InodeId)`), unlike path-based `FatFile`. However, the current `FileObject` descriptor shape alone does **not** automatically guarantee mapping lifetime after `close(fd)` or `unlink`:
    - **Required for `#47` implementation & tests:** Active mappings must retain the backing inode reference (and mount/volume lease) across `close(fd)` and `unlink` until `munmap` / process exit, and must prevent inode-number reuse (or key mappings by generation/object handle so a deleted-and-reallocated inode number cannot alias an active mapping). Add explicit tests covering `mmap` → `close(fd)` → `unlink` → create-new-file-reusing-inode → read/fault from the retained mapping.
  - **`FileObject::FatFile { rel_path, .. }` boundary:** Currently stores only `rel_path: String` and resolves the path + rebuilds the entire FAT cluster chain (`O(N × C)`) on each `pread`, following any renamed or replaced file at that path. **Boundary rule:** Keep `FatFile` returning `-ENODEV` for `mmap` until `FatFile` is refactored to carry a stable opened identity (volume + starting cluster / directory slot generation) and bounded cluster traversal. SD-root systems use Ext4 and `MemFs` (`tmpfs`), so `hgit` and dynamic ELF binaries do not depend on FAT `mmap`.

### 5.3 Flags, Placement, and Bounds

Add missing constants to `kernel_core::abi::map_flags`:
- `MAP_SHARED = 0x01`, `MAP_PRIVATE = 0x02`, `MAP_SHARED_VALIDATE = 0x03`, `MAP_TYPE = 0x0f`
- `MAP_FIXED = 0x10`, `MAP_ANONYMOUS = 0x20`, `MAP_FIXED_NOREPLACE = 0x10_0000`

Enforce Linux AArch64 validation rules in `sys_mmap` / `VmSpace`:
1. **Mapping type:** Exactly one of `MAP_SHARED`, `MAP_PRIVATE`, or `MAP_SHARED_VALIDATE` (masked with `MAP_TYPE = 0x0f`) must be set; otherwise `-EINVAL`. For `MAP_SHARED_VALIDATE`, reject unknown flag bits outside the supported set with `-EOPNOTSUPP`.
2. **Length & alignment:** `len == 0` → `-EINVAL` (also enforce for `MAP_ANONYMOUS`, matching Linux). Non-anonymous `offset & (PAGE_SIZE - 1) != 0` → `-EINVAL`.
3. **Offset overflow:** Compute `aligned_len = len.checked_next_multiple_of(PAGE_SIZE)` (overflow → `-ENOMEM`) and `offset.checked_add(aligned_len)`. If the rounded byte span overflows signed `off_t` (`i64::MAX`), return **`-EOVERFLOW`** (per POSIX / Linux `ksys_mmap_pgoff`).
4. **Placement & `USER_VA_LIMIT`:**
   - Reject `MAP_FIXED` / `MAP_FIXED_NOREPLACE` when `addr` is not page-aligned (`-EINVAL`) or `[addr, addr + aligned_len)` exceeds `USER_VA_LIMIT` (`-ENOMEM`).
   - **`MAP_FIXED_NOREPLACE`:** If any page in `[addr, addr + aligned_len)` is already mapped in `VmSpace::pages`, fail atomically with **`-EEXIST`** without unmapping anything.
   - **Non-fixed placement:** Search via `find_vacant(self.mmap_cursor, aligned_len)` bounded by `USER_VA_LIMIT`; if exhausted above `mmap_cursor`, fall back to scanning `[MMAP_BASE, self.mmap_cursor)` before returning `-ENOMEM`.

### 5.4 Permissions & Instruction Cache Coherency

| Check | Condition | Error |
| --- | --- | --- |
| `O_PATH` fd | `entry.file` opened with `O_PATH` | `-EBADF` |
| Write-only fd | `acc == O_WRONLY` (even for `PROT_NONE` or `PROT_READ`) | `-EACCES` |
| `MAP_SHARED` write | `(flags & MAP_SHARED != 0)` and `(prot & PROT_WRITE != 0)` on an `O_RDONLY` fd or `MS_RDONLY` mount | `-EACCES` |
| `PROT_EXEC` on `noexec` (`mmap` vs. `mprotect`) | `(prot & PROT_EXEC != 0)` on a file whose mount has `MS_NOEXEC` | **`mmap` returns `-EPERM`**; **`mprotect` adding `PROT_EXEC`** to an `MS_NOEXEC`-backed mapping returns **`-EACCES`** (verify both against the pinned Linux v7.3.7 oracle) |

- **`mprotect` rules:**
  - Track per-mapping `max_prot` / `noexec` / `shared_ro` ceiling so `mprotect` cannot add `PROT_WRITE` to a read-only `MAP_SHARED` file mapping (`-EACCES`) or add `PROT_EXEC` on a `MS_NOEXEC` mount (`-EACCES`, distinct from `mmap`'s `-EPERM`).
  - If `mprotect` spans unmapped addresses, return `-ENOMEM` (after splitting/checking the range cleanly, or validate full range coverage before mutating).
  - **Crucial for dynamic linking (`ld.so` / `dlopen`):** When `mprotect` adds `MapFlags::EXEC` to any resident page (or installs an executable file-backed page on fault), execute `arch::cache::clean_dcache_pou(phys_to_virt(pa), PAGE_SIZE)` and `arch::cache::invalidate_icache_all_is()` before updating hardware PTEs.

### 5.5 EOF, Tail Zeroing, and `SIGBUS` Semantics

Let `file_size` be the file's byte length at fault/map time:
- **Partial last page (`page_file_off < file_size < page_file_off + PAGE_SIZE`):** Read `file_size - page_file_off` bytes and zero-fill the remainder of the 4 KiB frame. For `MAP_SHARED`, modifications past `file_size` do not extend the file.
- **Whole pages at or past EOF (`page_file_off >= file_size`):**
  - Accessing a mapped page whose entire 4 KiB span begins at or past `file_size` must raise **`SIGBUS`** (`7`) rather than silently mapping zero-filled anonymous pages.
  - **Current gap to close in `arch/exceptions.rs` / `sched`:** Today `handle_el0_sync` terminates the whole process with `sched::exit_group(7)` when `retry_user_fault` returns an error. If a userspace process installs a `SIGBUS` handler (standard for testing `SIGBUS` past EOF), the fault path must deliver a real `SIGBUS` signal frame via the signal delivery machinery (falling back to `exit_group(7)` only when `SIG_DFL` is active).

### 5.6 `MAP_PRIVATE` vs. `MAP_SHARED` and Lifecycle Interactions

- **`MAP_PRIVATE` (Phase 1, `#47`):**
  - Pages belong privately to the process (or CoW-shared across `fork()` via `FRAME_REFS` + `cow = true`). Writes never modify the underlying file.
  - **Consistency rule:** To satisfy POSIX `MAP_PRIVATE` and avoid stale-data hazards, either eagerly populate into staged frames outside `vm.lock()` (bounded or chunked safely without holding `vm.lock()`) or back lazily from a `(FileIdentity, file_page_index)` descriptor so `clone_cow`, `mprotect`, `munmap`, and `mremap` preserve file backing metadata until privatized on write.
- **`MAP_SHARED` / `MAP_SHARED_VALIDATE` (Phase 3, coordinated with `#88`):**
  - Multiple processes mapping the same `(FileIdentity, file_page_index)` with `MAP_SHARED` must resolve to the same shared physical frame cache entry so stores in one process are immediately visible to loads in another process.
  - `fork()` (`clone_cow`) must **not** downgrade `MAP_SHARED` writable mappings to CoW — both parent and child keep direct shared access to the shared page frame.
  - Writable `MAP_SHARED` dirties/writes back through the backing filesystem (`Ext4` / `MemFs`), coordinated with `msync` and clean unmount/teardown (`#88`).
  - Shared file-backed pages are excluded from anonymous swap eviction (or handled via page-cache writeback/eviction, never written to the anonymous swap partition).

---

## 6. Implementation Phases

1. **Phase 0 — VM Lock-Order & Fallible Metadata Prerequisite ([#50](https://github.com/kerryhatcher/hatos/issues/50)):**
   - Eliminate frame allocation and OOM/reclaim calls under `VmSpace` lock; make page-table and VMA/page metadata inserts fallible (`-ENOMEM`).
2. **Phase 1 — Regular-File `MAP_PRIVATE` `mmap` ([#47](https://github.com/kerryhatcher/hatos/issues/47)):**
   - Extract pure `mmap` flag/alignment/`EOVERFLOW`/permission validation into `kernel-core` for `just check-kernel` host testing, and implement `sys_mmap` regular-file dispatch (`Ext4File`, `MemFile`) with inode/mount retention across `close(fd)`/`unlink`/inode reuse, strict `FileObject` rejection (`ENODEV` on `EventFd`/`Epoll`/`FatFile`), `MAP_FIXED_NOREPLACE` (`EEXIST`), `MS_NOEXEC` split (`mmap` `EPERM` vs. `mprotect` `EACCES`), atomic staging outside `vm.lock()`, `find_vacant` wrap-around + `USER_VA_LIMIT` checks, `mprotect` `PROT_EXEC` I-cache sync, and partial-page EOF tail zeroing.
   - Outcome: Unblocks `hgit status`, `hgit commit`, and `hgit restore` on the Rust kernel.
3. **Phase 2 — `PT_INTERP` Handoff & Process-Start ABI ([#95](https://github.com/kerryhatcher/hatos/issues/95) part 1):**
   - Extract pure `PT_INTERP`/`PT_PHDR` parsing, dual-image collision checks, `auxv` layout building, and `mmap` flag/offset/permission validation into `kernel-core` so `just check-kernel` can host-test them directly (`just check-kernel` runs host unit tests on `kernel-core` only; `VmSpace`, VFS, fault delivery, and `execve` integration run in QEMU guests).
   - Load main executable (PIE & non-PIE) + interpreter (`ET_DYN`, validated against all staged ranges) in staged `VmSpace` with D/I-cache sync and `brk` anchored to main executable; keep first interpreter fixture on Ext4 (or add shared execute-mode check to `MemFs` `read_backing_file` before enabling `MemFs` interpreters).
   - Populate full `auxv` (`AT_BASE`, `AT_PHDR`, `AT_ENTRY`, `AT_UID`..`AT_EGID`, `AT_HWCAP`, `AT_SECURE`, `AT_EXECFN`), add `ENOEXEC`/`ELIBBAD` error codes, and deliver catchable `SIGBUS` / `SIGSEGV` where required.
4. **Phase 3 — `MAP_SHARED` / `msync` & `SIGBUS` Past EOF ([#88](https://github.com/kerryhatcher/hatos/issues/88) & [#95](https://github.com/kerryhatcher/hatos/issues/95) part 2):**
   - Add shared page cache keyed by stable file identity for cross-process `MAP_SHARED` visibility, `fork` sharing without CoW, `msync`, and `SIGBUS` delivery on whole-page accesses past EOF.
5. **Phase 4 — Compatibility Fixture & Dual-Kernel Acceptance ([#95](https://github.com/kerryhatcher/hatos/issues/95) gate):**
   - Package matching `/lib/ld-musl-aarch64.so.1` and compatibility test binaries/shared objects in the test image, verify identical execution on Linux 7.3.7 and the Rust kernel, and confirm static ELF64 startup remains green.

---

## 7. Fixtures and Verification Commands

### 7.1 Existing Commands (Implemented Today)

These commands exist in [justfile](../../../justfile) and verify the current static baseline and Linux fallback behavior:

```sh
just check                  # userspace fmt/clippy/nextest/doctest/rustdoc, kernel checks, licenses, Python tests
just check-kernel           # kernel-core + hatos-kernel fmt, clippy, host tests, docs
just smoke-rust-kernel      # Rust kernel Milestone 1 static ELF64 boot, 4 CPUs, shell, hatosctl
just smoke-rust-ext4-ro     # Rust kernel read-only ext4 mount and static execve
just smoke-rust-sd          # Rust kernel ext4 rw data persistence in QEMU
just smoke-rust-swap        # Rust kernel swap, demand-zero anon mmap, and mremap
just smoke-rust-ssh         # Rust kernel OpenSSH, PTYs, pipelines, and TCP/UDP
just smoke-hgit             # Linux fallback baseline: hgit status/commit/restore (currently fails on Rust due to #47)
```

### 7.2 Planned Fixtures and Verification Commands (`[planned]`)

All items below are **`[planned]`** for the implementation PRs (`#50`, `#47`, `#95`) and do not exist yet:

1. **`[planned]` `kernel-core` host unit tests (`just check-kernel`):**
   - *Extraction requirement:* `just check-kernel` executes host unit tests on `kernel-core` only (`hatos-kernel` is `#![no_std]` bare-metal AArch64); therefore pure `auxv` layout construction, dual-image placement/collision logic, and `mmap` flag/offset/permission validation must be extracted into `kernel-core` modules to run under `just check-kernel`, while `VmSpace`, VFS, page-fault, `SIGBUS`, and `execve` integration tests run in QEMU guests.
   - `PT_INTERP` parsing (valid NUL-terminated path, empty path rejection, duplicate `PT_INTERP` rejection, truncated/unterminated rejection, `PT_PHDR` vs `e_phoff` fallback).
   - Dual-image placement & collision checks (non-PIE `ET_EXEC` + `ET_DYN` interpreter, PIE `ET_DYN` + `ET_DYN` interpreter, cross-image/stack/trampoline collision rejection, legitimate same-image page-rounded `PT_LOAD` boundary overlap preserved, nested-`PT_INTERP` interpreter rejection).
   - `auxv` layout builder (`AT_BASE`, `AT_ENTRY`, `AT_PHDR`, `AT_PHENT`, `AT_PHNUM`, `AT_UID`/`AT_EUID`/`AT_GID`/`AT_EGID`, `AT_HWCAP`, `AT_SECURE`, `AT_EXECFN`, 16-byte `SP_EL0` alignment).
   - `mmap` validation rules (`MAP_TYPE`, `EOPNOTSUPP` on invalid `MAP_SHARED_VALIDATE` flags, `EOVERFLOW` on `off_t` wrap, `EEXIST` on `MAP_FIXED_NOREPLACE`, `EINVAL` on `len == 0` or unaligned offset, `MS_NOEXEC` `mmap` `EPERM` vs. `mprotect` `EACCES`).
2. **`[planned]` Isolated compatibility test fixture (musl 1.2.6, Ext4-hosted interpreter):**
   - **Pinned isolated musl source input (test packaging only; separate from production toolchain/ledger in step 2–3):**
     - Source: `musl 1.2.6` — `https://musl.libc.org/releases/musl-1.2.6.tar.gz`
     - SHA-256: `d585fd3b613c66151fc3249e8ed44f77020cb5e6c1e635a616d3f9f82460512a` (reference: `https://lists.buildroot.org/pipermail/buildroot/2026-March/799627.html`)
     - License hygiene: copy musl's `COPYRIGHT` into the fixture staging tree alongside the test license manifest (`build/dynamic-fixture/COPYRIGHT` / `config/licenses/` when packaged into a test image).
   - **`[planned]` Source, build script, and output paths:**
     - Fixture sources: `tests/dynamic-musl/` (probe main C/Rust sources, `libhatos_dynprobe.so`, `libhatos_plugin.so`).
     - Isolated builder script: `scripts/build-dynamic-fixture.sh` (cross-compiles `musl 1.2.6` with `CROSS_COMPILE=aarch64-linux-gnu-` / `--target=aarch64-linux-musl` into an isolated sysroot under `build/dynamic-fixture/sysroot/` with `build/dynamic-fixture/sysroot/lib/ld-musl-aarch64.so.1`, `libc.so`, and `musl-gcc` wrapper).
     - Staged Ext4-hosted test artifacts under `build/dynamic-fixture/rootfs/` (`/lib/ld-musl-aarch64.so.1`, `/usr/lib/libhatos_dynprobe.so`, `/usr/lib/libhatos_plugin.so`, `/usr/bin/dynprobe-pie`, `/usr/bin/dynprobe-nopie`). Kept on **Ext4** for the initial fixture so `Ext4Volume::read_exec` enforces execute bits (`MemFs` remains off-limits for interpreters until `vfs::read_backing_file` checks execute mode).
   - **`[planned]` Link & ELF verification commands (run against `build/dynamic-fixture/`):**
     ```sh
     # [planned] Link shared libraries and PIE / non-PIE dynamic test binaries against the isolated musl sysroot
     aarch64-linux-gnu-gcc -shared -fPIC -nostdinc -isystem build/dynamic-fixture/sysroot/include \
       -Wl,-soname,libhatos_dynprobe.so -o build/dynamic-fixture/rootfs/usr/lib/libhatos_dynprobe.so tests/dynamic-musl/dynprobe_lib.c
     aarch64-linux-gnu-gcc -shared -fPIC -nostdinc -isystem build/dynamic-fixture/sysroot/include \
       -o build/dynamic-fixture/rootfs/usr/lib/libhatos_plugin.so tests/dynamic-musl/plugin.c
     # PIE (ET_DYN + PT_INTERP):
     build/dynamic-fixture/sysroot/bin/musl-gcc -fPIE -pie -Wl,--dynamic-linker=/lib/ld-musl-aarch64.so.1 \
       -Wl,-rpath,/usr/lib -Lbuild/dynamic-fixture/rootfs/usr/lib -lhatos_dynprobe \
       -o build/dynamic-fixture/rootfs/usr/bin/dynprobe-pie tests/dynamic-musl/main.c
     # Non-PIE (ET_EXEC + PT_INTERP):
     build/dynamic-fixture/sysroot/bin/musl-gcc -fno-PIE -no-pie -Wl,--dynamic-linker=/lib/ld-musl-aarch64.so.1 \
       -Wl,-rpath,/usr/lib -Lbuild/dynamic-fixture/rootfs/usr/lib -lhatos_dynprobe \
       -o build/dynamic-fixture/rootfs/usr/bin/dynprobe-nopie tests/dynamic-musl/main.c
     # [planned] Verify ELF headers, PT_INTERP, PT_PHDR, PT_TLS, and DT_NEEDED
     aarch64-linux-gnu-readelf -h -l -d build/dynamic-fixture/rootfs/usr/bin/dynprobe-pie
     aarch64-linux-gnu-readelf -h -l -d build/dynamic-fixture/rootfs/usr/bin/dynprobe-nopie
     ```
   - **Runtime behaviors exercised by `dynprobe-pie` (`ET_DYN`) and `dynprobe-nopie` (`ET_EXEC`):**
     - Startup `argc`, `argv`, `envp`, and `getauxval(AT_BASE / AT_ENTRY / AT_PHDR / AT_EXECFN / AT_SECURE)`.
     - Main-thread + `pthread_create` (`CLONE_SETTLS`) TLS isolation (`TPIDR_EL0`).
     - Linked `.so` call, `dlopen` / `dlsym` / `dlclose`, and `mprotect(..., PROT_READ | PROT_EXEC)` on newly mapped code.
     - File-backed `mmap`: `MAP_PRIVATE` isolation from file/process writes, `MAP_SHARED` cross-process visibility + `msync`, `MAP_FIXED_NOREPLACE` (`EEXIST`), `mmap` → `close(fd)` → `unlink` → inode-reuse retention on Ext4 and `MemFs`, `ENODEV` on `eventfd`/`epoll`/`FatFile`, `EACCES` on `O_WRONLY` fd and `O_RDONLY` + `MAP_SHARED | PROT_WRITE`, **`mmap` with `PROT_EXEC` on an `MS_NOEXEC` mount returning `EPERM`**, **`mprotect` adding `PROT_EXEC` on an `MS_NOEXEC`-backed mapping returning `EACCES`**, `EOVERFLOW` offset check, partial-page EOF tail zeroing, and `SIGBUS` handler firing on whole-page access past EOF.
     - Negative `execve` probes compared directly against the pinned Linux v7.3.7 oracle (`[planned] just smoke-linux-dynamic`): missing interpreter (`ENOENT`), **non-executable (`0644`) Ext4 interpreter (`EACCES`)**, `MS_NOEXEC` interpreter (`EACCES`), malformed/nested interpreter (`ELIBBAD`), and bad main ELF (`ENOEXEC`). Strict D4 malformed-ELF and interpreter limits scoped in §3.1 and §3.2 (single `PT_INTERP`, trailing-only NUL with no embedded NUL, `ET_DYN`-only interpreters with no nested `PT_INTERP`, `MAX_LOAD_SEGMENTS = 16`, `MAX_LOAD_BYTES = 128 MiB`) are **expected oracle deviations**: verified directly by host/guest assertions for those D4 rejections rather than requiring identical errnos with Linux v7.3.7 where Linux is more permissive.
3. **`[planned]` Pinned Linux v7.3.7 oracle probe suite (`[planned] just smoke-linux-dynamic` / host helper):**
   - Run the edge-case `execve` and `mmap` error probes (unmappable object types, directory `execve`, malformed `PT_INTERP`, overlapping/nested interpreter, `MS_NOEXEC` `mmap` `EPERM` vs. `mprotect` `EACCES`) against `linux/` in QEMU first to lock exact Linux errnos for standard compatibility cases, while recording the §3.1 / §3.2 strict D4 bounds as expected oracle deviations.
4. **`[planned]` `just smoke-rust-mmap` (`#47` gate):**
   - Verifies regular-file `mmap` edge cases and re-enables `hgit status`, `hgit commit`, and `hgit restore` on the Rust kernel (`smoke-rust-ssh` / `smoke-rust-sd`).
5. **`[planned]` `just smoke-rust-dynamic` and `just smoke-linux-dynamic` (`#95` gate):**
   - Runs the exact same dynamic AArch64 musl compatibility fixture bytes (`dynprobe-pie`, `dynprobe-nopie`, `/lib/ld-musl-aarch64.so.1`, `.so` plugins, and `mmap`/`SIGBUS` suite) on both `HATOS_KERNEL=linux` (v7.3.7) and `HATOS_KERNEL=rust`. Reports normalized structured results and asserts matching exit codes, errnos, permissions, and relative address relationships (e.g., `AT_BASE != 0`, `AT_ENTRY` inside main image, distinct per-thread TLS addresses, non-overlapping segment ranges) rather than comparing raw load addresses or entire stdout byte-for-byte where ASLR, `AT_RANDOM`, or kernel-chosen mapping addresses vary. Confirms existing static smokes (`just smoke-rust-kernel`, `just smoke-rust-ext4-ro`) continue to pass.

---

## 8. Cross-References

- Design spec: [Desktop compatibility, SD-card root, and on-device Rust development](../specs/2026-12-04-desktop-and-devtools-design.md) (step 1d)
- Docs: [Kernel and image build](../../kernel-build.md) · [Documentation home](../../README.md) · [Project README](../../../README.md)
- Issues: [#72 (D4 plan)](https://github.com/kerryhatcher/hatos/issues/72) · [#47 (file-backed mmap / hgit)](https://github.com/kerryhatcher/hatos/issues/47) · [#50 (VM lock ordering / metadata)](https://github.com/kerryhatcher/hatos/issues/50) · [#95 (dynamic AArch64 musl)](https://github.com/kerryhatcher/hatos/issues/95) · [#84 (set-ID exec & DAC)](https://github.com/kerryhatcher/hatos/issues/84) · [#88 (POSIX shm / msync)](https://github.com/kerryhatcher/hatos/issues/88) · [#96 (stock glibc)](https://github.com/kerryhatcher/hatos/issues/96)
