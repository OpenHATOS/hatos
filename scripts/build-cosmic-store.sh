#!/usr/bin/env bash
# Build the modified Store against Alpine musl for the x86-64 COSMIC guest.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
config=$root/config/cosmic-vm/store
output=$root/build/x86-cosmic/store
mkdir -p "$output"
source_tree=$(mktemp -d "$output/source.XXXXXX")
trap 'rm -rf -- "$source_tree"' EXIT
revision=$(cat "$config/upstream-revision")
git -C "$source_tree" init --quiet
git -C "$source_tree" fetch --quiet --depth 1 https://github.com/pop-os/cosmic-store.git "$revision"
git -C "$source_tree" checkout --quiet --detach FETCH_HEAD
git -C "$source_tree" apply "$config/hatos-store.patch"
for resource in "$source_tree"/i18n/*/cosmic_store.ftl; do
    mv -- "$resource" "${resource%/*}/hatos_cosmic_store_probe.ftl"
done
podman run --rm --arch amd64 -v hatos-cosmic-store-build-cache:/root/.cargo \
    -v "$source_tree:/src:Z" -w /src docker.io/library/alpine:3.24.4 sh -ec '
    apk add --no-cache build-base cargo clang-libclang glib-dev libxkbcommon-dev wayland-dev openssl-dev zstd-dev git
    cargo build --locked --release --no-default-features --features wayland,desktop --bin hatos-cosmic-store-probe
'
install -m 755 "$source_tree/target/release/hatos-cosmic-store-probe" "$source_tree/hatos-cosmic-store-probe"
mv -f -- "$source_tree/hatos-cosmic-store-probe" "$output/hatos-cosmic-store-probe"
printf '%s\n' "$output/hatos-cosmic-store-probe"
