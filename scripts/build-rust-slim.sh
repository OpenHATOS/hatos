#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
# shellcheck source=scripts/sd-build-lock.sh
source "$root/scripts/sd-build-lock.sh"
mkdir -p build/rust-kernel
# Stamp the build ID into a copy of the kernel ELF (kept as IMAGE.sym, the symbol
# file) and write IMAGE (raw binary) and IMAGE.build-id from it.
stamped_image() {
    local image=build/rust-kernel/$1
    cp kernel/target/aarch64-unknown-none-softfloat/release/hatos-kernel "$image.sym"
    python3 scripts/kernel_build_id.py stamp "$image.sym" --id-file "$image.build-id" >/dev/null
    aarch64-linux-gnu-objcopy -O binary "$image.sym" "$image"
}
if [[ ${1:-} == uartboot ]]; then
    cargo build --manifest-path kernel/Cargo.toml --locked --release --target aarch64-unknown-none-softfloat -p hatos-uartboot
    aarch64-linux-gnu-objcopy -O binary kernel/target/aarch64-unknown-none-softfloat/release/hatos-uartboot build/rust-kernel/uartboot.img
elif [[ ${1:-} == sdroot ]]; then
    rm -f build/rust-kernel/Image-sdroot.generation
    HATOS_INITRAMFS_CPIO="$PWD/build/rust-kernel/initramfs-boot.cpio" cargo build --manifest-path kernel/Cargo.toml --locked --release --target aarch64-unknown-none-softfloat -p hatos-kernel
    stamped_image Image-sdroot
    cp build/rust-kernel/{generation,Image-sdroot.generation}
else
    HATOS_INITRAMFS_CPIO="" cargo build --manifest-path kernel/Cargo.toml --locked --release --target aarch64-unknown-none-softfloat -p hatos-kernel
    stamped_image Image-slim
fi
