# Updating the Firefox package

How a maintainer publishes a new Firefox package after Alpine releases a security fix for
`firefox-esr` (FR-017, SC-010). The update needs no new base image. Updates follow Alpine's
releases, which can trail Mozilla's (FR-017a; [docs/firefox.md](../../docs/firefox.md#update)).

**Deadline:** the updated package is published within 14 days of Alpine's security release.
The procedure should take under two hours (SC-010).

**Status:** the steps below run today, except the last one. Step 4 can sign with a YubiKey PIV
slot ([Release signing](../../docs/firefox.md#release-signing)), but no release key has been
generated, and the catalog has no publish destination, so the publish step is blocked
([#532](https://github.com/OpenHATOS/hatos/issues/532)). Until it is, the update ends with the
signed catalog and its release record attached to the pull request.

## 1. Notice the release

Alpine lists firefox-esr fixes in its security database. Check the community feed for the
pinned release, and note the date of the fix as the start of the 14 days:

```sh
wget -q -O - https://secdb.alpinelinux.org/v3.25/community.json | jq '.packages[] | select(.pkg.name == "firefox-esr")'
```

## 2. Regenerate the lock

Run `scripts/firefox_lock.py` in the pinned Alpine image. It resolves firefox-esr against the
signed index and records every package, file and SHA-256 (about a minute, with network access).
Write to a temporary file, so a failed run does not leave `packages.lock` empty. The `,Z` on the
mount is needed on SELinux hosts such as Fedora (issue [#513](https://github.com/OpenHATOS/hatos/issues/513)).

```sh
mkdir -p build/firefox
podman run --rm -v "$PWD/scripts:/gen:ro,Z" docker.io/library/alpine@sha256:9a02d613f3a6d99870f9a9dd74a8cd2fe7cd1e61ff8d0b44381464e26b8b8d0d \
  sh -c 'apk add --no-cache python3 binutils >/dev/null && python3 -I /gen/firefox_lock.py' \
  > build/firefox/packages.lock.new
mv build/firefox/packages.lock.new config/firefox/packages.lock
```

Check the diff. The version of `firefox-esr` and any package added or removed should be the only
changes you expect. Then update the licence records and the per-package licence files from the
new lock:

```sh
just firefox-licences
```

This rewrites `config/licenses/firefox-packages.spdx` and `config/licenses/firefox/`. A package
with a licence that has no file in `config/licenses/spdx/` is marked missing in its licence file,
and the upstream text must then be added (issue [#535](https://github.com/OpenHATOS/hatos/issues/535)).

## 3. Check that every pinned archive is served

```sh
just firefox-lock-check
```

It sends a HEAD request for each of the 123 archives and exits 1 if any returns 404 or fails.
Do not continue past a 404: regenerate the lock from step 2.

## 4. Build the package and the catalog

```sh
just build-firefox-package
```

The build fetches the pinned archive (or reads it from `build/firefox/apk`), checks its SHA-256,
builds the payload with podman, runs the payload gate, packages it, signs the catalog, and
imports, installs and verifies it in the pinned Alpine container. It writes
`build/firefox/release.json` with the digests for the release record. Run it a second time and
compare the outputs, to confirm the build is reproducible (FR-024c, SC-008). With a PIV slot the
package stays the same, but the catalog may differ because ECDSA signatures can differ on each run,
so compare the package and `catalog.json`, and let the verification step check the signature:

```sh
scratch=$(mktemp -d)
cp build/firefox/package/*.tar.gz "$scratch/first-package.tar.gz"
cp build/firefox/catalog/hatos-firefox.tar "$scratch/first-catalog.tar"
just build-firefox-package
cmp "$scratch/first-package.tar.gz" build/firefox/package/*.tar.gz
cmp "$scratch/first-catalog.tar" build/firefox/catalog/hatos-firefox.tar
```

The signer is a development key, `build/firefox/keys/publisher-ed25519.pem`, unless
`HATOS_FIREFOX_PIV_SLOT` or `HATOS_FIREFOX_SIGNING_KEY` is set. A development key is not a
release key (issue #532). For a release, sign with the YubiKey in the next section.

## 4a. Sign the release with the YubiKey

Use this for a release instead of the development key. The slot, touch and PIN policy, and the
reasons, are in [docs/firefox.md](../../docs/firefox.md#release-signing).

First time only, on the workstation with the token inserted (no script runs this; the maintainer
runs it):

```text
ykman piv keys generate --algorithm eccp256 --pin-policy always --touch-policy always 9c build/firefox/keys/piv-9c-public.pem
```

`ykman` asks for the management key and the PIN. Generating in 9c replaces the key already there,
and catalogs signed with the old key then fail against a trust file that names the new one. Do
this only with a plan for the devices' trust files.

For each release, run this in place of the plain build above, after steps 1 to 3. `yubico-piv-tool` asks for the PIN at the terminal, and
the token waits for a touch:

```sh
HATOS_FIREFOX_PIV_SLOT=9c \
HATOS_FIREFOX_PIV_CERTIFICATE=build/firefox/keys/piv-9c-public.pem \
just build-firefox-package
```

The build writes `build/firefox/catalog/trust.json` with the key as `p256_public_key`. Give the
devices a trust file with the same key, printed by:

```sh
python3 scripts/rack_piv.py public-key --certificate build/firefox/keys/piv-9c-public.pem
```

The tool needs `yubico-piv-tool` installed. The build checks each signature with OpenSSL before it
writes the catalog, so a wrong slot or hashing mode stops the build.

## 5. Run the checks

```sh
just check-python
```

This runs the Python suite, including the payload gate, the licence records and the
byte-identity test for two builds. Run `just check` before opening the pull request (CI runs it
too), and `just check-adr` if you touched an ADR.

## 6. Run the guest smoke

```sh
just smoke-x86-firefox
```

It runs the package in the COSMIC VM on the Rust kernel and needs KVM and OVMF. It writes
`build/firefox/smoke/<run>/`. The lifecycle smoke `just smoke-x86-firefox-lifecycle` (T095) covers the update, roll back and base-update
path in QEMU; it passed on 2026-12-19 (22 of 22 checks, one run).

## 7. Record the release

Copy the figures from `build/firefox/release.json` into the pull request and into the Status
section of [docs/firefox.md](../../docs/firefox.md): the Firefox version, the Alpine APK
SHA-256, the package SHA-256 and size, the catalog SHA-256 and size, and the package date
(`origin.built`). Also record the date the Alpine fix was published and the date the package was
built, so the 14-day deadline can be checked.

## 8. Publish the catalog

**Blocked** until a publish destination exists and the release key is generated
([#532](https://github.com/OpenHATOS/hatos/issues/532)). When they do, publish both
`build/firefox/package/*.tar.gz` and `build/firefox/catalog/hatos-firefox.tar`, with the release
record, and record the published location in the pull request. Until then, state in the pull
request that the package is built but not published, and name the date it must be published by.

## Rollback

Hat Rack keeps the previous generation, so a device can return to the earlier Firefox with
`rack rollback` ([docs/hat-rack-format.md](../../docs/hat-rack-format.md)). The base image is not changed by a rollback. Do not publish a
package that failed step 4 or step 6.
