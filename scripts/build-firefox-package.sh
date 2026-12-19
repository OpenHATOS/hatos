#!/usr/bin/env bash
# Build the Firefox Hat Rack package and its signed offline catalog
# (specs/001-firefox-on-hatos: T014, T045, T055 to T060).
#
# Steps, in order. Each stops the build on failure, and nothing is packaged before the payload gate:
#   1. Payload tree: podman builds config/firefox/Containerfile from packages.lock, or
#      HATOS_FIREFOX_PAYLOAD_TREE is copied in (tests use this).
#   2. HATOS files: the loader copy beside libxul.so, the defaults file, the licence records (the
#      index and one file per package from config/licenses/firefox/), and the launcher entry that
#      replaces Alpine's (config/firefox/hatos-firefox.desktop).
#   3. Payload gate (scripts/firefox_payload_check.py): every binary's libraries are in the
#      payload, every locked package has a licence record and a licence file, and the run-time
#      file list is written.
#   4. Firefox binary (T060): the pinned firefox-esr archive is fetched (or read from the cache),
#      its SHA-256 is checked against packages.lock, and the payload's binary must match the
#      file inside it. The archive's build date is recorded as origin.built (T099).
#   5. Launcher (T057): config/firefox/launcher.rs, built static for musl after its unit tests pass.
#   6. Package: scripts/rack-pack.py, from config/firefox/manifest.json.in.
#   7. Catalog: scripts/rack-catalog.py, signed with a YubiKey PIV slot (NIST P-256, see
#      scripts/rack_piv.py) when HATOS_FIREFOX_PIV_SLOT is set, otherwise with an Ed25519 key. If
#      no key is given, a development key is created under build/firefox/keys; it is not a release key.
#   8. Verification: in the pinned Alpine container, rack imports the catalog, installs the
#      package and verifies it. The host is not used: it has its own /usr/bin/firefox.
#
# Environment (for tests and reruns):
#   HATOS_FIREFOX_BUILD_DIR      output directory (default build/firefox)
#   HATOS_FIREFOX_PAYLOAD_TREE   use this tree instead of podman
#   HATOS_FIREFOX_LOCK           lock file (default config/firefox/packages.lock)
#   HATOS_FIREFOX_LICENCES       licence records (default config/licenses/firefox-packages.spdx)
#   HATOS_FIREFOX_SIGNING_KEY    Ed25519 PEM key for the catalog
#   HATOS_FIREFOX_PIV_SLOT       sign with this PIV slot (9a, 9c, 9d or 9e) instead of an Ed25519 key
#   HATOS_FIREFOX_PIV_CERTIFICATE PEM certificate or public key of that slot (required with the slot)
#   HATOS_FIREFOX_EXPIRES        catalog expiry, Unix seconds (default 2028-01-01T00:00:00Z)
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

build_dir=${HATOS_FIREFOX_BUILD_DIR:-build/firefox}
lock=${HATOS_FIREFOX_LOCK:-config/firefox/packages.lock}
licences=${HATOS_FIREFOX_LICENCES:-config/licenses/firefox-packages.spdx}
payload="$build_dir/payload"
package_dir="$build_dir/package"
catalog_dir="$build_dir/catalog"
keys_dir="$build_dir/keys"
apk_dir="$build_dir/apk"
launcher_dir="$build_dir/launcher"
image=localhost/hatos-firefox-payload:build
expires=${HATOS_FIREFOX_EXPIRES:-1830297600}
trust_floor=1767225600

fail() {
    echo "build-firefox-package: $*" >&2
    exit 1
}

for tool in jq sha256sum openssl python3; do
    command -v "$tool" >/dev/null 2>&1 || fail "$tool is required"
done

# The pinned archive, from the lock: "package NAME VERSION REPOSITORY DIGEST LICENCE".
firefox_line=$(awk '$1 == "package" && $2 == "firefox-esr" { print; exit }' "$lock")
[[ -n "$firefox_line" ]] || fail "$lock has no firefox-esr record"
read -r _ apk_name apk_version apk_repo apk_digest apk_licence <<<"$firefox_line"
apk_file="$apk_name-$apk_version.apk"

