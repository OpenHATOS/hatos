#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
out="$root/build/linux-qemu"
# shellcheck source=scripts/sd-build-lock.sh
source "$root/scripts/sd-build-lock.sh"
rm -f -- "$out/generation"
cargo run --locked --quiet -p hatos-sshd -- --keygen "$root/build/ssh"
mkdir -p "$out" "$root/build/rootfs/proc" "$root/build/rootfs/dev"
guest_tools="$root/build/guest-tools"
source "$root/scripts/guest-tools.sh"
install_guest_tools "$root" "$guest_tools" "$root/target/guest-tools"
HATOS_BUILD_COMMIT=$(git describe --always --dirty --abbrev=12 2>/dev/null || echo unknown)
export HATOS_BUILD_COMMIT
build_linux_guest aarch64-unknown-linux-musl
bash scripts/linux-guest-manifest.sh aarch64 "$root/target/aarch64-unknown-linux-musl/release" \
    "$guest_tools" "$root/build/ssh" "$root/build/initramfs.list"
python3 scripts/sd-root-manifest.py linux
python3 scripts/sd-boot-manifest.py linux
python3 scripts/pack-initramfs.py "$out/initramfs-boot.list" "$out/initramfs-boot.cpio"
python3 scripts/pack-initramfs.py "$root/build/initramfs.list" "$out/initramfs-test.cpio"
cp config/qemu-pi3.config "$out/seed.config"
printf 'CONFIG_INITRAMFS_SOURCE="%s/initramfs-boot.list"\n' "$out" >> "$out/seed.config"
export ARCH=arm64 CROSS_COMPILE=${CROSS_COMPILE:-aarch64-linux-gnu-}
make -C linux O="$out" KCONFIG_ALLCONFIG="$out/seed.config" allnoconfig
make -C linux O="$out" -j"${JOBS:-$(nproc)}" Image broadcom/bcm2837-rpi-3-b.dtb
python3 scripts/prepare-display.py
python3 scripts/check-qemu-dtb.py

python3 -c 'import secrets; print(secrets.token_hex(16))' > "$out/generation"
