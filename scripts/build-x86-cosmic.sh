#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
out=$root/build/x86-cosmic
shared=$root/build/x86-linux
config=$root/config/cosmic-vm
alpine=$(realpath -- "${HATOS_COSMIC_ROOT:?Set HATOS_COSMIC_ROOT to the unpacked Alpine COSMIC payload}")
mkdir -p "$out" "$shared"
exec 8>"$out/build.lock"
flock 8
stage=$(mktemp -d "$out/stage.XXXXXX")
trap 'rm -r -- "$stage"' EXIT
binaries=(init)
stage_args=()
if [[ ${HATOS_X86_WIFI:-0} == 1 ]]; then
    if [[ ${HATOS_X86_INSTALLER:-0} == 1 || ${HATOS_X86_RUST_DATA:-0} == 1 ||
          -n ${HATOS_JOURNAL_TLS_DIR:-} ]]; then
        echo 'Wi-Fi requires a Linux RAM boot without private journal files.' >&2
        exit 1
    fi
    umask 077
    : "${HATOS_WIFI_RECIPIENT:?Set the disposable age recipient for this boot}"
    sops exec-env "${HATOS_WIFI_SOPS:-$HOME/secrets/secrets.env}" \
        'python3 scripts/seal-x86-wifi.py "$HATOS_WIFI_RECIPIENT"' > "$stage/wifi.age"
    stage_args+=(--wifi)
fi
if [[ ${HATOS_X86_INSTALLER:-0} == 1 ]]; then
    stage_args+=(--installed)
fi
image=boot.efi
if [[ -n ${HATOS_COSMIC_STORE_BIN:-} ]]; then
    stage_args+=(--store-binary "$HATOS_COSMIC_STORE_BIN")
fi
if [[ ${HATOS_X86_RUST_DATA:-0} == 1 ]]; then
    if [[ ${HATOS_X86_INSTALLER:-0} == 1 ]]; then
        echo 'The installer uses NVMe, not the VM VirtIO data volume.' >&2
        exit 1
    fi
    stage_args+=(--persistent-data)
    image=boot-data.efi
fi
if [[ ${HATOS_X86_RUST_DATA:-0} == 1 || ${HATOS_X86_INSTALLER:-0} == 1 ]]; then
    # Reuse the musl startup files from the required guest Rust target.
    libdir=$(rustc --print target-libdir --target x86_64-unknown-linux-musl)
    cp "$libdir"/self-contained/{Scrt1,crti,crtn}.o "$stage/"
fi
if [[ ${HATOS_FIREFOX_THROWAWAY:-0} == 1 ]]; then
    # THROWAWAY (specs/001-firefox-on-hatos, T015): a measurement image, never shipped. It has
    # its own output file, so boot.efi is not replaced.
    if [[ ${HATOS_X86_INSTALLER:-0} == 1 || ${HATOS_X86_WIFI:-0} == 1 ||
          ${HATOS_X86_RUST_DATA:-0} == 1 || ${HATOS_X86_HARDWARE:-0} == 1 ||
          -n ${HATOS_COSMIC_STORE_BIN:-} ]]; then
        echo 'The Firefox throwaway image is a plain COSMIC VM boot image.' >&2
        exit 1
    fi
    if [[ ! -f $root/build/firefox/payload/bin/firefox-esr ]]; then
        echo 'Run just build-firefox-package first: no payload under build/firefox/payload.' >&2
        exit 1
    fi
    stage_args+=(--firefox-payload "$root/build/firefox/payload" --syscall-log --firefox-probe)
    image=boot-firefox-throwaway.efi
fi
if [[ ${HATOS_FIREFOX_SMOKE:-0} == 1 ]]; then
    # SMOKE (specs/001-firefox-on-hatos, T061): a test image, never shipped. It needs the data
    # volume, because rack keeps the package under /var on it. It has no Firefox file.
    if [[ ${HATOS_X86_RUST_DATA:-0} != 1 || ${HATOS_X86_INSTALLER:-0} == 1 ||
          ${HATOS_X86_WIFI:-0} == 1 || ${HATOS_X86_HARDWARE:-0} == 1 ||
          ${HATOS_FIREFOX_THROWAWAY:-0} == 1 || -n ${HATOS_COSMIC_STORE_BIN:-} ]]; then
        echo 'The Firefox smoke image needs HATOS_X86_RUST_DATA=1 and no other image option.' >&2
        exit 1
    fi
    # The kernel's refused-request log (contract K8) is on, so a failed run shows what Firefox asked for.
    stage_args+=(--firefox-smoke --syscall-log)
    image=boot-data-firefox-smoke.efi
    if [[ -n ${HATOS_FIREFOX_SMOKE_BASE_GENERATION:-} ]]; then
        # LIFECYCLE (specs/001-firefox-on-hatos, T091): the base after a base update. It gets its own image,
        # so the generation 1 smoke image is not replaced. Its base is the same except for one file.
        stage_args+=(--firefox-smoke-base-generation "$HATOS_FIREFOX_SMOKE_BASE_GENERATION")
        image=boot-data-firefox-smoke-base$HATOS_FIREFOX_SMOKE_BASE_GENERATION.efi
    fi
