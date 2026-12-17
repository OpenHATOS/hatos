#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
out="$root/build/rust-kernel"
# shellcheck source=scripts/sd-build-lock.sh
source "$root/scripts/sd-build-lock.sh"
rm -f -- "$out/generation"
mkdir -p "$out" "$root/build/rootfs/proc" "$root/build/rootfs/dev"

# Build the unmodified HATOS ARM64 musl userspace and pack the initramfs CPIO archive.
if [[ ${HATOS_PUBLIC_RELEASE:-0} != 1 ]]; then
    cargo run --locked --quiet -p hatos-sshd -- --keygen "$root/build/ssh"
fi
guest_tools="$root/build/guest-tools"
# shellcheck source=scripts/guest-tools.sh
source "$root/scripts/guest-tools.sh"
if [[ ! -x "$guest_tools/bin/brush" || ! -x "$guest_tools/bin/coreutils" || ! -x "$guest_tools/bin/diffutils" ]]; then
    install_guest_tools "$root" "$guest_tools" "$root/target/guest-tools"
fi
guest_packages=(
    -p hatos-init -p hatos-clock -p hatos-mount -p hatos-console -p hatos-net -p hatos-otel-collector -p hatos-obsd
    -p hatos-sshd -p hatos-shell -p hatos-ff -p hatos-git -p hatos-rg
)
if [[ ${HATOS_RUST_KERNEL_HEADLESS:-0} != 1 ]]; then
    guest_packages+=(-p hatos-compositor -p hatos-ui)
fi
# hatos-otel labels every reading with the build's git description.
HATOS_BUILD_COMMIT=$(git describe --always --dirty --abbrev=12 2>/dev/null || echo unknown)
export HATOS_BUILD_COMMIT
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
slink /etc/resolv.conf ../run/hatos/resolv.conf 777 0 0
file /etc/hosts $root/config/hosts 644 0 0
dir /run 755 0 0
dir /tmp 1777 0 0
dir /bin 755 0 0
file /bin/hff $root/target/aarch64-unknown-linux-musl/release/hff 755 0 0
file /bin/hgit $root/target/aarch64-unknown-linux-musl/release/hgit 755 0 0
file /bin/hrg $root/target/aarch64-unknown-linux-musl/release/hrg 755 0 0
file /bin/brush $guest_tools/bin/brush 755 0 0
file /bin/coreutils $guest_tools/bin/coreutils 755 0 0
file /bin/diffutils $guest_tools/bin/diffutils 755 0 0
file /bin/hatos-console $root/target/aarch64-unknown-linux-musl/release/hatos-console 755 0 0
file /bin/hatos-clock $root/target/aarch64-unknown-linux-musl/release/hatos-clock 755 0 0
file /bin/hatos-mount $root/target/aarch64-unknown-linux-musl/release/hatos-mount 755 0 0
file /bin/hatosctl $root/target/aarch64-unknown-linux-musl/release/hatosctl 755 0 0
file /bin/hatos-net $root/target/aarch64-unknown-linux-musl/release/hatos-net 755 0 0
file /bin/hatos-otel-collector $root/target/aarch64-unknown-linux-musl/release/hatos-otel-collector 755 0 0
file /bin/hatos-obsd $root/target/aarch64-unknown-linux-musl/release/hatos-obsd 755 0 0
file /bin/hatos-sshd $root/target/aarch64-unknown-linux-musl/release/hatos-sshd 755 0 0
file /bin/hatos-shell $root/target/aarch64-unknown-linux-musl/release/hatos-shell 755 0 0
dir /dev 755 0 0
nod /dev/console 600 0 0 c 5 1
dir /proc 755 0 0
dir /sys 755 0 0
dir /sysroot 755 0 0
file /init $root/build/rootfs/init 755 0 0
LIST
if [[ ${HATOS_RUST_KERNEL_HEADLESS:-0} != 1 ]]; then
    cat >> "$root/build/initramfs.list" <<LIST
file /bin/hatos-compositor $root/target/aarch64-unknown-linux-musl/release/hatos-compositor 755 0 0
file /bin/hatos-ui $root/target/aarch64-unknown-linux-musl/release/hatos-ui 755 0 0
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
fi
if [[ ${HATOS_PUBLIC_RELEASE:-0} != 1 ]]; then
    cat >> "$root/build/initramfs.list" <<LIST
dir /etc/ssh 700 0 0
file /etc/ssh/host_key $root/build/ssh/host_key 600 0 0
file /etc/ssh/authorized_keys $root/build/ssh/id_ed25519.pub 600 0 0
LIST
fi
for applet in "${coreutils_applets[@]}"; do
    printf 'slink /bin/%s coreutils 777 0 0\n' "$applet" >> "$root/build/initramfs.list"
