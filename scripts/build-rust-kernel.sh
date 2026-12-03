#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
out="$root/build/rust-kernel"
mkdir -p "$out" "$root/build/rootfs/proc" "$root/build/rootfs/dev"

# Build the unmodified HATOS ARM64 musl userspace and pack the initramfs CPIO archive.
cargo run --locked --quiet -p hatos-sshd -- --keygen "$root/build/ssh"
cargo build --locked --release --target aarch64-unknown-linux-musl --workspace
cp target/aarch64-unknown-linux-musl/release/hatos-init "$root/build/rootfs/init"

cat > "$root/build/initramfs.list" <<LIST
dir /etc 755 0 0
dir /etc/hatos 755 0 0
dir /etc/hatos/units 755 0 0
dir /etc/ssh 700 0 0
file /etc/ssh/host_key $root/build/ssh/host_key 600 0 0
file /etc/ssh/authorized_keys $root/build/ssh/id_ed25519.pub 600 0 0
file /etc/resolv.conf $root/config/resolv.conf 644 0 0
file /etc/hosts $root/config/hosts 644 0 0
dir /run 755 0 0
dir /bin 755 0 0
file /bin/hatos-console $root/target/aarch64-unknown-linux-musl/release/hatos-console 755 0 0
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
file /init $root/build/rootfs/init 755 0 0
LIST
for unit in "$root"/config/units/*; do
    printf 'file /etc/hatos/units/%s %s 644 0 0\n' "$(basename "$unit")" "$unit" >> "$root/build/initramfs.list"
done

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
