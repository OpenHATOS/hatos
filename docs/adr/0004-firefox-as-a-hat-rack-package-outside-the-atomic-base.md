---
number: 4
title: Firefox as a Hat Rack package outside the atomic base
status: proposed
date: 2026-12-15
---

# Firefox as a Hat Rack package outside the atomic base

## Context and Problem Statement

Firefox ESR, with the private library set it needs from Alpine, is about 537 MiB decoded and 203 MiB gzipped, in 1,739 payload entries: 1,513 files and 226 directories (research R14, measured 2026-12-15). Hat Rack stores only the files, plus the manifest. Hat Rack v1 allowed 256 MiB decoded, 64 MiB gzipped and 4,096 entries, and it refused third-party packages and any path character outside letters, digits, dots, underscores and hyphens. The base image is immutable and updated as a whole (FR-024), so putting a browser in it would couple browser updates to base releases and would enlarge every base update.

Where does Firefox live, and which Hat Rack format changes does that need?

## Decision Drivers

* Firefox must not be part of the atomic base image or its boot archive (FR-024). A base update must not change what Firefox links against (FR-024a).
* Installation, signature checks, rollback and removal must use one existing mechanism (FR-009a, research R14).
* The browser profile must survive removal and rollback of the package (FR-005, Browser profile).
* The v1 format must stay a strict, fail-closed format: a package is refused when a field is unknown or a value is out of range.
* A change to the format must be as small as the measured package allows, and must not add a new trust boundary.

## Considered Options

* Firefox in the base image.
* A Hat Rack package outside the base, with the v1 limits raised and third-party packages allowed (chosen).
* A separate system-extension image for Firefox.
* Unpack Firefox under `/usr/local`, outside Hat Rack.
* A Firefox package that depends on the base's libraries.

## Decision Outcome

Chosen option: "a Hat Rack package outside the base", because it is the only option that keeps Firefox out of the base and still gives signed catalogs, generations and rollback through the mechanism HATOS already has. The format changes are these, and each one is a constant or a field in `docs/hat-rack-format.md`:

1. **Limits.** A package may have 256 MiB of gzip bytes (was 64 MiB), 768 MiB of decoded bytes (was 256 MiB), 8,192 tar entries including `manifest.json` (was 4,096), and a manifest of 1 MiB (was 256 KiB). The measured Firefox package uses 203.2 MiB, 537.0 MiB, 1,739 entries and 1,513 manifest records, so the new limits leave 26 % headroom in gzip bytes and 43 % in decoded bytes. A catalog still holds up to 256 releases, and an offline bundle still holds 1 GiB.
2. **Path characters.** Payload path components may contain `+`. Six Firefox paths need it, such as `lib/libstdc++.so.6`. No other character is added.
3. **Third-party packages.** A manifest may carry `origin` with `kind` set to `third-party`, and it must then carry `name`, `version` and `source`. It must also list `license_files`, each a payload file. A manifest without `origin` is first-party, as in v1, and may list `license_files` too. The manifest keeps `schema_version` 1. A v1 reader refuses a package that uses these fields, which is the fail-closed behaviour the format already has.
4. **Symbolic links stay out.** The package carries each link as a copy of the file it resolves to, and the build records the link in `packages.lock`. Hat Rack continues to reject link entries in the archive and in the installed tree.

The copy approach is chosen over relative symbolic links with validation for three reasons. First, the copies add about 116 MB of decoded bytes, which the raised limits absorb, so the cost is within the budget. Second, accepting links would put a new kind of entry in the signed archive and in the installed tree. Extraction would have to refuse every target that leaves the payload, and that check would have to hold against races during installation. That is a new trust boundary and needs its own fuzzing and an ADR of its own. Third, the copy approach keeps the extractor and `verify` unchanged.

### Consequences

* Good, because the base image, its A/B updater and its release process do not change for Firefox (FR-024, FR-024b).
* Good, because Firefox is installed, verified, rolled back and removed with the commands and the trust model that already exist.
* Good, because the new fields are fail-closed: the host publisher refuses a third-party package without its origin or its licence file, and the guest refuses it when the package is installed.
* Good, because the symbolic-link decision adds no link handling to the extractor.
* Bad, because a Firefox package takes about 213 MB of the data volume and about 537 MiB once extracted, plus the profile. The copies of linked files are part of that size.
* Bad, because v1 readers that do not know `origin` and `license_files` refuse the new packages. Every host and guest that imports Firefox must run this version of Hat Rack.
* Bad, because the 1 GiB offline bundle limit holds about four packages of Firefox's size. A catalog with several large packages must be split across bundles.
* Bad, because the copy approach doubles the linked libraries in the package (about 116 MB), and a future update rebuilds all of them.

### Confirmation

* `cargo test --locked -p hatos-rack` covers the raised limits (a package with 4,200 entries and a manifest above 256 KiB extracts), the `+` path character, the third-party origin and licence rules, and the 256 MiB release size.
* `python3 -m unittest discover -s tests` covers the same rules in `scripts/rack-pack.py` and `scripts/rack-catalog.py`, and the build gate in `scripts/build-firefox-package.sh` through `tests/test_firefox_package.py`.
* `just build-firefox-package` imports, installs and verifies the signed package in a clean Alpine container, with the musl `rack` binary.
* The QEMU smoke `just smoke-x86-firefox` (task T061) is the guest-side confirmation. It is not yet implemented.

## Pros and Cons of the Options

### Firefox in the base image

Firefox would be built into the immutable base and updated with it.

* Good, because the browser needs no separate install step.
* Bad, because every base update would change the browser, and a browser security fix would wait for a base release (FR-024).
* Bad, because the base would grow by about 537 MiB, and every base update would carry those bytes.

### A Hat Rack package outside the base, with raised limits and third-party packages (chosen)

* Good, because the base stays the same, and the browser has its own signed release line (FR-017).
* Good, because the change to the format is small and measured.
* Neutral, because the format now has third-party packages, which need licence records.
* Bad, because v1 readers must be updated before they can import Firefox.

### A separate system-extension image

* Good, because it could be updated independently of the base.
* Bad, because it is a new mechanism for one application, with no rollback path of its own, and it needs its own trust model.

### Unpack under `/usr/local`

* Good, because it survives base updates without any format change.
* Bad, because there is no signature, no rollback and no launcher integration. It would be a second installer beside Hat Rack.

### A package that depends on the base's libraries

* Good, because the package would be smaller.
* Bad, because Hat Rack packages do not supply shared runtime dependencies, and a base update could break Firefox silently (FR-024a).

## More Information

* Research: `specs/001-firefox-on-hatos/research.md`, R14 (the measurements and the layout), R7 (the pinned Alpine build), R8 (provenance).
* Format: `docs/hat-rack-format.md`, section "V1 format limits" and "Package archive".
* The payload gate and build: `scripts/firefox_payload_check.py`, `scripts/build-firefox-package.sh`.
* The loader copy beside `libxul.so` and the run-time file list are part of the launcher decision in `config/firefox/launcher.rs`. The launcher relies on the package's own loader; the alternative of relying on a base loader at `/lib/ld-musl-x86_64.so.1` is not taken, which keeps Firefox independent of the base (FR-024a). This choice is open for maintainer review.
* Related decisions: [ADR 0002](0002-linux-compatibility-before-c-and-c-reduction-naming-and-provenance.md) (third-party C and C++ and their provenance), [ADR 0003](0003-x86-64-fault-delivery-and-the-linux-signal-frame-abi.md) (fault delivery, which Firefox needs).
