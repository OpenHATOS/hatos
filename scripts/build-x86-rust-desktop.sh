#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
shared=$root/build/x86-linux
out=$root/build/x86-rust-desktop
persistent_data=${HATOS_X86_RUST_DATA:-0}
image=boot.efi
features=x86-uefi
if [[ $persistent_data == 1 ]]; then
    image=boot-data.efi
fi
if [[ ${HATOS_X86_DESKTOP_MEMORY:-0} == 1 ]]; then
    if [[ $persistent_data != 1 ]]; then
        printf 'The stock desktop memory profile requires HATOS_X86_RUST_DATA=1.\n' >&2
        exit 2
    fi
    image=boot-data-desktop-memory.efi
    features+=,x86-desktop-memory
fi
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
    if [[ $persistent_data == 1 ]]; then
        printf 'hatos.target=graphical.target hatos.virtio-data=1\n' > "$work/x86-cmdline"
        printf '\nslink /root home/root 777 0 0\n' >> "$work/guest.list"
    else
        printf 'hatos.target=graphical.target\n' > "$work/x86-cmdline"
    fi
    printf '\nfile /etc/hatos/x86-cmdline %s 644 0 0\n' "$work/x86-cmdline" >> "$work/guest.list"
    python3 scripts/pack-initramfs.py "$work/guest.list" "$work/root.cpio"
) 9>"$shared/build.lock"

export CARGO_TARGET_DIR=$out/kernel-target
export HATOS_INITRAMFS_CPIO=$work/root.cpio
cargo build --locked --manifest-path kernel/Cargo.toml --release --target x86_64-unknown-uefi \
    -p hatos-kernel --features "$features" --bin hatos-kernel-x86
cp "$CARGO_TARGET_DIR/x86_64-unknown-uefi/release/hatos-kernel-x86.efi" "$work/boot.efi"
# Stamp the build ID (panic records carry it as build=) and keep the PDB beside the image.
python3 scripts/kernel_build_id.py stamp "$work/boot.efi" --id-file "$out/${image%.efi}.build-id" >/dev/null
cp "$CARGO_TARGET_DIR/x86_64-unknown-uefi/release/hatos_kernel_x86.pdb" "$out/${image%.efi}.pdb"
mv -f -- "$work/boot.efi" "$out/$image"
