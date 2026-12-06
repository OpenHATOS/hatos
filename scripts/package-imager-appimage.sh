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
imager_validate_metadata "$root/packaging/imager"
imager_build_release_bins "$root"

out_root="$root/build/packages"
appdir="$out_root/appimage/HatosImager.AppDir"

rm -rf "$appdir"
mkdir -p "$appdir/usr"
imager_stage_tree "$root" "$appdir/usr"

cp "$appdir/usr/share/applications/io.github.kerryhatcher.HatosImager.desktop" \
    "$appdir/io.github.kerryhatcher.HatosImager.desktop"
cp "$appdir/usr/share/icons/hicolor/scalable/apps/io.github.kerryhatcher.HatosImager.svg" \
    "$appdir/io.github.kerryhatcher.HatosImager.svg"

if command -v rsvg-convert >/dev/null 2>&1; then
    rsvg-convert -w 256 -h 256 "$appdir/io.github.kerryhatcher.HatosImager.svg" \
        -o "$appdir/io.github.kerryhatcher.HatosImager.png"
    ln -sf "io.github.kerryhatcher.HatosImager.png" "$appdir/.DirIcon"
elif command -v magick >/dev/null 2>&1; then
    magick -background none "$appdir/io.github.kerryhatcher.HatosImager.svg" -resize 256x256 \
        "$appdir/io.github.kerryhatcher.HatosImager.png"
    ln -sf "io.github.kerryhatcher.HatosImager.png" "$appdir/.DirIcon"
else
    ln -sf "io.github.kerryhatcher.HatosImager.svg" "$appdir/.DirIcon"
fi

cat >"$appdir/AppRun" <<'APPRUN'
#!/usr/bin/env bash
set -euo pipefail
HERE="$(dirname "$(readlink -f "$0")")"
export PATH="$HERE/usr/bin:${PATH:-}"
if [[ "${1:-}" == "cli" ]]; then
    shift
    exec "$HERE/usr/bin/hatos-imager" "$@"
fi
exec "$HERE/usr/bin/hatos-imager-gui" "$@"
APPRUN
chmod 0755 "$appdir/AppRun"

echo "Staged AppDir: $appdir"
if [[ "$stage_only" == "1" ]]; then
    exit 0
fi

tool=${APPIMAGETOOL:-appimagetool}
if ! command -v "$tool" >/dev/null 2>&1; then
    echo "appimagetool not found (set APPIMAGETOOL=/path/to/appimagetool or pass --stage-only)." >&2
    echo "AppDir is staged and ready at: $appdir" >&2
    exit 1
fi

out_file="$out_root/hatos-imager-${version}-${arch}.AppImage"
ARCH="$arch" "$tool" "$appdir" "$out_file"
echo "Built AppImage: $out_file"
