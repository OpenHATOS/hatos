#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
root=$PWD
# shellcheck source=scripts/imager-package-common.sh
source "$root/scripts/imager-package-common.sh"

if [[ $# -gt 0 ]]; then
    echo "usage: $0" >&2
    exit 2
fi

version=$(imager_version "$root")
case "$(uname -m)" in
    x86_64) deb_arch="amd64" ;;
    aarch64) deb_arch="arm64" ;;
    armv7l) deb_arch="armhf" ;;
    *) deb_arch="$(uname -m)" ;;
esac

imager_validate_metadata "$root/packaging/imager"
imager_build_release_bins "$root"

out_root="$root/build/packages"
deb_root="$out_root/deb"
pkg_root="$deb_root/root"

rm -rf "$deb_root"
mkdir -p "$pkg_root/DEBIAN"
imager_stage_tree "$root" "$pkg_root/usr"
mkdir -p "$pkg_root/usr/share/doc/hatos-imager"

# Debian policy places license/copyright under /usr/share/doc/<pkg>/copyright.
cat "$pkg_root/usr/LICENSE-MIT" "$pkg_root/usr/LICENSE-APACHE" \
    >"$pkg_root/usr/share/doc/hatos-imager/copyright"
chmod 0644 "$pkg_root/usr/share/doc/hatos-imager/copyright"
rm -f "$pkg_root/usr/LICENSE-MIT" "$pkg_root/usr/LICENSE-APACHE"

installed_kb=$(du -sk "$pkg_root/usr" | awk '{print $1}')

cat >"$pkg_root/DEBIAN/control" <<CONTROL
Package: hatos-imager
Version: ${version}-1
Section: utils
Priority: optional
Architecture: ${deb_arch}
Installed-Size: ${installed_kb}
Depends: polkitd | policykit-1
Maintainer: HATOS Project <hatos@example.invalid>
Homepage: https://github.com/kerryhatcher/hatos
Description: Create and verify bootable HATOS SD cards and target media
 HATOS Imager is a Rust host-side media creation suite (CLI and Iced GUI)
 for writing and verifying bootable HATOS images, starting with Raspberry Pi
 3 Model B microSD cards and extensible to future hardware targets.
CONTROL
chmod 0644 "$pkg_root/DEBIAN/control"

(
    cd "$pkg_root"
    find usr -type f -print0 | sort -z | xargs -0 md5sum >DEBIAN/md5sums
)
chmod 0644 "$pkg_root/DEBIAN/md5sums"

out_deb="$out_root/hatos-imager_${version}-1_${deb_arch}.deb"
rm -f "$out_deb"

if command -v dpkg-deb >/dev/null 2>&1; then
    dpkg-deb --root-owner-group --build "$pkg_root" "$out_deb"
elif command -v ar >/dev/null 2>&1; then
    printf '2.0\n' >"$deb_root/debian-binary"
    tar --owner=0 --group=0 -C "$pkg_root/DEBIAN" -czf "$deb_root/control.tar.gz" ./control ./md5sums
    tar --owner=0 --group=0 -C "$pkg_root" -czf "$deb_root/data.tar.gz" ./usr
    (
        cd "$deb_root"
        ar rcs "$out_deb" debian-binary control.tar.gz data.tar.gz
    )
else
    echo "either dpkg-deb or ar is required to assemble a .deb archive" >&2
    exit 1
fi

echo "Built DEB: $out_deb"
echo "Install with: sudo apt install $out_deb"
