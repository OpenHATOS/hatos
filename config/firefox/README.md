# Firefox package recipe

Status: **planned, not built.** This directory holds the recipe for the Firefox Hat Rack
package described in
[specs/001-firefox-on-hatos](../../specs/001-firefox-on-hatos/plan.md) (Increment 1). No
file here is built into a system image yet. The `just` recipes that will use it are
stubs that fail with "not implemented" (see the justfile).

## Origin

- **Upstream**: Mozilla Firefox ESR 153.8.0, as packaged by Alpine Linux 3.25 in the
  `firefox-esr` package, with its complete private library set.
- **Distributor**: Alpine Linux. HATOS takes Alpine's binary unmodified, so the package
  build checks the binary's checksum against the pinned Alpine package before it
  publishes anything under the Firefox name.
- **Pinning**: the exact versions and checksums will be in `packages.lock`, which is not
  written yet (task T013).
- **Scope**: this is third-party, unmodified C and C++ in an optional package outside the
  base image. Constitution v1.2.0, Principle IV, permits it when an ADR records the
  decision and a tracking issue lists the added C and C++. See
  [ADR 0002](../../docs/adr/0002-linux-compatibility-before-c-and-c-reduction-naming-and-provenance.md)
  and the tracking issue below.

## Licence set

Alpine records the `firefox-esr` package as
`GPL-3.0-only AND LGPL-2.1-only AND LGPL-3.0-only AND MPL-2.0`. Each library in the
private set needs its own file in [config/licenses/](../licenses/), and the package
build fails if one is missing.

## Not part of the base payload

Firefox is not in the base image or the boot archive. It is installed as a Hat Rack
package on the persistent data volume (research R14). Nothing in this directory is added
to `config/cosmic-vm/` or the base image. Firefox's C and C++ are not in the HATOS guest
crates, so `just check-no-c` keeps its current scope.

## Tracking issue

The C and C++ this feature adds are listed in
[the tracking issue, #452](https://github.com/OpenHATOS/hatos/issues/452).

## Planned contents

| File | Purpose |
|---|---|
| `Containerfile` | Pinned Alpine stage that builds the payload |
| `packages.lock` | Exact package versions and checksums |
| `launcher.rs` | Static launcher that sets the library, schema, font and data paths |
| `alsa-hatos-pcm.c` | alsa-lib I/O plug-in that writes to `/dev/hatos-pcm` |
| `hatos-prefs.js` | HATOS defaults, each with a reason |
| `manifest.json.in` | Hat Rack manifest template |
| `UPDATING.md` | Manual update procedure (within 14 days of an Alpine security update) |
