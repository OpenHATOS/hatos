#!/usr/bin/env bash
# Build the x86-64 installable desktop ISO: the Linux live installer (installer.efi and
# installer.cpio) on a UEFI-bootable ISO 9660 image with a GRUB boot entry, whose installed
# data volume carries the Firefox Hat Rack store from build/firefox/catalog.
#
# Inputs: HATOS_COSMIC_ROOT (unpacked Alpine COSMIC payload, as for build-x86-installer) and
# build/firefox/catalog/{hatos-firefox.tar,trust.json} (just build-firefox-package).
# The guest password is HATOS_INSTALLER_PASSWORD, or a random one written to
# build/x86-installer-iso/guest-password (mode 0600). It is used by the QEMU and mini PC smokes.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
out=$root/build/x86-installer-iso
iso=$out/hatos-installer.iso
mkdir -p "$out"
password_file=$out/guest-password
if [[ -n ${HATOS_INSTALLER_PASSWORD:-} ]]; then
    (umask 077; printf '%s' "$HATOS_INSTALLER_PASSWORD" > "$password_file")
fi
if [[ ! -s $password_file ]]; then
    (umask 077; openssl rand -hex 12 > "$password_file")
fi
chmod 600 "$password_file"
password=$(cat "$password_file")
if [[ ${#password} -lt 8 ]]; then
    echo 'HATOS_INSTALLER_PASSWORD must be at least 8 characters' >&2
    exit 1
fi
catalog=$root/build/firefox/catalog/hatos-firefox.tar
trust=$root/build/firefox/catalog/trust.json
for needed in "$catalog" "$trust"; do
    if [[ ! -f $needed ]]; then
        echo "Missing ${needed#"$root"/}; run just build-firefox-package first" >&2
        exit 1
    fi
done
rack=$root/build/x86-linux/guest-target/x86_64-unknown-linux-musl/release/rack
if [[ ! -x $rack ]]; then
    echo "Missing ${rack#"$root"/}; run just build-x86-installer first" >&2
    exit 1
fi
# Prepare the Hat Rack store for /var/lib/hatos/rack. rack refuses a package whose CLI command
# name exists in /bin or /usr/bin; the host has /usr/bin/firefox, the guest does not, so build
# the store in a throwaway user-namespace chroot where those directories are empty.
store_root=$out/store-root
rm -rf -- "$store_root"
mkdir -p "$store_root/bin" "$store_root/etc/hatos" "$store_root/data" "$store_root/var/lib/hatos/rack"
cp "$rack" "$store_root/bin/rack"
cp config/app-api "$store_root/etc/hatos/app-api"
cp "$trust" "$store_root/data/trust.json"
cp "$catalog" "$store_root/data/catalog.tar"
unshare -r chroot "$store_root" /bin/rack --trust /data/trust.json import /data/catalog.tar >/dev/null
unshare -r chroot "$store_root" /bin/rack --trust /data/trust.json install firefox >/dev/null
rm -rf -- "$store_root/data" "$store_root/etc"
store=$store_root/var/lib/hatos/rack
printf '%s\n' "$password" | HATOS_X86_INSTALLER=1 HATOS_X86_INSTALLER_STORE="$store" \
    HATOS_COSMIC_ROOT="${HATOS_COSMIC_ROOT:?Set HATOS_COSMIC_ROOT to the unpacked Alpine COSMIC payload}" \
    bash scripts/build-x86-cosmic.sh
isodir=$out/iso
rm -rf -- "$isodir"
mkdir -p "$isodir/boot/grub"
cp build/x86-installer/installer.efi "$isodir/boot/installer.efi"
cp build/x86-installer/installer.cpio "$isodir/boot/installer.cpio"
cat > "$isodir/boot/grub/grub.cfg" <<'GRUB'
set timeout=1
set default=0
menuentry "HATOS installer" {
    linux /boot/installer.efi console=tty0 console=ttyS0,115200 quiet rdinit=/init panic=0
    initrd /boot/installer.cpio
}
GRUB
grub2-mkrescue -o "$iso" "$isodir" >/dev/null
rm -rf -- "$isodir"
echo "HATOS installable desktop ISO: $iso"
