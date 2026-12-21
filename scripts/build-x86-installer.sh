#!/usr/bin/env bash
# Called by build-x86-cosmic.sh while it still owns the staging area.
set -euo pipefail
cd "$(dirname "$0")/.."
esp_efi=${1:?need the native COSMIC EFI}
manifest=${2:?need the COSMIC root manifest}
out=$PWD/build/x86-installer
mkdir -p "$out/kernel"
work=$(mktemp -d "$out/stage.XXXXXX")
trap 'rm -rf -- "$work"' EXIT
export CARGO_TARGET_DIR=$PWD/build/x86-linux/guest-target
target=x86_64-unknown-linux-musl
cargo build --release --locked --target "$target" -p hatos-installer
init=$CARGO_TARGET_DIR/$target/release/hatos-installer
{
    grep -v '^CONFIG_CMDLINE=' config/qemu-x86-64.config
    grep -v '^CONFIG_CMDLINE=' config/x86-64-netboot.config
    # CONFIG_EFI_HANDOVER_PROTOCOL lets GRUB load this kernel with an initrd from the ISO.
    printf '%s\n' CONFIG_EFIVAR_FS=y CONFIG_EFI_HANDOVER_PROTOCOL=y \
        CONFIG_PARTITION_ADVANCED=y CONFIG_EFI_PARTITION=y \
        'CONFIG_CMDLINE="quiet rdinit=/init panic=0"'
} > "$work/installer.config"
make -C linux O="$out/kernel" ARCH=x86 KCONFIG_ALLCONFIG="$work/installer.config" allnoconfig
for option in EFIVAR_FS EFI_STUB BLK_DEV_NVME DRM_FBDEV_EMULATION USB_HID; do
    grep -qx "CONFIG_$option=y" "$out/kernel/.config" || { echo "Missing $option" >&2; exit 1; }
done
make -C linux O="$out/kernel" ARCH=x86 -j"${JOBS:-8}" bzImage
cat > "$work/live.list" <<EOF
dir /dev 755 0 0
nod /dev/console 600 0 0 c 5 1
file /init $init 755 0 0
dir /payload 700 0 0
EOF
if [[ -n ${HATOS_X86_UPDATE_PUB:-} ]]; then
    echo "file /payload/updates $manifest.updates 600 0 0" >> "$work/live.list"
    printf 'nvme-ab1\n' > "$manifest.updates"
fi
pack() {
    local name=$1
    gzip -1n -c "$work/$name.img" > "$work/$name.gz"
    sha256sum "$work/$name.gz" | cut -d' ' -f1 > "$work/$name.sha256"
    for suffix in gz sha256; do
        echo "file /payload/$name.$suffix $work/$name.$suffix 600 0 0" >> "$work/live.list"
    done
    rm "$work/$name.img"
}
truncate -s 1G "$work/esp.img"
mkfs.fat -F32 -n HATOS "$work/esp.img"
mmd -i "$work/esp.img" ::/EFI ::/EFI/BOOT
mcopy -i "$work/esp.img" "$esp_efi" ::/EFI/BOOT/BOOTX64.EFI
pack esp
cargo build --locked --release -p hatos-image
for slot in system-a system-b data; do
    args=(--rootfs-list "$manifest")
    if [[ $slot == data ]]; then
        args=(--data-layout config/data-layout)
        if [[ -f $manifest.seed ]]; then
            args+=(--data-seed "$manifest.seed")
        fi
        if [[ -n ${HATOS_X86_INSTALLER_STORE:-} ]]; then
            # An installable desktop ISO carries the Firefox Hat Rack store on hatos-data.
            python3 scripts/x86_store_manifest.py "$HATOS_X86_INSTALLER_STORE" "$work/store.list"
            args+=(--data-extra "$work/store.list")
        fi
    fi
    "$CARGO_TARGET_DIR/release/hatos-image" build-volume --out "$work/$slot.img" \
        --installed-volume "$slot" "${args[@]}"
    if [[ $slot == system-a && -n ${HATOS_X86_UPDATE_PUB:-} ]]; then
        # pack removes its input. Keep a distinct output for each signing mode.
        if [[ -f $manifest.seed ]]; then
            ln "$work/$slot.img" "$work/release-root.img"
        else
            ln "$work/$slot.img" "$work/update.img"
        fi
    fi
    pack "$slot"
done
python3 scripts/pack-initramfs.py "$work/live.list" "$work/installer.cpio"
cp "$out/kernel/arch/x86/boot/bzImage" "$work/installer.efi"
for image in update.img release-root.img; do
    if [[ -f $work/$image ]]; then
        mv -f "$work/$image" "$out/"
    else
        rm -f "$out/$image"
    fi
done
mv -f "$work/installer.efi" "$work/installer.cpio" "$out/"
echo "Installer: $out/installer.efi + $out/installer.cpio"
