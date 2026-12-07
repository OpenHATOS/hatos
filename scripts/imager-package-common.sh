#!/usr/bin/env bash
# Shared helpers for HATOS Imager Linux packaging scripts (RPM/DNF, AppImage, Flatpak).

imager_version() {
    python3 - "$1/Cargo.toml" <<'PY'
import sys, tomllib
with open(sys.argv[1], "rb") as fh:
    data = tomllib.load(fh)
print(data["workspace"]["package"]["version"])
PY
}

imager_build_release_bins() {
    local root=$1
    local skip_build=${HATOS_IMAGER_SKIP_BUILD:-0}
    if [[ "$skip_build" != "1" ]]; then
        cargo build --locked --release -p hatos-imager-cli -p hatos-imager-gui
    fi
    local target_dir=${CARGO_TARGET_DIR:-"$root/target"}
    IMAGER_CLI_BIN="$target_dir/release/hatos-imager"
    IMAGER_GUI_BIN="$target_dir/release/hatos-imager-gui"
    if [[ ! -x "$IMAGER_CLI_BIN" || ! -x "$IMAGER_GUI_BIN" ]]; then
        echo "missing release binaries in $target_dir/release" >&2
        exit 1
    fi
}

imager_validate_metadata() {
    local pkg_dir=$1
    if command -v desktop-file-validate >/dev/null 2>&1; then
        desktop-file-validate "$pkg_dir/io.github.kerryhatcher.HatosImager.desktop"
    fi
    if command -v appstreamcli >/dev/null 2>&1; then
        appstreamcli validate --no-net "$pkg_dir/io.github.kerryhatcher.HatosImager.metainfo.xml"
    fi
    python3 - "$pkg_dir/io.github.kerryhatcher.hatos-imager.policy" <<'PY'
import sys, xml.etree.ElementTree as ET
ET.parse(sys.argv[1])
PY
}

imager_stage_tree() {
    local root=$1
    local stage=$2
    local pkg_dir="$root/packaging/imager"
    rm -rf "$stage"
    mkdir -p \
        "$stage/bin" \
        "$stage/share/applications" \
        "$stage/share/metainfo" \
        "$stage/share/icons/hicolor/scalable/apps" \
        "$stage/share/polkit-1/actions"

    install -m0755 "$IMAGER_CLI_BIN" "$stage/bin/hatos-imager"
    install -m0755 "$IMAGER_GUI_BIN" "$stage/bin/hatos-imager-gui"
    install -m0644 "$pkg_dir/io.github.kerryhatcher.HatosImager.desktop" \
        "$stage/share/applications/io.github.kerryhatcher.HatosImager.desktop"
    install -m0644 "$pkg_dir/io.github.kerryhatcher.HatosImager.metainfo.xml" \
        "$stage/share/metainfo/io.github.kerryhatcher.HatosImager.metainfo.xml"
    install -m0644 "$root/assets/hatos-hat.svg" \
        "$stage/share/icons/hicolor/scalable/apps/io.github.kerryhatcher.HatosImager.svg"
    install -m0644 "$pkg_dir/io.github.kerryhatcher.hatos-imager.policy" \
        "$stage/share/polkit-1/actions/io.github.kerryhatcher.hatos-imager.policy"
    install -m0644 "$root/LICENSE-MIT" "$stage/LICENSE-MIT"
    install -m0644 "$root/LICENSE-APACHE" "$stage/LICENSE-APACHE"
}
