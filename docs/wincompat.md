# Windows Compatibility Layer (Userspace PE / Win32)

HATOS includes a userspace Windows compatibility layer for running x86-64 PE32+ console and service binaries without adding Windows-specific code to the kernel.

## Architectural Decisions

1. **Builtin DLLs: Native Rust Thunk Tables with Synthetic In-Memory PE Headers** (settles [#128](https://github.com/kerryhatcher/hatos/issues/128) / [#157](https://github.com/kerryhatcher/hatos/issues/157))
   - Builtin DLLs (`ntdll.dll`, `kernel32.dll`, `kernelbase.dll`, `advapi32.dll`, `ws2_32.dll`, `ucrtbase.dll`, `msvcrt.dll`, plus `api-ms-win-*` API-set redirections) are implemented as native Rust `extern "win64"` functions in `crates/hatos-win32`.
   - `hatos_pe::build_stub_pe` generates minimal read-only PE32+ headers and export directories in memory so `GetModuleHandleA`/`W`, `GetProcAddress`, and `PEB.Ldr` see standard PE modules.
   - Guest-supplied PE DLLs are loaded from disk with full base relocation, cross-DLL import resolution, `.pdata` registration, TLS callbacks, and `DllMain` (`DLL_PROCESS_ATTACH` / `DLL_PROCESS_DETACH`).
2. **CRT Strategy: Pure-Rust Native CRT Shim** (from [#125](https://github.com/kerryhatcher/hatos/issues/125))
   - Static-CRT binaries (e.g. `no_std` or statically linked CRT tools) require no external CRT DLLs.
   - Dynamic-CRT binaries (`msvcrt.dll`, `ucrtbase.dll`, `api-ms-win-crt-*`) use a pure-Rust CRT shim layered over `hatos-win32` heap, console, and process primitives, avoiding mingw or LGPL Wine DLL build dependencies.

## Crates & Tooling

- [`crates/hatos-pe`](../crates/hatos-pe/Cargo.toml) (`#![forbid(unsafe_code)]`): Hardened PE32+ parser and validator rejecting `W+X` sections, out-of-bounds headers/relocations/imports, and PE32 (`0x10B`) images; decodes `.reloc`, imports (name + ordinal), exports (including forwarders), delay-load imports, TLS directory, and `.pdata`/`UNWIND_INFO` + `__C_specific_handler` scope tables.
- [`crates/hatos-winsrv`](../crates/hatos-winsrv/Cargo.toml) (`#![forbid(unsafe_code)]`): Win32 server daemon (`hatos-winsrv`) providing handle/object management (`Event`, `Mutex`, `Semaphore`, `RegKey`), `Condvar`-based synchronization (`WaitForSingleObject` / `WaitForMultipleObjects`), and a hierarchical Windows Registry (`HKLM`, `HKCU`, `HKCR`, `HKU`) over framed `AF_UNIX` IPC or in-process mode.
- [`crates/hatos-win32`](../crates/hatos-win32/Cargo.toml): Host-first x86-64 runtime and `hatos-win` CLI runner implementing `Platform` (`LinuxPlatform` + `MockPlatform`), `ProcessEnvBlock` (`TEB` with `GS` via `arch_prctl(ARCH_SET_GS)`, `PEB`, `PEB.Ldr`, `RTL_USER_PROCESS_PARAMETERS`, x87 `0x027F` / MXCSR `0x1F80`), multi-module PE loader, async-signal-safe SEH dispatcher (`SIGSEGV`/`SIGFPE`/`SIGILL`/`SIGBUS` on `sigaltstack`, `.pdata` + `UNWIND_INFO` virtual unwinding, `__C_specific_handler`, `RtlUnwindEx`, `RaiseException`), and Win32/NT/CRT API thunks.
- [`tools/wincompat-oracle/oracle.py`](../tools/wincompat-oracle/oracle.py) & [`build_fixtures.py`](../tools/wincompat-oracle/build_fixtures.py): Bubblewrap (`--ro-bind`) differential-testing oracle against Wine with SHA-256 provenance manifests.

## Commands

```sh
just check-wincompat              # Clippy, nextest, and oracle unit tests
cargo build --target x86_64-unknown-linux-musl -p hatos-win32 --bin hatos-win

# Build PE64 test corpus and run Wine differential oracle
python3 tools/wincompat-oracle/build_fixtures.py
python3 tools/wincompat-oracle/oracle.py record \
  --cases build/wincompat-oracle/cases.json \
  --corpus build/wincompat-oracle/corpus \
  --out build/wincompat-oracle/out --clean
python3 tools/wincompat-oracle/oracle.py compare \
  --cases build/wincompat-oracle/cases.json \
  --corpus build/wincompat-oracle/corpus \
  --baseline build/wincompat-oracle/out -- target/debug/hatos-win
```

The ARM64 Linux fallback image excludes the host-only `hatos-win32` runtime.
Its native Win64 entry points require an x86-64 build.

## Tested Capabilities & Limits

- **Tested (host x86-64 Linux, glibc & static `x86_64-unknown-linux-musl`):**
  - PE64 mapping (preferred base + `--relocate` ASLR), `TEB`/`PEB`/`PEB.Ldr`, x87 `0x027F` FP control word, heap, TLS slots, file I/O, `hatos-winsrv` `Event`/`Registry` over both in-process and Unix socket (`--server`), cross-DLL imports with `DllMain` lifecycle (`base_dll.dll` -> `top_dll.dll` -> `dll_host.exe`), and clang `-fms-extensions` SEH (`__try/__except`, `__finally`, `SIGSEGV`, `SIGFPE` divide-by-zero, `RaiseException`), matching Wine 11.22 (`4/4 SAME`).
- **Material limitations:**
  - **Phase 3 (GUI/GDI):** `user32`/`gdi32` and `hatos-compositor` integration ([#134](https://github.com/kerryhatcher/hatos/issues/134), [#158](https://github.com/kerryhatcher/hatos/issues/158)) are not implemented yet.
  - **Phase 4 (HATOS Rust kernel):** Running `hatos-win` on the HATOS Rust kernel awaits the generic Linux ABI fixes in [#139](https://github.com/kerryhatcher/hatos/issues/139)–[#147](https://github.com/kerryhatcher/hatos/issues/147).
  - **Phase 5 (ARM64 / x86 translation):** `hatos-pe` parses ARM64 PE headers/relocations, but execution is x86-64 Linux only ([#136](https://github.com/kerryhatcher/hatos/issues/136)).
  - **C++ exceptions & Win32 long tail:** `__CxxFrameHandler3` C++ `throw`/`catch` and larger third-party corpus binaries (e.g. `sqlite3.exe`) are not yet tested/covered.
