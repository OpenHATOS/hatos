#!/usr/bin/env bash
# Build one EFI file (Linux plus the full HATOS root as an initramfs) that boots
# HATOS from RAM on real x86-64 hardware, for example over iPXE.
# Output: build/x86-netboot/hatos-netboot.efi. Uses its own output directory and
# lock so it does not disturb build-x86-linux.sh.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
out=$root/build/x86-netboot
stage=$out/stage
mkdir -p "$stage" "$out/kernel"
exec 9>"$out/build.lock"
flock 9
guest_target=x86_64-unknown-linux-musl
guest_tools=$out/guest-tools
ssh_dir=$out/ssh
source scripts/guest-tools.sh
# Optional: seed the guest tools and Cargo cache from the QEMU build to save time.
if [[ ! -x $guest_tools/bin/brush && -d $root/build/x86-linux/guest-tools ]]; then
    cp -a "$root/build/x86-linux/guest-tools" "$guest_tools"
fi
if [[ ! -d $out/guest-target && -d $root/build/x86-linux/guest-target ]]; then
    cp -a --reflink=auto "$root/build/x86-linux/guest-target" "$out/guest-target"
fi
install_guest_tools "$root" "$guest_tools" "$out/guest-tool-target" "$guest_target"
cargo run --locked --quiet -p hatos-sshd -- --keygen "$ssh_dir"
export CARGO_TARGET_DIR=$out/guest-target
export HATOS_BUILD_COMMIT
HATOS_BUILD_COMMIT=$(git describe --always --dirty --abbrev=12)
build_linux_guest "$guest_target"
cargo build --locked --release --target "$guest_target" -p hatos-rack
bash scripts/linux-guest-manifest.sh x86_64 "$CARGO_TARGET_DIR/$guest_target/release" \
    "$guest_tools" "$ssh_dir" "$stage/guest.list"
unset CARGO_TARGET_DIR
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
# The full manifest holds /etc/hatos/full-system, so hatos-init runs the whole
# system from this initramfs when the command line has no hatos.root=.
python3 scripts/order-initramfs-manifest.py "$stage/guest.list" "$stage/guest-ordered.list"
python3 scripts/pack-initramfs.py "$stage/guest-ordered.list" "$stage/full.cpio"
grep -v '^CONFIG_CMDLINE=' config/qemu-x86-64.config > "$stage/linux.config"
{
  cat config/x86-64-netboot.config config/x86-wifi.config config/x86-sound.config
  printf 'CONFIG_EXTRA_FIRMWARE_DIR="%s"\n' "$root/config/firmware"
  printf 'CONFIG_INITRAMFS_SOURCE="%s/full.cpio"\n' "$stage"
} >> "$stage/linux.config"
make -C linux O="$out/kernel" ARCH=x86 KCONFIG_ALLCONFIG="$stage/linux.config" allnoconfig
make -C linux O="$out/kernel" ARCH=x86 -j"${JOBS:-8}" bzImage
cp "$out/kernel/arch/x86/boot/bzImage" "$out/hatos-netboot.efi.tmp"
mv -f "$out/hatos-netboot.efi.tmp" "$out/hatos-netboot.efi"
