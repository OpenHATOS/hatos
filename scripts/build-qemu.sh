#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
out="$root/build/linux-qemu"
mkdir -p "$out" "$root/build/rootfs/proc" "$root/build/rootfs/dev"
${CROSS_COMPILE:-aarch64-linux-gnu-}gcc -Os -static -nostdlib -fno-builtin -fno-stack-protector -no-pie -Wl,-e,_start -o "$root/build/rootfs/init" userspace/init.c
cat > "$root/build/initramfs.list" <<LIST
dir /dev 755 0 0
nod /dev/console 600 0 0 c 5 1
dir /proc 755 0 0
file /init $root/build/rootfs/init 755 0 0
LIST
cp config/qemu-pi3.config "$out/seed.config"
printf 'CONFIG_INITRAMFS_SOURCE="%s/build/initramfs.list"\n' "$root" >> "$out/seed.config"
export ARCH=arm64 CROSS_COMPILE=${CROSS_COMPILE:-aarch64-linux-gnu-}
make -C linux O="$out" KCONFIG_ALLCONFIG="$out/seed.config" allnoconfig
make -C linux O="$out" -j"${JOBS:-$(nproc)}" Image broadcom/bcm2837-rpi-3-b.dtb