fi
if [[ ${HATOS_COSMIC_EDITOR_PROOF:-0} == 1 ]]; then
    binaries+=(verify-editor)
    stage_args+=(--editor-proof)
fi
for binary in "${binaries[@]}"; do
    rustc --edition 2024 --target x86_64-unknown-linux-musl -C panic=abort -C opt-level=2 \
        "$config/$binary.rs" -o "$stage/$binary"
done
CARGO_TARGET_DIR="$out/session-target" cargo build --locked --release \
    --target x86_64-unknown-linux-musl --manifest-path "$config/session-service/Cargo.toml"
cp "$out/session-target/x86_64-unknown-linux-musl/release/hatos-cosmic-session-service" \
    "$stage/session-service"
(
    flock 9
    bash scripts/stage-x86-guest.sh
    python3 scripts/stage-x86-cosmic.py "$alpine" "$stage" "${stage_args[@]}"
    if [[ ${HATOS_X86_INSTALLER:-0} == 1 ]]; then
        unset HATOS_INITRAMFS_CPIO
        CARGO_TARGET_DIR="$out/kernel-target" cargo build --locked --manifest-path kernel/Cargo.toml \
            --release --target x86_64-unknown-uefi -p hatos-kernel --features x86-installed --bin hatos-kernel-x86
        bash scripts/build-x86-installer.sh \
            "$out/kernel-target/x86_64-unknown-uefi/release/hatos-kernel-x86.efi" "$stage/guest.list"
    else
        if [[ ${HATOS_X86_WIFI:-0} == 1 ]]; then
            python3 scripts/order-initramfs-manifest.py "$stage/guest.list" "$stage/ordered.list"
            mv "$stage/ordered.list" "$stage/guest.list"
        fi
        python3 scripts/pack-initramfs.py "$stage/guest.list" "$stage/root.cpio"
    fi
) 9>"$shared/build.lock"
if [[ ${HATOS_X86_INSTALLER:-0} == 1 ]]; then
    exit 0
fi
if [[ ${HATOS_X86_WIFI:-0} == 1 ]]; then
    wifi=$root/build/x86-wifi
    mkdir -p "$wifi/kernel"
    {
        grep -h -v '^CONFIG_CMDLINE=' config/qemu-x86-64.config config/x86-64-netboot.config
        cat config/x86-64-cosmic.config config/x86-wifi.config
        printf 'CONFIG_EXTRA_FIRMWARE_DIR="%s/config/firmware"\n' "$root"
    } > "$stage/linux.config"
    make -C linux O="$wifi/kernel" ARCH=x86 KCONFIG_ALLCONFIG="$stage/linux.config" allnoconfig
    for option in RTW88_8821CE EFI_STUB RD_ZSTD USB_HID PACKET; do
        grep -qx "CONFIG_$option=y" "$wifi/kernel/.config" || { echo "Missing $option" >&2; exit 1; }
    done
    make -C linux O="$wifi/kernel" ARCH=x86 -j"${JOBS:-4}" bzImage
    zstd -T2 -3 -q "$stage/root.cpio" -o "$stage/cosmic.cpio.zst"
    cp "$wifi/kernel/arch/x86/boot/bzImage" "$stage/cosmic.efi"
    mv "$stage/cosmic.efi" "$stage/cosmic.cpio.zst" "$wifi/"
    echo "Linux Wi-Fi RAM boot: $wifi/cosmic.efi + $wifi/cosmic.cpio.zst"
    exit 0
fi
export CARGO_TARGET_DIR=$out/kernel-target
export HATOS_INITRAMFS_CPIO=$stage/root.cpio
features=x86-cosmic-memory
if [[ ${HATOS_X86_HARDWARE:-0} == 1 ]]; then
    # Physical machines: USB input, the firmware framebuffer as the display,
    # and the on-screen kernel log.
    features+=,x86-hardware
    image=${image%.efi}-hardware.efi
fi
cargo build --locked --manifest-path kernel/Cargo.toml --release --target x86_64-unknown-uefi \
    -p hatos-kernel --features "$features" --bin hatos-kernel-x86
cp "$CARGO_TARGET_DIR/x86_64-unknown-uefi/release/hatos-kernel-x86.efi" "$stage/boot.efi"
mv -f -- "$stage/boot.efi" "$out/$image"
printf 'COSMIC VM image is available in %s\n' "$out/$image"