# 1. Payload tree.
rm -rf "$payload"
mkdir -p "$payload"
if [[ -n "${HATOS_FIREFOX_PAYLOAD_TREE:-}" ]]; then
    cp -a "$HATOS_FIREFOX_PAYLOAD_TREE/." "$payload/"
else
    command -v podman >/dev/null 2>&1 || fail "podman is required"
    podman build --file config/firefox/Containerfile --tag "$image" config/firefox
    container=$(podman create "$image")
    trap 'podman rm -f "$container" >/dev/null 2>&1 || true' EXIT
    podman cp "$container:/hatos/payload/." "$payload/"
fi

# 2. HATOS files. The musl loader is copied beside libxul.so: Firefox finds libxul.so through
# /proc/self/exe, which under a loader is the loader (research R14, item 4).
[[ -f "$payload/lib/ld-musl-x86_64.so.1" ]] || fail "the payload lacks lib/ld-musl-x86_64.so.1"
cp -p "$payload/lib/ld-musl-x86_64.so.1" "$payload/firefox-esr/ld-musl-x86_64.so.1"
install -D -m 0644 config/firefox/hatos-prefs.js "$payload/firefox-esr/browser/defaults/preferences/hatos.js"
install -D -m 0644 "$licences" "$payload/share/licenses/packages.spdx"
# The per-package licence files (T097, FR-026): one for each locked package, checked by the gate in step 3.
install -d "$payload/share/licenses/firefox-packages"
install -m 0644 -t "$payload/share/licenses/firefox-packages" config/licenses/firefox/*.txt
# The launcher entry (FR-009, T093). Alpine's entry runs firefox-esr, which this package does not run,
# and Hat Rack refuses an entry that names a command. Rack writes the launch line itself.
rm -f "$payload/share/applications/org.mozilla.firefox-esr.desktop"
install -D -m 0644 config/firefox/hatos-firefox.desktop "$payload/share/applications/hatos-firefox.desktop"

# 3. Payload gate. It writes the files the launcher needs at run time.
python3 scripts/firefox_payload_check.py --payload "$payload" --lock "$lock" \
    --licences "$licences" --required-out "$build_dir/required-files.txt" \
    || fail "the payload does not pass the gate"
install -D -m 0644 "$build_dir/required-files.txt" "$payload/share/hatos/required-files.txt"

# 4. The Firefox binary matches the pinned archive (FR-025, T060).
mkdir -p "$apk_dir"
apk="$apk_dir/$apk_file"
if ! echo "$apk_digest  $apk" | sha256sum -c --status 2>/dev/null; then
    command -v wget >/dev/null 2>&1 || fail "wget is required to fetch $apk_file"
    wget -q -O "$apk.part" "$apk_repo/x86_64/$apk_file" || fail "cannot fetch $apk_repo/x86_64/$apk_file"
    mv "$apk.part" "$apk"
fi
echo "$apk_digest  $apk" | sha256sum -c --status \
    || { rm -f "$apk"; fail "$apk_file does not match its SHA-256 in $lock"; }
extract="$apk_dir/extract"
rm -rf "$extract"
mkdir -p "$extract"
tar -xzf "$apk" -C "$extract" usr/lib/firefox-esr/firefox-esr \
    || fail "$apk_file has no usr/lib/firefox-esr/firefox-esr"
upstream_binary="$extract/usr/lib/firefox-esr/firefox-esr"
cmp -s "$upstream_binary" "$payload/firefox-esr/firefox-esr" \
    || fail "the payload's firefox-esr binary differs from the one in $apk_file"
binary_sha256=$(sha256sum "$upstream_binary" | cut -d' ' -f1)
rm -rf "$extract"
# The build date of the pinned archive (T099): origin.built, so rack info can show the package date.
apk_built=$(python3 scripts/apk_build_date.py "$apk") || fail "$apk_file has no usable build date"

# 5. Launcher: unit tests on the host, then a static musl build installed as bin/firefox.
mkdir -p "$launcher_dir"
rustc --edition 2024 --test config/firefox/launcher.rs -o "$launcher_dir/launcher-tests"
"$launcher_dir/launcher-tests" --quiet
rustc --edition 2024 --target x86_64-unknown-linux-musl -C opt-level=2 -C strip=symbols \
    config/firefox/launcher.rs -o "$launcher_dir/firefox"
install -D -m 0755 "$launcher_dir/firefox" "$payload/bin/firefox"

# 6. Package. The manifest template is filled from the lock and from git; the Rack fields are
# passed to rack-pack.py as arguments.
source_revision=$(git rev-parse HEAD 2>/dev/null || echo unknown)
manifest="$build_dir/manifest.json"
sed -e "s|@SOURCE_REVISION@|$source_revision|" \
    -e "s|@LICENCE@|$apk_licence|" \
    -e "s|@APK_SOURCE@|$apk_repo/x86_64/$apk_file sha256:$apk_digest|" \
    config/firefox/manifest.json.in >"$manifest"
field() { jq -r "$1" "$manifest"; }
package_id=$(field .id)
package_version=$(field .version)
package_revision=$(field .revision)
package="$package_dir/$package_id-$package_version-r$package_revision.tar.gz"
mkdir -p "$package_dir"
python3 scripts/rack-pack.py \
    --id "$package_id" --version "$package_version" --revision "$package_revision" \
    --base-min "$(field .base_api.min)" --base-max "$(field .base_api.max)" \
    --licenses "$(field .licenses)" --source-revision "$(field .source_revision)" \
    --cli "$(field .cli.name)" "$(field .cli.executable)" \
    --wayland "$(field .wayland.name)" "$(field .wayland.executable)" \
    --third-party "$(field .origin.name)" "$(field .origin.version)" "$(field .origin.source)" \
    --third-party-built "$apk_built" \
    --license-file "$(field '.license_files[0]')" \
    --payload "$payload" --output "$package"

# 7. Signed catalog. The trust file holds the public key for the verification in step 8.
piv_slot=${HATOS_FIREFOX_PIV_SLOT:-}
if [[ -n "$piv_slot" ]]; then
    piv_certificate=${HATOS_FIREFOX_PIV_CERTIFICATE:-}
    [[ -f "$piv_certificate" ]] || fail "HATOS_FIREFOX_PIV_CERTIFICATE must name the slot's PEM certificate or public key"
    public_hex=$(python3 scripts/rack_piv.py public-key --certificate "$piv_certificate") \
        || fail "$piv_certificate is not a NIST P-256 public key"
    key_algorithm=ecdsa-p256
    public_field=p256_public_key
    signer=(--piv-slot "$piv_slot" --piv-certificate "$piv_certificate")
else
    key=${HATOS_FIREFOX_SIGNING_KEY:-$keys_dir/publisher-ed25519.pem}
    if [[ ! -f "$key" ]]; then
        mkdir -p "$keys_dir"
        openssl genpkey -algorithm Ed25519 -out "$key"
        chmod 600 "$key"
        echo "build-firefox-package: created a development signing key at $key; it is not a release key" >&2
    fi
    public_hex=$(openssl pkey -in "$key" -pubout -outform DER | tail -c 32 | od -An -v -tx1 | tr -d ' \n')
    key_algorithm=ed25519
    public_field=ed25519_public_key
    signer=(--key "$key")
fi
mkdir -p "$catalog_dir"
jq -n --arg key "$public_hex" --arg field "$public_field" --argjson floor "$trust_floor" \
    --arg repository "hatos" \
    '{repository: $repository, ($field): $key, not_before_unix: $floor}' \
    >"$catalog_dir/trust.json"
bundle="$catalog_dir/hatos-firefox.tar"
python3 scripts/rack-catalog.py --repository hatos --revision 1 --expires-unix "$expires" \
    "${signer[@]}" --output "$bundle" "$package"

# 8. Verification in a clean Alpine userland. The host is not used: it has its own /usr/bin/firefox,
# which Hat Rack refuses to shadow. The rack binary is built for musl (static, no C), and the image
# is the one pinned in config/firefox/Containerfile.
alpine=$(awk '$1 == "FROM" { print $2; exit }' config/firefox/Containerfile)
install -D -m 0644 config/app-api "$build_dir/app-api"
CARGO_TARGET_DIR="$build_dir/cargo" cargo build --locked -q -p hatos-rack --bin rack \
    --target x86_64-unknown-linux-musl
rm -rf "$build_dir/verify-store"
command -v podman >/dev/null 2>&1 || fail "podman is required for the verification step"
# The volume needs an absolute host path: HATOS_FIREFOX_BUILD_DIR may be absolute (the determinism test uses one).
build_abs=$(cd "$build_dir" && pwd)
podman run --rm --volume "$build_abs:/hatos-build:Z" "$alpine" sh -eu -c '
    rack=/hatos-build/cargo/x86_64-unknown-linux-musl/debug/rack
    rack_args="--store /hatos-build/verify-store --trust /hatos-build/catalog/trust.json --base-api-file /hatos-build/app-api"
    $rack $rack_args import /hatos-build/catalog/hatos-firefox.tar
    $rack $rack_args install firefox
    $rack $rack_args verify firefox
' || fail "the package did not import, install and verify in the Alpine container"
rm -rf "$build_dir/verify-store"

# Release record: the digests the documentation and the catalog refer to.
package_sha256=$(sha256sum "$package" | cut -d' ' -f1)
bundle_sha256=$(sha256sum "$bundle" | cut -d' ' -f1)
jq -n \
    --arg id "$package_id" --arg version "$package_version" \
    --argjson revision "$package_revision" \
    --arg upstream "$(field .origin.version)" \
    --arg source "$(field .origin.source)" \
    --arg checksum "$apk_digest" \
    --arg binary "$binary_sha256" \
    --arg package_sha "$package_sha256" \
    --argjson package_size "$(stat -c %s "$package")" \
    --arg bundle_sha "$bundle_sha256" \
    --argjson bundle_size "$(stat -c %s "$bundle")" \
    --argjson expires "$expires" \
    --arg public_key "$public_hex" \
    --argjson built "$apk_built" \
    --arg key_algorithm "$key_algorithm" \
    '{
        id: $id, version: $version, revision: $revision,
        origin: "prebuilt", upstream_version: $upstream, source: $source, built: $built,
        checksum: $checksum, binary_sha256: $binary,
        branding: "official", hatos_changes: [],
        package: {file: "package/" + ($id + "-" + $version + "-r" + ($revision | tostring) + ".tar.gz"),
                  sha256: $package_sha, size: $package_size},
        catalog: {file: "catalog/hatos-firefox.tar", sha256: $bundle_sha, size: $bundle_size,
                  repository: "hatos", revision: 1, expires_unix: $expires},
        publisher_key_algorithm: $key_algorithm, publisher_public_key: $public_key
    }' >"$build_dir/release.json"

# Payload figures (T014): the entry count Hat Rack sees is the files plus the manifest.
files=$(find "$payload" -type f | wc -l)
directories=$(find "$payload" -mindepth 1 -type d | wc -l)
links=$(find "$payload" -type l | wc -l)
[[ "$links" -eq 0 ]] || fail "the payload contains symbolic links"
echo "Firefox package: $package ($(stat -c %s "$package") bytes)"
echo "  payload: $files files, $directories directories; Hat Rack entries: $((files + 1)) including the manifest"
echo "  catalog: $bundle"
echo "  verified: import, install and verify in the pinned Alpine container"
