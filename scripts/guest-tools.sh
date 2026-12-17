# Guest tools installed from crates.io. Sourced by build-qemu.sh (which installs
# them into the image) and by check-no-c.py (which builds them with the C
# compiler disabled), so both always use the same versions and applets.

brush_version=0.5.0
coreutils_version=0.13.0
diffutils_version=0.6.0
# Select applets that build with the guest toolchain without a C sysroot.
coreutils_applets=(
    arch base32 base64 basename basenc cat chmod comm
    cp csplit cut date dd dir dircolors dirname du echo env expand expr
    factor false fmt fold head hostid join link ln ls mkdir mktemp mv
    nl numfmt od paste pathchk pr printenv printf ptx pwd readlink realpath
    rm rmdir seq shred shuf
    sleep sort split stat sum sync tac tail tee test touch tr true truncate tsort
    tty uname unexpand uniq unlink vdir wc whoami yes
)
diffutils_applets=(
    cmp diff
)

# install_guest_tools REPO_ROOT INSTALL_ROOT TARGET_DIR [GUEST_TARGET]
install_guest_tools() {
    local root=$1 install_root=$2 target_dir=$3 guest_target=${4:-aarch64-unknown-linux-musl} coreutils_features
    cargo install --config "$root/.cargo/config.toml" --locked --version "=$brush_version" \
        --target "$guest_target" --root "$install_root" --target-dir "$target_dir" brush-shell || return
    coreutils_features=$(IFS=,; printf '%s' "${coreutils_applets[*]}")
    cargo install --config "$root/.cargo/config.toml" --locked --version "=$coreutils_version" \
        --target "$guest_target" --root "$install_root" --target-dir "$target_dir" \
        --no-default-features --features "$coreutils_features" coreutils || return
    cargo install --config "$root/.cargo/config.toml" --locked --version "=$diffutils_version" \
        --target "$guest_target" --root "$install_root" --target-dir "$target_dir" diffutils || return
}

# Build the shared Linux guest payload for the requested Rust target.
build_linux_guest() {
    local guest_target=$1
    cargo build --locked --release --target "$guest_target" \
        -p hatos-init -p hatos-clock -p hatos-mount -p hatos-console -p hatos-net -p hatos-otel-collector -p hatos-obsd \
        -p hatos-sshd -p hatos-shell -p hatos-ff -p hatos-git -p hatos-rg \
        -p hatos-compositor -p hatos-ui || return
    # Keep hatosctl separate from packages that enable regex acceleration.
    bash scripts/build-hatosctl.sh "$guest_target"
}
