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

- The guest smoke harness (T061): `just smoke-x86-firefox`, and the smoke image that it boots,
  `just build-firefox-smoke-image`. In the COSMIC VM on the Rust kernel, rack imports, installs and
  verifies the package on the data volume, and the launcher starts Firefox. The smoke passes (2026-12-18, run `vm-4010164`). Its SIGSEGV at address 0 ([#487](https://github.com/OpenHATOS/hatos/issues/487)) is fixed:
  the launcher sets `ICU_DATA`, and Firefox stays alive for 60 seconds. Its content processes now
  start ([#491](https://github.com/OpenHATOS/hatos/issues/491)): the kernel finds the package's
  loader beside the binary (ADR 0008, contract K24), and the launcher runs the binary directly. The IPC
  channels work (K25). On the rebased tree the harness passes its 60 s checks (two runs, `…044439Z` and
  `…045146Z`): Firefox loads the test page and its script. `just smoke-x86-firefox` stopped at
  the package build, because five pinned Alpine archives were no longer served
  ([#513](https://github.com/OpenHATOS/hatos/issues/513)). The lock was regenerated on 2026-12-18, and the
  package builds again; the smoke has not been re-run on that package. On the K25 tree the page was requested too late
  in the 60 s window, because Firefox's start-up requests queue on the cache path
  ([#512](https://github.com/OpenHATOS/hatos/issues/512)). See [Guest smoke (T061)](#guest-smoke-t061).

Latest run (2026-12-19, after the multi-sector VirtIO block change for [#512](https://github.com/OpenHATOS/hatos/issues/512) and a 120 s alive window): `just smoke-x86-firefox` **passes in full**: base has no Firefox file, import, rack install and verify, start, alive 120 s, page request 1, script request 1, probe end status 0, no kernel exception. With the 60 s window the script request arrived at +54 to +66 s, so the default alive window is now 120 s. See [Install and verify I/O](#install-and-verify-io-572).

Done (2026-12-18): `just smoke-x86-firefox` passes in full on the re-pinned package (base has no Firefox file, rack install and verify, start, alive 60 s, page and script each requested, probe status 0, no kernel exception). Not done: a run on the COSMIC session (not headless) and on the mini PC. The `just` recipes
`smoke-x86-firefox-crash` and `smoke-x86-firefox-tabs` run other scenarios of the same harness
(T062 and T063; not re-run here). The recipe
`smoke-x86-firefox-lifecycle` (T091, T095) passes in QEMU (2026-12-19, 22 of 22 checks): see
[Lifecycle smoke (T091, T095)](#lifecycle-smoke-t091-t095). Nothing has run on the mini PC (T065). T015 and
T016 are not checked off in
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
2. It adds the musl loader beside `firefox-esr/firefox-esr` (the kernel uses that copy as the binary's
   interpreter when `/lib/ld-musl-x86_64.so.1` is missing, ADR 0008 and K24), beside `libxul.so`, the defaults file
   (`browser/defaults/preferences/hatos.js`), the licence records
   (`share/licenses/packages.spdx`), and one licence file per locked package in
   `share/licenses/firefox-packages/` (T097, from `config/licenses/firefox/`).
3. **The payload gate** (`scripts/firefox_payload_check.py`) refuses the build when a binary
   needs a library the payload does not contain, when a locked package has no licence record
   in [config/licenses/firefox-packages.spdx](../config/licenses/firefox-packages.spdx), or when
   a locked package has no licence file in the payload. It writes the list of files the launcher
   needs at run time.
4. It fetches the pinned `firefox-esr` archive (cached in `build/firefox/apk/`), checks its
   SHA-256 against the lock, and requires the payload's `firefox-esr` binary to be the one inside
   it (T060).
5. It runs the launcher's unit tests, then builds the static launcher for musl and installs it as
   `bin/firefox` (T057).
6. It writes the Hat Rack package with `rack-pack.py`, from
   [config/firefox/manifest.json.in](../config/firefox/manifest.json.in).
7. It signs the offline catalog with `rack-catalog.py`: with a YubiKey PIV slot when
   `HATOS_FIREFOX_PIV_SLOT` is set (see [Release signing](#release-signing)), otherwise with an
   Ed25519 key. If no key is given, it creates a **development key** under
   `build/firefox/keys/`. That key is not a release key.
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

Measured 2026-12-18, after the #513 re-pin (busybox, busybox-binsh and ssl_client at 1.38.0-r13;
libtasn1 and sqlite-libs at r1), Alpine 3.25.0 base image, `firefox-esr` 153.8.0-r0 with 127 packages.
The 2026-12-15 figures, before the re-pin, were 1,739 entries and 213,121,172 bytes gzipped. The
change is the five files the build now writes (the loader copy, the launcher, the defaults, the
licence record and the run-time list: 1,172,825 bytes). The 123 locked packages total the same size.

| Measure | Value | Limit before T055 | Limit now |
|---|---|---|---|
| Entries (files and directories) | 1,746 (1,518 files, 228 directories) | 4,096 | 8,192 tar entries |
| File bytes | 563,021,576 (536.9 MiB) | none stated | none stated |
| Uncompressed ustar archive | 564,305,920 bytes (538.2 MiB) | 256 MiB | 768 MiB |
| Gzip of that archive | 214,764,929 bytes (204.8 MiB) | 64 MiB | 256 MiB |

The figures above are for the payload alone, measured with the packer's settings (USTAR, gzip
level 6, mtime 0). The package that the build writes is **219,105,434 bytes** (209.0 MiB) with the
launcher, the defaults, the licence records, the loader copy and the run-time file list (1,519 Hat
Rack entries including the manifest). The catalog is 219,115,520 bytes. Against the new limits,
the package uses 209.0 of its 256 MiB gzip limit (18 % headroom), and the payload's decoded archive
uses 538.2 of 768 MiB (30 % headroom).

The 123 packages include the base packages an empty root pulls in (`musl`, `busybox`,
`ssl_client`). The payload has no symbolic links. Hat Rack v1 rejects them, so each link is a
copy, which adds 115,972,953 bytes.

The package was over the v1 byte limits, so T055 raised them (see
[docs/hat-rack-format.md](hat-rack-format.md#v1-format-limits)). The full figures, the link
closure (88 files, 211 MB decoded) and the runtime-only files are in
[research R14](../specs/001-firefox-on-hatos/research.md).

### Packaging decisions

- Reproducible bytes (FR-024c, T090, T094). Paths are sorted, every ustar entry has mtime, uid, gid
  and names set to zero, and gzip runs with mtime zero and no file name. The catalog is signed with
  Ed25519, which is deterministic, so two builds with the same key give the same catalog. A PIV slot
  signs with ECDSA, which may give different signature bytes on each run, so two slot-signed builds
  give the same package and may give a different `catalog.sig` and catalog. The package bytes stay the
  same. A build that creates a new development key gives a different catalog, because `trust.json`
  carries the key.
  `tests/test_firefox_package.py` runs two clean builds with one key and compares them. It found one
  real fault: the verification step built its volume path from the working directory, so an absolute
  `HATOS_FIREFOX_BUILD_DIR` failed. That is fixed.
- **What changes the package and catalog digests** ([#584](https://github.com/OpenHATOS/hatos/issues/584)).
  Two clean builds on the **same commit** with the same toolchain produce byte-identical package
  (`.tar.gz`) bytes (verified by `PackageDeterminismTests` on 2026-12-23): file mtimes, directory
  creation order, build directory path, wall-clock time, signing key, and `HATOS_FIREFOX_EXPIRES` do
  not affect the package digest. The **package digest changes** when any packed input changes:
  1. **Git `HEAD` (`source_revision`)**: `scripts/build-firefox-package.sh` writes `git rev-parse HEAD`
     into `manifest.json` as `source_revision`. Building on a different commit changes `manifest.json`
     and therefore changes the `.tar.gz` digest (often shifting the compressed size by a few bytes even
     when zero payload files changed — that accounts for the 2026-12-18 `e50326…` / 219,476,385-byte
     and 2026-12-19 `e7b9bef…` / 219,476,388-byte builds across `3baa15e..8a993fa`).
  2. **Locked Alpine archives and base image**: re-pinning `config/firefox/packages.lock` (including
     an updated `firefox-esr` archive or `origin.built` date) or changing the base image in
     `config/firefox/Containerfile`.
  3. **HATOS payload files, manifest template, or launcher toolchain**: edits to
     `config/firefox/launcher.rs` (or a different host `rustc` version compiling static `bin/firefox`),
     `config/firefox/hatos-prefs.js`, `config/firefox/hatos-firefox.desktop`,
     `config/firefox/hatos-fonts.conf`, `config/firefox/manifest.json.in`,
     `config/licenses/firefox-packages.spdx`, `config/licenses/firefox/*.txt`, or the required-file
     list written by `scripts/firefox_payload_check.py`.
  4. **Packer settings**: `scripts/rack-pack.py` compression level, USTAR layout, or host Python `zlib`.
  The **catalog (`.tar`) digest** additionally changes when the signing key or algorithm changes (a new
  development key, or non-deterministic ECDSA PIV signatures), or when `HATOS_FIREFOX_EXPIRES` or the
  catalog revision changes.
- Six paths contain `+`: `lib/libstdc++.so.6` (two files) and the glycin loaders under `2+/`.
  Hat Rack now accepts `+` in path components (T055). The upstream names are kept.
- Symbolic links are copied as files, so some libraries appear twice in the package. Hat Rack
  keeps refusing links, which is the decision recorded in
  [ADR 0004](adr/0004-firefox-as-a-hat-rack-package-outside-the-atomic-base.md). The copies add
  about 116 MB of decoded bytes, and the raised limits absorb them.
- Licence records: `config/licenses/firefox-packages.spdx` has one line per locked package,
  with its SPDX expression from the lock. Each package also has a licence file in
  `config/licenses/firefox/` (T097), written by `just firefox-licences`, and the build copies it to
  `share/licenses/firefox-packages/`. The file holds the standard SPDX text of each licence. **It is
  not the upstream copyright notice**: the Alpine APKs carry none (see
  [licence-texts](#licence-texts), issue [#535](https://github.com/OpenHATOS/hatos/issues/535)).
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
Outputs are `build/firefox/gaps/<run>.json`, `<run>.summary.json` and `<run>.serial.log`. Once the
probe prints its end marker, the runner ignores an incomplete final serial line with no trailing
newline (reporting it in stdout and `truncated_last_line`) so a line cut off when QEMU stops does
not discard the gap list; `fault_lines` records both unresolved kernel exceptions and
`HATOS failure:` `signal=` process crashes ([#483](https://github.com/OpenHATOS/hatos/issues/483)).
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
| syscall | `link` (86), `symlink` (88), `gettimeofday` (96), syscall 252 | `ENOSYS`, 6, 2, 1 and 1 times after K21 to K23 | implemented (K28): `link` and `symlink` were already routed and are checked by K28; `gettimeofday` and `ioprio_get` (252) are new in K28. Not re-measured in Firefox |
| syscall | `setitimer` (38), `getitimer` (36) | `ENOSYS`: a busybox `wget -T 10` timeout never fired; not measured in Firefox | implemented (K29) for `ITIMER_REAL`, with `alarm` (37). `ITIMER_VIRTUAL` and `ITIMER_PROF` are `EINVAL` and logged as `36:0:<which>` and `38:0:<which>` |
| syscall | 7, 24, 60, 99, 202, 228 | `ENOSYS` in earlier runs (K17) | not in the K21 run; 202, 24, 60 and 228 were in the K20 run. Not claimed as fixed (R14) |
| option | `prctl` option 15 (`PR_SET_NAME`) and `PR_SET_VMA` | `ENOSYS`, 4,605 and 194 times | implemented (K21) |
| option | `prctl` `PR_SET_PTRACER` (`1499557217`) | `ENOSYS`, 1 time after K21 to K23 | implemented (K28): the pid rule, with no ptrace. Not re-measured in Firefox |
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

A later run, `firefox-esr-153.8.0-r0-linux-relocated-20261216T100728Z`, used the current payload.
Its headless variants ran 60 seconds, were stopped with `SIGTERM` and exited `status=0`. They
reached the GPU helper step and did not crash. Its environment is the three settings above, with no
`ICU_DATA`. So the Linux fallback does not abort on the missing ICU data file, which is why the
HATOS abort is not explained by the file alone (see [Guest smoke (T061)](#guest-smoke-t061)). On
HATOS the same `SIGTERM` gives `status=143`, so Firefox's shutdown handler is not running there. That
is not investigated.

The full list of requirements is in [research R14](../specs/001-firefox-on-hatos/research.md).

## Guest smoke (T061)

```sh
just smoke-x86-firefox
```

The recipe builds the package and the smoke image, then runs
[scripts/smoke-x86-firefox.py](../scripts/smoke-x86-firefox.py) in QEMU on the Rust kernel with KVM and
OVMF. One run takes about 6 minutes. It does the following:

1. Reads the names in the base archive that the smoke image embeds, and checks that no Firefox file
   is there (FR-028). The archive is found by its cpio entries; the smoke image has 2,206 entries and
   no Firefox file. The harness's own two files are excluded by name. The guest checks the base again.
2. Builds a data volume (`hatos-image build-volume --installed-volume data`) and writes the signed
   catalog `hatos-firefox.tar`, `trust.json`, the page URL and the alive time to it.
3. Serves a test page on the host's loopback interface, on port 8080. The page loads one script, so a successful
   load makes two requests, `/` and `/app.js`. The guest reaches the host at `10.0.2.2:8080` through QEMU's
   user network (T082, the third session below). The harness runs in a new user and network namespace
   (`unshare -rn`) with only loopback, so the outside is not reachable from QEMU.
4. The guest probe (`config/firefox/smoke/hatos-firefox-smoke.sh`, unit `firefox-smoke.service`, staged
   only into the smoke image) imports the catalog, installs Firefox with `rack`, verifies it, and runs
   `rack run firefox --headless` against the page. The store is `/var/lib/hatos/rack`, which is
   `/data/var` on the data volume (see [config/fstab](../config/fstab)).
5. Passes only if every check in the summary passes. It writes `build/firefox/smoke/<run>/serial.log`,
   `server.log` (one line per request) and `summary.json`. A failing run keeps its data volume under
   `build/firefox/smoke/vm-<pid>/`.

`python3 scripts/smoke-x86-firefox.py --url about:blank` is a diagnostic run. It loads another URL, so
the request checks fail by design. It shows whether a fault depends on the page load.

Results, 2026-12-16 (the image with the kernel's refused-request log, `hatos.syscall-log=1`, from the
third run on):

| Check | Page `…091553Z` | Page, gap log `…093219Z` | Diagnostic `about:blank` `…092403Z` |
|---|---|---|---|
| Base image has no Firefox file (host) | pass | pass | pass |
| Base has no Firefox file (guest, FR-028) | pass | pass | pass |
| `rack import` of the signed catalog | pass | pass | pass |
| `rack install firefox`, `rack verify firefox` | pass | pass | pass |
| Firefox starts from `rack run` | pass (pid 69) | pass (pid 69) | pass (pid 69) |
| Firefox alive after 60 s | fail: dead, `status=139` | fail: dead, `status=139` | fail: dead, `status=139` |
| Page requests / script requests | 0 / 0 | 0 / 0 | 0 / 0 |
| Probe end status | 1 | 1 | 1 |
| No kernel exception line | pass | pass | pass |

What the logs show, in order:

- Firefox prints `*** You are running in headless mode.` and creates its profile under
  `/data/firefox-smoke-profile`. At the fault, `.startup-incomplete` is still there.
- A crash-reporter child starts. `prctl(PR_SET_PTRACER)` and `symlink` return `ENOSYS`, the open K17
  gaps in [#470](https://github.com/OpenHATOS/hatos/issues/470).
- The GPU helper `glxtest` cannot load `libXrandr.so.2`, and its `XRR*` and `gdk` symbols do not
  resolve. The libraries are in the package but outside its loader search. See
  [#488](https://github.com/OpenHATOS/hatos/issues/488).
- The main process takes `SIGSEGV` at address 0 (the failure record's PC is `0x1001719e1c7`). The module
  base is `0x10012f00000`, so the PC is libxul VA `0x429e1c7`. The earlier figure `0x429d1c7` is one page
  off: it falls inside an instruction. The fault map region starts at base + `0x263f000`, the first page
  of libxul's read-execute segment. The instruction at `0x429e1c7` stores `0x7a` (122) to address 0.
  That is how `MOZ_CRASH` ends, so this is a deliberate abort. The function at VA `0x429e2a0` is
  SpiderMonkey's start-up. It returns the message of the step that failed, and its caller passes that
  message to `MOZ_CRASH`. The message itself is not printed (the crash reporter is disabled), so which
  step failed is not captured directly.
- The last two refused lookups before the fault are `/usr/share/icu/78.3/icudt78l/cnvalias.icu` and
  `/usr/share/icu/78.3/icudt78l.dat` (serial lines 1900 and 1901; the failure record is line 1902). The
  package ships the ICU data file at `share/icu/78.3/icudt78l.dat`, but ICU looks in its compiled-in
  directory, and the launcher did not set `ICU_DATA`. The throwaway probe lays the payload out under `/usr`,
  so its `icudt78l.dat` lookup succeeds (the probe's gap log has no refusal for that file). The fault also
  happens with `about:blank`, so it does not depend on the page load or the network.
- The fix (this change): the launcher sets `ICU_DATA=<payload>/share/icu/78.3`, and the payload gate
  requires `share/icu/78.3/icudt78l.dat`. See [#487](https://github.com/OpenHATOS/hatos/issues/487).
  It is distinct from the child-thread fault in [#482](https://github.com/OpenHATOS/hatos/issues/482).
- The store is on the data volume: after the diagnostic run, the volume holds `/var/lib/hatos/rack`
  with `catalogs`, `archives`, `objects`, `generations` and `active.json`.

### After the `ICU_DATA` fix (2026-12-16)

Two fixed-build runs with the launcher's `ICU_DATA` set reached the 60-second check:
`firefox-esr-153.8.0-r0-cosmic-smoke-20261216T095749Z` (`build/firefox/smoke/vm-2718635/`) and
`…102757Z` (`vm-3002848/`). A third run, `…101551Z` (`vm-2914737/`), timed out in `rack install`
while the host load average was about 30 (another project's QEMU and builds were running). It never
reached the Firefox start, so it says nothing about Firefox. Only the launcher changed from the
runs above; the package was rebuilt from the same payload lock.

| Check | Runs `…095749Z` and `…102757Z` |
|---|---|
| Base image and base guest (FR-028), `rack import`, `rack install`, `rack verify` | pass |
| Firefox starts from `rack run` | pass (pid 69) |
| Firefox alive after 60 s | pass. No `SIGSEGV` and no kernel exception line |
| Probe end status | pass (`status=0`) |
| Page requests / script requests | **fail: 0 / 0** |
| Overall | **fail** (T061 stays open) |

What still blocks the page load:

- Resolved by [#491](https://github.com/OpenHATOS/hatos/issues/491) (see the next section): the
  content processes started through `/proc/self/exe`, which was the musl loader. The kernel now finds
  the loader beside the binary, and the launcher runs the binary directly.
- The GPU helper still cannot load its libraries ([#488](https://github.com/OpenHATOS/hatos/issues/488)).
  The compositor also reports `RenderCompositorSWGL failed mapping default framebuffer` (a crash
  annotation at 33 s). Not investigated.

What is not established: why a missing ICU data file is fatal here. The Linux fallback relocation
runs (`…20261215T233242Z` and `…20261216T100728Z`) ran headless for 60 s without `ICU_DATA`, with the
same payload and without a crash. So the missing file alone does not abort Firefox on the Linux
fallback, and the HATOS-specific step that turns it into the abort has not been measured. The
`ICU_DATA` setting is still needed on its own: the package ships the file and must say where it is.

Not checked yet: a window in the COSMIC session (the smoke is headless and has no screendump),
Firefox running as the COSMIC user (uid 1001; the probe runs it as root), and the desktop launcher
entry.

### After the interpreter fallback and the direct launch (#491, 2026-12-16)

One run, `firefox-esr-153.8.0-r0-cosmic-smoke-20261216T105729Z` (serial and summary in
`build/firefox/smoke/firefox-esr-153.8.0-r0-cosmic-smoke-20261216T105729Z/`, data volume kept in
`build/firefox/smoke/vm-3198983/`). `just smoke-x86-firefox` rebuilt the package with the new launcher
and built the smoke image on the kernel that passes K24. The payload binary `firefox-esr` and its loader
are byte-identical to the previous package, and the launcher is the only change.

| Check | Result |
|---|---|
| Base image and base guest (FR-028), `rack import`, `rack install`, `rack verify` | pass |
| Firefox starts from `rack run` | pass (pid 69) |
| Firefox alive after 60 s | pass (was `status=139` before) |
| Probe end status, no kernel exception line | pass |
| Page requests / script requests | **fail: 0 / 0** (`server.log` is empty) |
| Overall | **fail** (T061 stays open) |

Measured against the runs above:

- Content processes: before, the loader printed `ld-musl-x86_64.so.1: cannot load -contentproc` (17 times
  in one run) and Firefox printed `Failed to launch tab subprocess` for each tab. Now neither appears. The serial log has 24 `firefox-esr` processes: the
  main process (pid 69) and 23 others, which are content and IPC children.
- No SIGSEGV, no `HATOS failure` record and no `MOZ_CRASH` line.
- The only `59:load` refusals (`execve` `ENOENT`) in the run are from `cosmic-greeter` and `dbus`, not from Firefox.

What still blocks the page load: the IPC channel fails, and no page is requested.

- Content processes exit with `Exiting due to channel error` (11 lines). The parent logs
  `pipe error: Not supported` (`ipc/chromium/src/chrome/common/ipc_channel_posix.cc:644`), and the parent and
  the children log `Unable to determine pipe buffer size: Protocol not available` (`…ipc_channel_posix.cc:123`).
  The GPU process then reports `VideoBridgeParent receives IPC close with reason=AbnormalShutdown` (10 lines).
- The failing call is not identified. The gap log records `ENOSYS` for syscalls and `ENOPROTOOPT` for
  options, but not the errno of an `fcntl` or a `sendmsg` that succeeds or fails with another errno. So
  the two `ipc_channel_posix.cc` messages cannot yet be tied to a kernel call. This is the next thing to
  measure, and it is not a hypothesis to act on yet.
- The `firefox-esr` processes also see these refusals, all `ENOSYS` unless stated: `link` (86),
  `symlink` (88), `fadvise64` (221), `utimes` (235), `futimesat` (261), `utimensat` (280) and `fallocate`
  (285), `setsockopt` level 6 option 4 (`ENOPROTOOPT`), and `prctl` `PR_SET_PTRACER` (`1499557217`).
- `glxtest` and the GPU helper's libraries ([#488](https://github.com/OpenHATOS/hatos/issues/488)) were not
  re-checked in this run.

What this run does not show: a page load, a window, a crash of the content process (none happened), or
which of the refusals above matters for the IPC channel.

### After the K25 socket fix (#492, 2026-12-16)

Runs in `build/firefox/smoke/`. Each is one `just smoke-x86-firefox`.

| Run | Kernel state | Result |
|---|---|---|
| `firefox-esr-153.8.0-r0-cosmic-smoke-20261216T111644Z` | before K25 | Socket buffer reads refused (`getsockopt(SO_SNDBUF)`, `ENOPROTOOPT`), and `sendmsg` refused descriptors of `SOCK_SEQPACKET` sockets. Page requests: 0. |
| `firefox-esr-153.8.0-r0-cosmic-smoke-20261216T112759Z` | K25 | Base image, base guest, import, install, firefox-start (pid 69), alive 60 s, and page request PASS. Script request FAIL (0). **Overall FAIL**, so T061 stays open. |
| `firefox-esr-153.8.0-r0-cosmic-smoke-20261216T113916Z` | K25 and the thread-aware gap-log check | Did not finish cleanly. The host load average was 15 to 24 (other projects' builds), and the probe hit its 600 s timeout. Alive FAIL (no ALIVE marker), page request 1, script request 0. |

Measured in the clean run (`...112759Z`):

- The IPC errors are gone: no `pipe error`, no `Unable to determine pipe buffer size`, and no refused
  `sendmsg` or `getsockopt`.
- Firefox reaches the test server. `server.log` has one request, `{"path": "/"}`.
- The test page loads one script, `/app.js`, and Firefox does not request it. The cause is not established.
  It is filed as [#493](https://github.com/OpenHATOS/hatos/issues/493). The page-load umbrella is #446.
- Four `Exiting due to channel error.` lines remain after the alive check. Their cause is not established.

The `recvmsg` lines that looked like refusals in the earlier runs were logger artifacts, and the K8 check now
compares thread ids. See contract K25 in `specs/001-firefox-on-hatos/contracts/kernel-abi.md`.

### Diagnosis of the missing script request (#493, 2026-12-16 to 2026-12-18)

Runs are in `build/firefox/smoke/`. This diagnosis used the four iterations allowed for #493. The
runs were made with the harness as it stands, plus a diagnostic probe (below) in the first four rows.

| Run | Probe and window | Result |
|---|---|---|
| `…112759Z` | K25 tree, default probe, 60 s | Page request 1, script request 0. Four `Exiting due to channel error.` lines after the probe's SIGTERM |
| `…120344Z` | Gecko log to the serial console, 60 s (diagnostic) | The log (1.5 MB) slowed start-up. Page request 0 |
| `…121242Z` | Gecko log to a file on the data volume, 60 s (diagnostic) | The probe's ALIVE line was malformed, so the alive check failed for that reason. The parent log shows the test page's HTTP channel created late in the window. Its cache callback arrived at the kill, so no connection to the test server was started. Page 0, script 0 |
| `…122025Z` | Gecko log to a file, `--alive 150` (diagnostic) | Timed out at 900 s while host load was 39 (other projects' builds). Not valid |
| `…043150Z` | Gecko log to a file, `--alive 150`, rebased tree (diagnostic) | Harness passes: alive 150 s, page 1, script 1. Server log `/`, `/app.js`, `/favicon.ico`. The probe's log dump failed (the guest has no `grep` or `sed` on its path), so the parent log was not captured |
| `…044439Z` | Default probe, 60 s, rebased tree | Harness passes every check. Page 1, script 1 |
| `…045146Z` | Default probe, 60 s, repeat | Harness passes every check. Page 1, script 1 |

What the runs show, in the order measured:

- The four `Exiting due to channel error.` lines (seven in `…043150Z`) come after the probe's SIGTERM, so
  they are shutdown artefacts. No content process dies during the page load. Hypothesis (a) is not
  supported.
- The script is requested once the page has been parsed. With 150 s (`…043150Z`) the server logs `/`,
  then `/app.js`. The script request is not blocked by IPC, memory, or a kernel refusal. Hypotheses (b)
  and (c) are not supported for the script.
- Before 60 s, Firefox's own start-up requests queue on the cache path. Each cache-backed channel waits in
  `nsHttpChannel::Connect` with `AwaitingCacheCallbacks forces async` and a 20 s wait timer. In `…121242Z`
  the test page is the sixth such channel, and its cache callback arrives at the kill. The cause of the
  slow cache callbacks is not measured. Gecko's log has no timestamps in this build, and `cache2` was
  enabled only in the runs that were not valid.
- The rebased tree differs from the failing K25 tree. The failing `…112759Z` logs `link` (86, `ENOSYS`) ten
  times and `symlink` (88, `ENOSYS`) twice from the content processes. The passing runs log neither.
  Hard links and symlinks were added in `2ba96a1` (the filesystem calls for the Rust tools), and they
  are in the rebased tree. This correlates with the change. The mechanism is not measured, and the host
  load differed (39 in `…122025Z`, 8 in `…044439Z`).
- Hypothesis (e), a commit limit or `mmap` failures, is not measured. The gap log (K8) records neither
  `mmap` refusals nor `connect` or `socket` errors, so the absence of a line is not evidence.

Status: T061 is done. `just smoke-x86-firefox` passes in full on the re-pinned package (2026-12-18; the re-pin fixed [#513](https://github.com/OpenHATOS/hatos/issues/513)). The start-up queue is
[#512](https://github.com/OpenHATOS/hatos/issues/512). #493 is commented on, not closed. No kernel change
was made by this work, so there is no K26.

To repeat the measurement: set `MOZ_LOG_FILE=/data/firefox-smoke-profile/moz-%PID.log` and
`MOZ_LOG='nsHttp:5,nsSocketTransport:4,ScriptLoader:5,DocLoader:4,nsDocShell:4,cache2:5'` in the probe's
environment. The parent log is `moz--main.<pid>.log.moz_log` on the data volume, which the harness keeps
only when the run fails (`debugfs -R "dump …" data.ext4`). Logging to the serial console changes the timing.
The instrumented probe is in the WIP commit `b396fad` (on `phase4-script`), not in the smoke. In the guest, `grep` and
`sed` were not on the probe's path (`/bin/grep` and `/bin/sed` do not exist), so that probe's in-guest dump
printed nothing. How the guest should run them is not yet checked.

### Start-up request queue (#512)

Status (2026-12-19): **not fixed**. The default `just smoke-x86-firefox` still fails its script check.
The change that is in place cuts the VirtIO round trips, and it is measured below.

Root cause of the slow path (measured): the VirtIO block driver moved one 512-byte sector per request,
and `read_bytes` and `write_bytes` issued one request per sector. The 4 KiB reads of the file cache and
the cache writes of start-up each cost eight synchronous round trips. Benchmark, 64 MiB of the catalog
read through the guest's ext4 path:

| Block size | Before (one sector per request) | After (runs of up to 64 KiB) |
|---|---|---|
| 4 KiB | 27 s (about 2.4 MB/s) | 2 s |
| 1 MiB | 12 s (about 5.3 MB/s) | 3 s |

The change (uncommitted in `q9`, branch `fix-512`): `kernel-core`'s `BlockDevice` has `read_sectors` and
`write_sectors`, with per-sector defaults. `read_bytes` and `write_bytes` batch whole, aligned sectors in
runs of up to `MAX_RUN_SECTORS` (128). The VirtIO driver takes a run in one request, with a 64 KiB DMA
buffer, and `disk::Device` dispatches to it. Other devices still move one sector at a time. Tests in
`kernel-core` count the device calls and compare the bytes with the per-sector path.

Page and script times, measured from the `firefox-start` marker, on the same installed store:

| Run | Tree and probe | Host load | Page | Script |
|---|---|---|---|---|
| `…022700Z` (earlier, #512 origin) | Before the change, Gecko log, alive 60 | not recorded | none within 60 s | none |
| `…031637Z` (earlier) | Before the change, Gecko log, alive 300 | not recorded | +170 s | +217 s (`app.js`) |
| `…044439Z`, `…045146Z` (earlier, see the table above) | Before the change, default probe, 60 s | 8 | passed | passed |
| `…042943Z` (clean profile, E) | After the change, alive 120 | 13 to 16 | +53 s | +61 s |
| `…043431Z` (F, disk cache off) | After the change, alive 120 | 13 to 16 | +52 s | +66 s |
| `…043918Z` (G, first-run and start-up prefs off) | After the change, alive 120 | 13 to 16 | +48 s | +54 s |
| `…050852Z` (acceptance, default probe, 60 s, fresh install) | After the change | 15 to 23 | +60 s | none (FAIL) |

The acceptance run passed import, install and verify, start, and the 60 s alive check. The page
request arrived just outside the window, and the script was never requested.

What the measurements rule out, and what they do not settle:

- Disk cache: with the cache off (F), the page and script times do not move, so the disk cache is not
  what holds the page back.
- First-run and start-up network prefs (G): no measurable effect.
- The Gecko log adds delay: the light-log run `…041712Z` (`nsHttp:5,DocLoader:4,nsDocShell:4`) put the page at +85 s, against +48 to +53 s without it.
- Remaining wait: after the change, the page arrives roughly 50 to 60 s after Firefox starts. The
  harness's own probe measured about 33 s from start to the first network connect in the light-log run, and
  the cache-wait timer (20 s) and the cache index update (about 50 s after start) follow. How much of
  this is CPU time under the host load, and how much is I/O, is not measured. The VM has 4 vCPUs on a
  16-core host that was at load 15 to 23 during the failed run.
- The earlier passing runs were at host load 8. The batching change has not been compared with the
  previous kernel at the current load. That control is the next measurement.

Probe bug fixed while measuring: the probe's `rm -rf` of the profile was a bare `rm`, which the guest
does not link, so the skip-install branch never cleared the profile. Runs A to D were on a warm profile
and are not used above.

Next steps, not done: (1) a control run of the pre-change kernel at the same load, to show whether batching
alone changes the outcome at load 15 to 23; (2) measure the page-in cost with fault-around or
readahead for file-backed pages (`x86_64/lazy.rs`, `file_frame` reads one page per fault), which is a
kernel contract change and needs an ADR if it is kept; (3) decide with the maintainer whether the 60 s window
should stay the acceptance bound on a loaded host.

## Install

*Run in the guest by the T061 smoke on 2026-12-16: import, install and verify pass, and the browser
then fails (see [Guest smoke (T061)](#guest-smoke-t061)).* Firefox is installed from a terminal with Hat Rack, from the signed,
offline catalog that the build writes. It is not part of the base image, so it does not change
the base system. The CLI name is `firefox`, and Hat Rack publishes its launcher entry for COSMIC
(FR-009, T093; see [Launcher entry](#launcher-entry)). The steps, in a guest, are:

```sh
rack --trust <trust.json> import hatos-firefox.tar
rack install firefox
rack launch firefox
```

The guest's trust file path is checked by the guest smoke test (T061). Whether COSMIC lists the
launcher entry is not yet checked (see [Limits](#limits)).

A release key is needed before a catalog is published. The build uses a development key unless
`HATOS_FIREFOX_PIV_SLOT` or `HATOS_FIREFOX_SIGNING_KEY` names another one (T108). The release key
is planned to be a YubiKey PIV slot; see [Release signing](#release-signing).

### First run on the mini PC, in the COSMIC session (T065, 2026-12-20)

Not complete: Firefox installs and starts on the mini PC, then aborts in GTK before it shows a
window. This is the first run against a real compositor; the QEMU smoke runs headless.

What worked, on the installed NVMe image with the raised process limits
([#597](https://github.com/OpenHATOS/hatos/issues/597)):

- The 219 MB catalog was copied with `busybox wget` from the LAN, because on that build the SSH
  server stalled a file piped over stdin after 128 KiB
  ([#602](https://github.com/OpenHATOS/hatos/issues/602), since fixed in the x86 kernel). SHA-256
  matched.
- `rack --trust /data/trust.json import`, `install firefox` and `verify firefox` all passed.
  Pass `--trust` to every call, including `install`. `rack run firefox --version` printed
  `Mozilla Firefox 153.8.0esr`.
- `cosmic-edit`, started the same way, connected to the session's Wayland socket.

What did not work:

1. **Store files were root-only.** `rack` wrote `active.json` and the generation records as 0600
   (temporary-file default), so the desktop user got `Permission denied` from `rack run`. Fixed in
   `crates/hatos-rack/src/store.rs` (0644, with a test). It reaches the device with the next image.
   For this run the modes were changed by hand with `chmod 644`.
2. **`rack run` needs real XDG directories.** SSH sets `HOME=/` and `XDG_*` under `/`, which is
   read-only, so `rack run` fails with `Read-only file system`. The COSMIC session sets them.
3. **Firefox's Wayland proxy exits at once** with `broken source socket` and
   `we don't have any display`, while another Wayland client works. `MOZ_DISABLE_WAYLAND_PROXY=1`
   gets past it. The cause is not found.
4. **GTK aborts.** gdk-pixbuf 2.44 loads images through `glycin`. `glycin` logs
   `Couldn't get Linux caps: Function not implemented (os error 38)` (`capget` is not implemented in
   the kernel), cannot spawn its loader, and GTK then asserts on `image-missing.png` and
   `window-minimize-symbolic.symbolic.png`. Firefox aborts.

Second run (2026-12-20, after a fourth reinstall with `capget` and the `rack` fix, no manual chmod):
`rack run` works for the desktop user, `capget` is no longer the failure, and Firefox still aborts
in GTK. glycin now runs its image loader through `bwrap --unshare-all`. Without `bwrap` on `PATH` it
fails with `Could not spawn`; with the package's `bin` on `PATH` it fails with `Loader process exited
early with status '1'`, because the kernel has no user namespaces. `GLYCIN_DISABLE_SANDBOX=1` (the
string is in libglycin) did not stop the `bwrap` call, and the cause is not found. Options, all open
and not chosen: build gdk-pixbuf without glycin in the package; find the working switch for the
sandbox; or add namespace support to the kernel (large). Running the image loader unsandboxed is
a security trade-off that needs the maintainer's decision. See [#600](https://github.com/OpenHATOS/hatos/issues/600).

Not verified: a page load over Ethernet, a forced browser failure, the power-cut check on the
profile (FR-026a), and anything on screen. The display was asleep and the injector could not wake
it, because the injector re-enumerates its USB device on each run and the running compositor does
not pick up the new node. T065 stays open.

### Release signing

The release catalog can be signed with a NIST P-256 key that is generated on a YubiKey PIV slot
and cannot be exported (issue #532, option A). Hat Rack verifies it with `p256_public_key` in
`trust.json`. Ed25519 stays supported as `ed25519_public_key`, and a trust file names exactly one.

- **Slot.** Use 9c (digital signature). The key must be ECCP256. The message is hashed with SHA-256.
- **PIN.** `yubico-piv-tool` asks for the PIN at the terminal during the signing step. The PIN is
  never on the command line or in a file.
- **Touch and PIN policy.** Generate the key with `--touch-policy always` so each signature needs a
  touch. With `--pin-policy always` the PIN is asked before each signature. The build signs one
  catalog per run.
- **Generate (maintainer, once).** No script runs this. Insert the token and run, as plain text:

  ```text
  ykman piv keys generate --algorithm eccp256 --pin-policy always --touch-policy always 9c build/firefox/keys/piv-9c-public.pem
  ```

  `ykman` asks for the management key and the PIN. Generating in 9c replaces the key already in that
  slot. Catalogs signed with the old key then fail against a trust file that names the new one.
- **Public key to trust.json.** `python3 scripts/rack_piv.py public-key --certificate build/firefox/keys/piv-9c-public.pem`
  prints the 130 hex characters. With `HATOS_FIREFOX_PIV_SLOT` set, the build writes them to
  `trust.json` as `p256_public_key`. Devices need a trust file with the same key.
- **Build.** `HATOS_FIREFOX_PIV_SLOT=9c HATOS_FIREFOX_PIV_CERTIFICATE=build/firefox/keys/piv-9c-public.pem just build-firefox-package`
- **Signing command.** The build runs `yubico-piv-tool -a verify-pin -a sign-data -s 9c -A ECCP256 -H SHA256 -i <message> -o <signature.der>`,
  where the message is `HATOS-RACK-CATALOG` NUL then `catalog.json`. It converts the DER signature to 64
  bytes of `r || s` and checks it with OpenSSL against the public key. A mismatch stops the build before
  the bundle is written. The tool is not installed on the current workstation, so its flags have not been
  run against this version.
- **Tested so far.** The DER conversion, the argument list, the PIN-free command, slot checks, the
  public key from a certificate, and a catalog that verifies under OpenSSL are tested without hardware
  (`tests/test_rack_piv.py`, with a stand-in tool that signs with OpenSSL). The Rust verifier is tested
  with the `p256` crate (`cargo test -p hatos-rack`). No YubiKey has been used for this yet.

The launcher `bin/firefox` finds the payload from its own path. It checks the files in
`share/hatos/required-files.txt`, and if one is missing it prints the missing names and says to
reinstall. The profile is kept. Then it sets the environment, including `LD_LIBRARY_PATH` for the
payload's `firefox-esr` and `lib` directories, and `exec`s `firefox-esr/firefox-esr` directly (see
[config/firefox/launcher.rs](../config/firefox/launcher.rs)). The kernel runs the binary through the copy
of the loader beside it, so `/proc/self/exe` is the binary (#491).

### Install and verify I/O (#572)

`rack install` reads the package twice: once to check its signed SHA-256 (`verified_archive` in
`crates/hatos-rack/src/package.rs`) and once to decode and unpack it. The digest check comes first,
so a tampered package is refused before any byte is decoded (the unit test
`a_tampered_package_is_rejected_before_anything_is_staged`). `rack verify` reads the package once
for its digest, reads the manifest, then hashes every installed payload file. A third pass would be
waste, so none was added.

Since #572 the package reads, the copies into the archive and the payload, and the digest passes use
1 MiB buffers (`IO_BUFFER` in `crates/hatos-rack/src/ustar.rs`), not 8 KiB. The digests are the same
SHA-256 of the same bytes, so the package hash and signature formats do not change. Every `sync_all`
is kept: each payload file before the object is published, the staged manifest, and the directories.
The unit tests in `cargo test -p hatos-rack` count the calls. For a 3 MiB package the 8 KiB code made
386 reads for one hash pass, and two passes made 772 reads. The 1 MiB code asserts at most
`ceil(size / 1 MiB) + 1` reads per pass.

Measured, 2026-12-19:

| Measurement | Result |
|---|---|
| Guest smoke (`…20261219T020108Z`, host load 18 to 35): import, install, verify | 104 s, 891 s, 397 s (`install-end` minus `install-start`, and so on). Install passes; the issue's figure was about 580 s at load 25 with 8 KiB I/O |
| Guest, verify throughput | about 795 MB read in 397 s, about 2.0 MB/s |
| Host, release build, empty `/usr/bin` namespace: `rack install firefox` | 4.1 s wall, 507 reads, 3,009 writes, 1,884 `fsync` calls, `fsync` about 1.6 % of the time |
| Host: `rack verify firefox` | 1.6 s wall, 3,930 reads (644 of them 1 MiB) |

So the chunk size is not the limit in the guest. The verify rate of about 2 MB/s matches the
issue's 8 KiB reads at 3.7 to 4.2 ms each, and the 1 MiB install was slower, not faster. The guest
install still reads about 438 MB, writes about 576 MB, and runs 1,518 per-file `sync_all` calls.
The likely cause is the emulated data disk's throughput under host load, with the per-file
`fsync` as a second candidate. One run cannot separate them. Measure the guest's disk throughput
and per-file `fsync` cost before changing the I/O path again. Do not remove a `sync_all` to save time.

Why `rack verify` looked silent. `verify` in `crates/hatos-rack/src/main.rs` prints `Verified <id>`
only after `hatos_rack::verify` has checked every installed app, so a verify that is still running
prints nothing. The guest's verify printed `Verified firefox` when it finished (397 s). The
hour-long run's silence was therefore a verify still running, not a hang. The 3,600 s probe window
covered import, install and verify together. This was not reproduced as a hang.

### Launcher entry

The package ships `share/applications/hatos-firefox.desktop`, built from
[config/firefox/hatos-firefox.desktop](../config/firefox/hatos-firefox.desktop). It sets the
name, comment, categories and the icon `share/icons/hicolor/256x256/apps/firefox-esr.png`, and
no command. The build removes Alpine's `org.mozilla.firefox-esr.desktop` from the payload, because
that entry runs `firefox-esr`, which this package does not provide.

Hat Rack writes the `Exec` line itself as `/bin/rack launch firefox`, and publishes the entry to
`/var/lib/hatos/rack/share/applications/hatos-firefox.desktop`. The icon is published as its
absolute path in the store. The session exports `XDG_DATA_DIRS` with `/var/lib/hatos/rack/share`
first ([config/cosmic-vm/session.sh](../config/cosmic-vm/session.sh)). The rules for every desktop
entry are in [Hat Rack format: desktop entries](hat-rack-format.md#desktop-entries), and the
decision is [ADR 0009](adr/0009-publish-hat-rack-desktop-entries-from-the-store.md).

Install writes the entry. Upgrade rewrites it when its content changes. Remove and rollback withdraw
it when the generation no longer lists it. None of this has been seen in COSMIC yet (see
[Limits](#limits)). The launcher in [docs/launcher.md](launcher.md) also reads
`$XDG_DATA_DIRS/applications`, so it may list the entry too; that has not been measured.

### Removing Firefox and its profile

`rack remove firefox` removes the app from the active set and withdraws its launcher entry. It does
not touch the Firefox profile or the app's data directory. Earlier generations stay available for
`rack rollback`, which the format document describes as leaving "user data and earlier payloads
available". The store test
`remove_withdraws_the_entry_and_keeps_the_user_data_and_profile` checks that the entry is withdrawn
and the user's files stay. It was not measured in a guest.

The launcher does not choose a profile: it passes no `-profile` argument and does not change `HOME`.
Firefox therefore uses its default profile, under `$HOME/.mozilla/firefox` for the guest user. That
is Firefox's own default on Linux and has not been measured on HATOS (see [Limits](#limits)). To see
the real path, open `about:support` in Firefox and read **Profile Directory**.

To delete the profile after `rack remove firefox`:

1. Quit Firefox.
2. Check the profile directory in `about:support`, for example `~/.mozilla/firefox/<name>.default-esr`.
3. Delete the profile directory shown there. To delete every Firefox profile of the user, delete
   `$HOME/.mozilla/firefox`:

   ```sh
   rm -rf "$HOME/.mozilla/firefox"
   ```

This deletes the bookmarks, history, passwords and cookies in those profiles, and it cannot be
undone. Hat Rack also creates a data directory for each app, `$XDG_DATA_HOME/hatos/rack/apps/firefox`,
and passes it to the app as `HATOS_APP_DATA_DIR`. The Firefox launcher does not use it, but remove it
too if it exists.

## Update

Firefox follows Alpine's releases (FR-017a). The package is the Alpine 3.25 ESR archive pinned in
`config/firefox/packages.lock`, so its version is Alpine's (the lock's `153.8.0-r0`, upstream
`153.8.0esr`). A newer Firefox reaches a guest only when the lock is regenerated against a newer
Alpine release. The package date is the Alpine build date of that archive, read from the APK as
`origin.built` (T099). Both are shown by:

```sh
rack info firefox
```

The first line is `installed: <version>-r<revision>, package date <YYYY-MM-DD>` (or `installed: no`),
and each `available:` line is a release in the catalog. `rack --json info firefox` gives the same fields,
with `package_date` (see [Hat Rack commands](hat-rack-format.md#application-generation-commands)).

The update procedure, within 14 days of an Alpine security release, is in
[config/firefox/UPDATING.md](../config/firefox/UPDATING.md) (FR-017, T098). It regenerates the lock,
builds and checks the package, and ends with the catalog. **Publishing the catalog is blocked**: no
publish destination or release key exists yet ([#532](https://github.com/OpenHATOS/hatos/issues/532)).
The lock pins each archive by URL and SHA-256, so the build fails if Alpine replaces a pinned archive;
an update then means regenerating the lock. Hat Rack keeps retained generations, so `rack rollback`
returns to an earlier package once a newer one is installed.

## Lifecycle smoke (T091, T095)

```sh
just smoke-x86-firefox-lifecycle
```

**Status: passes** (run `firefox-esr-153.8.0-r0-cosmic-lifecycle-smoke-20261219T070608Z`, 2026-12-19, exit 0).
In the COSMIC VM on the Rust kernel, install, start, update to B, start, roll back, start, base update,
start and remove all pass, with every check in the table below. The 2026-12-18 stall at `rack install`
([#564](https://github.com/OpenHATOS/hatos/issues/564)) did not recur. Two harness-side problems were
found on 2026-12-19: a stale update fixture (fixed: it is rebuilt on every run), and the 600 s and 900 s
per-boot timeouts of 2026-12-18 (now 7200 s). See [Lifecycle results](#lifecycle-results).

The recipe builds the package and both smoke images, then runs
[scripts/smoke-x86-firefox-lifecycle.py](../scripts/smoke-x86-firefox-lifecycle.py). The host builds
the update fixture once, then boots the COSMIC VM twice on one data volume (`hatos-image build-volume
--installed-volume data`, 8 GiB):

| Boot | Base | Steps in the guest (`FIREFOX LIFECYCLE` markers) |
|---|---|---|
| 1 | generation 1: `build/x86-cosmic/boot-data-firefox-smoke.efi` | import catalog 1 (A); install A (`install`); start (`start-a`); import catalog 2 (A and B); upgrade to B (`update`); start (`start-b`); roll back (`rollback`); start (`start-a-after-rollback`) |
| 2 | generation 2: `build/x86-cosmic/boot-data-firefox-smoke-base2.efi`, the base update | start (`start-after-base`); remove (`remove`) |

The guest part is the `lifecycle` scenario of
[config/firefox/smoke/hatos-firefox-smoke.sh](../config/firefox/smoke/hatos-firefox-smoke.sh). Its
`start` steps keep Firefox running for the alive time (120 s by default, the probe's window since [#583](https://github.com/OpenHATOS/hatos/issues/583)).
Each boot may take up to 7200 s (`--timeout`), because boot 1 imports and installs two catalogs. A start passes when Firefox is
alive after that time and the profile token that the first start wrote is still in the profile. Each Rack step passes when its command exits 0 and `rack list` then shows the
expected version: A is `153.8.0-r0`, B is `153.8.1-r0`, and nothing after remove. The probe ends the
run at the first failing Rack command. The test page is not checked per start: the `page-requests` check
counts its requests over the whole run and needs at least four.

**Version B** is a repack, not an Alpine build. The host copies `build/firefox/payload`, prepends one
comment line to `firefox-esr/browser/defaults/preferences/hatos.js`, and packs the copy with
`scripts/rack-pack.py`, using the arguments that `just build-firefox-package` passes. The result has
version `153.8.1` and revision 0. Its ID and revision match A, and it differs from A in exactly one
file; the host refuses the fixture otherwise (`fixture_problems`). It is a test fixture: it is never
published, and its origin still names the upstream archive of A. The update catalog is revision 2, signed
with the development key, and holds A and B.

**The base update** swaps the smoke image. The generation 2 image has one more file,
`/etc/hatos/base-generation` (`2`), staged by `--firefox-smoke-base-generation` in
[scripts/stage-x86-cosmic.py](../scripts/stage-x86-cosmic.py). This shows that the base changed and that
Firefox survives a boot into it. It is not the shipped update path: HATOS has no signed base update on
x86-64 yet ([#372](https://github.com/OpenHATOS/hatos/issues/372)), and the base-update rollback is a
separate check ([hat-rack-format.md](hat-rack-format.md#application-generation-commands)).

The host checks (`evaluate`):

- **Base.** Each base archive has no Firefox file. Each boot's base image and archive are the
  same after that boot as before it, so Firefox's steps change nothing in the base. The two archives
  differ, so the base did change. The base archive is read from the EFI image by walking its newc
  entries (`cpio_entries`). The walk skips the zero padding that `scripts/pack-initramfs.py` puts before
  files of a page or more. The generation 1 image holds 2,218 entries and no Firefox file; the
  generation 2 image holds 2,219 entries, including `etc/hatos/base-generation`.
- **Store.** A digest of every file under `/var/lib/hatos/rack`, with `rack verify`, at the end of
  boot 1 equals the digest at the start of boot 2. The base update leaves the Rack store unchanged.
- **Steps.** The command status and the installed version after install, update, rollback and remove.
- **Profile.** After each start and after remove.
- **Boots.** The probe's end status is 0 in each boot, and no kernel exception line is logged. The test
  page is requested at least four times.

Its outputs are `build/firefox/smoke/<run>/`: `serial-first.log`, `serial-second.log`, `server.log` and
`summary.json` (every check, the base digests, the update package's changed files and the run's inputs).
A failing run keeps its data volume under `build/firefox/smoke/vm-<pid>-1/`. The data volume can be
several gigabytes: delete it after inspection.

Its unit tests are [tests/test_smoke_x86_firefox_lifecycle.py](../tests/test_smoke_x86_firefox_lifecycle.py),
run by `just check-python`. They cover the plan (the state transitions of
[data-model.md](../specs/001-firefox-on-hatos/data-model.md#firefox-package)), the marker parser, every
check of the evaluation, the archive walk, the fixture check and the `rack-pack.py` arguments. They do
not start QEMU.

### Lifecycle results

| Date (UTC) | Run | Result |
|---|---|---|
| 2026-12-18 18:58 | `firefox-esr-153.8.0-r0-cosmic-lifecycle-smoke-20261218T185855Z`, `--timeout 600` (wall 636 s) | Fail. Boot 1 timed out after 600 s. Base generation 1 passed (no Firefox file). Catalog 1 imported with status 0. `rack install firefox` printed no action marker. Boot 2 did not run. |
| 2026-12-18 19:15 | `firefox-esr-153.8.0-r0-cosmic-lifecycle-smoke-20261218T191514Z`, `--timeout 900` (wall 913 s) | Fail. The same step and the same result after 900 s. |
| 2026-12-19 06:46 | `firefox-esr-153.8.0-r0-cosmic-lifecycle-smoke-20261219T065152Z`, `--timeout 7200`, `--alive 120` (boot 1 ended at 01:59 host time, 8 min) | Fail in the harness, not in the guest. Base generation 1 passed (no Firefox file). Catalog 1 imported (status 0). `rack install firefox` passed (status 0, `153.8.0-r0`), so the 2026-12-18 stall did not recur. `start-a` alive after 120 s, profile PASS. Catalog 2 import failed: `rack: a release identity maps to changed bytes`. The update fixture was cached from 2026-12-18 13:44 and held version A at `e50326…` (219476385 bytes), while the installed A is `e7b9bef…` (219476388 bytes). The update, rollback and start-b steps did not run. Boot 2 ran: base generation 2, start after the base update alive 120 s with profile PASS, remove status 0, profile PASS. The store check failed only because boot 1 ended before its digest. Fix: the update fixture is rebuilt on every run. |
| 2026-12-19 07:06 | `firefox-esr-153.8.0-r0-cosmic-lifecycle-smoke-20261219T070608Z`, `--timeout 7200`, `--alive 120`, fixture rebuilt | **Pass.** `boot outcomes ['ended', 'ended']`, exit 0, 22 of 22 checks PASS, page requests 4. Boot 1 (guest clock, `FIREFOX SMOKE TIME`): start 1797664000; start-a at 1797664340 (catalog 1 import, install A, 340 s); start-b at 1797664842 (catalog 2 import, upgrade to B); start-a-after-rollback at 1797664965; boot 1 ended with `FIREFOX LIFECYCLE END status=0`. Boot 2: start 1797665213; start-after-base at 1797665340. Kernel exception lines: none on either boot. The store digest before and after the base update is `c8619f1c…` with `verify 0` both times. |

Both runs stopped after the catalog import. The kernel's syscall-gap log for the install shows `rack`
(pid 68) refused lookups of `/var/lib/hatos/rack/active.json`, of the package object under
`/var/lib/hatos/rack/objects/`, of `/bin/firefox` and of `/usr/bin/firefox`. Then it logs nothing more from
`rack`, while the COSMIC session keeps logging. No kernel exception was logged. The earlier
`just smoke-x86-firefox` run on 2026-12-18 ([Guest smoke (T061)](#guest-smoke-t061)) ran the same
`rack install` on the same kernel and passed, so the cause is either specific to this sequence or to the
host. It is not diagnosed. The candidates are a blocking store write (Rack calls `sync_all` during install,
and the data volume uses virtio-blk with writeback caching) and the COSMIC session starting in the same
guest. The one-minute load average was about 30 during the first run and 9.2 when the second started, so
load does not explain it. The package and probe were the same in both runs. The first image's SHA-256
differed between them (`962583a7179b…` and `3bab67335617…`), so the image file changed between the runs.

**Rehearsal, outside QEMU.** The Rack sequence of the lifecycle was run in the pinned Alpine container,
with the musl `rack` that `just build-firefox-package` verifies, against the same two catalogs: import
catalog 1; install → `firefox 153.8.0-r0`; import catalog 2; upgrade → `firefox 153.8.1-r0`; rollback →
`firefox 153.8.0-r0`; verify; remove → an empty list. Every command exited 0. This shows that the
Rack side of the lifecycle works. It does not show the guest install, which is the failing step.

**Unit tests.** `tests/test_smoke_x86_firefox_lifecycle.py` has 39 tests, all passing. The full suite
(`uv run --no-project python3 -m unittest discover -s tests -p "test_*.py"`) ran 444 tests, all OK, on 2026-12-19.

### What is not done

- The run is one passing run on the x86-64 COSMIC VM. It is not repeated, and the timing above is one host's load.
- The install stall of 2026-12-18 ([#564](https://github.com/OpenHATOS/hatos/issues/564)) did not recur in one run, so it is not proven fixed.
- The base update is a generation swap of the smoke image. It is not a signed base update
  ([#372](https://github.com/OpenHATOS/hatos/issues/372)).
- The COSMIC launcher entry across the update is not checked ([#522](https://github.com/OpenHATOS/hatos/issues/522),
  [#523](https://github.com/OpenHATOS/hatos/issues/523)). The profile path on a guest is not measured
  ([#524](https://github.com/OpenHATOS/hatos/issues/524)).
- The mini PC run (T102) is not done.

## Limits

Each limit has a record in the first table below, in the form of the Limitation record in
[data-model.md](../specs/001-firefox-on-hatos/data-model.md): a one-sentence `summary`, the tracking
`issue`, the `doc_anchor` of its detail, and the `workaround_default`. Every limit has a GitHub issue
with the `limitation` label (FR-016, SC-009). A limit is something Firefox on HATOS does not do, or
does not do yet. Planned work is not listed here. `just check-python` checks the table
(`tests/test_firefox_limits.py`).

### Limitation records

| summary | issue | doc_anchor | workaround_default |
|---|---|---|---|
| Firefox runs without its web-content sandbox, so a web page that exploits it has more room; do not use it for sensitive accounts or untrusted sites. | [#526](https://github.com/OpenHATOS/hatos/issues/526) | [no-sandbox](#no-sandbox) | none: Firefox starts without the sandbox and needs no user step (FR-015) |
| Firefox renders in software only, with no GPU acceleration and no hardware video decoding. | [#527](https://github.com/OpenHATOS/hatos/issues/527) | [software-rendering](#software-rendering) | `config/firefox/hatos-prefs.js` turns off the GPU buffer path and hardware video decoding |
| Firefox has no camera or microphone input. | [#528](https://github.com/OpenHATOS/hatos/issues/528) | [no-camera-microphone](#no-camera-microphone) | none |
| Protected media (DRM) does not play in Firefox. | [#529](https://github.com/OpenHATOS/hatos/issues/529) | [no-protected-media](#no-protected-media) | none |
| Firefox cannot print, because HATOS has no printing subsystem. | [#530](https://github.com/OpenHATOS/hatos/issues/530) | [no-printing](#no-printing) | none |
| Firefox is not tested over IPv6 on HATOS. | [#531](https://github.com/OpenHATOS/hatos/issues/531) | [no-ipv6](#no-ipv6) | none |
| The Firefox catalog is signed with a development key by default, no release key is generated, and it has no publish destination yet. | [#532](https://github.com/OpenHATOS/hatos/issues/532) | [signing-key](#signing-key) | the build creates a development key under `build/firefox/keys`; a catalog signed with it is not a release |
| Firefox follows Alpine's ESR build, which can lag upstream and so miss a fix that Mozilla has shipped. | [#533](https://github.com/OpenHATOS/hatos/issues/533) | [alpine-esr-lag](#alpine-esr-lag) | updates follow Alpine's releases (FR-017a); the procedure is in [UPDATING.md](../config/firefox/UPDATING.md) |
| The guest smoke runs Firefox headless and as root, with no COSMIC window, so it does not show what a user sees. | [#534](https://github.com/OpenHATOS/hatos/issues/534) | [smoke-headless-root](#smoke-headless-root) | none |
| The licence files hold standard SPDX texts, not the upstream copyright notices, and some texts carry placeholders. | [#535](https://github.com/OpenHATOS/hatos/issues/535) | [licence-texts](#licence-texts) | each licence file's header says which notice is missing |
| The COSMIC launcher may not list the Firefox entry until the session restarts. | [#522](https://github.com/OpenHATOS/hatos/issues/522) | [cosmic-launcher-restart](#cosmic-launcher-restart) | log out and back in |
| COSMIC's handling of an absolute `Icon` path to a store file is not measured. | [#523](https://github.com/OpenHATOS/hatos/issues/523) | [cosmic-icon](#cosmic-icon) | none |
| The Firefox profile location is Firefox's default, and it is not measured on the guest. | [#524](https://github.com/OpenHATOS/hatos/issues/524) | [profile-location](#profile-location) | the steps in [Removing Firefox and its profile](#removing-firefox-and-its-profile) |
| Firefox can request the smoke page after the 60-second window, because its start-up requests queue behind its cache. | [#512](https://github.com/OpenHATOS/hatos/issues/512) | [page-late](#page-late) | none |
| Alpine can stop serving a pinned archive, which stops the package build until the lock is regenerated. | [#513](https://github.com/OpenHATOS/hatos/issues/513) | [pinned-archives](#pinned-archives) | `just firefox-lock-check`, then the lock regeneration in [UPDATING.md](../config/firefox/UPDATING.md) |
| The measured syscall gap list is not proven complete, because the kernel keeps up to 1024 keys per process and does not count drops. | [#455](https://github.com/OpenHATOS/hatos/issues/455) | [gap-list-incomplete](#gap-list-incomplete) | none |
| The Firefox package includes C and C++ code, which HATOS does not allow yet. | [#452](https://github.com/OpenHATOS/hatos/issues/452) | [c-and-cpp](#c-and-cpp) | none; `just check-no-c` keeps its current scope |
| A process that ends from a signal gets no HATOS failure record yet, so a Firefox crash record can be incomplete (FR-012). | [#516](https://github.com/OpenHATOS/hatos/issues/516) | [failure-record-signal](#failure-record-signal) | none |
| Other processes cannot be read through `/proc` yet, so a tool cannot find a Firefox content process. | [#517](https://github.com/OpenHATOS/hatos/issues/517) | [procfs-other-processes](#procfs-other-processes) | none |
| The file page cache does not retain pages after a file's last mapping goes away (by design in ADR 0006). | [#465](https://github.com/OpenHATOS/hatos/issues/465) | [page-cache](#page-cache) | none |
| Some syscalls and options that Firefox uses, including `PR_SET_NAME`, are not implemented on the x86-64 kernel. | [#470](https://github.com/OpenHATOS/hatos/issues/470) | [unimplemented-syscalls](#unimplemented-syscalls) | none |
| Some `/proc`, `/sys` and `/dev` paths that Firefox reads are missing on the x86-64 kernel. | [#469](https://github.com/OpenHATOS/hatos/issues/469) | [missing-paths](#missing-paths) | none |
| Ignored signals interrupt sleeps and waits with EINTR, and `kill` reports the wrong signal source. | [#478](https://github.com/OpenHATOS/hatos/issues/478) | [signal-eintr](#signal-eintr) | none |
| A Firefox child process once took SIGSEGV in libxul at address 0x1b8, and its cause is not known. | [#482](https://github.com/OpenHATOS/hatos/issues/482) | [sigsegv-libxul](#sigsegv-libxul) | none |
| Per-thread GS base is not proven on application processors, so per-thread state there is unverified. | [#473](https://github.com/OpenHATOS/hatos/issues/473) | [per-thread-gs](#per-thread-gs) | none |

### Details

<a id="no-sandbox"></a>

- **No content sandbox.** This is a maintainer decision recorded in the feature plan (FR-015).
  Firefox detects that the sandbox is unavailable and starts without it. Do not use this Firefox
  for sensitive accounts or untrusted sites until the sandbox works (FR-016).

<a id="software-rendering"></a>

- **Software rendering only.** The defaults turn off the GPU buffer path and hardware video
  decoding (see [config/firefox/hatos-prefs.js](../config/firefox/hatos-prefs.js)). GPU
  acceleration and hardware video decoding remain unimplemented ([#527](https://github.com/OpenHATOS/hatos/issues/527)).

<a id="no-camera-microphone"></a>

- **No camera or microphone input.** Known from the start (data-model.md, Limitation record). Not
  measured.

<a id="no-protected-media"></a>

- **No protected media.** Known from the start (data-model.md, Limitation record). Not measured.

<a id="no-printing"></a>

- **No printing.** Known from the start (data-model.md, Limitation record). HATOS has no printing
  subsystem (`lp` in [docs/posix-utilities.md](posix-utilities.md)).

<a id="no-ipv6"></a>

- **No IPv6 testing.** Known from the start (data-model.md, Limitation record). The networking smoke
  does not cover IPv6 ([docs/networking-ssh.md](networking-ssh.md)).

<a id="signing-key"></a>

- **Development signing key.** The package is built with a development signing key by default. A
  release catalog needs a release key (T108). Hat Rack can verify a YubiKey PIV key
  ([Release signing](#release-signing)), but none has been generated, and no publish destination exists
  yet, so the publish step in [UPDATING.md](../config/firefox/UPDATING.md) is blocked.

<a id="alpine-esr-lag"></a>

- **Alpine's ESR build.** Firefox follows Alpine 3.25's ESR build, which can lag upstream ESR. Updates
  follow Alpine's releases (FR-017a).

<a id="smoke-headless-root"></a>

- **Headless smoke, run as root.** The smoke is headless and runs Firefox as root. It has no COSMIC
  window and no screendump yet.

<a id="licence-texts"></a>

- **Licence texts.** Each package's licence file in `config/licenses/firefox/` holds the standard SPDX
  text of its licence. The Alpine APKs carry no licence file and no upstream copyright notice: all
  123 archives were checked on 2026-12-18. Where a text carries a placeholder such as
  `<year> <copyright holders>`, the notice is missing (T097).

<a id="cosmic-launcher-restart"></a>

- **COSMIC launcher entry.** The COSMIC launcher may not show a Hat Rack entry until the session
  restarts. The session exports `XDG_DATA_DIRS` with the Hat Rack share directory first, so the path
  does not depend on the directory existing at login. Whether a running launcher rescans the directory
  is not measured ([#522](https://github.com/OpenHATOS/hatos/issues/522)). If the entry is missing after
  `rack install firefox`, log out and back in, then check `ls /var/lib/hatos/rack/share/applications`.

<a id="cosmic-icon"></a>

- **COSMIC icon path.** COSMIC's handling of an absolute `Icon=` path to a store file is not measured
  ([#523](https://github.com/OpenHATOS/hatos/issues/523)).

<a id="profile-location"></a>

- **Profile location.** The Firefox profile location is Firefox's default, not measured on the guest
  ([#524](https://github.com/OpenHATOS/hatos/issues/524)). The steps in
  [Removing Firefox and its profile](#removing-firefox-and-its-profile) must be checked there.

<a id="page-late"></a>

- **Late page request.** Firefox loads the smoke page only once its start-up requests have cleared the
  cache queue. On the K25 tree the page was late in the 60 s window in the measured runs
  ([#512](https://github.com/OpenHATOS/hatos/issues/512)); the cause in the cache I/O path is not
  measured. See [Guest smoke (T061)](#guest-smoke-t061).

<a id="pinned-archives"></a>

- **Pinned archives.** Alpine can stop serving a pinned archive. Five archives in
  `config/firefox/packages.lock` returned 404 until the lock was regenerated on 2026-12-18
  ([#513](https://github.com/OpenHATOS/hatos/issues/513)). `just firefox-lock-check` reports any pinned
  archive that is no longer served.

<a id="gap-list-incomplete"></a>

- **Gap list.** The measured gap list is not proven complete. The kernel keeps up to 1024 keys per
  process and does not count drops (K8; see [Measured gap list](#measured-gap-list-t015-rust-kernel)).

<a id="gpu-helper-libraries"></a>

- **GPU helper (resolved, [#488](https://github.com/OpenHATOS/hatos/issues/488)).** Firefox starts
  its GPU probe (`glxtest`) with an interpreter at `/lib/ld-musl-x86_64.so.1`, which the kernel
  finds beside the probe (ADR 0008, K24). Because the launcher now exports
  `LD_LIBRARY_PATH=<payload>/firefox-esr:<payload>/lib` instead of passing `--library-path` to the
  loader, Firefox passes `LD_LIBRARY_PATH` through to `glxtest`, which loads all five `DT_NEEDED`
  libraries (`libXrandr.so.2`, `libX11.so.6`, `libgdk-3.so.0`, `libstdc++.so.6`,
  `libc.musl-x86_64.so.1`) cleanly (`rc=0`). `scripts/firefox_payload_check.py` includes
  `firefox-esr/glxtest` in `ROOTS` so its library closure is gated at build time and checked by the
  launcher at start time. (Software-only rendering without `libGL.so.1` / `libpci` remains tracked
  under [#527](https://github.com/OpenHATOS/hatos/issues/527).)

<a id="c-and-cpp"></a>

- **C and C++.** The Firefox package adds C and C++ code. The list of it is in
  [#452](https://github.com/OpenHATOS/hatos/issues/452).

<a id="failure-record-signal"></a>

- **Failure record for a signal.** A process ended by a signal gets no HATOS failure record yet
  ([#516](https://github.com/OpenHATOS/hatos/issues/516)).

<a id="procfs-other-processes"></a>

- **Other processes in `/proc`.** Other processes cannot be read through `/proc` yet
  ([#517](https://github.com/OpenHATOS/hatos/issues/517)).

<a id="page-cache"></a>

- **File page cache.** Inode generation keying, `write(2)` / `pwrite(2)` / `ftruncate(2)` /
  `PUNCH_HOLE` coherence, `SIGBUS` on beyond-EOF and read errors, uncharged file mappings, and
  `MAP_SHARED` hints / `MAP_FIXED` are implemented ([#465](https://github.com/OpenHATOS/hatos/issues/465)).
  By design in ADR 0006, pages are released once a file's last mapping goes away.

<a id="unimplemented-syscalls"></a>

- **Unimplemented syscalls and options.** Some syscalls and options that Firefox uses are not
  implemented, including `PR_SET_NAME` ([#470](https://github.com/OpenHATOS/hatos/issues/470)).

<a id="missing-paths"></a>

- **Missing paths.** Some `/proc`, `/sys` and `/dev` paths that Firefox reads are missing
  ([#469](https://github.com/OpenHATOS/hatos/issues/469)).

<a id="signal-eintr"></a>

- **Signals and EINTR.** Ignored unblocked signals interrupt `nanosleep` and `futex` waits with EINTR,
  and `kill` reports `SI_KERNEL`, not `SI_USER` ([#478](https://github.com/OpenHATOS/hatos/issues/478)).

<a id="sigsegv-libxul"></a>

- **One SIGSEGV in libxul.** A Firefox child process took SIGSEGV at address 0x1b8 in libxul, seen
  once. The cause is not known ([#482](https://github.com/OpenHATOS/hatos/issues/482)).

<a id="per-thread-gs"></a>

- **Per-thread GS base.** The per-thread GS base is not proven on application processors
  ([#473](https://github.com/OpenHATOS/hatos/issues/473)).


## What was tested and where

Results are recorded here with the command that produced each one. Guest results are in [Guest smoke (T061)](#guest-smoke-t061).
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
| Hat Rack desktop entries (install, upgrade, remove, rollback, refusals, symlinks), origin build date, `rack info` package date, profile kept | `cargo test -p hatos-rack` | Pass (2026-12-19): 45 library tests and 3 CLI tests (including the #572 I/O-size tests) |
| Hat Rack lints and formatting | `cargo clippy -p hatos-rack --all-targets -- -D warnings`; `cargo fmt -p hatos-rack -- --check` | Pass (2026-12-18) |
| Hat Rack P-256 catalog verification and trust key choice: valid signature, wrong message, truncated signature, wrong key, Ed25519 bundle under a P-256 key, malformed points, exactly one key | `cargo test -p hatos-rack` | Pass (2026-12-18): 46 library tests (6 new) and 6 CLI tests (3 new) |
| PIV signing helper and catalog built with `--piv-slot`, without hardware: DER to raw r \|\| s, PIN-free command, slot checks, public key from a certificate, bundle verified under OpenSSL | `python3 -m unittest tests/test_rack_piv.py` | Pass (2026-12-18): 18 tests, with a stand-in `yubico-piv-tool` that signs with OpenSSL |
| OpenSSL-signed P-256 bundle imported by the host `rack` binary (cross-implementation check, scratch directory, not a test) | `rack --trust trust.json import bundle.tar`, then `rack search`, with `trust.json` from `scripts/rack_piv.py public-key` | Pass (2026-12-18): import exit 0, `search` lists `test-app` |
| Desktop entry and origin build date rules in the Python publishers | `python3 -m unittest tests/test_rack_pack.py tests/test_apk_build_date.py tests/test_firefox_desktop.py tests/test_cosmic_session.py` | Pass (2026-12-18) |
| Build date of the pinned archive | `python3 scripts/apk_build_date.py build/firefox/apk/firefox-esr-153.8.0-r0.apk` | Pass: `1795540815` (2026-11-24 UTC), the same value recorded as `origin.built` |
| Firefox package with the desktop entry and build date | `just build-firefox-package` | Pass (2026-12-18): 219,099,042 bytes; payload 1,518 files; `origin.built` 1795540815; `share/applications/hatos-firefox.desktop` present and Alpine's entry absent; import, install (publishes the entry) and verify in the pinned Alpine container |
| Payload gate: fixture ELF closure (including `glxtest`), licence records and licence files, required list, build gate | `python3 -m unittest tests/test_firefox_package.py` (PayloadCheckTests, PackageBuildGateTests, LauncherStartFailureTests) | Pass (2026-12-23, [#488](https://github.com/OpenHATOS/hatos/issues/488)): `firefox-esr/glxtest` and its `DT_NEEDED` closure are included in `required-files.txt`, and missing `glxtest` or a `glxtest`-only library fails both the build gate and launcher start |
| `glxtest` library resolution in clean Alpine container (no host X11/GTK libs) | `podman run --network none` on `build/firefox/payload` comparing `glxtest` without vs. with `LD_LIBRARY_PATH` and probing `bin/firefox --headless` spawn env | Pass (2026-12-23, [#488](https://github.com/OpenHATOS/hatos/issues/488)): without `LD_LIBRARY_PATH`, `glxtest` exits 127 missing `libXrandr.so.2`/`libX11.so.6`/`libgdk-3.so.0`/`libstdc++.so.6`; `bin/firefox` passes `LD_LIBRARY_PATH=<payload>/firefox-esr:<payload>/lib` through to `glxtest`, which loads all five libraries cleanly (`rc=0`, reporting only `libpci`/`libGL.so.1` missing for software-only mode) |
| Package bytes do not depend on file times or creation order | `python3 -m unittest tests/test_firefox_package.py` (PackageBytesIgnoreFileTimesTests) | Pass (2026-12-18); a guard, it passed before the T094 change |
| Two package builds from one revision are byte-identical (package and catalog) | `python3 -m unittest tests/test_firefox_package.py` (PackageDeterminismTests, 2 clean builds, one shared test key) | Pass (2026-12-18, 60 s; re-verified 2026-12-23 on `4035c50`, 109 s, [#584](https://github.com/OpenHATOS/hatos/issues/584)); it failed before the verify-path fix, see Build the package |
| Two `just build-firefox-package` runs in one build directory give identical bytes | `just build-firefox-package` twice, then `cmp` on the package, the catalog and `release.json` | Pass (2026-12-18): both runs exit 0; `cmp` exit 0 for the package (219,476,377 bytes, SHA-256 `4de905609b3a67c33bf5526f79bec78dfb114f8ff14a0831c9987cedd304ed24`), the catalog (SHA-256 `806c146fa4450011c96dc2a6b4547cee2d683f7f309afd783a66a42005cae73f`) and `release.json`; 1,641 payload files |
| Licence file per locked package; committed files and records match the generator (7 tests) | `python3 -m unittest tests/test_firefox_licences.py` | Pass (2026-12-18) |
| Limitation records: issue format, anchors, one issue per record (6 tests) | `python3 -m unittest tests/test_firefox_limits.py` | Pass (2026-12-18) |
| All Python tests, including the determinism, licence and limitation tests | `just check-python` | Pass (2026-12-18): 372 tests, 71.5 s, the byte-identity test ran and was not skipped |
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
| Smoke harness: markers, request counts, archive names, checks, page server, arguments, volume commands, 37 cases | `python3 -m unittest tests/test_smoke_x86_firefox.py` | Pass (2026-12-16) |
| Python suite, including the smoke tests | `just check-python` | 278 tests pass (2026-12-16) |
| Smoke image, without a Firefox file in the base | `just build-firefox-smoke-image` | Built (2026-12-16); 0 Firefox files in its base archive |
| Guest smoke, page load, before the `ICU_DATA` fix | `just smoke-x86-firefox` | Fail (2026-12-16): Firefox dies of SIGSEGV at address 0 before any request ([#487](https://github.com/OpenHATOS/hatos/issues/487)) |
| Guest smoke, `about:blank` diagnostic, before the fix | `python3 scripts/smoke-x86-firefox.py --url about:blank` | Fail (2026-12-16): the same fault at the same PC |
| Guest smoke, page load, after the `ICU_DATA` fix | `just smoke-x86-firefox` (run `…095749Z`) | Fail (2026-12-16): no SIGSEGV, Firefox alive 60 s, 0 page requests; content processes cannot start (see [Guest smoke (T061)](#guest-smoke-t061)) |
| Payload gate with the ICU data file | `python3 -m unittest tests.test_firefox_package` | Pass (7 tests, fixture now includes `share/icu/78.3/icudt78l.dat`) |
| Linux fallback relocation, current payload | `just firefox-relocate-linux` (`…100728Z`) | Ran; headless 60 s, status 0, no crash, without `ICU_DATA` |
| UEFI regression, after the smoke changes to `boot()` and the build script | `just smoke-x86-rust-uefi` | Pass (2026-12-16): exit 0, 55 PASS lines |
| UEFI regression, on the rebased tree (#493) | `just smoke-x86-rust-uefi` | Pass (2026-12-18): exit 0, 61 PASS lines, 0 FAIL |
| Python suite on the rebased tree (#493) | `just check-python` | Pass (2026-12-18): 288 tests |
| Guest smoke, 60 s, rebased tree (#493) | `just smoke-x86-firefox` | Fails before the guest starts: the package build gets 404 for five pinned archives ([#513](https://github.com/OpenHATOS/hatos/issues/513)) |
| Pinned archives, before the re-pin (#513) | `just firefox-lock-check` against the pre-re-pin lock (`git show 8673ddd:config/firefox/packages.lock`) | Fail (2026-12-18): 5 of 123 archives return 404 (busybox, busybox-binsh, ssl_client 1.38.0-r9; libtasn1 4.21.0-r0; sqlite-libs 3.54.1-r0) |
| Lock regenerated (#513) | `scripts/firefox_lock.py` in the pinned Alpine image (see [config/firefox/README.md](../config/firefox/README.md#regenerate-the-lock)) | Done (2026-12-18): 123 packages, 997 files, 221 links; only the five pins above changed; firefox-esr 153.8.0-r0 unchanged |
| Lock check after the re-pin (#513) | `just firefox-lock-check` | Pass (2026-12-18): 123 pinned archives, 0 not served |
| Package build from the re-pinned lock (#513) | `just build-firefox-package` | Pass (2026-12-18): payload gate (166 files needed at run time), Alpine verification and catalog import; package 219,105,434 bytes |
| Python suite after the re-pin (#513) | `just check-python` | Pass (2026-12-18): 306 tests |
| Guest smoke harness, 60 s, rebased tree, existing catalog (#493) | `just build-firefox-smoke-image && python3 scripts/smoke-x86-firefox.py` (runs `…044439Z`, `…045146Z`) | Pass in both runs: alive 60 s, page 1, script 1, `/app.js` in the server log |

## Crash and tab scenarios (T062, T063)

Status 2026-12-18, host load under 1. Both scenarios pass in the COSMIC VM on the Rust kernel.

`just smoke-x86-firefox-crash` runs the normal smoke, sends SIGSEGV to one content process (found through `/proc/<pid>/cmdline` of other processes, K27, [#517](https://github.com/OpenHATOS/hatos/issues/517)), and checks that the browser keeps running, a second application (`rack list`) answers, and the kernel wrote a failure record (K26, [#516](https://github.com/OpenHATOS/hatos/issues/516)). It then sends SIGKILL to the browser, checks the second application and the failure record again, and starts Firefox once more (alive after 20 s). T062 is done.

`just smoke-x86-firefox-tabs` serves `config/firefox/smoke/tabs.js`: a JavaScript test and two WebAssembly modules (one adds, one traps) in the main page, two tabs and a popup window; one tab fails (a WebAssembly trap, then an uncaught error) and the other documents still send a heartbeat 6 s later. T063 is done. Limits: the failure is at page level, a content process is not killed in this scenario (the crash scenario does that), and the JIT mode of each process is not measured, so no JIT limitation is recorded.

T064 is done: the launcher prints one line and exits non-zero when a payload library or the binary is missing (`LauncherStartFailureTests` removes each in turn).

## Fonts, certificates and name resolution (T079, T082)

Status 2026-12-19 (see [Rebase onto main and the runs of 2026-12-19](#rebase-onto-main-and-the-runs-of-2026-12-19)); the 2026-12-18 runs below are earlier. Host load was 5 to 200 during these runs (another agent's kernel fixture builds); the load of each run is noted where it matters. **T079 and T082 are not marked done in `tasks.md`**: the page smoke, which carries the font text check, the subresource check and the TLS check, did not pass in any run on this branch.

### What is in the package

- `font-dejavu` 2.37-r6, `encodings` 1.1.0-r0, `libfontenc` 1.1.10-r0 and `mkfontscale` 1.2.4-r0 are added to `scripts/firefox_lock.py`'s root packages. The lock now has 127 packages (was 123). `just firefox-lock-check` passes: 127 archives, none unserved.
- Licences: `config/licenses/spdx/Bitstream-Vera.txt` (a verbatim copy of the DejaVu licence), `config/licenses/firefox-packages.spdx`, and one licence file per package in `config/licenses/firefox/` (regenerated by `just firefox-licences`).
- `etc/fonts/hatos-fonts.conf` is a template. It sets one font directory (`@PAYLOAD@/share/fonts`), a writable cache (`xdg`), includes the package's `etc/fonts/conf.d` (missing directories are ignored), and maps `sans-serif`, `serif` and `monospace` to DejaVu Sans, DejaVu Serif and DejaVu Sans Mono. `scripts/firefox_payload_check.py` checks the template: each `<dir>` must exist in the package, the cache must be `xdg` and relative, and the aliases must match.
- The launcher (`config/firefox/launcher.rs`) fills in `@PAYLOAD@`, writes the copy to `$XDG_CACHE_HOME/hatos-firefox/fonts.conf` (or `~/.cache/...`) with a temporary file and a rename, and sets `FONTCONFIG_FILE` to it. It does not set `FONTCONFIG_SYSROOT`.

### Why not FONTCONFIG_SYSROOT

The sysroot approach moved fontconfig's cache into the read-only package. Firefox then segfaulted about 0.3 s after `Failed to initialize shared font list`, in the no-network container. Control runs: absolute paths with a writable cache stayed alive for 75 s; absolute paths with an unwritable cache stayed alive for 60 s with fontconfig errors only. The absolute copy with a writable cache is what the launcher does now.

### Measurements in QEMU

| Run | Load | Result |
|---|---|---|
| `…161830Z` (vm `1112195`) | 8.6 | Import, install and verify PASS. Firefox alive 60 s. `font-sans-serif`, `font-serif`, `font-monospace` PASS: the package's fontconfig maps the generic families to `/var/lib/hatos/rack/objects/…/payload/share/fonts/dejavu/`. `font-page`, `subresource-request` FAIL (the page did not load). |
| `…155724Z`, `…160333Z` (vm `1043839`, `1061344`) | 181, 201 | `rack install` failed with `rack: I/O error (os error 5)` in the guest. The data image passed `e2fsck`. Re-run at load 8 installed cleanly. |
| run 10 (`run-page10.log`) | 7 | Firefox alive 60 s; name and busybox fetches status 2; the probe ended 0. |
| run 11 (`run-page11.log`) | 5 | The probe timed out before Firefox started. The count of 1 page request was the probe's own `/` fetch (see below). |
| run 12 (`run-page12.log`) | 5 to 8 | The probe timed out after `NET reach … status=0` and before Firefox started. Server log: `/diag` only. `requests: 0`. |

The first runs counted the probe's own fetches (`GET /`) as Firefox's page request. From run 11 on, the probe fetches `/diag`, which the page checks ignore. The count is now correct.

### Name resolution and routes (measured)

- In the container with `--network none`, the package's libc resolves `hatos-smoke.test` through `/etc/hosts`.
- In the guest, `busybox route -n` and `ip route` print nothing, and the probe's route check exits 1. The VirtIO DHCP path installs no default route (#554).
- With `restrict=on`, DHCP gives no router and no DNS server, and the resolver at `10.0.2.3` answers nothing (#556). The name check therefore uses `/etc/hosts` only.
- The first fetches to the forwarded `10.0.2.100` sometimes stall after one success (#555).

### Firefox's page request (measured, not fixed)

Firefox's parent process, with `MOZ_LOG=nsHttp:5,nsSocketTransport:4` written to the data volume:

- It starts its own background lookups (`location.services`, `detectportal`, `firefox.settings`). These are cache-backed and wait (#512). The test profile turns them off (`network.captive-portal-service.enabled`, `app.update.*`, telemetry, safe browsing, geolocation, region updates), which is not a package change.
- The page channel reaches `http://10.0.2.100:8080/`, creates the connection (`Creating HttpConnectionBase`) and writes `GET / HTTP/1.1` (335 bytes). No response arrives in the 60 s window, and the page server logs no request for `/` from Firefox.

This is recorded in #512 and #555.

### Rebase onto main and the runs of 2026-12-19

The branch was rebased onto `main` at 8c3fd81 (#583: `--alive` 120 s, `--timeout` 3600 s; #582: multi-sector VirtIO block I/O). The one conflict, in `scripts/smoke-x86-firefox.py`, kept both sides: main's defaults and the branch's `tls` scenario, its arguments and its volume inputs. `config/firefox/packages.lock` and `config/licenses/firefox-packages.spdx` were not changed on main since the branch's font commit, so they were not regenerated. `just firefox-lock-check` passes (127 archives). `just build-firefox-package` passes and the package holds `etc/fonts/hatos-fonts.conf`.

Two runs of `just smoke-x86-firefox` on this branch, both stopped by hand. The host waits for the probe's end marker up to the 3600 s timeout, and neither run printed one:

| Run | Load | Probe markers (serial log) | Result |
|---|---|---|---|
| Started 07:39 UTC (VM dir `vm-496278`) | 10 to 19 | `START`, `BASE PASS`, `IMPORT PASS` (50 s), `INSTALL PASS` (install 276 s, verify 39 s). Then `GUEST_HTTP_PORT: parameter not set` and `sed: not found` in the probe; `firefox-smoke.service` exited 2 with no end marker. Firefox never started. | Not complete. The probe's own bug (below). |
| Started 08:06 UTC (VM dir `vm-537275`) | 7 to 17 | `BASE`, `IMPORT`, `INSTALL` PASS as above. `NET route` status 1 (no `/proc/net/route`, no `AF_NETLINK`; #554). `NET resolv` status 0. `NAME host=hatos-smoke.test status=0 via=package-libc-hosts`: the test name resolved through `/etc/hosts` by the package's own libc and the page was fetched by that name. Then no output for more than 10 minutes. Firefox never started. | Not complete. Stalled at the next fetch (below). |

The serial logs are in `build/firefox/smoke/vm-496278/serial.log` and `build/firefox/smoke/vm-537275/serial.log` (build output, not committed).

Fixes to the guest probe (`config/firefox/smoke/hatos-firefox-smoke.sh`), made after run 1:

- `GUEST_HTTP_PORT=8080` is now set. It was never assigned, and `set -u` ended the probe at the first fetch. That was the cause of run 1 (`status=2` in the NAME and busybox lines).
- The probe no longer calls `sed`: the base has no `sed` (`sed: not found`), so the diagnostics printed nothing. The output is joined with shell word splitting, and the stderr dump reads with a loop.
- An EXIT trap prints `FIREFOX SMOKE END status=<n>` when the shell stops early. Before, a probe that stopped without the marker left the host waiting for the full timeout.
- `tests/test_smoke_x86_firefox.py` has `ProbeScriptTests` (three checks): the port is assigned before use, no `sed` command, and the end marker on an early exit.
- `scripts/smoke-x86-firefox.py` refuses `--reuse-volume` with `--scenario tls`: the TLS certificate files are written only into a new data volume.

The stall in run 2 comes after the name check, at the probe's next `wget -T 10` to `http://10.0.2.100:8080/diag` (through the package's loader). The guest kernel logs `syscall unimplemented=0x26` (38, `setitimer`) several times during the name fetch. BusyBox `wget -T` relies on a timer, so the timeout may not fire and the fetch waits forever. This is measured in the serial log only. It is not yet confirmed as the cause, and the run did not show whether the page server received that request. A fix needs a decision: implement `setitimer` in the kernel, or change how the probe times out its fetches. Either one needs another measured run.

Not run: the font checks (they follow Firefox's start), the page checks, and the `tls` scenario (`just smoke-x86-firefox-tls`). The default run does not include the TLS scenario, so T082's TLS check has not been measured.

### Second session of 2026-12-19: the rebase, the TLS run and the guest network

The rebase onto `main` (adb848e, with the lifecycle smoke #565 and the K29 interval timers #585) was still in progress when this session started. Three files conflicted: `config/firefox/smoke/hatos-firefox-smoke.sh`, `justfile` and `docs/commands.md`. Both sides are kept: main's lifecycle scenario, dispatch, recipes and rows, and this branch's `tls` scenario, recipe and row. The branch's "not implemented" stub for `smoke-x86-firefox-lifecycle` is dropped, because main implements it. The `smoke-x86-firefox` row keeps main's 120 s. The three files are staged. The rebase is not continued, and nothing is committed or pushed here.

Unit tests: 471 pass after the resolution. After the harness changes below, `tests.test_smoke_x86_firefox` has 95 tests, and all pass.

| Run | Scenario | Load | Result |
|---|---|---|---|
| `firefox-esr-153.8.0-r0-cosmic-smoke-20261219T091717Z` | page | 18 to 20 | Base, import, install and verify PASS. Firefox alive 120 s. `NAME` PASS (`hatos-smoke.test` through `/etc/hosts`). `font-sans-serif`, `font-serif`, `font-monospace` PASS (DejaVu from the package's fontconfig). `page-request` FAIL (0 page requests; the server logged only the probe's `/diag`). `subresource-request` FAIL (0). `font-page` FAIL (the page reported no text widths). Probe ended with status 0; no kernel exception. The `warm-up` lines printed `status=0` for failed tries (a probe bug, fixed below). |
| `firefox-esr-153.8.0-r0-cosmic-tls-smoke-20261219T093013Z` | tls | about 15 | Not run: QEMU refused the network: `duplicate yank instance` for the two `guestfwd` forwards to guest port 8443. No guest output. |
| `firefox-esr-153.8.0-r0-cosmic-tls-smoke-20261219T093208Z` | tls | about 15 | After the port change (below): base, import, install, alive, `name-resolution`, and the three font checks PASS. `tls-trusted` FAIL (0 handshakes, 0 requests: both server handshakes timed out). `tls-untrusted-refused` PASS, but that was wrong: the timeouts were counted as refusals (fixed below). |
| `firefox-esr-153.8.0-r0-cosmic-tls-smoke-20261219T094445Z` (`--net-capture`) | tls | about 15 to 20 | Same results, with the refusal check now correct: `tls-trusted` FAIL, `tls-untrusted-refused` FAIL (0 refused, 0 completed). `guest-net.pcap` is in the VM directory, `build/firefox/smoke/vm-731469/`. |

The `TLS` runs did not reach Firefox's handshake, so T082's TLS check is still unmeasured. Firefox's page request, which T079's page text check needs, is still unmeasured as well.

#### Harness and probe changes made in this session

- `scripts/smoke-x86-firefox.py`: the untrusted TLS server is on guest port 8444 (`GUEST_TLS_BAD_PORT`), not 8443. QEMU names each `guestfwd` device by its guest port, so two forwards to 8443 on different addresses fail with `duplicate yank instance`. `ProbeScriptTests` has a test that the TLS forwards use distinct ports.
- `scripts/smoke-x86-firefox.py`: `tls-untrusted-refused` counts a refusal only when a handshake failed for a reason other than a timeout. The 2026-12-19 TLS run had both handshakes time out, and the check passed on them.
- `config/firefox/smoke/hatos-firefox-smoke.sh`: `warm_up` reads the fetch's status right after the fetch. Before, `$?` after a failed `if` was 0.
- `scripts/smoke-x86-firefox.py --net-capture` (diagnostic, off by default): writes every frame of the guest's NIC to `guest-net.pcap` in the VM directory, through QEMU's `filter-dump` object (`scripts/hatos-x86-rust-desktop.py` `netdev_arguments(capture=)`). Read it with `tshark`.

#### Name resolution and routes (measured again)

- `busybox route -n` reads no `/proc/net/route`, and `ip route add default` fails with `AF_NETLINK` unsupported (#554). The default route is still not installed.
- `/etc/resolv.conf` takes `nameserver 10.0.2.3` (written by the probe). The DNS query to `10.0.2.3` fails (#556), so the name check uses `/etc/hosts`.

#### The stall after the first connection (measured, not yet a root cause)

`guest-net.pcap` from the `…094445Z` run (`tshark`, `tcp.analysis.retransmission`: 0 frames):

- The guest's ARP and TCP work at the wire level. The first HTTP fetch, `GET` with `Host: hatos-smoke.test:8080`, gets its response (173 bytes), and the server logs that one request (`/diag`).
- Every later connection in the run is accepted by QEMU's slirp (SYN, SYN-ACK), and slirp ACKs the bytes the guest sends: the `GET /diag` requests to `10.0.2.100:8080`, and the TLS ClientHello (sent in two segments, 1460 and 440 bytes, SNI `hatos-smoke.test`) to `10.0.2.100:8443`, and the ClientHellos to `10.0.2.101:8444` (SNI `hatos-untrusted.test`). No response comes back, and the host servers log nothing for them. The TLS servers log `The handshake operation timed out` after their 10 s socket timeout.
- The guest does not retransmit, and no kernel gap line is logged for these connections. The busybox `wget -T 10` timeouts do fire (`wget: download timed out`), so the timer that `setitimer` (K29) provides works. The gap log has no `setitimer` (syscall 38) line in either run.

The pattern is the same in the page run, the TLS runs and the earlier runs (#555): the first guest connection to the forwarded services succeeds and the later ones do not reach the host server. The evidence places the loss between QEMU's `guestfwd` and the host socket, outside the guest kernel and the package. That is a hypothesis about QEMU's `guestfwd`, not a confirmed cause: no host-side accept log exists to show whether the later connections reach the host. A next measurement could log each host accept (for example, a host socket log in the harness), or use another forward method for the test services.

#### Kernel gaps

No kernel gap is on the network path in these runs. The gap log has the usual `ENOSYS` for syscall numbers 221 and 275 (from `cat` at boot and during Firefox's start) and `EINVAL` and `EAGAIN` option gaps from `cat`, `dbus-daemon` and the COSMIC session. None of them is logged in the window of the stall. `setitimer` (38) is not logged.

#### Status (end of the second session; superseded by the third session below)

- T079 stayed open at the end of the second session. The package, the fontconfig template and the licences are in place, and the three fontconfig checks pass. The page's text-width check (`font-page`) had not passed, because Firefox never loaded the page.
- T082 stayed open at the end of the second session. The name lookup passed. The TLS handshakes did not complete, and the untrusted-certificate refusal was unmeasured.

### Third session of 2026-12-19: the gateway, the namespace and the TLS pass

The test servers are no longer `guestfwd` forwards. The guest connects to `10.0.2.2:<port>`, and the
harness's servers listen on the same ports on the host's loopback: 8080 (the page, and the probe's
`/diag`), 8443 (the HTTPS server with a certificate signed by the test CA) and 8444 (the HTTPS server with
a self-signed certificate that nothing trusts). The probe maps `hatos-smoke.test` and
`hatos-untrusted.test` to `10.0.2.2` in `/etc/hosts`. The certificates carry `10.0.2.2` and the names.

Two measured results changed the design. The earlier `10.0.2.2` results came from runs before the isolated network (restrict=on), so they do not show that the host is reachable with it:

- **`restrict=on` refuses the host.** The first design kept `restrict=on`. QEMU's man page says it stops
  the guest from contacting the host, and the run `…101006Z` confirms it: the first fetch to `10.0.2.2:8080`
  got `Connection refused`, and so did every later try. Firefox requested no page.
- **`restrict=off` gives the outside too.** With `restrict=off` the DHCP reply names `10.0.2.2` as the
  router, so the base gets a default route through the host. Run `…102044Z` reached the host and passed
  every check, but its guest capture (`--net-capture`) has 525 IPv4 packets to public addresses (for
  example `151.101.17.91`), and DNS queries for Mozilla and Google names through `10.0.2.3`. That broke
  the isolation the test promised.

The fix that stays: the harness runs itself, and so QEMU and the servers, in `unshare -rn` (a user and a
network namespace with only loopback; `isolation_command` in `scripts/smoke-x86-firefox.py`). QEMU's
`10.0.2.2` is the loopback of that namespace, so the servers are still reached at `10.0.2.2`, and the
namespace has no route out: a connection to a public address fails. Removing the default route in the
guest (`route del default`, tried in run `…103123Z`) does not work: the kernel has no `SIOCDELRT`
(`ioctl 0x890c failed: Not a tty`), and the route stayed, with 552 public packets in that run.

Runs of this session (VM directories under `build/firefox/smoke/`):

| Run | Scenario | Network | Result |
|---|---|---|---|
| `firefox-esr-153.8.0-r0-cosmic-smoke-20261219T101006Z` | page | `restrict=on`, `10.0.2.2:8080` | FAIL: `page-request` 0, `subresource-request` 0, `font-page` FAIL (no report). `NAME` status 1 (`Connection refused`), and every warm-up try status 1. Alive 120 s, base, import, install, start, end and kernel PASS, and the three fontconfig checks PASS. |
| `firefox-esr-153.8.0-r0-cosmic-smoke-20261219T102044Z` | page | `restrict=off` (`--net-capture`) | PASS, every check: `NAME` 0 through the package's libc, `page-request` 1, `subresource-request` 1, `font-page` PASS (`sans-serif` 1402.1, `DejaVu Sans` 1402.1, `serif` 1439.8, `DejaVu Serif` 1439.8, `monospace` 1454.8, `DejaVu Sans Mono` 1454.8, and the missing face 1439.8, which is not the sans-serif width). Isolation FAILED: 525 public IPv4 packets. |
| `firefox-esr-153.8.0-r0-cosmic-smoke-20261219T103123Z` | page | `restrict=off`, `route del default` (`--net-capture`) | PASS, every check (the same numbers as `…102044Z` for `font-page`). The route removal failed: `ioctl 0x890c failed: Not a tty`. Isolation FAILED: 552 public IPv4 packets. |
| `firefox-esr-153.8.0-r0-cosmic-tls-smoke-20261219T104351Z` | tls | `restrict=off`, in the namespace | PASS, every check. `name-resolution` status 0 through the package's libc. `tls-trusted`: 2 handshakes completed, and Firefox requested `/` and `/favicon.ico`. `tls-untrusted-refused`: 1 handshake refused (`TLS_ALERT_BAD_CERTIFICATE`), 0 completed, 0 requests. The probe's outside fetch to `192.0.2.1` (`outside=… status=1`) failed. The run had no capture. |

Status:

- **T082** (the TLS run, `…104351Z`): the name lookup, the trusted handshake and the refusal of the untrusted
  certificate pass, in a run of `just smoke-x86-firefox-tls`. Isolation is measured from the guest only
  (`outside=… status=1`), not by a capture.
- **T079** (the page run, `…103123Z`): the page's `font-page` check passed in a real run, with the fontconfig
  checks. That run used the `route del` probe, before the namespace was added. The final configuration of
  the default scenario has not been run (see the limits).

Nothing was committed. The changes are in the working tree of the branch.

### Limits

- The default scenario has not been run in its final form. The last default run (`…103123Z`) used the namespace-free design (`restrict=off` with the route removal that does not work); the page checks use only `10.0.2.2`, which the TLS run shows works in the namespace, but they are unmeasured with the namespace. The run budget for this session was used up.
- `unshare` (util-linux) and unprivileged user namespaces are required. The harness fails to start without `unshare`. Measured: `user.max_user_namespaces` is 256106, and `/dev/kvm` is world read-write, so KVM works inside the namespace.
- The host ports 8080, 8443 and 8444 on `127.0.0.1` must be free: the harness fails to bind them otherwise.
- The guest's default route stays (the kernel has no `SIOCDELRT`). It leads only to the namespace's missing route, so the outside fails. A kernel `SIOCDELRT` would let the probe remove it.
- The TLS run has no guest capture: the recipe does not pass `--net-capture`, so the isolation of the TLS run is measured by the probe's outside fetch only.
- The TLS server does its handshake on the accept thread (`TlsServer.get_request`), so a client that stalls the handshake holds the accept loop for up to 10 s. No run showed this.
- `smoke-x86-firefox-lifecycle` still uses `PageServer()`'s default address `10.0.2.100`, which is not forwarded by any harness. Its page URL is unchanged by this session and not measured here.
- No CA bundle is added. The package's NSS has the built-in roots module `libnssckbi`, with about 167 roots, measured with `certutil`. Whether a CA bundle is needed is decided by the TLS run.
- The isolated smoke namespace now runs a local UDP `DnsServer` on `127.0.0.1:53` (guest `10.0.2.2:53`),
  answering `A` queries for `hatos-smoke.test` and `hatos-untrusted.test` with `10.0.2.2` (`NOERROR` empty
  for `AAAA`, `NXDOMAIN` for other names). The probe points `/etc/resolv.conf` at `10.0.2.2` without adding
  `/etc/hosts` entries for the test names and checks resolution via `via=package-libc-dns` (#556).
- `/proc/net/route` is now exposed by the Rust kernel from its DHCP IPv4 stack, so `busybox route -n` displays the DHCP default route and connected subnet route and the probe reports `FIREFOX SMOKE NET route=default via=10.0.2.2 status=0` (#554; verified on both `igb` and `virtio` via `just smoke-x86-rust-net`).
