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
mkdir "$work/state" "$work/recovery-state" "$work/boot"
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

if [[ -n ${HATOS_FLASH_SELFTEST_BIN:-} ]]; then
    binary=$(realpath "$HATOS_FLASH_SELFTEST_BIN")
else
    cargo build --locked --release -p hatos-image
    binary=$(realpath "${CARGO_TARGET_DIR:-target}/release/hatos-image")
fi
card_command() {
    if [[ -n ${LLVM_PROFILE_FILE:-} ]]; then
        sudo env LLVM_PROFILE_FILE="$LLVM_PROFILE_FILE" "$binary" "$@"
    else
        sudo "$binary" "$@"
    fi
}
expect_refusal() {
    local expected_status=$1 message=$2 output code
    shift 2
    if output=$(card_command "$@" 2>&1); then
        printf 'Expected a refusal but command succeeded\n%s\n' "$output" >&2
        return 1
    else
        code=$?
    fi
    printf '%s\n' "$output"
    [[ "$code" == "$expected_status" && "$output" == *"$message"* && "$output" != *"token:"* ]]
}
"$binary" build --image "$image" --rootfs-list "$work/root.list" \
    --data-layout "$work/data-layout" "${boot_args[@]}"
truncate -s 34359738368 "$target"
printf 'zero this' | dd of="$target" bs=1 seek=4096 conv=notrunc status=none
printf 'keep this' | dd of="$target" bs=1 seek=31138512896 conv=notrunc status=none
device=$(sudo losetup --find --show --partscan "$target")
common=(--device "$device" --image "$image" --state-dir "$work/state" --allow-loop-fixture)
initial=(--initial-fingerprint size=34359738368,sector=512,parts=0)
expect_refusal 3 "MISMATCH size" flash-plan "${common[@]}" \
    --initial-fingerprint size=34359738369,sector=512,parts=0
plan=$(card_command flash-plan "${common[@]}" "${initial[@]}")
printf '%s\n' "$plan"
token=$(sed -n 's/^token: //p' <<< "$plan")
[[ -n "$token" ]]
expect_refusal 1 "does not match this disk attachment" flash "${common[@]}" "${initial[@]}" --token wrong
card_command flash "${common[@]}" "${initial[@]}" --token "$token"
expect_refusal 1 "cannot override a recorded card" flash-plan "${common[@]}" "${initial[@]}"
card_command verify-card "${common[@]}" --full
[[ $(dd if="$target" bs=1 skip=31138512896 count=9 status=none) == 'keep this' ]]
recorded=$(card_command flash-plan "${common[@]}")
printf '%s\n' "$recorded"
grep -Fq 'fingerprint: match (recorded)' <<< "$recorded"
expect_refusal 1 "already has a fingerprint record" recover-card "${common[@]}" --token "$token"

recovery=(--device "$device" --image "$image" --state-dir "$work/recovery-state" --allow-loop-fixture)
expect_refusal 1 "--token is required" recover-card "${recovery[@]}"
expect_refusal 1 "does not match this disk attachment" recover-card "${recovery[@]}" --token wrong
printf 'X' | dd of="$target" bs=1 seek=4096 conv=notrunc status=none
expect_refusal 1 "card contents differ" recover-card "${recovery[@]}" --token "$token"
[[ -z $(ls -A "$work/recovery-state") ]]
printf '\0' | dd of="$target" bs=1 seek=4096 conv=notrunc status=none
card_command recover-card "${recovery[@]}" --token "$token"
card_command verify-card "${recovery[@]}"
