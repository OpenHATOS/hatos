#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
shared=$root/build/x86-linux
out=$root/build/x86-rust-desktop
mkdir -p "$shared" "$out"
exec 8>"$out/build.lock"
flock 8

# Use a private staging directory and publish the final EFI image atomically.
work=$(mktemp -d "$out/stage.XXXXXX")
trap 'rm -r -- "$work"' EXIT
(
    flock 9
    bash scripts/stage-x86-guest.sh
    cp "$shared/stage/guest.list" "$work/guest.list"
    printf 'hatos.target=graphical.target\n' > "$work/x86-cmdline"
    printf '\nfile /etc/hatos/x86-cmdline %s 644 0 0\n' "$work/x86-cmdline" >> "$work/guest.list"
    python3 scripts/pack-initramfs.py "$work/guest.list" "$work/root.cpio"
) 9>"$shared/build.lock"

export CARGO_TARGET_DIR=$out/kernel-target
export HATOS_INITRAMFS_CPIO=$work/root.cpio
cargo build --locked --manifest-path kernel/Cargo.toml --release --target x86_64-unknown-uefi \
    -p hatos-kernel --features x86-uefi --bin hatos-kernel-x86
cp "$CARGO_TARGET_DIR/x86_64-unknown-uefi/release/hatos-kernel-x86.efi" "$work/boot.efi"
mv -f -- "$work/boot.efi" "$out/boot.efi"
