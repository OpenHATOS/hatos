#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
out=$root/build/x86-linux
stage=$out/stage
kernel=$out/kernel
boot=boot.efi
if [[ ${1:-} == --ota ]]; then
    kernel=$out/kernel-ota
    boot=boot-ota.efi
elif [[ $# != 0 ]]; then
    printf 'usage: %s [--ota]\n' "$0" >&2
    exit 2
fi
mkdir -p "$stage" "$kernel"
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
if [[ $boot == boot-ota.efi ]]; then
    # The UEFI selector supplies the physical root and trial state.
    sed -i 's/ hatos.root=LABEL=hatos-root / /; s/ panic=5"/ panic=5 i6300esb.heartbeat=120"/' "$stage/linux.config"
    printf 'CONFIG_WATCHDOG=y\nCONFIG_I6300ESB_WDT=y\n' >> "$stage/linux.config"
fi
printf 'CONFIG_INITRAMFS_SOURCE="%s/boot.cpio"\n' "$stage" >> "$stage/linux.config"
make -C linux O="$kernel" ARCH=x86 KCONFIG_ALLCONFIG="$stage/linux.config" allnoconfig
make -C linux O="$kernel" ARCH=x86 -j"${JOBS:-8}" bzImage
cp "$kernel/arch/x86/boot/bzImage" "$volumes/$boot"
for file in root.ext4 data.ext4 "$boot"; do
    mv -f "$volumes/$file" "$out/$file"
done
