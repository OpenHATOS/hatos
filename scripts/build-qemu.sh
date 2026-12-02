#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
out="$root/build/linux-qemu"
mkdir -p "$out" "$root/build/rootfs/proc" "$root/build/rootfs/dev"
cargo build --locked --release --target aarch64-unknown-linux-musl --workspace
cp target/aarch64-unknown-linux-musl/release/hatos-init "$root/build/rootfs/init"
cat > "$root/build/initramfs.list" <<LIST
dir /run 755 0 0
dir /bin 755 0 0
file /bin/hatos-compositor $root/target/aarch64-unknown-linux-musl/release/hatos-compositor 755 0 0
file /bin/hatos-ui $root/target/aarch64-unknown-linux-musl/release/hatos-ui 755 0 0
file /bin/hatos-shell $root/target/aarch64-unknown-linux-musl/release/hatos-shell 755 0 0
dir /dev 755 0 0
nod /dev/console 600 0 0 c 5 1
dir /proc 755 0 0
dir /sys 755 0 0
file /init $root/build/rootfs/init 755 0 0
LIST
cp config/qemu-pi3.config "$out/seed.config"
printf 'CONFIG_INITRAMFS_SOURCE="%s/build/initramfs.list"\n' "$root" >> "$out/seed.config"
export ARCH=arm64 CROSS_COMPILE=${CROSS_COMPILE:-aarch64-linux-gnu-}
make -C linux O="$out" KCONFIG_ALLCONFIG="$out/seed.config" allnoconfig
make -C linux O="$out" -j"${JOBS:-$(nproc)}" Image broadcom/bcm2837-rpi-3-b.dtb
python3 scripts/prepare-display.py
