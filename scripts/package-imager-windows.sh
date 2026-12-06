#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
root=$PWD
# shellcheck source=scripts/imager-package-common.sh
source "$root/scripts/imager-package-common.sh"

target=${HATOS_IMAGER_WINDOWS_TARGET:-}
if [[ -z "$target" ]]; then
    case "$(uname -s)" in
        MINGW*|MSYS*|CYGWIN*|Windows_NT) target="x86_64-pc-windows-msvc" ;;
        *) target="x86_64-pc-windows-gnu" ;;
    esac
fi

stage_only=0
for arg in "$@"; do
    case "$arg" in
        --stage-only) stage_only=1 ;;
        *)
            echo "usage: $0 [--stage-only]" >&2
            exit 2
            ;;
    esac
done

version=$(imager_version "$root")
target_dir=${CARGO_TARGET_DIR:-"$root/target"}
cli_bin="$target_dir/$target/release/hatos-imager.exe"
gui_bin="$target_dir/$target/release/hatos-imager-gui.exe"

if [[ "${HATOS_IMAGER_SKIP_BUILD:-0}" != "1" ]]; then
    cargo build --locked --release --target "$target" -p hatos-imager-cli -p hatos-imager-gui
fi

if [[ ! -f "$cli_bin" || ! -f "$gui_bin" ]]; then
    echo "missing Windows binaries under $target_dir/$target/release" >&2
    exit 1
fi

out_root="$root/build/packages"
win_root="$out_root/windows-x86_64"
stage_dir="$win_root/hatos-imager-${version}-windows-x86_64"

rm -rf "$win_root"
mkdir -p "$stage_dir"
cp "$cli_bin" "$stage_dir/hatos-imager.exe"
cp "$gui_bin" "$stage_dir/hatos-imager-gui.exe"
cp "$root/LICENSE-MIT" "$stage_dir/LICENSE-MIT"
cp "$root/LICENSE-APACHE" "$stage_dir/LICENSE-APACHE"

echo "Staged Windows payload: $stage_dir"
if [[ "$stage_only" == "1" ]]; then
    exit 0
fi

zip_out="$out_root/hatos-imager-${version}-windows-x86_64.zip"
rm -f "$zip_out"
python3 - "$stage_dir" "$zip_out" <<'PY'
import os, sys, zipfile
src, dst = sys.argv[1], sys.argv[2]
base = os.path.basename(src)
with zipfile.ZipFile(dst, "w", compression=zipfile.ZIP_DEFLATED) as zf:
    for name in sorted(os.listdir(src)):
        full = os.path.join(src, name)
        if os.path.isfile(full):
            zf.write(full, os.path.join(base, name))
PY
echo "Built Windows ZIP: $zip_out"

if command -v wix >/dev/null 2>&1; then
    msi_out="$out_root/hatos-imager-${version}-windows-x86_64.msi"
    wix build "$root/packaging/imager/hatos-imager.wxs" \
        -d "Version=$version" \
        -d "StageDir=$stage_dir" \
        -o "$msi_out"
    echo "Built Windows MSI: $msi_out"
fi
