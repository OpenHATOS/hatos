#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
root=$PWD
# shellcheck source=scripts/imager-package-common.sh
source "$root/scripts/imager-package-common.sh"

target="aarch64-apple-darwin"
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
cli_bin="$target_dir/$target/release/hatos-imager"
gui_bin="$target_dir/$target/release/hatos-imager-gui"

if [[ "${HATOS_IMAGER_SKIP_BUILD:-0}" != "1" ]]; then
    if [[ "$(uname -s)" != "Darwin" ]]; then
        echo "macOS ARM ($target) release builds require a macOS host (or macOS SDK cross-toolchain)." >&2
        echo "Use the GitHub Actions workflow (.github/workflows/imager-release.yml) on macos-15," >&2
        echo "or run this script natively on an Apple Silicon Mac." >&2
        exit 1
    fi
    cargo build --locked --release --target "$target" -p hatos-imager-cli -p hatos-imager-gui
fi

if [[ ! -x "$cli_bin" || ! -x "$gui_bin" ]]; then
    echo "missing macOS ARM binaries under $target_dir/$target/release" >&2
    exit 1
fi

out_root="$root/build/packages"
mac_root="$out_root/macos-arm64"
app_dir="$mac_root/HATOS Imager.app"

rm -rf "$mac_root"
mkdir -p "$app_dir/Contents/MacOS" "$app_dir/Contents/Resources"

install -m0755 "$cli_bin" "$app_dir/Contents/MacOS/hatos-imager"
install -m0755 "$gui_bin" "$app_dir/Contents/MacOS/hatos-imager-gui"
install -m0644 "$root/assets/hatos-hat.svg" "$app_dir/Contents/Resources/hatos-imager.svg"
install -m0644 "$root/LICENSE-MIT" "$app_dir/Contents/Resources/LICENSE-MIT"
install -m0644 "$root/LICENSE-APACHE" "$app_dir/Contents/Resources/LICENSE-APACHE"
sed "s/@VERSION@/$version/g" "$root/packaging/imager/Info.plist" >"$app_dir/Contents/Info.plist"

echo "Staged macOS ARM app bundle: $app_dir"
if [[ "$stage_only" == "1" ]]; then
    exit 0
fi

tarball="$out_root/hatos-imager-${version}-macos-arm64.tar.gz"
tar -C "$mac_root" -czf "$tarball" "HATOS Imager.app"
echo "Built macOS ARM tarball: $tarball"

if command -v hdiutil >/dev/null 2>&1; then
    dmg_stage="$mac_root/dmg-stage"
    mkdir -p "$dmg_stage"
    cp -R "$app_dir" "$dmg_stage/"
    ln -s /Applications "$dmg_stage/Applications"
    dmg_out="$out_root/hatos-imager-${version}-macos-arm64.dmg"
    rm -f "$dmg_out"
    hdiutil create -volname "HATOS Imager" -srcfolder "$dmg_stage" -ov -format UDZO "$dmg_out"
    echo "Built macOS ARM DMG: $dmg_out"
fi
