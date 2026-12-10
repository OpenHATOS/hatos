#!/usr/bin/env bash
# The caller holds the x86 build lock while using the staged payload.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
out=$root/build/x86-linux
stage=$out/stage
mkdir -p "$stage"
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
cargo build --locked --release --target "$guest_target" -p hatos-rack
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
