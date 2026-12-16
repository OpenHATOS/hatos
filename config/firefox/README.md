# Firefox package recipe

Status: **the signed Hat Rack package and offline catalog are built. The guest smoke test
(`just smoke-x86-firefox`, T061) runs the package in the COSMIC VM; it does not pass yet. Firefox
starts and stays alive, and its content processes start (#491), but the IPC channels between its
processes fail, so no page is loaded (see [docs/firefox.md](../../docs/firefox.md#guest-smoke-t061)).** This directory holds the recipe for the Firefox Hat Rack package described in
[specs/001-firefox-on-hatos](../../specs/001-firefox-on-hatos/plan.md) (Increment 1). No file here
is built into a shipped system image. `just build-firefox-package` builds the payload, the package
and the catalog under `build/firefox/`. `just build-firefox-throwaway` and `just firefox-gaps` use
the files in `throwaway/` to build and measure a test-only image (T015), and
`just firefox-relocate-linux` runs the payload from a store layout (T016). `just smoke-x86-firefox`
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

## Files

| File | Purpose | Status |
|---|---|---|
| `packages.lock` | Every package (123) with version, repository URL, SHA-256 and licence; every file and link with its payload path, mode and owner; `runtime=yes` for entries not reached by link dependencies | Written (T013) |
| `Containerfile` | Pinned Alpine stage that builds the payload from the lock | Written (T013) |
| `payload-tree.sh` | Fetches, checks and unpacks each archive, then copies the locked files; links become copies | Written (T014) |
| `launcher.rs` | Static launcher `bin/firefox`: checks the run-time files, sets `LD_LIBRARY_PATH`, the schema, font, ICU and data paths, then `exec`s `firefox-esr/firefox-esr` directly. The kernel finds the package's loader beside the binary ([ADR 0008](../../docs/adr/0008-interpreter-lookup-beside-the-program-for-relocated-packages.md), K24), so `/proc/self/exe` is the binary for content processes (#491). Reports a clear message when Firefox cannot start | Written (T057); direct exec (#491); unit tests run by the build |
| `alsa-hatos-pcm.c` | alsa-lib I/O plug-in that writes to `/dev/hatos-pcm` | Planned (T078) |
| `hatos-prefs.js` | HATOS defaults, each with a reason; installed as `browser/defaults/preferences/hatos.js` | Written (T058) |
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

## Licence set

Alpine records the `firefox-esr` package as
`GPL-3.0-only AND LGPL-2.1-only AND LGPL-3.0-only AND MPL-2.0`. The lock records each
package's own licence, as apk reports it. Each library in the private set needs its own file
in [config/licenses/](../licenses/). `firefox-packages.spdx` there holds one record per locked
package, with its SPDX expression, and the build fails if a locked package has no record (T045).
The full licence texts are not shipped yet (T097).

## Not part of the base payload

Firefox is not in the base image or the boot archive. It is installed as a Hat Rack
package on the persistent data volume (research R14). Nothing in this directory is added
to `config/cosmic-vm/` or the base image. Firefox's C and C++ are not in the HATOS guest
crates, so `just check-no-c` keeps its current scope.

## Tracking issue

The C and C++ this feature adds are listed in
[the tracking issue, #452](https://github.com/OpenHATOS/hatos/issues/452).
