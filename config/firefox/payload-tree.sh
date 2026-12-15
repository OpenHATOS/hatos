#!/bin/sh
# Build the Firefox payload tree that config/firefox/packages.lock describes.
# Runs as the RUN step of config/firefox/Containerfile (specs/001-firefox-on-hatos, R14, T014).
#
#   payload-tree.sh LOCK OUT
#
# For each package record: fetch the archive from the repository URL in the lock, check its
# SHA-256 and unpack it. For each file record: copy the file to its payload path with the
# locked mode. For each link record: copy the payload file the link resolves to, because a
# Hat Rack v1 package cannot carry symbolic links (docs/hat-rack-format.md). Nothing is taken
# from the build image: the output holds only files named in the lock.
set -eu

lock=$1
out=$2
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$out" "$work/archives" "$work/unpacked"

awk '$1 == "package" { print $2, $3, $4, $5 }' "$lock" > "$work/packages"
while read -r name version url digest; do
    archive="$name-$version.apk"
    wget -q -O "$work/archives/$archive" "$url/x86_64/$archive"
    printf '%s  %s\n' "$digest" "$work/archives/$archive" > "$work/check"
    if ! sha256sum -c "$work/check" > /dev/null; then
        echo "payload-tree: $archive does not match its SHA-256 in the lock" >&2
        exit 1
    fi
    mkdir -p "$work/unpacked/$name"
    tar -xzf "$work/archives/$archive" -C "$work/unpacked/$name"
done < "$work/packages"

files=0
awk '$1 == "file" { print $2, $3, $4, $5 }' "$lock" > "$work/files"
while read -r source dest package mode; do
    install -D -m "$mode" "$work/unpacked/$package/$source" "$out/$dest"
    files=$((files + 1))
done < "$work/files"

links=0
awk '$1 == "link" { print $3, $5 }' "$lock" > "$work/links"
while read -r dest target; do
    install -D -m "$(stat -c %a "$out/$target")" "$out/$target" "$out/$dest"
    links=$((links + 1))
done < "$work/links"

if [ -n "$(find "$out" -type l)" ]; then
    echo "payload-tree: the payload still contains symbolic links" >&2
    exit 1
fi
echo "payload-tree: $files file records and $links link records written to $out"
