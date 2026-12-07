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

# The A/B (ab1) layout goes through the same guards on a second loop device:
# plan, token, flash, full readback (which covers the raw boot environment
# copies below p1), a layout-mismatch refusal, and a re-verify of the card.
sudo losetup -d "$device"
device=
ab1_dir="$work/ab1"
mkdir -p "$ab1_dir/state"
ab1_image="$ab1_dir/source.img"
ab1_target="$ab1_dir/card.img"
printf 'hatos-boot selftest\n' >"$ab1_dir/kernel8.img"
printf 'selftest slot kernel\n' >"$ab1_dir/slot-Image"
printf 'selftest update key\n' >"$ab1_dir/trusted.pub"
ab1_boot=()
for name in bootcode.bin start.elf fixup.dat bcm2710-rpi-3-b.dtb overlays/disable-bt.dtbo config.txt generation; do
    ab1_boot+=(--boot "$name=$work/boot/$name")
done
"$binary" build --image "$ab1_image" --rootfs-list "$work/root.list" \
    --data-layout "$work/data-layout" --layout ab1 \
    --slot-kernel "$ab1_dir/slot-Image" --update-key "$ab1_dir/trusted.pub" \
    "${ab1_boot[@]}" --boot "kernel8.img=$ab1_dir/kernel8.img"
truncate -s 34359738368 "$ab1_target"
printf 'keep this' | dd of="$ab1_target" bs=1 seek=31138512896 conv=notrunc status=none
device=$(sudo losetup --find --show --partscan "$ab1_target")
ab1_common=(--device "$device" --image "$ab1_image" --state-dir "$ab1_dir/state" --allow-loop-fixture)
ab1_plan=$(card_command flash-plan "${ab1_common[@]}" "${initial[@]}")
printf '%s\n' "$ab1_plan"
grep -Fq 'Image layout: ab1' <<< "$ab1_plan"
ab1_token=$(sed -n 's/^token: //p' <<< "$ab1_plan")
[[ -n "$ab1_token" ]]
expect_refusal 1 "does not match this disk attachment" flash "${ab1_common[@]}" "${initial[@]}" --token wrong
card_command flash "${ab1_common[@]}" "${initial[@]}" --token "$ab1_token"
card_command verify-card "${ab1_common[@]}" --full
[[ $(dd if="$ab1_target" bs=1 skip=31138512896 count=9 status=none) == 'keep this' ]]
# Both raw environment copies on the card equal the image's.
for offset in 131072 524288; do
    cmp <(dd if="$ab1_image" bs=1 skip="$offset" count=16384 status=none) \
        <(dd if="$ab1_target" bs=1 skip="$offset" count=16384 status=none)
done
# A card flashed with ab1 is not verified against a single-slot image.
expect_refusal 1 "flashed with the ab1 layout" verify-card \
    --device "$device" --image "$image" --state-dir "$ab1_dir/state" --allow-loop-fixture
# A damaged environment pair makes the card unbootable and the verification fail.
printf '\0\0\0\0\0\0\0\0' | dd of="$ab1_target" bs=1 seek=131072 conv=notrunc status=none
printf '\0\0\0\0\0\0\0\0' | dd of="$ab1_target" bs=1 seek=524288 conv=notrunc status=none
expect_refusal 1 "environment" verify-card "${ab1_common[@]}"