done
for applet in "${diffutils_applets[@]}"; do
    printf 'slink /bin/%s diffutils 777 0 0\n' "$applet" >> "$root/build/initramfs.list"
done
for unit in "$root"/config/units/*; do
    printf 'file /etc/hatos/units/%s %s 644 0 0\n' "$(basename "$unit")" "$unit" >> "$root/build/initramfs.list"
done
# When OpenObserve is installed on this host, embed the development client certificate so the
# guest can export telemetry (HATOS_OTEL=off skips it). Development images only.
otel_config=${XDG_CONFIG_HOME:-$HOME/.config}
if [[ ${HATOS_PUBLIC_RELEASE:-0} != 1 && -z ${HATOS_JOURNAL_TLS_DIR:-} && ${HATOS_OTEL:-on} != off \
    && -f "$otel_config/hatos-openobserve/credentials.env" && -f "$otel_config/hatos-logd/tls/client.key" ]]; then
    HATOS_JOURNAL_TLS_DIR="$otel_config/hatos-logd/tls"
fi
if [[ ${HATOS_PUBLIC_RELEASE:-0} != 1 && -n ${HATOS_JOURNAL_TLS_DIR:-} ]]; then
    tls=$(realpath -e -- "$HATOS_JOURNAL_TLS_DIR")
    cat >> "$root/build/initramfs.list" <<LIST
dir /etc/hatos/syslog 700 0 0
file /etc/hatos/syslog/ca.pem $tls/ca.pem 600 0 0
file /etc/hatos/syslog/client.pem $tls/client.pem 600 0 0
file /etc/hatos/syslog/client.key $tls/client.key 600 0 0
LIST
fi
if [[ -f "$root/build/firmware/brcm/brcmfmac43430-sdio.bin" && -f "$root/build/firmware/brcm/brcmfmac43430-sdio.txt" ]]; then
    cat >> "$root/build/initramfs.list" <<LIST
dir /lib 755 0 0
dir /lib/firmware 755 0 0
dir /lib/firmware/brcm 755 0 0
file /lib/firmware/brcm/brcmfmac43430-sdio.bin $root/build/firmware/brcm/brcmfmac43430-sdio.bin 644 0 0
file /lib/firmware/brcm/brcmfmac43430-sdio.txt $root/build/firmware/brcm/brcmfmac43430-sdio.txt 644 0 0
LIST
    if [[ -f "$root/build/firmware/brcm/brcmfmac43430-sdio.clm_blob" ]]; then
        printf 'file /lib/firmware/brcm/brcmfmac43430-sdio.clm_blob %s 644 0 0\n' \
            "$root/build/firmware/brcm/brcmfmac43430-sdio.clm_blob" >> "$root/build/initramfs.list"
    fi
fi

python3 scripts/sd-root-manifest.py rust
python3 scripts/sd-boot-manifest.py rust
python3 scripts/pack-initramfs.py "$out/initramfs-boot.list" "$out/initramfs-boot.cpio"
python3 scripts/pack-initramfs.py "$root/build/initramfs.list" "$out/initramfs.cpio"

# Compile the standalone BCM2837 QEMU device tree (requires no Linux checkout).
dtc -I dts -O dtb -o "$out/qemu-raspi3b.dtb" "$root/kernel/dts/qemu-raspi3b.dts"

# Build the bare-metal AArch64 Rust kernel with embedded initramfs and emit a Linux-format Image.
HATOS_INITRAMFS_CPIO="$out/initramfs-boot.cpio" \
    cargo build --manifest-path "$root/kernel/Cargo.toml" \
    --locked --release --target aarch64-unknown-none-softfloat -p hatos-kernel

objcopy=${OBJCOPY:-}
if [[ -z "$objcopy" ]]; then
    if command -v aarch64-linux-gnu-objcopy >/dev/null 2>&1; then
        objcopy=aarch64-linux-gnu-objcopy
    else
        objcopy=objcopy
    fi
fi
# Stamp the build ID into a copy of the ELF, keep that copy as the symbol file
# for scripts/hatos_symbolize.py, and make the Image from it so both agree.
cp "$root/kernel/target/aarch64-unknown-none-softfloat/release/hatos-kernel" "$out/Image.sym"
python3 "$root/scripts/kernel_build_id.py" stamp "$out/Image.sym" --id-file "$out/Image.build-id" >/dev/null
"$objcopy" -O binary "$out/Image.sym" "$out/Image"

python3 -c 'import secrets; print(secrets.token_hex(16))' > "$out/generation"
