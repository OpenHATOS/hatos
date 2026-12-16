---
number: 8
title: Interpreter lookup beside the program for relocated packages
status: proposed
date: 2026-12-16
---

# Interpreter lookup beside the program for relocated packages

## Context and Problem Statement

The Firefox Hat Rack package ([ADR 0004](0004-firefox-as-a-hat-rack-package-outside-the-atomic-base.md))
carries Alpine's `firefox-esr` binary unmodified (FR-025, checksum-verified). That binary's ELF
`PT_INTERP` is `/lib/ld-musl-x86_64.so.1`. The HATOS guest has no such file, and the base image must
not gain one (FR-024a). So the launcher runs Firefox through the package's own copy of the loader,
`firefox-esr/ld-musl-x86_64.so.1`, with the binary as the loader's argument. Inside that process
`/proc/self/exe` is the loader, not the binary. Firefox starts its content processes by executing
`/proc/self/exe` with `-contentproc`, so each child runs the loader with the wrong argument and fails
(`ld-musl-x86_64.so.1: cannot load -contentproc`). Measured on 2026-12-16 after the ICU fix (#487):
Firefox stays alive, but no content process starts and no page is requested (issue #491).

How should the kernel find the interpreter of a binary whose `PT_INTERP` names a file that the guest
does not have, so that the binary can run directly and `/proc/self/exe` names the binary?

## Decision Drivers

* The Firefox binary stays unmodified, so `PT_INTERP` cannot be rewritten (FR-025).
* The base image does not gain a loader or any other Firefox file (FR-024, FR-024a).
* An absolute interpreter path that exists must keep its meaning, so base programs do not change.
* The search must not reach writable system directories, and it must be bounded in depth and in the
  kinds of files it accepts.
* The loader must have the same trust as the package that provides the binary. A loader found by the
  search must not gain privileges that the program would not have.
* The change must be small and must be testable on the host and in the QEMU fixture (K24).

## Considered Options

* A kernel `PT_INTERP` fallback that looks for the interpreter's basename beside the program, then in
  the program's sibling `lib` directory (chosen).
* Put `/lib/ld-musl-x86_64.so.1` in the base image.
* Keep the launcher running the loader, and make the kernel report the program as `/proc/self/exe`.
* Rewrite the binary's `PT_INTERP` in the package.
* Mount or bind a private `/lib` for Firefox.

## Decision Outcome

Chosen option: "a kernel `PT_INTERP` fallback that looks beside the program", because it is the only
option that keeps the binary unmodified, keeps the base image unchanged, and makes `/proc/self/exe`
the real binary for every process it starts.

The rule, implemented in `kernel-core` (`interp_search`) and used by the x86-64 ELF loader:

1. The absolute interpreter path from `PT_INTERP` is tried first. If it exists, it is used, as before.
   The fallback is used only when that lookup fails with `ENOENT`.
2. If the program's resolved path is absolute, the fallback tries `<program dir>/<basename>`, then
   `<program dir>/../lib/<basename>`. `<basename>` is the last component of `PT_INTERP`. The second
   candidate is skipped when the program directory is a top-level directory (its parent is `/`), so
   the rule never names `/lib` or any other top-level system library directory.
3. Bounds. At most two candidates are tried, and the search goes up at most one directory. A `.` or
   `..` basename, or a path that is not absolute, gives no fallback. A candidate path of 4095 bytes or
   more is skipped. A candidate's final component is looked up without following a symbolic link,
   and the candidate must be a regular file with an execute bit (as for the absolute path). Only
   intermediate directories are resolved as ordinary paths, and the program's directory is already
   resolved (`/proc/self/exe` names the resolved path).
4. Trust. The loader's trust is computed as for any interpreter (`executable()` sets `trusted` only for
   a root-owned file on the boot volume that is not writable by group or others). A loader found beside a
   program on another volume is untrusted, so it cannot grant the set-group identity that a
   set-group program would otherwise get. The search adds no privilege. It finds a file in the same
   place that the program's own package uses.
5. The search reads only the program's own directory and its sibling `lib`. It never looks in `/lib`
   or a `lib` directory above a top-level program. A program under a base `bin` directory (for example
   `/usr/bin/x`) does get `/usr/lib` as its sibling. That directory is on the immutable base, and the
   same check applies to it. This is the one place the search reads a base directory, and it is
   accepted, because a base program with a missing interpreter used to fail and now finds a base file
   of the same name only.

**Security note.** A program's interpreter is code that runs with the program's rights. The fallback
therefore runs code that is found beside the program. That is the same trust as the program: whoever
can write the program's directory can already replace the program. The fallback is defensive, because
it lets an immutable package run without a base file. It does not widen who can run what. The
set-group rule above is the only place where a trust difference could matter, and it is enforced by
the existing code.

**Linux compatibility.** Stock Linux does not do this: on Linux a missing interpreter is `ENOENT`. This
is a deliberate, bounded difference. The contract K24 in `specs/001-firefox-on-hatos/contracts/kernel-abi.md`
records it. Programs with an existing interpreter, and programs whose interpreter is missing everywhere,
behave as on Linux. Only a program whose interpreter is missing at the absolute path, and present beside
it, starts differently. Linux wins where they differ, so this difference needs the maintainer's review
(see the Status of this ADR).

**Launcher.** The launcher (`config/firefox/launcher.rs`) executes `firefox-esr/firefox-esr` directly.
It sets `LD_LIBRARY_PATH` to the payload's `firefox-esr` and `lib` directories, which the loader reads in
place of its `--library-path` option. The rest of the environment is unchanged.

### Consequences

* Good, because `/proc/self/exe` is the Firefox binary, so content processes start through the same
  path as the parent.
* Good, because the base image, its loader and the Firefox binary are unchanged (FR-024, FR-024a,
  FR-025).
* Good, because the fallback is a fixed, small search of two candidates, with no new kind of file in
  the Hat Rack format.
* Neutral, because the set-group rule means a loader found beside a program never grants a set-group
  identity.
* Bad, because the kernel differs from Linux for programs whose interpreter is missing at the
  absolute path. Any program that relies on `ENOENT` there now runs when a loader sits beside it.
* Bad, because the libraries are still found by the loader's own search, so `LD_LIBRARY_PATH` must be
  set for every start. The launcher sets it.

### Confirmation

* `cargo test --manifest-path kernel/Cargo.toml --target x86_64-unknown-linux-gnu -p kernel-core --locked interp_search`
  (part of `just check-kernel`) covers the candidate order, the absolute path
  first, the top-level rule, the bounds (relative paths, `.` and `..` basenames, long paths), and the
  depth limit.
* `just smoke-x86-rust-uefi` with the K24 fixture (`tests/x86-k24-interp-fallback.rs`,
  `HATOS_X86_SMOKE_CONTRACT=k24`) checks in QEMU: beside the program, beside through the sibling `lib`,
  the absolute path wins when it exists, `ENOENT` when the loader is missing everywhere, a symbolic link
  beside the program is not followed, and a loader two directories up is not found. In each run
  `/proc/self/exe` must be the program.
* `just smoke-x86-firefox` (T061) is the guest confirmation for the package. Its result is recorded
  in `docs/firefox.md`.

## Pros and Cons of the Options

### A kernel `PT_INTERP` fallback beside the program (chosen)

* Good, because the binary is unmodified, the base is unchanged, and `/proc/self/exe` is correct.
* Good, because the rule is small and bounded, and it is testable without Firefox.
* Bad, because it is a deliberate difference from Linux for one case.

### Put `/lib/ld-musl-x86_64.so.1` in the base image

* Good, because Firefox would run unchanged, with no kernel change.
* Bad, because it couples every browser update to a base release, and it adds a file to every base
  image (FR-024, FR-024a). It also puts a third-party C library in the base.

### Keep the launcher running the loader, and report the program as `/proc/self/exe`

* Good, because no interpreter change is needed.
* Bad, because it makes `/proc/self/exe` a lie for every process, which Linux programs rely on, and it
  is harder to check than the path rule.

### Rewrite the binary's `PT_INTERP`

* Good, because the kernel stays as it is.
* Bad, because it modifies the Alpine binary, which breaks the checksum (FR-025).

### Mount or bind a private `/lib` for Firefox

* Good, because it gives the program the path it asks for.
* Bad, because it needs mount namespaces, which HATOS does not have for an optional application, and
  it is a larger trust change than this one.

## More Information

* Issue [#491](https://github.com/OpenHATOS/hatos/issues/491) (this decision); issue
  [#487](https://github.com/OpenHATOS/hatos/issues/487) (the ICU fix that exposed it).
* Firefox layout and measurements: [docs/firefox.md](../firefox.md), section "Guest smoke (T061)".
* Package and contract: [ADR 0004](0004-firefox-as-a-hat-rack-package-outside-the-atomic-base.md),
  `specs/001-firefox-on-hatos/contracts/kernel-abi.md` (K24).
* Implementation: `kernel/crates/kernel-core/src/interp_search.rs`,
  `kernel/crates/hatos-kernel/src/x86_64/user.rs` (`load_interpreter`), and
  `kernel/crates/hatos-kernel/src/x86_64/fs.rs` (`executable_at`).
* The status of this ADR is "proposed" until the maintainer reviews the Linux difference above.
