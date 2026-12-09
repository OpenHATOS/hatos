#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
out=$root/build/x86-linux
stage=$out/stage
mkdir -p "$stage" "$out/kernel"
# Share this lock with the x86 launcher. Pi outputs use a different lock.
exec 9>"$out/build.lock"
flock 9
bash scripts/stage-x86-guest.sh
python3 scripts/sd-root-manifest.py linux --input "$stage/guest.list" --output "$stage/root.list"
python3 scripts/sd-boot-manifest.py linux --input "$stage/guest.list" --output "$stage/boot.list"
python3 scripts/pack-initramfs.py "$stage/boot.list" "$stage/boot.cpio"

volumes=$(mktemp -d "$stage/volumes.XXXXXX")
trap 'rm -rf -- "$volumes"' EXIT
cargo run --locked --release -p hatos-image -- build-volume \
    --rootfs-list "$stage/root.list" --out "$volumes/root.ext4"
cargo run --locked --release -p hatos-image -- build-volume \
    --data-layout config/data-layout --out "$volumes/data.ext4"
cp config/qemu-x86-64.config "$stage/linux.config"
printf 'CONFIG_INITRAMFS_SOURCE="%s/boot.cpio"\n' "$stage" >> "$stage/linux.config"
make -C linux O="$out/kernel" ARCH=x86 KCONFIG_ALLCONFIG="$stage/linux.config" allnoconfig
make -C linux O="$out/kernel" ARCH=x86 -j"${JOBS:-8}" bzImage
cp "$out/kernel/arch/x86/boot/bzImage" "$volumes/boot.efi"
for file in root.ext4 data.ext4 boot.efi; do
    mv -f "$volumes/$file" "$out/$file"
done
