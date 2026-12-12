#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
out=$root/build/x86-cosmic
shared=$root/build/x86-linux
config=$root/config/cosmic-vm
alpine=$(realpath -- "${HATOS_COSMIC_ROOT:?Set HATOS_COSMIC_ROOT to the unpacked Alpine COSMIC payload}")
mkdir -p "$out" "$shared"
exec 8>"$out/build.lock"
flock 8
stage=$(mktemp -d "$out/stage.XXXXXX")
trap 'rm -r -- "$stage"' EXIT
binaries=(init)
stage_args=()
if [[ ${HATOS_X86_INSTALLER:-0} == 1 ]]; then
    stage_args+=(--installed)
fi
image=boot.efi
if [[ -n ${HATOS_COSMIC_STORE_BIN:-} ]]; then
    stage_args+=(--store-binary "$HATOS_COSMIC_STORE_BIN")
fi
if [[ ${HATOS_X86_RUST_DATA:-0} == 1 ]]; then
    if [[ ${HATOS_X86_INSTALLER:-0} == 1 ]]; then
        echo 'The installer uses NVMe, not the VM VirtIO data volume.' >&2
        exit 1
    fi
    stage_args+=(--persistent-data)
    image=boot-data.efi
fi
if [[ ${HATOS_COSMIC_EDITOR_PROOF:-0} == 1 ]]; then
    binaries+=(verify-editor)
    stage_args+=(--editor-proof)
fi
for binary in "${binaries[@]}"; do
    rustc --edition 2024 --target x86_64-unknown-linux-musl -C panic=abort -C opt-level=2 \
        "$config/$binary.rs" -o "$stage/$binary"
done
CARGO_TARGET_DIR="$out/session-target" cargo build --locked --release \
    --target x86_64-unknown-linux-musl --manifest-path "$config/session-service/Cargo.toml"
cp "$out/session-target/x86_64-unknown-linux-musl/release/hatos-cosmic-session-service" \
    "$stage/session-service"
(
    flock 9
    bash scripts/stage-x86-guest.sh
    python3 scripts/stage-x86-cosmic.py "$alpine" "$stage" "${stage_args[@]}"
    if [[ ${HATOS_X86_INSTALLER:-0} == 1 ]]; then
        unset HATOS_INITRAMFS_CPIO
        CARGO_TARGET_DIR="$out/kernel-target" cargo build --locked --manifest-path kernel/Cargo.toml \
            --release --target x86_64-unknown-uefi -p hatos-kernel --features x86-installed --bin hatos-kernel-x86
        bash scripts/build-x86-installer.sh \
            "$out/kernel-target/x86_64-unknown-uefi/release/hatos-kernel-x86.efi" "$stage/guest.list"
    else
        python3 scripts/pack-initramfs.py "$stage/guest.list" "$stage/root.cpio"
    fi
) 9>"$shared/build.lock"
if [[ ${HATOS_X86_INSTALLER:-0} == 1 ]]; then
    exit 0
fi
export CARGO_TARGET_DIR=$out/kernel-target
export HATOS_INITRAMFS_CPIO=$stage/root.cpio
features=x86-cosmic-memory
if [[ ${HATOS_X86_HARDWARE:-0} == 1 ]]; then
    # Physical machines: USB input, the firmware framebuffer as the display,
    # and the on-screen kernel log.
    features+=,x86-hardware
    image=${image%.efi}-hardware.efi
fi
cargo build --locked --manifest-path kernel/Cargo.toml --release --target x86_64-unknown-uefi \
    -p hatos-kernel --features "$features" --bin hatos-kernel-x86
cp "$CARGO_TARGET_DIR/x86_64-unknown-uefi/release/hatos-kernel-x86.efi" "$stage/boot.efi"
mv -f -- "$stage/boot.efi" "$out/$image"
printf 'COSMIC VM image is available in %s\n' "$out/$image"
