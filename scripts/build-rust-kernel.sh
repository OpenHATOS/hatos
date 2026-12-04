#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
out="$root/build/rust-kernel"
mkdir -p "$out" "$root/build/rootfs/proc" "$root/build/rootfs/dev"

# Build the unmodified HATOS ARM64 musl userspace and pack the initramfs CPIO archive.
cargo run --locked --quiet -p hatos-sshd -- --keygen "$root/build/ssh"
guest_tools="$root/build/guest-tools"
coreutils_applets=(
    arch base32 base64 basename basenc cat chmod comm
    cp csplit cut date dd dir dircolors dirname du echo env expand expr
    factor false fmt fold head hostid join link ln ls mkdir mktemp mv
    nl numfmt od paste pathchk pr printenv printf ptx pwd readlink realpath
    rm rmdir seq shred shuf
    sleep sort split stat sum tac tail tee test touch tr true truncate tsort
    tty uname unexpand uniq unlink vdir wc whoami yes
)
if [[ ! -x "$guest_tools/bin/brush" ]]; then
    cargo install --config "$root/.cargo/config.toml" --offline --locked --version '=0.5.0' \
        --target aarch64-unknown-linux-musl --root "$guest_tools" \
        --target-dir "$root/target/guest-tools" brush-shell
fi
if [[ ! -x "$guest_tools/bin/coreutils" ]]; then
    coreutils_features=$(IFS=,; printf '%s' "${coreutils_applets[*]}")
    cargo install --config "$root/.cargo/config.toml" --offline --locked --version '=0.13.0' \
        --target aarch64-unknown-linux-musl --root "$guest_tools" \
        --target-dir "$root/target/guest-tools" \
        --no-default-features --features "$coreutils_features" coreutils
fi
# Guest crates with vendored C dependencies (ring, fff-search) need target musl headers.
guest_zig=${HATOS_ZIG:-$(python3 scripts/prepare-zig.py)}
guest_packages=(
    -p hatos-init -p hatos-console -p hatosctl -p hatos-net
    -p hatos-sshd -p hatos-shell -p hatos-fff
)
if [[ ${HATOS_RUST_KERNEL_HEADLESS:-0} != 1 ]]; then
    guest_packages+=(-p hatos-compositor -p hatos-ui)
fi
HATOS_ZIG="$guest_zig" CC_aarch64_unknown_linux_musl="$root/scripts/guest-zig-cc" \
    cargo build --locked --release --target aarch64-unknown-linux-musl "${guest_packages[@]}"
cp target/aarch64-unknown-linux-musl/release/hatos-init "$root/build/rootfs/init"

cat > "$root/build/initramfs.list" <<LIST
dir /etc 755 0 0
dir /etc/hatos 755 0 0
dir /etc/hatos/units 755 0 0
dir /etc/hatos/licenses 755 0 0
file /etc/hatos/licenses/brush.txt $root/config/licenses/brush.txt 644 0 0
file /etc/hatos/licenses/coreutils.txt $root/config/licenses/coreutils.txt 644 0 0
file /etc/hatos/licenses/fff.txt $root/config/licenses/fff.txt 644 0 0
dir /etc/ssh 700 0 0
file /etc/ssh/host_key $root/build/ssh/host_key 600 0 0
file /etc/ssh/authorized_keys $root/build/ssh/id_ed25519.pub 600 0 0
file /etc/resolv.conf $root/config/resolv.conf 644 0 0
file /etc/hosts $root/config/hosts 644 0 0
dir /run 755 0 0
dir /tmp 1777 0 0
dir /bin 755 0 0
file /bin/fff $root/target/aarch64-unknown-linux-musl/release/fff 755 0 0
file /bin/brush $guest_tools/bin/brush 755 0 0
file /bin/coreutils $guest_tools/bin/coreutils 755 0 0
file /bin/hatos-console $root/target/aarch64-unknown-linux-musl/release/hatos-console 755 0 0
file /bin/hatosctl $root/target/aarch64-unknown-linux-musl/release/hatosctl 755 0 0
file /bin/hatos-net $root/target/aarch64-unknown-linux-musl/release/hatos-net 755 0 0
file /bin/hatos-sshd $root/target/aarch64-unknown-linux-musl/release/hatos-sshd 755 0 0
file /bin/hatos-shell $root/target/aarch64-unknown-linux-musl/release/hatos-shell 755 0 0
dir /dev 755 0 0
nod /dev/console 600 0 0 c 5 1
dir /proc 755 0 0
dir /sys 755 0 0
file /init $root/build/rootfs/init 755 0 0
LIST
if [[ ${HATOS_RUST_KERNEL_HEADLESS:-0} != 1 ]]; then
    cat >> "$root/build/initramfs.list" <<LIST
file /bin/hatos-compositor $root/target/aarch64-unknown-linux-musl/release/hatos-compositor 755 0 0
file /bin/hatos-ui $root/target/aarch64-unknown-linux-musl/release/hatos-ui 755 0 0
LIST
fi
for applet in "${coreutils_applets[@]}"; do
    printf 'slink /bin/%s coreutils 777 0 0\n' "$applet" >> "$root/build/initramfs.list"
done
for unit in "$root"/config/units/*; do
    printf 'file /etc/hatos/units/%s %s 644 0 0\n' "$(basename "$unit")" "$unit" >> "$root/build/initramfs.list"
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

python3 scripts/pack-initramfs.py "$root/build/initramfs.list" "$out/initramfs.cpio"

# Compile the standalone BCM2837 QEMU device tree (requires no Linux checkout).
dtc -I dts -O dtb -o "$out/qemu-raspi3b.dtb" "$root/kernel/dts/qemu-raspi3b.dts"

# Build the bare-metal AArch64 Rust kernel with embedded initramfs and emit a Linux-format Image.
HATOS_INITRAMFS_CPIO="$out/initramfs.cpio" \
    cargo build --manifest-path "$root/kernel/Cargo.toml" \
    --locked --release --target aarch64-unknown-none-softfloat -p hatos-kernel

aarch64-linux-gnu-objcopy -O binary \
    "$root/kernel/target/aarch64-unknown-none-softfloat/release/hatos-kernel" \
    "$out/Image"
