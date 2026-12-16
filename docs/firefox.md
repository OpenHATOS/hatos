# Firefox on HATOS

Documentation home: [docs/README.md](README.md). Feature specification:
[specs/001-firefox-on-hatos](../specs/001-firefox-on-hatos/plan.md).

Nothing here describes a working install yet. Firefox does not start on HATOS. This page
records what is built and tested, with the commands that produced each result.

## Status

**Not implemented as a user feature.** Increment 1 (run and install) is in progress.
Increment 2 (build Firefox on HATOS) follows it.

Done so far (Phases 1, 2 and most of Phase 4 of [tasks.md](../specs/001-firefox-on-hatos/tasks.md)):

- The payload recipe: [config/firefox/](../config/firefox/README.md), with a pinned
  package lock. `just build-firefox-package` builds the payload, checks it, and writes a signed
  Hat Rack package and an offline catalog under `build/firefox/` (see
  [Build the package](#build-the-package)).
- The Hat Rack changes that the package needs (T044, T055, T056): raised limits, `+` in paths,
  and third-party packages with origin and licence fields. See
  [docs/hat-rack-format.md](hat-rack-format.md) and
  [ADR 0004](adr/0004-firefox-as-a-hat-rack-package-outside-the-atomic-base.md).
- The static launcher `bin/firefox` (T057, [config/firefox/launcher.rs](../config/firefox/launcher.rs)),
  the HATOS defaults (T058, [config/firefox/hatos-prefs.js](../config/firefox/hatos-prefs.js)),
  and the check that the Firefox binary matches the pinned Alpine archive (T060).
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

Not done: any run of the package on a guest or on the mini PC. The launcher has never started
Firefox, and the install has been checked only in an Alpine container (see
[What was tested](#what-was-tested-and-where)). The `just` recipes `smoke-x86-firefox`,
`smoke-x86-firefox-crash` and `smoke-x86-firefox-lifecycle` are still stubs that fail with
"not implemented" (T061 to T063). T015 and T016 are not checked off in
[tasks.md](../specs/001-firefox-on-hatos/tasks.md): the Linux fallback kernel has no gap log, so
it cannot produce gap lines, and Rack refused the payload when T016 ran.

## Build the package

```sh
just build-firefox-package
```

Requires `podman`, `jq`, `wget`, `openssl`, `rustc` and `cargo` with the
`x86_64-unknown-linux-musl` target, and `git`. The steps are in
[scripts/build-firefox-package.sh](../scripts/build-firefox-package.sh):

1. The recipe builds [config/firefox/Containerfile](../config/firefox/Containerfile),
   which fetches each archive named in [packages.lock](../config/firefox/packages.lock) from its
   Alpine repository URL, checks its SHA-256, and copies the files it lists. The tree is written
   to `build/firefox/payload/`.
2. It adds the musl loader beside `libxul.so`, the defaults file
   (`browser/defaults/preferences/hatos.js`) and the licence records
   (`share/licenses/packages.spdx`).
3. **The payload gate** (`scripts/firefox_payload_check.py`) refuses the build when a binary
   needs a library the payload does not contain, or when a locked package has no licence record
   in [config/licenses/firefox-packages.spdx](../config/licenses/firefox-packages.spdx). It
   writes the list of files the launcher needs at run time.
4. It fetches the pinned `firefox-esr` archive (cached in `build/firefox/apk/`), checks its
   SHA-256 against the lock, and requires the payload's `firefox-esr` binary to be the one inside
   it (T060).
5. It runs the launcher's unit tests, then builds the static launcher for musl and installs it as
   `bin/firefox` (T057).
6. It writes the Hat Rack package with `rack-pack.py`, from
   [config/firefox/manifest.json.in](../config/firefox/manifest.json.in).
7. It signs the offline catalog with `rack-catalog.py`. If no key is given, it creates a
   **development key** under `build/firefox/keys/`. That key is not a release key.
8. It imports the catalog, installs the package and verifies it, in the Alpine image pinned in
   the Containerfile, with the musl `rack` binary. The host is not used for this step: it has
   its own `/usr/bin/firefox`, which Hat Rack refuses to shadow.

The outputs are:

- `build/firefox/payload/`, the payload tree.
- `build/firefox/package/firefox-153.8.0-r0.tar.gz`, the Hat Rack package.
- `build/firefox/catalog/hatos-firefox.tar` and `trust.json`, the signed offline catalog and the
  public key that verifies it.
- `build/firefox/release.json`, the digests: the package, the catalog, the pinned archive, the
  binary, and the public key.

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

| Measure | Value | Limit before T055 | Limit now |
|---|---|---|---|
| Entries (files and directories) | 1,739 (1,513 files, 226 directories) | 4,096 | 8,192 tar entries |
| File bytes | 561,848,751 (535.8 MiB) | none stated | none stated |
| Uncompressed ustar archive | 563,128,320 bytes (537.0 MiB) | 256 MiB | 768 MiB |
| Gzip of that archive | 213,121,172 bytes (203.2 MiB) | 64 MiB | 256 MiB |

The figures above are for the payload alone. The package that the build writes is
**219,105,315 bytes** (209.0 MiB) with the launcher, the defaults, the licence records, the
loader copy and the run-time file list (1,519 Hat Rack entries including the manifest).
The catalog is 219,115,520 bytes. The new limits leave 22 % headroom in gzip bytes for the
package, and 43 % in decoded bytes for the payload.

The 123 packages include the base packages an empty root pulls in (`musl`, `busybox`,
`ssl_client`). The payload has no symbolic links. Hat Rack v1 rejects them, so each link is a
copy, which adds 115,972,953 bytes.

The package was over the v1 byte limits, so T055 raised them (see
[docs/hat-rack-format.md](hat-rack-format.md#v1-format-limits)). The full figures, the link
closure (88 files, 211 MB decoded) and the runtime-only files are in
[research R14](../specs/001-firefox-on-hatos/research.md).

### Packaging decisions

- Six paths contain `+`: `lib/libstdc++.so.6` (two files) and the glycin loaders under `2+/`.
  Hat Rack now accepts `+` in path components (T055). The upstream names are kept.
- Symbolic links are copied as files, so some libraries appear twice in the package. Hat Rack
  keeps refusing links, which is the decision recorded in
  [ADR 0004](adr/0004-firefox-as-a-hat-rack-package-outside-the-atomic-base.md). The copies add
  about 116 MB of decoded bytes, and the raised limits absorb them.
- Licence records: `config/licenses/firefox-packages.spdx` has one line per locked package,
  with its SPDX expression from the lock. **It is not the licence texts.** The texts are
  shipped in the package only after T097.
- `bin/firefox-esr` is Alpine's `/bin/sh` wrapper, which runs `/usr/lib/firefox-esr/firefox-esr`.
  The package keeps it because the lock lists it, but nothing runs it, and the path does not exist
  in the package. The launcher `bin/firefox` is the entry point.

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

The gap list for Firefox is measured by `just firefox-gaps`, which boots the throwaway image
(`build/x86-cosmic/boot-firefox-throwaway.efi`) and runs `firefox-esr --headless` for 60 seconds.
Outputs are `build/firefox/gaps/<run>.json`, `<run>.summary.json` and `<run>.serial.log`.
The full analysis, with the before and after runs, is in
[research.md R14](../specs/001-firefox-on-hatos/research.md#r14-firefox-is-installed-outside-the-atomic-base-image-as-a-hat-rack-package-adr),
under "Re-measurement".

**Current result (run `firefox-esr-153.8.0-r0-rust-headless-k21-after-20261216T085637Z`, after K21 to K23;
the before run is `...k20-after-20261216T080306Z`, see [research.md R14](../specs/001-firefox-on-hatos/research.md#re-measurement-after-k21-to-k23-469-470)).**
The probe ends normally after 60 seconds (status 143 is its own SIGTERM). Firefox prints
`*** You are running in headless mode.`, uses its profile directory and loads `about:blank`.
This run does not show a window or a page load. No process fails: there are no `HATOS failure`
records. Before K20, a child `firefox-esr` aborted in `MOZ_CRASH(failed to fork)`, because its `fork`
was refused by the process-slot limit: unreaped exited children counted against it (K20). The
`rt_sigsuspend` loop (K18), the `pwritev2` loop (K19) and the fork refusal (K20) are gone.

| Kind | Name | Result | Status |
|---|---|---|---|
| crash | child `fork` refused: `MOZ_CRASH(failed to fork)` at `libxul+0x45dbc29`, SIGSEGV at address 0 | `EAGAIN` from `57:process-slots` | fixed (K20, #481): unreaped exits no longer take live process slots |
| syscall | `pwritev2` (328) | was `ENOSYS`, 5,301 times | implemented (K19) |
| option | `arch_prctl(ARCH_SET_GS)`, `158:0:4097` | was `EINVAL` | implemented (K15) |
| syscall | `readahead` (187), `membarrier` (324) | was `ENOSYS` | implemented (K10, #457, #458) |
| option | `setsockopt(SO_PASSCRED)` on AF_UNIX, `54:1:16` | was `ENOTSOCK`, aborting the crash reporter | implemented (K13) |
| option | `prctl` option 22, `PR_SET_SECCOMP` | was `ENOSYS` | `EINVAL` (K11, K7) |
| path | `/proc/self/stat` | was `ENOENT` | resolved (K12) |
| syscall | `umask` (95), `getrusage` (98), `getpriority` and `setpriority` (140, 141), `clock_getres` (229), `fchown` (93) | `ENOSYS`, 597, 66, 381, 209 and 61 times before | implemented (K21, K23) |
| syscall | `waitid` (247), `epoll_pwait` (281) | `ENOSYS`, 299 and 230 times before | implemented (K22) |
| syscall | `link` (86), `symlink` (88), `gettimeofday` (96), syscall 252 | `ENOSYS`, 6, 2, 1 and 1 times after K21 to K23 | open (K17, outside K21 to K23) |
| syscall | 7, 24, 60, 99, 202, 228 | `ENOSYS` in earlier runs (K17) | not in the K21 run; 202, 24, 60 and 228 were in the K20 run. Not claimed as fixed (R14) |
| option | `prctl` option 15 (`PR_SET_NAME`) and `PR_SET_VMA` | `ENOSYS`, 4,605 and 194 times | implemented (K21) |
| option | `prctl` `PR_SET_PTRACER` (`1499557217`) | `ENOSYS`, 1 time after K21 to K23 | open (K17) |
| path | `/proc/self/cgroup`, `/proc/sys/crypto/fips_enabled`, `/dev/random`, `/dev/urandom` | `ENOENT` | implemented (K23): empty cgroup file, `0` for FIPS, character devices 1:8 and 1:9 on devtmpfs |
| path | `/proc/<pid>/statm`, `smaps`, `maps`, `oom_score_adj`, `stat` for another pid; `/sys/devices` paths | `ENOENT` | kept as `ENOENT`: procfs serves the calling process only, and there is no sysfs device tree (K16 limits) |
| path | library search misses under `/lib`, `/usr/local/lib` and `/usr/lib/firefox-esr` | `ENOENT` | loader search order, not gaps |

Before and after, for `firefox-esr` keys: the first run had 128 keys (the cap, which hid the
rest); the uncapped run had 243 keys; the run at `b77c933` (K10 to K15) had 1025 keys and timed out;
the run at `b30713e` (K18) had 1021 keys, and the run after K19 had 1023. The limits of the measurement
are in research R14. After K21 to K23 (run `...k21-after-20261216T085637Z`), `firefox-esr` has 1020 keys (907 with pids
normalised, the same as before) and 576 processes (480 before), with no failure or `MOZ_CRASH` lines.
The `option` refusals fell from 4,800 to 1, and the `syscall` refusals from 1,893 to 10. The table
above shows what remains. Before and after numbers and the limits are in research R14.

The after-K20 run had 1022 `firefox-esr` keys and 480 `firefox-esr` processes
(pids up to 2999), against 92 processes before the fix, when the run stopped at the refused fork.
The fork, clone and execve refusals are now logged (`kind=process`, K8), so the process limits are
measured. The descriptor limit (`EMFILE` from `open`) is not logged, so this run cannot show whether
Firefox needs it (T053).

The first run (`firefox-esr-153.8.0-r0-rust-headless-1dcee797c265-20261215T232720Z`) stopped at
a write to address 0 (K9, before K1 and K2 were implemented). It is kept in the history of this
page and in K9.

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

*Not yet run on a guest.* Firefox is installed from a terminal with Hat Rack, from the signed,
offline catalog that the build writes. It is not part of the base image, so it does not change
the base system. The CLI name is `firefox`, and the launcher entry appears in COSMIC after install
(FR-009, T093). The steps, in a guest, are:

```sh
rack --trust <trust.json> import hatos-firefox.tar
rack install firefox
rack launch firefox
```

The guest's trust file path and the COSMIC desktop entry are checked by the guest smoke test
(T061), not here.

A release key is needed before a catalog is published. The build uses a development key unless
`HATOS_FIREFOX_SIGNING_KEY` names another one (T108).

The launcher `bin/firefox` finds the payload from its own path. It checks the files in
`share/hatos/required-files.txt`, and if one is missing it prints the missing names and says to
reinstall. The profile is kept. Then it sets the environment and runs the payload's loader on
Firefox (see [config/firefox/launcher.rs](../config/firefox/launcher.rs)).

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
- Software rendering only. The defaults turn off the GPU buffer path and hardware video decoding
  (see [config/firefox/hatos-prefs.js](../config/firefox/hatos-prefs.js)).
- Firefox follows Alpine 3.25's ESR build, which can lag upstream ESR.
- The measured gap list is not proven complete. The kernel keeps up to 1024 keys per process
  and does not count drops (K8; see [Measured gap list](#measured-gap-list-t015-rust-kernel)).
- Firefox starts its GPU probe (`glxtest`) with an interpreter at `/lib/ld-musl-x86_64.so.1`,
  which the guest does not have. The probe's spawn fails with `ENOENT` (research R14, item 3).
  The launcher cannot change that path. The probe is not expected to affect software rendering,
  but this is not yet confirmed on a guest. Whether the base should provide that loader is open
  (research R14, unknowns table).
- The licence records name each package's SPDX expression. They do not yet ship the licence
  texts (T097).
- The package is built with a development signing key by default. A release catalog needs a
  release key (T108).
- The launcher has not started Firefox on a guest. The unit tests cover its paths, its messages
  and its environment, not a running browser (T061 and T065).

## What was tested and where

*Not yet run on HATOS.* Results are recorded here with the command that produced each one.
Hardware results (the mini PC) and QEMU regression results are reported separately.

| Check | Command | Result (2026-12-15) |
|---|---|---|
| Gap-list grammar and converter, 21 cases including the shared fixture | `python3 -m unittest tests/test_firefox_gaps.py` | Pass |
| Lock generator helpers, 19 cases | `python3 -m unittest tests/test_firefox_lock.py` | Pass |
| All Python tests, including the two above | `just check-python` | 238 tests pass (2026-12-15, after the T044 to T060 changes) |
| Gap-line crate, 8 unit tests including the shared fixture | `cargo nextest run -p hatos-gap-line --locked` | Pass |
| Gap-line crate lints and docs | `cargo clippy -p hatos-gap-line --all-targets --locked -- -D warnings`; `RUSTDOCFLAGS="-D warnings" cargo doc -p hatos-gap-line --no-deps --locked` | Pass |
| Fuzz target for the gap line | `cargo +nightly fuzz run --fuzz-dir fuzz firefox_gap_line -- -max_total_time=30` | 1,094,867 runs in 31 s, no crash |
| Payload build and measurement | `just build-firefox-package` | Built; figures above |
| Hat Rack limits, `+` in paths, third-party origin and licence fields | `cargo nextest run -p hatos-rack`, 18 tests | Pass |
| Hat Rack publishers: limits, entry count, origin and licence rules | `python3 -m unittest tests/test_rack_pack.py` (15 tests) | Pass |
| Payload gate: fixture ELF closure, licence records, required list, build gate | `python3 -m unittest tests.test_firefox_package` (7 tests) | Pass |
| Launcher: root, missing files, environment, arguments, messages | `rustc --edition 2024 --test config/firefox/launcher.rs` (9 tests), run by the build | Pass |
| Launcher lints | `clippy-driver --edition 2024 -D warnings -W clippy::pedantic --test config/firefox/launcher.rs` | Pass |
| Firefox binary matches the pinned archive | the build, step 4 | Pass: `binary_sha256` in `release.json` |
| Package imports, installs and verifies in the pinned Alpine container | the build, step 8 | Pass |
| Preference names exist in the shipped `libxul.so` | `grep -c -F` on each name (R7 list) | Pass: all five found |
| Overlay planner for the throwaway image, 15 cases | `python3 -m unittest tests/test_firefox_stage.py` | Pass |
| Gap runner: probe status, fault lines, waiting, outputs, refused arguments, 22 cases | `python3 -m unittest tests/test_firefox_gaps_run.py` | Pass |
| Relocation: store layout, `debugfs` script, variants, size parser, 20 cases | `python3 -m unittest tests/test_firefox_relocate.py` | Pass |
| Throwaway image | `just build-firefox-throwaway` | Built; contains `hatos.syscall-log=1` and the probe |
| Gap list on the Rust kernel | `just firefox-gaps` (run used `--timeout 900`) | Ran; the probe reached its headless banner, then a kernel fault; list above |
| Relocation on the Linux fallback kernel | `just firefox-relocate-linux` | Ran; headless start with `FONTCONFIG_FILE` and the loader beside `libxul.so` |
| Rack packaging of the payload | `rack-pack.py` (run by the relocation) | Refused: `libexec/glycin-loaders/2+` |
| Bring-up QEMU smokes, mini PC | not yet | Not run |
