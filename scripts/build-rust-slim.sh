#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
# shellcheck source=scripts/sd-build-lock.sh
source "$root/scripts/sd-build-lock.sh"
mkdir -p build/rust-kernel
if [[ ${1:-} == uartboot ]]; then
    cargo build --manifest-path kernel/Cargo.toml --locked --release --target aarch64-unknown-none-softfloat -p hatos-uartboot
    aarch64-linux-gnu-objcopy -O binary kernel/target/aarch64-unknown-none-softfloat/release/hatos-uartboot build/rust-kernel/uartboot.img
elif [[ ${1:-} == sdroot ]]; then
    rm -f build/rust-kernel/Image-sdroot.generation
    HATOS_INITRAMFS_CPIO="$PWD/build/rust-kernel/initramfs-boot.cpio" cargo build --manifest-path kernel/Cargo.toml --locked --release --target aarch64-unknown-none-softfloat -p hatos-kernel
    aarch64-linux-gnu-objcopy -O binary kernel/target/aarch64-unknown-none-softfloat/release/hatos-kernel build/rust-kernel/Image-sdroot
    cp build/rust-kernel/{generation,Image-sdroot.generation}
else
    HATOS_INITRAMFS_CPIO="" cargo build --manifest-path kernel/Cargo.toml --locked --release --target aarch64-unknown-none-softfloat -p hatos-kernel
    aarch64-linux-gnu-objcopy -O binary kernel/target/aarch64-unknown-none-softfloat/release/hatos-kernel build/rust-kernel/Image-slim
fi
