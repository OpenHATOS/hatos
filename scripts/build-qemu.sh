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
guest_packages=(
    -p hatos-init -p hatos-mount -p hatos-console -p hatos-net
    -p hatos-sshd -p hatos-shell -p hatos-ff -p hatos-git -p hatos-rg
    -p hatos-compositor -p hatos-ui
)
cargo build --locked --release --target aarch64-unknown-linux-musl "${guest_packages[@]}"
# Isolate hatosctl so hatos-ff-search cannot unify regex performance features into it.
bash scripts/build-hatosctl.sh
cp target/aarch64-unknown-linux-musl/release/hatos-init "$root/build/rootfs/init"
cat > "$root/build/initramfs.list" <<LIST
dir /etc 755 0 0
dir /etc/xdg 755 0 0
dir /etc/hatos 755 0 0
file /etc/hatos/full-system $root/config/full-system 644 0 0
dir /etc/hatos/units 755 0 0
dir /etc/hatos/licenses 755 0 0
file /etc/hatos/licenses/brush.txt $root/config/licenses/brush.txt 644 0 0
file /etc/hatos/licenses/coreutils.txt $root/config/licenses/coreutils.txt 644 0 0
file /etc/hatos/licenses/diffutils.txt $root/config/licenses/diffutils.txt 644 0 0
file /etc/hatos/licenses/fff.txt $root/config/licenses/fff.txt 644 0 0
file /etc/hatos/licenses/ripgrep.txt $root/config/licenses/ripgrep.txt 644 0 0
file /etc/hatos/licenses/russh.txt $root/config/licenses/russh.txt 644 0 0
file /etc/hatos/licenses/webpki-roots.txt $root/config/licenses/webpki-roots.txt 644 0 0
file /etc/hatos/licenses/HATOS-GPL-2.0.txt $root/LICENSE 644 0 0
file /etc/hatos/licenses/HATOS-MIT.txt $root/LICENSE-MIT 644 0 0
file /etc/hatos/licenses/HATOS-Apache-2.0.txt $root/LICENSE-APACHE 644 0 0
dir /etc/ssh 700 0 0
file /etc/ssh/host_key $root/build/ssh/host_key 600 0 0
file /etc/ssh/authorized_keys $root/build/ssh/id_ed25519.pub 600 0 0
slink /etc/resolv.conf ../run/hatos/resolv.conf 777 0 0
file /etc/hosts $root/config/hosts 644 0 0
dir /run 755 0 0
dir /bin 755 0 0
dir /tmp 1777 0 0
file /bin/hff $root/target/aarch64-unknown-linux-musl/release/hff 755 0 0
file /bin/hgit $root/target/aarch64-unknown-linux-musl/release/hgit 755 0 0
file /bin/hrg $root/target/aarch64-unknown-linux-musl/release/hrg 755 0 0
file /bin/brush $guest_tools/bin/brush 755 0 0
file /bin/check-mmc-driver $root/scripts/check-mmc-driver.sh 755 0 0
file /bin/coreutils $guest_tools/bin/coreutils 755 0 0
file /bin/diffutils $guest_tools/bin/diffutils 755 0 0
file /bin/hatos-console $root/target/aarch64-unknown-linux-musl/release/hatos-console 755 0 0
file /bin/hatos-mount $root/target/aarch64-unknown-linux-musl/release/hatos-mount 755 0 0
file /bin/hatosctl $root/target/aarch64-unknown-linux-musl/release/hatosctl 755 0 0
file /bin/hatos-net $root/target/aarch64-unknown-linux-musl/release/hatos-net 755 0 0
file /bin/hatos-sshd $root/target/aarch64-unknown-linux-musl/release/hatos-sshd 755 0 0
file /bin/hatos-compositor $root/target/aarch64-unknown-linux-musl/release/hatos-compositor 755 0 0
file /bin/hatos-ui $root/target/aarch64-unknown-linux-musl/release/hatos-ui 755 0 0
file /bin/hatos-shell $root/target/aarch64-unknown-linux-musl/release/hatos-shell 755 0 0
dir /dev 755 0 0
nod /dev/console 600 0 0 c 5 1
dir /proc 755 0 0
dir /sys 755 0 0
dir /sysroot 755 0 0
file /init $root/build/rootfs/init 755 0 0
LIST
for applet in "${coreutils_applets[@]}"; do
    printf 'slink /bin/%s coreutils 777 0 0\n' "$applet" >> "$root/build/initramfs.list"
done
for applet in "${diffutils_applets[@]}"; do
    printf 'slink /bin/%s diffutils 777 0 0\n' "$applet" >> "$root/build/initramfs.list"
done
for unit in "$root"/config/units/*; do
    printf 'file /etc/hatos/units/%s %s 644 0 0\n' "$(basename "$unit")" "$unit" >> "$root/build/initramfs.list"
done
cat >> "$root/build/initramfs.list" <<LIST
dir /usr/share 755 0 0
dir /usr/share/applications 755 0 0
dir /usr/share/icons 755 0 0
dir /usr/share/icons/hicolor 755 0 0
dir /usr/share/icons/hicolor/scalable 755 0 0
dir /usr/share/icons/hicolor/scalable/apps 755 0 0
LIST
for desktop in "$root"/config/applications/*.desktop; do
    printf 'file /usr/share/applications/%s %s 644 0 0\n' "$(basename "$desktop")" "$desktop" >> "$root/build/initramfs.list"
done
for icon in "$root"/crates/hatos-ui/assets/icons/*.svg; do
    printf 'file /usr/share/icons/hicolor/scalable/apps/hatos-%s %s 644 0 0\n' "$(basename "$icon")" "$icon" >> "$root/build/initramfs.list"
done
if [[ -n ${HATOS_JOURNAL_TLS_DIR:-} ]]; then
    tls=$(realpath -e -- "$HATOS_JOURNAL_TLS_DIR")
    cat >> "$root/build/initramfs.list" <<LIST
dir /etc/hatos/syslog 700 0 0
file /etc/hatos/syslog/ca.pem $tls/ca.pem 600 0 0
file /etc/hatos/syslog/client.pem $tls/client.pem 600 0 0
file /etc/hatos/syslog/client.key $tls/client.key 600 0 0
LIST
fi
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
