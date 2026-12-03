#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
out="$root/build/linux-qemu"
cargo run --locked --quiet -p hatos-sshd -- --keygen "$root/build/ssh"
mkdir -p "$out" "$root/build/rootfs/proc" "$root/build/rootfs/dev"
guest_tools="$root/build/guest-tools"
cargo install --config "$root/.cargo/config.toml" --locked --version '=0.5.0' --target aarch64-unknown-linux-musl \
    --root "$guest_tools" --target-dir "$root/target/guest-tools" brush-shell
# Select applets that build with the guest toolchain without a C sysroot.
coreutils_applets=(
    arch base32 base64 basename basenc cat chmod comm
    cp csplit cut date dd dir dircolors dirname du echo env expand expr
    factor false fmt fold head hostid join link ln ls mkdir mktemp mv
    nl numfmt od paste pathchk pr printenv printf ptx pwd readlink realpath
    rm rmdir seq shred shuf
    sleep sort split stat sum tac tail tee test touch tr true truncate tsort
    tty uname unexpand uniq unlink vdir wc whoami yes
)
coreutils_features=$(IFS=,; printf '%s' "${coreutils_applets[*]}")
cargo install --config "$root/.cargo/config.toml" --locked --version '=0.13.0' \
    --target aarch64-unknown-linux-musl --root "$guest_tools" --target-dir "$root/target/guest-tools" \
    --no-default-features --features "$coreutils_features" coreutils
cargo build --locked --release --target aarch64-unknown-linux-musl --workspace --exclude hatos-fff
# FFF's vendored C dependencies need target musl headers.
fff_zig=${HATOS_ZIG:-$(python3 scripts/prepare-zig.py)}
HATOS_ZIG="$fff_zig" CC_aarch64_unknown_linux_musl="$root/scripts/guest-zig-cc" \
    cargo build --locked --release --target aarch64-unknown-linux-musl -p hatos-fff
cp target/aarch64-unknown-linux-musl/release/hatos-init "$root/build/rootfs/init"
cat > "$root/build/initramfs.list" <<LIST
dir /etc 755 0 0
dir /etc/hatos 755 0 0
dir /etc/hatos/units 755 0 0
dir /etc/hatos/licenses 755 0 0
file /etc/hatos/licenses/brush.txt $root/config/licenses/brush.txt 644 0 0
file /etc/hatos/licenses/coreutils.txt $root/config/licenses/coreutils.txt 644 0 0
file /etc/hatos/licenses/fff.txt $root/config/licenses/fff.txt 644 0 0
file /etc/hatos/licenses/ripgrep.txt $root/config/licenses/ripgrep.txt 644 0 0
dir /etc/ssh 700 0 0
file /etc/ssh/host_key $root/build/ssh/host_key 600 0 0
file /etc/ssh/authorized_keys $root/build/ssh/id_ed25519.pub 600 0 0
file /etc/resolv.conf $root/config/resolv.conf 644 0 0
file /etc/hosts $root/config/hosts 644 0 0
dir /run 755 0 0
dir /bin 755 0 0
dir /tmp 1777 0 0
file /bin/fff $root/target/aarch64-unknown-linux-musl/release/fff 755 0 0
file /bin/hrg $root/target/aarch64-unknown-linux-musl/release/hrg 755 0 0
file /bin/brush $guest_tools/bin/brush 755 0 0
file /bin/coreutils $guest_tools/bin/coreutils 755 0 0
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
for applet in "${coreutils_applets[@]}"; do
    printf 'slink /bin/%s coreutils 777 0 0\n' "$applet" >> "$root/build/initramfs.list"
done
for unit in "$root"/config/units/*; do
    printf 'file /etc/hatos/units/%s %s 644 0 0\n' "$(basename "$unit")" "$unit" >> "$root/build/initramfs.list"
done
cp config/qemu-pi3.config "$out/seed.config"
printf 'CONFIG_INITRAMFS_SOURCE="%s/build/initramfs.list"\n' "$root" >> "$out/seed.config"
export ARCH=arm64 CROSS_COMPILE=${CROSS_COMPILE:-aarch64-linux-gnu-}
make -C linux O="$out" KCONFIG_ALLCONFIG="$out/seed.config" allnoconfig
make -C linux O="$out" -j"${JOBS:-$(nproc)}" Image broadcom/bcm2837-rpi-3-b.dtb
python3 scripts/prepare-display.py
