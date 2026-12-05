#!/usr/bin/env bash
set -euo pipefail

mkdir -p build/fixtures
work=$(mktemp -d "$PWD/build/fixtures/flash-selftest.XXXXXXXX")
device=
cleanup() {
    if [[ -n "$device" ]]; then
        sudo losetup -d "$device"
    fi
    rm -rf -- "$work"
}
trap cleanup EXIT
mkdir "$work/state" "$work/boot"
image="$work/source.img"
target="$work/card.img"
generation=selftest-$$
printf '%s\n' "$generation" >"$work/boot/generation"
printf 'console=serial0,115200 hatos.root=LABEL=hatos-root hatos.target=graphical.target hatos.generation=%s\n' \
    "$generation" >"$work/boot/cmdline.txt"
printf 'dir /etc 755 0 0\n' >"$work/root.list"
printf 'version 1\n' >"$work/data-layout"
boot_args=()
for name in bootcode.bin start.elf fixup.dat bcm2710-rpi-3-b.dtb overlays/disable-bt.dtbo config.txt kernel8.img; do
    mkdir -p "$(dirname -- "$work/boot/$name")"
    printf 'HATOS-SELFTEST %s\n' "$name" >"$work/boot/$name"
    boot_args+=(--boot "$name=$work/boot/$name")
done
for name in generation cmdline.txt; do
    boot_args+=(--boot "$name=$work/boot/$name")
done

cargo build --locked --release -p hatos-image
binary=$(realpath "${CARGO_TARGET_DIR:-target}/release/hatos-image")
"$binary" build --image "$image" --rootfs-list "$work/root.list" \
    --data-layout "$work/data-layout" "${boot_args[@]}"
truncate -s 34359738368 "$target"
printf 'zero this' | dd of="$target" bs=1 seek=4096 conv=notrunc status=none
printf 'keep this' | dd of="$target" bs=1 seek=31138512896 conv=notrunc status=none
device=$(sudo losetup --find --show --partscan "$target")
common=(--device "$device" --image "$image" --state-dir "$work/state" --allow-loop-fixture)
initial=(--initial-fingerprint size=34359738368,sector=512,parts=0)
plan=$(sudo "$binary" flash-plan "${common[@]}" "${initial[@]}")
printf '%s\n' "$plan"
token=$(sed -n 's/^token: //p' <<< "$plan")
[[ -n "$token" ]]
sudo "$binary" flash "${common[@]}" "${initial[@]}" --token "$token"
sudo "$binary" verify-card "${common[@]}" --full
[[ $(dd if="$target" bs=1 skip=31138512896 count=9 status=none) == 'keep this' ]]
recorded=$(sudo "$binary" flash-plan "${common[@]}")
printf '%s\n' "$recorded"
grep -Fq 'fingerprint: match (recorded)' <<< "$recorded"
