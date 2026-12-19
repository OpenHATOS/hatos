# Firefox package recipe

Status: **the signed Hat Rack package and offline catalog are built, and the guest smoke test
(`just smoke-x86-firefox`, T061) passed in full on the re-pinned package on 2026-12-18.** Firefox
starts and stays alive, loads the smoke page and its script, and its content processes start (see
[docs/firefox.md](../../docs/firefox.md#guest-smoke-t061)). This directory holds the recipe for the Firefox Hat Rack package described in
[specs/001-firefox-on-hatos](../../specs/001-firefox-on-hatos/plan.md) (Increment 1). No file here
is built into a shipped system image. `just build-firefox-package` builds the payload, the package
and the catalog under `build/firefox/`. `just build-firefox-throwaway` and `just firefox-gaps` use
the files in `throwaway/` to build and measure a test-only image (T015), and
`just firefox-relocate-linux` runs the payload from a store layout (T016). `just firefox-lock-check`
checks that every pinned archive is still served (#513). `just smoke-x86-firefox`
(T061) installs the package with rack in a smoke image and starts it headless. The crash and lifecycle
smoke recipes are still stubs that fail with "not implemented" (see the justfile). See
[docs/firefox.md](../../docs/firefox.md).

## Origin

- **Upstream**: Mozilla Firefox ESR 153.8.0, as packaged by Alpine Linux 3.25 in the
  `firefox-esr` package (153.8.0-r0, community repository), with its complete private library set.
- **Distributor**: Alpine Linux. HATOS takes Alpine's binary unmodified. The lock pins each
  archive's repository URL and SHA-256, and the payload build fails if an archive differs.
- **Base image**: `docker.io/library/alpine@sha256:9a02d613f3a6d99870f9a9dd74a8cd2fe7cd1e61ff8d0b44381464e26b8b8d0d`
  (Alpine 3.25.0). The Containerfile pins it by digest.
- **Scope**: this is third-party, unmodified C and C++ in an optional package outside the
  base image. Constitution v1.2.0, Principle IV, permits it when an ADR records the
  decision and a tracking issue lists the added C and C++. See
  [ADR 0002](../../docs/adr/0002-linux-compatibility-before-c-and-c-reduction-naming-and-provenance.md)
  and the tracking issue below.

## Fonts (T079)

The package adds four Alpine packages to the lock: `font-dejavu` 2.37-r6 (the DejaVu faces Firefox's generic families map to), and the fontconfig helpers `encodings` 1.1.0-r0, `libfontenc` 1.1.10-r0 and `mkfontscale` 1.2.4-r0. Licences: `config/licenses/spdx/Bitstream-Vera.txt` (the DejaVu licence text) and the per-package files in `config/licenses/firefox/`. The lock now has 127 packages.

## Files

| File | Purpose | Status |
|---|---|---|
| `packages.lock` | Every package (127) with version, repository URL, SHA-256 and licence; every file and link with its payload path, mode and owner; `runtime=yes` for entries not reached by link dependencies | Written (T013) |
| `Containerfile` | Pinned Alpine stage that builds the payload from the lock | Written (T013) |
| `payload-tree.sh` | Fetches, checks and unpacks each archive, then copies the locked files; links become copies | Written (T014) |
| `hatos-fonts.conf` | fontconfig template in `etc/fonts/`. The launcher fills in `@PAYLOAD@` with the package root and writes a copy into the user's cache at each start; `FONTCONFIG_FILE` points at that copy. Maps `sans-serif`, `serif` and `monospace` to the DejaVu faces in the package (T079) | Written (T079) |
| `launcher.rs` | Static launcher `bin/firefox`: checks the run-time files, writes the per-start fontconfig copy, sets `LD_LIBRARY_PATH`, the schema, ICU and data paths and `FONTCONFIG_FILE`, then `exec`s `firefox-esr/firefox-esr` directly. The kernel finds the package's loader beside the binary ([ADR 0008](../../docs/adr/0008-interpreter-lookup-beside-the-program-for-relocated-packages.md), K24), so `/proc/self/exe` is the binary for content processes (#491). Reports a clear message when Firefox cannot start | Written (T057); direct exec (#491); unit tests run by the build |
| `alsa-hatos-pcm.c` | alsa-lib I/O plug-in that writes to `/dev/hatos-pcm` | Planned (T078) |
| `hatos-prefs.js` | HATOS defaults, each with a reason; installed as `browser/defaults/preferences/hatos.js` | Written (T058) |
| `hatos-firefox.desktop` | Launcher entry, installed as `share/applications/hatos-firefox.desktop`; it has no `Exec` line, because Hat Rack writes `/bin/rack launch firefox` (see [docs/firefox.md](../../docs/firefox.md#launcher-entry)). Alpine's entry is removed from the payload | Written (T093) |
| `manifest.json.in` | Hat Rack manifest template, filled in by the build | Written (T059) |
| `UPDATING.md` | Manual update procedure (within 14 days of an Alpine security update) | Planned (T098) |
| `smoke/hatos-firefox-smoke.sh`, `smoke/firefox-smoke.service` | SMOKE (T061) guest probe: base check, `rack import`, `install`, `verify`, `run firefox --headless` against the test page, and an alive check. Added to the smoke image only; never shipped | Written (T061); the run fails (see docs/firefox.md) |
| `throwaway/hatos-firefox-probe.sh`, `throwaway/firefox-probe.service` | THROWAWAY probe for the gap run: runs `firefox-esr --headless` for 60 seconds and prints `FIREFOX PROBE START` and `FIREFOX PROBE END status=N`. Added to a test image only; never shipped | Written (T015) |

## Build

```sh
just build-firefox-package
```

This needs `podman`, `jq`, `wget`, `openssl`, `rustc` and `cargo` (with the musl target). It
writes the payload, the launcher, the Hat Rack package `build/firefox/package/`, and the signed
catalog `build/firefox/catalog/`. It checks the Firefox binary against the pinned Alpine archive
and verifies the package in an Alpine container. The steps, the outputs and the limits are in
[docs/firefox.md](../../docs/firefox.md#build-the-package).

## Regenerate the lock

`packages.lock` is generated, not edited. It is generated inside the pinned base image, so
apk resolves against Alpine's signed index:

```sh
podman run --rm -v "$PWD/scripts:/gen:ro,Z" \
  docker.io/library/alpine@sha256:9a02d613f3a6d99870f9a9dd74a8cd2fe7cd1e61ff8d0b44381464e26b8b8d0d \
  sh -c 'apk add --no-cache python3 binutils >/dev/null && python3 -I /gen/firefox_lock.py' \
  > config/firefox/packages.lock
```

The generator's statistics go to standard error. Review the diff before committing a new lock.
An update means a new firefox-esr version, so the lock changes with it.

Alpine can also rebuild a pinned package under a new revision (the `-rN` suffix) and then stop
serving the old archive. That is a re-pin, not a new firefox-esr: the lock changes only the
packages whose archives moved. The `,Z` mount option above is needed on SELinux hosts such as Fedora (issue #513).

On 2026-12-18 `just firefox-lock-check` reported five archives as 404: busybox, busybox-binsh and
ssl_client at 1.38.0-r9, libtasn1 at 4.21.0-r0 and sqlite-libs at 3.54.1-r0. The lock was
regenerated with the command above. Those five packages now pin busybox, busybox-binsh and
ssl_client at 1.38.0-r13, libtasn1 at 4.21.0-r1 and sqlite-libs at 3.54.1-r1. The package set,
every file and link record, and firefox-esr 153.8.0-r0 did not change. The licence records in
`config/licenses/firefox-packages.spdx` were updated to match.

## Check that the pins are served

Alpine stops serving an archive once a later build replaces it, and the build then fails with a
404 from `wget` (issue #513). `just firefox-lock-check` sends a HEAD request for each pinned archive,
at `REPOSITORY/x86_64/NAME-VERSION.apk`, and exits 1 if any answers with something other than 2xx
or cannot be reached. It reports each one on standard error:

```sh
just firefox-lock-check
```

It needs network access, so it is not part of `just check`. Run it before
`just build-firefox-package`, and after the lock or the mirror changes. Its unit tests,
`tests/test_firefox_lock_check.py`, mock the HTTP layer and run in `just check-python`. The check
confirms that each archive is served, not its SHA-256: the build checks the digest of every
archive it downloads, and fails if one differs.

## Licence set

Alpine records the `firefox-esr` package as
`GPL-3.0-only AND LGPL-2.1-only AND LGPL-3.0-only AND MPL-2.0`. The lock records each
package's own licence, as apk reports it. Each library in the private set needs its own file
in [config/licenses/](../licenses/). `firefox-packages.spdx` there holds one record per locked
package, with its SPDX expression, and the build fails if a locked package has no record (T045).
`config/licenses/firefox/` holds one licence file per locked package (T097), written by
`just firefox-licences` from the lock and the standard SPDX texts in `config/licenses/spdx/`. The
build copies them to `share/licenses/firefox-packages/` in the package, and the payload gate
refuses a payload without one. They are not the upstream copyright notices, which the Alpine
packages do not carry (issue [#535](https://github.com/OpenHATOS/hatos/issues/535)).

## Updating

The update procedure for a Firefox security release, with the commands, is in
[UPDATING.md](UPDATING.md) (FR-017, SC-010).

## Not part of the base payload

Firefox is not in the base image or the boot archive. It is installed as a Hat Rack
package on the persistent data volume (research R14). Nothing in this directory is added
to `config/cosmic-vm/` or the base image. Firefox's C and C++ are not in the HATOS guest
crates, so `just check-no-c` keeps its current scope.

## Tracking issue

The C and C++ this feature adds are listed in
[the tracking issue, #452](https://github.com/OpenHATOS/hatos/issues/452).
