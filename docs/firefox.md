# Firefox on HATOS

Documentation home: [docs/README.md](README.md). Feature specification:
[specs/001-firefox-on-hatos](../specs/001-firefox-on-hatos/plan.md).

Nothing here describes a working install yet. Firefox does not start on HATOS. This page
records what is built and tested, with the commands that produced each result.

## Status

**Not implemented as a user feature.** Increment 1 (run and install) is in progress.
Increment 2 (build Firefox on HATOS) follows it.

Done so far (Phases 1 and 2 of [tasks.md](../specs/001-firefox-on-hatos/tasks.md)):

- The payload recipe: [config/firefox/](../config/firefox/README.md), with a pinned
  package lock, and `just build-firefox-package`, which builds the payload tree and prints its
  size and entry count.
- The gap-list converter `scripts/firefox_gaps.py` and its Rust counterpart for the same line
  format, `crates/hatos-gap-line`, with a fuzz target.
- The kernel diagnostic option `hatos.syscall-log=1` (contract K8, T011), with the UEFI fixture
  and smoke `just smoke-x86-rust-syscall-log` (T012). See
  [refused-request log](kernel-build.md#refused-request-log-contract-k8) for its limits.

Not done: the bring-up run and gap list (`just firefox-gaps`, T015), the signed Hat Rack package
and catalog (T059), the
launcher (T057), and every smoke test. The `just` recipes `smoke-x86-firefox`,
`smoke-x86-firefox-crash`, `smoke-x86-firefox-lifecycle` and `firefox-gaps` are still stubs
that fail with "not implemented".

## Build the payload

```sh
just build-firefox-package
```

Requires `podman`. The recipe builds [config/firefox/Containerfile](../config/firefox/Containerfile),
which fetches each archive named in [packages.lock](../config/firefox/packages.lock) from its
Alpine repository URL, checks its SHA-256, and copies the files it lists. The tree is written to
`build/firefox/payload/`. The last lines of the output give the size and entry count.

The first build downloads every archive in the lock. Later builds reuse podman's cached
layer while `packages.lock` and the scripts are unchanged. If `/tmp` is small, point buildah
at a larger directory:

```sh
TMPDIR="$HOME/.cache/hatos-buildah" just build-firefox-package
```

In this checkout `/tmp` is a 16 GB tmpfs. It was full when the first build tried to write its
layer, so the figures below were built with `TMPDIR` on `/home`.

### Measured figures

Measured 2026-12-15, Alpine 3.25.0 base image, `firefox-esr` 153.8.0-r0 with 123 packages:

| Measure | Value | Hat Rack v1 limit |
|---|---|---|
| Entries (files and directories) | 1,739 (1,513 files, 226 directories) | 4,096 |
| File bytes | 561,848,751 (535.8 MiB) | none stated |
| Uncompressed ustar archive | 563,128,320 bytes (537.0 MiB) | 256 MiB |
| Gzip of that archive | 213,121,172 bytes (203.2 MiB) | 64 MiB |

The 123 packages include the base packages an empty root pulls in (`musl`, `busybox`,
`ssl_client`). The payload has no symbolic links. Hat Rack v1 rejects them, so each link is a
copy, which adds 115,972,953 bytes.

The package is **over the v1 byte limits**. Increment 1 therefore needs the limits raised
(T055), or a smaller set. The full figures, the link closure (88 files, 211 MB decoded) and the
runtime-only files are in [research R14](../specs/001-firefox-on-hatos/research.md).

### Known packaging limits

- Six paths contain `+`: `lib/libstdc++.so.6` (two files) and the glycin loaders under `2+/`.
  Hat Rack v1 accepts only letters, digits, dots, underscores and hyphens. The format must
  allow `+`, or the upstream names must change.
- Symbolic links are copied as files, so some libraries appear twice in the package.

## Gap list

`scripts/firefox_gaps.py` turns the serial log of a run into a gap-list JSON file. The
run itself is T015. The log format is in
[contracts/commands.md](../specs/001-firefox-on-hatos/contracts/commands.md#gap-list-log-line):

```sh
python3 scripts/firefox_gaps.py --run <run> --kernel rust --log serial.log \
    --output build/firefox/gaps/<run>.json
```

A malformed gap line makes the converter fail, names the line, and writes no file. Each entry
starts with `"disposition": null`; a person sets it to `implement`, `tolerated` or `limitation`.

## Install

*Planned, not yet available.* Firefox will be installed from a terminal with Hat Rack,
from a signed, offline catalog. It will not be part of the base image, so it does not
change the base system. A launcher entry will appear in the COSMIC desktop after install.

## Update

*Planned, not yet available.* Firefox ESR from Alpine Linux 3.25 will be updated by a
manual procedure within 14 days of an Alpine security update. The procedure will live in
`config/firefox/UPDATING.md`. Updates will keep the previous package so that a rollback
is possible. The lock pins each archive by URL and SHA-256, so the build fails if Alpine
replaces a pinned archive; an update then means regenerating the lock.

## Limits

*To be completed.* Each limit will be listed here with its tracking issue, and
`README.md` will be kept in step. Known so far:

- No content sandbox. This is a maintainer decision recorded in the feature plan.
- Software rendering only.
- Firefox follows Alpine 3.25's ESR build, which can lag upstream ESR.
- The package exceeds the Hat Rack v1 byte limits and uses `+` in paths (see
  [Known packaging limits](#known-packaging-limits)).

## What was tested and where

*Not yet run on HATOS.* Results are recorded here with the command that produced each one.
Hardware results (the mini PC) and QEMU regression results are reported separately.

| Check | Command | Result (2026-12-15) |
|---|---|---|
| Gap-list grammar and converter, 21 cases including the shared fixture | `python3 -m unittest tests/test_firefox_gaps.py` | Pass |
| Lock generator helpers, 19 cases | `python3 -m unittest tests/test_firefox_lock.py` | Pass |
| All Python tests, including the two above | `just check-python` | 165 tests pass |
| Gap-line crate, 8 unit tests including the shared fixture | `cargo nextest run -p hatos-gap-line --locked` | Pass |
| Gap-line crate lints and docs | `cargo clippy -p hatos-gap-line --all-targets --locked -- -D warnings`; `RUSTDOCFLAGS="-D warnings" cargo doc -p hatos-gap-line --no-deps --locked` | Pass |
| Fuzz target for the gap line | `cargo +nightly fuzz run --fuzz-dir fuzz firefox_gap_line -- -max_total_time=30` | 1,094,867 runs in 31 s, no crash |
| Payload build and measurement | `just build-firefox-package` | Built; figures above |
| Bring-up gap list, QEMU smokes, mini PC | not yet | Not run |
