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
guest_target=x86_64-unknown-linux-musl
guest_tools=$out/guest-tools
ssh_dir=$out/ssh
source scripts/guest-tools.sh
install_guest_tools "$root" "$guest_tools" "$out/guest-tool-target" "$guest_target"
cargo run --locked --quiet -p hatos-sshd -- --keygen "$ssh_dir"
export CARGO_TARGET_DIR=$out/guest-target
export HATOS_BUILD_COMMIT
HATOS_BUILD_COMMIT=$(git describe --always --dirty --abbrev=12)
build_linux_guest "$guest_target"
bash scripts/linux-guest-manifest.sh x86_64 "$CARGO_TARGET_DIR/$guest_target/release" \
    "$guest_tools" "$ssh_dir" "$stage/guest.list"
# Check every executable staged in the guest, including installed applets.
while read -r kind guest source mode _; do
    if [[ $kind == file && $mode == 755 ]]; then
        if ! LC_ALL=C readelf -h -l -- "$source" | awk '
            /Machine:.*Advanced Micro Devices X86-64/ { native = 1 }
            $1 == "INTERP" { dynamic = 1 }
            END { exit !native || dynamic }
        '; then
            printf 'Expected a static x86-64 guest executable: %s\n' "$guest" >&2
            exit 1
        fi
    fi
done < "$stage/guest.list"
python3 scripts/sd-root-manifest.py linux --input "$stage/guest.list" --output "$stage/root.list"
python3 scripts/sd-boot-manifest.py linux --input "$stage/guest.list" --output "$stage/boot.list"
python3 scripts/pack-initramfs.py "$stage/boot.list" "$stage/boot.cpio"
unset CARGO_TARGET_DIR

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
