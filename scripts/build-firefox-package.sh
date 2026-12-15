#!/usr/bin/env bash
# Build the Firefox ESR payload tree from config/firefox/packages.lock into build/firefox/payload
# and print its size and entry count (specs/001-firefox-on-hatos, research R14, task T014).
#
# The tree is not yet a signed Hat Rack package: the manifest, signature and catalog are T059.
# The figures are compared with the Hat Rack v1 limits in docs/hat-rack-format.md, but this
# script only reports them. The limits are raised by T055.
#
# Requires podman. Nothing is written outside build/firefox/.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

if ! command -v podman >/dev/null 2>&1; then
    echo "build-firefox-package: podman is required" >&2
    exit 1
fi

image=localhost/hatos-firefox-payload:build
out=build/firefox/payload

podman build --file config/firefox/Containerfile --tag "$image" config/firefox

rm -rf "$out"
mkdir -p "$out"
container=$(podman create "$image")
trap 'podman rm -f "$container" >/dev/null 2>&1 || true' EXIT
podman cp "$container:/hatos/payload/." "$out/"

files=$(find "$out" -type f | wc -l)
directories=$(find "$out" -mindepth 1 -type d | wc -l)
links=$(find "$out" -type l | wc -l)
entries=$((files + directories))
file_bytes=$(find "$out" -type f -printf '%s\n' | awk '{ total += $1 } END { print total + 0 }')
archive_flags=(--format=ustar --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0)
tar_bytes=$(tar "${archive_flags[@]}" -C "$out" -cf - . | wc -c)
gzip_bytes=$(tar "${archive_flags[@]}" -C "$out" -cf - . | gzip -n -9 | wc -c)

mib() { awk -v bytes="$1" 'BEGIN { printf "%.1f", bytes / 1048576 }'; }

echo "Firefox payload: $out"
echo "  files: $files, directories: $directories, symbolic links: $links"
echo "  entries (files and directories): $entries (Hat Rack v1 limit 4096, before the manifest)"
echo "  file bytes: $file_bytes ($(mib "$file_bytes") MiB)"
echo "  uncompressed ustar archive: $tar_bytes bytes ($(mib "$tar_bytes") MiB; Hat Rack v1 limit 256 MiB)"
echo "  gzip archive: $gzip_bytes bytes ($(mib "$gzip_bytes") MiB; Hat Rack v1 limit 64 MiB)"
if [[ "$links" -ne 0 ]]; then
    echo "build-firefox-package: the payload contains symbolic links" >&2
    exit 1
fi
