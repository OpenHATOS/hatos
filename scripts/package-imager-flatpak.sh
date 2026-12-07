#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
root=$PWD
# shellcheck source=scripts/imager-package-common.sh
source "$root/scripts/imager-package-common.sh"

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
arch=$(uname -m)
app_id="io.github.kerryhatcher.HatosImager"
imager_validate_metadata "$root/packaging/imager"
imager_build_release_bins "$root"

out_root="$root/build/packages"
fp_root="$out_root/flatpak"
stage_dir="$fp_root/stage"
build_dir="$fp_root/build-dir"
repo_dir="$fp_root/repo"

rm -rf "$fp_root"
mkdir -p "$fp_root"
imager_stage_tree "$root" "$stage_dir"
cp "$root/packaging/imager/${app_id}.yml" "$fp_root/${app_id}.yml"

echo "Staged Flatpak manifest and payload: $fp_root/${app_id}.yml"
if [[ "$stage_only" == "1" ]]; then
    exit 0
fi

if ! command -v flatpak-builder >/dev/null 2>&1 || ! command -v flatpak >/dev/null 2>&1; then
    echo "flatpak and flatpak-builder are required (install on Fedora with: sudo dnf install flatpak flatpak-builder)." >&2
    echo "Manifest and staged payload are ready at: $fp_root" >&2
    exit 1
fi

flatpak-builder --force-clean --state-dir="$fp_root/state" --repo="$repo_dir" "$build_dir" "$fp_root/${app_id}.yml"
bundle="$out_root/hatos-imager-${version}-${arch}.flatpak"
flatpak build-bundle "$repo_dir" "$bundle" "$app_id"
echo "Built Flatpak bundle: $bundle"
echo "Install with: flatpak install --user $bundle"
