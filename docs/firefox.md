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
- A **THROWAWAY** COSMIC image with the payload staged, never shipped: `just build-firefox-throwaway`
  (T015). Its probe service runs `firefox-esr --headless` for 60 seconds.
- `just firefox-gaps` boots that image on the Rust kernel with `hatos.syscall-log=1` and writes
  the gap list. The measured result is in [Measured gap list](#measured-gap-list-t015-rust-kernel).
- `just firefox-relocate-linux` runs the payload from a store layout on the Linux fallback
  kernel (T016). It is a stand-in for a Rack store, because Rack refuses the payload. The
  results are in [Relocation](#relocation-on-the-linux-fallback-kernel-t016).

Not done: the signed Hat Rack package and catalog (T059), the launcher (T057), and every smoke
test. T015 and T016 are not checked off in [tasks.md](../specs/001-firefox-on-hatos/tasks.md):
the Linux fallback kernel has no gap log, so it cannot produce gap lines, and Rack refuses the
payload. The `just` recipes `smoke-x86-firefox`, `smoke-x86-firefox-crash` and
`smoke-x86-firefox-lifecycle` are still stubs that fail with "not implemented".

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

### Measured gap list (T015, Rust kernel)

Run `firefox-esr-153.8.0-r0-rust-headless-1dcee797c265-20261215T232720Z`, image
`build/x86-cosmic/boot-firefox-throwaway.efi` (sha256 `5d180a49…`). Its outputs are
`build/firefox/gaps/<run>.partial.json`, `<run>.summary.json` and `<run>.serial.log`.

1. The image booted, and the probe service started `firefox-esr --headless`.
2. Firefox loaded its libraries and printed `*** You are running in headless mode.`
3. Firefox (pid 12) took a write page fault at address 0. The kernel halted, and the runner
   stopped at that line (`probe_outcome: kernel-fault`). See K9.

The gap list has 173 entries. For `firefox-esr` alone there are 128. That is the per-process
limit, so the list is a **lower bound**:

| Kind | Name | Result | Tracked |
|---|---|---|---|
| syscall | `readahead` (187) | `ENOSYS` | [#457](https://github.com/OpenHATOS/hatos/issues/457), K10 |
| syscall | `membarrier` (324) | `ENOSYS` | [#458](https://github.com/OpenHATOS/hatos/issues/458), K10 |
| option | `prctl` option 22, `PR_SET_SECCOMP` | `ENOSYS` (K7 says `EINVAL`) | #326, K11 |
| path | `/proc/self/stat`, `/proc/self/task/17/stat` | `ENOENT` (K6 says they exist) | #101, K12 |
| path | `/proc/self/ns/user` | `ENOENT` (as K6 states) | none needed |
| path | 121 library search misses across 41 names | `ENOENT` (loader search order, not gaps) | none |
| path | `/etc/ld-musl-x86_64.path` | `ENOENT` (optional musl file) | none |
| fault | write to address 0, `pc=0x40175a36da` | halts the system | #139, #445, K9 |

The other processes in the same run were refused other requests (the COSMIC probe, init, dbus,
seatd and the greeter). Their entries are in the JSON and are not triaged here.

**Limits of this measurement**

- The kernel keeps at most 128 distinct keys per process and drops more without a count (K8).
  Firefox reached the cap. The kernel printed `syscall unimplemented=0000000000000019` (`mremap`),
  but the gap list has no entry for it. That is the dropped case, and other drops may be missing
  too.
- Count lines are written when a process exits. Firefox never exited, so none exist.
- The gap line does not record call arguments, so the `membarrier` command and whether Firefox
  made K7's `PR_SET_SECCOMP` call are not known.
- The Linux fallback kernel has no gap log. Its control is the relocation below.
- Earlier attempts are kept under `build/firefox/gaps/`, not used. `attempt-1-busybox-timeout`
  used busybox `timeout`, which needs `vfork`, so Firefox never started. `attempt-2-timeout-old-runner`
  used a runner that did not write the gap list at a kernel fault. `attempt-3-no-boot` did not
  boot: firmware found no bootable device. The same image booted on the next run; the cause is
  not known.

## Relocation on the Linux fallback kernel (T016)

`just firefox-relocate-linux` (`scripts/firefox_relocate_linux.py`) lays the payload out as a
store, writes it into a test-only 1 GiB copy of the data volume with `debugfs`, boots the Linux
fallback guest with `scripts/hatos-x86-linux.py`, and runs the variants. It records the result in
`build/firefox/relocate/<run>.json`. It is **not** a Rack package: `rack-pack.py` refuses the
payload (`libexec/glycin-loaders/2+`), so the store is a stand-in.

The measured run is `firefox-esr-153.8.0-r0-linux-relocated-20261215T233242Z`:

- The shipped launcher `bin/firefox-esr` is a `#!/bin/sh` script. It fails with `Exec format
  error`, because the Linux guest has no `/bin/sh`.
- `firefox-esr` and `glxtest` both request `/lib/ld-musl-x86_64.so.1`, which the guest does not
  have. Direct exec returns status 127. The `glxtest` spawn fails with `ENOENT`.
- With the loader in `lib/`, Firefox prints `Couldn't load XPCOM.`: it finds `libxul.so` through
  `/proc/self/exe`, which under a loader is the loader itself. With a copy of the loader beside
  `libxul.so`, `firefox-esr --version` prints `Mozilla Firefox 153.8.0esr` and exits 0.
- In headless runs, `FONTCONFIG_FILE=<store>/etc/fonts/fonts.conf` is **needed**: without it
  fontconfig reports `Cannot load default config file`. `XDG_DATA_DIRS` and
  `GSETTINGS_SCHEMA_DIR` were set but not tested separately.
- The guest's shell gave an empty pid for the background job, so the 60-second stop did nothing,
  and the headless runs ended at guest poweroff. That is a limit of the harness.

The full list of requirements is in [research R14](../specs/001-firefox-on-hatos/research.md).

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
- The measured gap list is a lower bound (128 keys per process; see
  [Measured gap list](#measured-gap-list-t015-rust-kernel)).
- The relocated store needs two layout changes: a loader beside `libxul.so`, and
  `/lib/ld-musl-x86_64.so.1` (see [Relocation](#relocation-on-the-linux-fallback-kernel-t016)).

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
| Overlay planner for the throwaway image, 15 cases | `python3 -m unittest tests/test_firefox_stage.py` | Pass |
| Gap runner: probe status, fault lines, waiting, outputs, refused arguments, 22 cases | `python3 -m unittest tests/test_firefox_gaps_run.py` | Pass |
| Relocation: store layout, `debugfs` script, variants, size parser, 20 cases | `python3 -m unittest tests/test_firefox_relocate.py` | Pass |
| Throwaway image | `just build-firefox-throwaway` | Built; contains `hatos.syscall-log=1` and the probe |
| Gap list on the Rust kernel | `just firefox-gaps` (run used `--timeout 900`) | Ran; the probe reached its headless banner, then a kernel fault; list above |
| Relocation on the Linux fallback kernel | `just firefox-relocate-linux` | Ran; headless start with `FONTCONFIG_FILE` and the loader beside `libxul.so` |
| Rack packaging of the payload | `rack-pack.py` (run by the relocation) | Refused: `libexec/glycin-loaders/2+` |
| Bring-up QEMU smokes, mini PC | not yet | Not run |
