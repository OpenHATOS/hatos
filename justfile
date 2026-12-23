ssh_port := env("HATOS_SSH_PORT", "2222")
# Select the active kernel backend: "rust" (default) or "linux" (upstream submodule fallback).
kernel := env("HATOS_KERNEL", "rust")

# Cache rustc output with sccache when it is installed. An existing RUSTC_WRAPPER wins.
export RUSTC_WRAPPER := env("RUSTC_WRAPPER", `command -v sccache || true`)

# Build the active kernel and install it on the persistent SD image.
build:
    python3 scripts/hatos_launch.py image "{{kernel}}"

# Build and boot the active kernel from the persistent SD image.
run:
    python3 scripts/hatos_launch.py run "{{kernel}}" --port "{{ssh_port}}"

# Boot the existing SD image and the matching active kernel.
boot:
    python3 scripts/hatos_launch.py boot "{{kernel}}" --port "{{ssh_port}}"

# Build and verify the active kernel using the full test initramfs.
smoke:
    @if [ "{{kernel}}" = "linux" ]; then just smoke-linux; else just smoke-rust-kernel; fi

# Replace the graphical VM with a fresh build on the persistent SD image.
gui:
    python3 scripts/restart-gui.py python3 scripts/hatos_launch.py gui "{{kernel}}" --port "{{ssh_port}}"

# Replace the graphical VM using the existing SD image.
boot-gui:
    python3 scripts/restart-gui.py python3 scripts/hatos_launch.py boot-gui "{{kernel}}" --port "{{ssh_port}}"

boot-gui-rust:
    HATOS_KERNEL=rust just boot-gui

sd-image: build

sd-image-rust:
    HATOS_KERNEL=rust just build

sd-image-linux:
    HATOS_KERNEL=linux just build

# Build the SD image with Pi firmware and the self-booting Rust kernel.
sd-image-pi:
    python3 scripts/hatos_launch.py image-pi rust

# Recreate all partitions, discarding any saved data in the image.
sd-reset:
    HATOS_SD_RESET=1 just build

sd-fsck:
    python3 scripts/hatos_launch.py fsck repair

# Test backup retirement as a non-root user on an existing NFSv4.2 test mount.
test-image-nfs directory:
    HATOS_TEST_NFS_DIR="$(realpath -e -- {{quote(directory)}})" cargo test --locked -p hatos-image --lib -- --ignored --exact tests::nfs::readonly_retirement_on_nfs

sd-fsck-check:
    python3 scripts/hatos_launch.py fsck check

sd-fsck-rollback:
    python3 scripts/hatos_launch.py fsck rollback

# Inspect a removable card and print a token only when it is safe to flash.
[positional-arguments]
sd-flash-plan device:
    bash scripts/sd-card-command.sh flash-plan "$1"

# Write the staged SD image to the card approved by the token.
[positional-arguments]
sd-flash device token:
    bash scripts/sd-card-command.sh flash "$1" --token "$2"

# Verify the unmounted card against the image and its recorded fingerprint.
[positional-arguments]
sd-verify device image="build/hatos-sd.img":
    cargo run --locked --release -p hatos-image -- verify-card --device "$1" --image "$2"

# Exercise guarded flashing against a disposable loop device.
sd-flash-selftest:
    bash scripts/sd-flash-selftest.sh

# Check QEMU and builder locking in writable and snapshot mode.
smoke-image-lock:
    python3 scripts/smoke-image-lock.py

# Check the standard Rust and Linux launch recipes with a disposable SD image.
smoke-sd-launch:
    python3 scripts/smoke-sd-launch.py

# Verify that provisioned SSH credentials survive rebuilding a disposable Rust SD root.
smoke-sdroot-ssh:
    HATOS_RUST_KERNEL_HEADLESS=1 python3 scripts/smoke-sd-launch.py --persistent-ssh

# Test SD journal replay between Rust and Linux in both directions.
smoke-sdroot-interchange:
    python3 scripts/smoke-sd-launch.py --journal-interchange

alias smoke-sd-journal-interchange := smoke-sdroot-interchange

# Exercise damaged data partitions and recovery on the selected kernel.
smoke-sdroot-faults:
    python3 scripts/smoke-sd-launch.py --storage-faults "{{kernel}}"

# Boot malformed SD roots and verify the initramfs recovery console.
smoke-sdroot-preflight:
    python3 scripts/smoke-sd-launch.py --root-preflight "{{kernel}}"

# Use the graphical Console over USB keyboard input while p4 is unavailable.
smoke-sdroot-degraded-gui:
    python3 scripts/smoke-sd-launch.py --degraded-gui "{{kernel}}"

# Export host-rendered UI frames for side-by-side visual inspection.
ui-snapshots:
    cargo nextest run -p hatos-ui --run-ignored only snapshots

# Build a Hat Rack app archive from a staged payload.
[positional-arguments]
rack-package *args:
    python3 scripts/rack-pack.py "$@"

# Assemble a signed offline Hat Rack catalog from app archives.
[positional-arguments]
rack-catalog *args:
    python3 scripts/rack-catalog.py "$@"

# Check userspace, kernel, and dependency licences.
check: check-userspace check-kernel check-licenses check-python check-adr

# Verify the pinned CLI and both agent integrations.
speckit-check:
    #!/usr/bin/env bash
    set -euo pipefail
    unset SPECIFY_INIT_DIR
    pin=$(jq -er .speckit_version .specify/init-options.json)
    if [[ "$(specify version --json | jq -er .cli_version)" != "$pin" ]]; then
        echo "Install specify-cli==$pin" >&2
        exit 1
    fi
    specify integration status --json | jq -e 'if .status == "ok" then .installed_integrations else error(.) end'
    python3 -m unittest discover -s tests -p test_speckit.py

# Select an existing spec in this checkout, including one without a plan yet.
[positional-arguments]
speckit-feature name:
    #!/usr/bin/env bash
    set -eu
    if [[ ! "$1" =~ ^[[:alnum:]][[:alnum:]_.-]*$ || ! -f "specs/$1/spec.md" ]]; then
        echo "Expected the name of a directory under specs/ containing spec.md" >&2
        exit 1
    fi
    pointer=$(mktemp .specify/feature.json.XXXXXX)
    trap 'rm -f "$pointer"' EXIT
    printf '{"feature_directory":"specs/%s"}\n' "$1" > "$pointer"
    mv "$pointer" .specify/feature.json

# Regenerate with an explicitly installed CLI version in a clean checkout.
[positional-arguments]
speckit-upgrade version:
    #!/usr/bin/env bash
    set -euo pipefail
    unset SPECIFY_INIT_DIR
    installed=$(specify version --json | jq -er .cli_version)
    if [[ "$installed" != "$1" ]]; then
        echo "Expected specify-cli $1, found $installed" >&2
        exit 1
    fi
    changes=$(git status --porcelain -- .specify .agents/skills .claude/skills)
    if [[ -n "$changes" ]]; then
        echo "Commit or move local Spec Kit and skill changes first" >&2
        exit 1
    fi
    specify init --here --force --non-interactive --integration claude
    specify integration upgrade codex --integration-options="--skills"
    just speckit-check

# Check ADRs with adrs doctor and that docs/adr/README.md matches `just adr-toc` (requires adrs).
check-adr:
    adrs doctor
    adrs generate toc --intro docs/adr/.index-intro.md | diff -u docs/adr/README.md - || (echo "docs/adr/README.md is stale: run just adr-toc" >&2; exit 1)

# Test host-side smoke-script comparison logic.
check-python:
    python3 -m unittest discover -s tests -p "test_*.py"

# Check dependency licence policy and its positive and negative fixtures.
check-licenses:
    ./scripts/check-licenses.sh

# Audit workspace lockfiles against the RustSec advisory database.
audit:
    cargo audit --file Cargo.lock
    cargo audit --file kernel/Cargo.lock
    cargo audit --file bootcode/Cargo.lock

# Lint GitHub Actions workflows for security issues with zizmor.
lint-workflows:
    zizmor --offline .github/workflows/

# Scan git history and workspace files for secrets with gitleaks.
secrets:
    gitleaks git --no-banner --redact --config .gitleaks.toml --log-opts="--all --full-history --diff-merges=first-parent"
    gitleaks dir --no-banner --redact --config .gitleaks.toml .

# Run Miri UB checks on host-testable crates (requires nightly toolchain with miri component).
miri:
    MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test --locked -p hatos-pe -p hatos-apps -p hatos-xdg --lib
    MIRIFLAGS="-Zmiri-disable-isolation" cargo +nightly miri test --manifest-path kernel/Cargo.toml --locked -p kernel-core --lib -- --skip dtb::tests:: --skip ext2::tests:: --skip fat32::tests:: --skip jbd2::tests::

# Report unsafe Rust usage across userspace and kernel crates with cargo-geiger.
geiger:
    python3 scripts/cargo-geiger.py

# Run Semgrep CE security rulesets (Rust, Python, GitHub Actions) with tuned exclusions.
semgrep:
    uvx --from semgrep==1.188.0 semgrep scan --config p/rust --config p/python --config p/github-actions --metrics=off --error --exclude-rule rust.lang.security.unsafe-usage.unsafe-usage --exclude-rule rust.lang.security.temp-dir.temp-dir --exclude-rule rust.lang.security.args.args --exclude-rule rust.lang.security.args-os.args-os --exclude-rule rust.lang.security.current-exe.current-exe

# Check Cargo dependency audits against supply-chain/ with cargo-vet.
vet:
    cargo vet --locked

# Create a MADR architecture decision record in docs/adr (requires `cargo install adrs`).
adr-new title *args:
    adrs new {{args}} "{{title}}"
    just adr-toc

# List architecture decision records.
adr-list:
    adrs list

# Check architecture decision records for structural problems.
adr-doctor:
    adrs doctor

# Regenerate the docs/adr/README.md index.
adr-toc:
    adrs generate toc --intro docs/adr/.index-intro.md > docs/adr/README.md

# Run short cargo-fuzz smoke across all parser fuzz targets (requires nightly + cargo-fuzz).
fuzz seconds="10":
    for target in pe_parse fsprobe_parse syslog_frame service_ipc kernel_elf_cpio firefox_gap_line vmspace_regions; do cargo +nightly fuzz run --target x86_64-unknown-linux-gnu --fuzz-dir fuzz "$target" -- -max_total_time={{seconds}} || exit 1; done

# Scan Cargo dependencies and code with Snyk, then apply the reviewed gate (needs `snyk auth` or SNYK_TOKEN).
snyk:
    bash scripts/snyk-scan.sh

# Format, lint, test, and document the userspace workspace crates.
check-userspace:
    cargo fmt --check
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo nextest run --workspace --locked
    cargo test --doc --workspace --exclude hatos-russh --locked
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked

# Verify the guest packages and crates.io guest tools still compile no C code.
check-no-c:
    python3 scripts/check-no-c.py --tools hatos-apps hatos-compositor hatos-console hatos-ff hatos-ff-search hatos-fsprobe hatos-git hatos-graphics hatos-init hatos-mount hatos-net hatos-otel hatos-otel-collector hatos-release hatos-rg hatos-russh hatos-service hatos-shell hatos-sshd hatos-syslog hatos-telemetry hatos-ui hatos-xdg hatosctl

# Regenerate the pinned Linux arm64 ABI reference artifact (override Linux source via HATOS_LINUX_SRC).
abi-reference:
    python3 scripts/generate-linux-abi-reference.py

# Verify the pinned Linux arm64 ABI reference matches a fresh generation.
abi-reference-check:
    python3 scripts/generate-linux-abi-reference.py --check

# Compare the same x86-64 userspace on Linux and the native Rust kernel.
smoke-x86-abi:
    python3 scripts/x86_abi.py

# Generate LCOV coverage for SonarCloud (needs cargo-nextest, cargo-llvm-cov, and llvm-tools-preview).
coverage:
    mkdir -p build/sonar
    cargo llvm-cov nextest --workspace --locked --lcov --output-path build/sonar/lcov.info

# Build and verify graphical.target (/dev/fb0, Wayland, Iced launcher) in QEMU using the active kernel.
smoke-gui:
    @if [ "{{kernel}}" = "linux" ]; then just smoke-wayland; else just smoke-rust-gui; fi

# Build and verify USB HID input in QEMU using the Rust kernel.
smoke-hid: smoke-rust-hid

# Build and verify audio (/dev/audio + /proc/audio) in QEMU using the Rust kernel.
smoke-audio: smoke-rust-audio

# Build and verify persistent FAT32 /data microSD storage in QEMU using the Rust kernel.
smoke-storage: smoke-rust-storage

# Build and verify VCHIQ/MMAL clean degradation in QEMU using the Rust kernel.
smoke-video: smoke-rust-video

# Build and verify SSH (Rust kernel QEMU smoke by default; set HATOS_KERNEL=linux for Linux QEMU USB-net SSH).
smoke-ssh:
    @if [ "{{kernel}}" = "linux" ]; then just smoke-ssh-linux; else just smoke-rust-ssh; fi

# --- Upstream Linux kernel fallback recipes (set HATOS_KERNEL=linux or invoke *-linux directly) ---

# Build the upstream Linux submodule kernel, embedded applications, and QEMU display DTB.
build-linux:
    bash scripts/build-qemu.sh

# Build the pinned Linux x86-64 UEFI guest and its ext4 volumes.
build-x86-linux:
    bash scripts/build-x86-linux.sh

# Build one EFI file with Linux plus the full HATOS root in RAM, for netbooting real x86-64 hardware.
build-x86-netboot:
    bash scripts/build-x86-netboot.sh

# Build the interactive Iced installer and its COSMIC disk payloads.
build-x86-installer:
    HATOS_X86_INSTALLER=1 bash scripts/build-x86-cosmic.sh

# Exercise cancellation and install on disposable NVMe drives, then boot from disk.
smoke-x86-installer:
    python3 scripts/smoke-x86-installer.py

# Build an opt-in test installer; stage a broken and a working signed release over HTTP.
smoke-x86-update:
    python3 scripts/smoke-x86-installer.py --update

# Install the current release-enabled build and verify a published HTTPS generation.
[positional-arguments]
smoke-x86-release generation:
    python3 scripts/smoke-x86-installer.py --release "$1"

# Launch the x86-64 Linux guest in a GTK window.
[positional-arguments]
run-x86-linux *args: build-x86-linux
    python3 scripts/hatos-x86-linux.py "$@"

# Verify the x86-64 Linux desktop, SSH, and disk persistence headlessly.
[positional-arguments]
smoke-x86-linux *args: build-x86-linux
    python3 scripts/hatos-x86-linux.py --smoke "$@"

# Exercise Hat Rack's signed Wayland launch and data schema rollback guard.
[positional-arguments]
smoke-rack-x86 *args: build-x86-linux
    python3 scripts/hatos-x86-linux.py --rack-smoke "$@"

# Exercise the signed CLI lifecycle on native x86-64 VirtIO ext4 over two boots.
[positional-arguments]
smoke-rack-x86-native *args:
    python3 scripts/smoke-rack-x86-native.py "$@"

# Build or boot the same persistent SD image with the Linux fallback.
run-linux:
    HATOS_KERNEL=linux just run

boot-linux:
    HATOS_KERNEL=linux just boot

gui-linux:
    HATOS_KERNEL=linux just gui

boot-gui-linux:
    HATOS_KERNEL=linux just boot-gui

# Boot and verify the Linux kernel in headless QEMU.
smoke-linux: build-linux
    python3 scripts/smoke-qemu.py

# Verify the Wayland compositor, framebuffer rendering, and USB keyboard roundtrip (Linux QEMU).
smoke-wayland: build-linux
    python3 scripts/smoke-wayland.py

# Verify launcher clicks, scrolling, Super navigation, and retained app state (Linux QEMU).
smoke-launcher: build-linux
    python3 scripts/smoke-launcher.py

# Measure emulator idle CPU and cached focus latency with all six apps open (Linux QEMU).
bench-ui: build-linux
    python3 scripts/smoke-launcher.py --benchmark --report build/launcher-performance.json

# Connect to a running Linux QEMU VM over forwarded localhost SSH using the generated development key.
ssh:
    ssh -F /dev/null -p {{ssh_port}} -i build/ssh/id_ed25519 -o IdentitiesOnly=yes -o HostKeyAlias=hatos -o UserKnownHostsFile=build/ssh/known_hosts -o StrictHostKeyChecking=yes hatos@127.0.0.1

# Build and verify SSH authentication, remote exec, PTY shell, and outbound TCP/UDP (Linux QEMU).
smoke-ssh-linux: build-linux
    python3 scripts/smoke-ssh.py

# Attach a disposable HATOS SD image and verify Linux SDHOST, filesystems, and swap.
smoke-linux-sd: build-linux
    python3 scripts/smoke-linux-sd.py

# Verify PID 1 switching to a read-only SD root and recovering from an invalid root.
smoke-linux-root-handoff: build-linux
    python3 scripts/smoke-linux-sd.py --handoff

# Verify persistent binds after a hard stop and keep a graphical session on data failure.
smoke-linux-sd-persistence: build-linux
    python3 scripts/smoke-linux-sd.py --persistence

# Verify PID 1 dependencies, GUI isolation/cleanup, and SSH service lifecycle (Linux QEMU).
smoke-services: build-linux
    python3 scripts/smoke-services.py

# Run the hgit commands in the guest, including clone/remote/fetch against a host git http-backend (Linux QEMU).
smoke-hgit: build-linux
    python3 scripts/smoke-hgit.py
# Install and start the local TLS syslog collector as a systemd user service.
journal-install:
    cargo build --locked --release -p hatos-logd
    bash scripts/install-journal.sh

# Install OpenObserve (Podman), the mutual-TLS telemetry gateway and the read-only MCP endpoint as systemd user services.
telemetry-install:
    cargo build --locked --release -p hatos-otel-gateway -p hatos-mcp
    bash scripts/install-telemetry.sh

# Send one span through the gateway and find it in OpenObserve (needs telemetry-install).
smoke-telemetry:
    python3 scripts/smoke-telemetry.py

# Call every hatos-mcp tool against the live service (needs telemetry-install).
smoke-mcp:
    python3 scripts/smoke-mcp.py

# Build and boot a Linux serial guest with forwarding to the local collector.
run-forwarding:
    HATOS_JOURNAL_FORWARD=10.0.2.2:6514 just run-linux

# Build and boot a Linux graphical guest with forwarding to the local collector.
gui-forwarding:
    HATOS_JOURNAL_FORWARD=10.0.2.2:6514 just gui-linux

# Check forwarding and shutdown with a separate collector database (Linux QEMU).
smoke-forwarding: build-linux
    cargo build --locked --release -p hatos-logd
    python3 scripts/smoke-forwarding.py

# Check forwarding of SD-root preflight and storage teardown (Linux QEMU).
smoke-forwarding-sdroot:
    cargo build --locked --release -p hatos-logd
    python3 scripts/smoke-forwarding.py --sdroot

# Format, lint, test, and document the Rust kernel workspace.
check-kernel:
    cargo fmt --manifest-path kernel/Cargo.toml --check
    cargo clippy --manifest-path kernel/Cargo.toml --target x86_64-unknown-linux-gnu -p kernel-core -p hatos-boot --all-targets --locked -- -D warnings
    cargo clippy --manifest-path kernel/Cargo.toml --target aarch64-unknown-none-softfloat --workspace --locked -- -D warnings
    cargo test --manifest-path kernel/Cargo.toml --target x86_64-unknown-linux-gnu -p kernel-core -p hatos-boot --locked
    RUSTDOCFLAGS="-D warnings" cargo doc --manifest-path kernel/Cargo.toml --target aarch64-unknown-none-softfloat --workspace --no-deps --locked

# Boot the experimental x86-64 UEFI kernel with a static musl /init in QEMU.
smoke-x86-rust-uefi:
    python3 scripts/smoke-x86-rust-uefi.py

# Exercise stereo userspace playback on QEMU intel-hda and hda-duplex.
smoke-x86-rust-hda:
    HATOS_X86_SMOKE_HDA=1 python3 scripts/smoke-x86-rust-uefi.py

# Exercise USB Audio Class 1.0 playback on QEMU usb-audio behind the xHCI controller.
smoke-x86-rust-usb-audio:
    HATOS_X86_SMOKE_USB_AUDIO=1 python3 scripts/smoke-x86-rust-uefi.py

# Check contract K8: refused calls and missing paths log gap lines with hatos.syscall-log=1.
smoke-x86-rust-syscall-log:
    HATOS_X86_SMOKE_SYSCALL_LOG=1 python3 scripts/smoke-x86-rust-uefi.py

# Check the shared IPv4 socket stack and both x86 Ethernet transports.
smoke-x86-rust-net:
    HATOS_X86_SMOKE_NET=igb python3 scripts/smoke-x86-rust-uefi.py
    HATOS_X86_SMOKE_NET=virtio python3 scripts/smoke-x86-rust-uefi.py

# Build the x86-64 Rust UEFI kernel with the stock graphical guest payload.
build-x86-rust-desktop:
    bash scripts/build-x86-rust-desktop.sh

# Open the stock x86-64 Rust desktop in QEMU.
run-x86-rust-desktop: build-x86-rust-desktop
    python3 scripts/hatos-x86-rust-desktop.py

# Boot the x86-64 UEFI kernel in QEMU with a disposable NVMe data volume.
smoke-x86-rust-nvme:
    HATOS_X86_SMOKE_NVME=1 python3 scripts/smoke-x86-rust-uefi.py

# Open the stock x86-64 Rust desktop with a persistent ext4 data image.
[positional-arguments]
run-x86-rust-persistent disk:
    HATOS_X86_RUST_DATA=1 just build-x86-rust-desktop
    python3 scripts/hatos-x86-rust-desktop.py --data-disk "$1"

# Open the persistent stock desktop with the 20 GiB desktop memory profile.
[positional-arguments]
run-x86-rust-persistent-large disk:
    HATOS_X86_RUST_DATA=1 HATOS_X86_DESKTOP_MEMORY=1 just build-x86-rust-desktop
    python3 scripts/hatos-x86-rust-desktop.py --data-disk "$1" --desktop-memory

# Boot the x86-64 Rust desktop and verify Notes through mouse and keyboard input.
build-x86-cosmic:
    bash scripts/build-x86-cosmic.sh

# Separate Linux RAM boot with an age-sealed Wi-Fi configuration.
build-x86-cosmic-wifi:
    HATOS_X86_WIFI=1 bash scripts/build-x86-cosmic.sh

run-x86-cosmic:
    python3 scripts/hatos-x86-rust-desktop.py --cosmic

smoke-x86-rust-desktop: build-x86-rust-desktop
    python3 scripts/hatos-x86-rust-desktop.py --smoke

# Build the ARM64 Rust kernel Image, embedded initramfs, and standalone QEMU DTB.
build-rust-kernel:
    bash scripts/build-rust-kernel.sh

# Fast kernel-only slim Image (~245 KiB, no embedded initramfs) for UART chainloader deploys.
build-rust-kernel-slim:
    python3 scripts/hatos_launch.py lock -- bash scripts/build-rust-slim.sh

# Build the self-relocating AArch64 UART chainloader (installed once as kernel8.img on Pi 3 B SD).
build-uartboot:
    python3 scripts/hatos_launch.py lock -- bash scripts/build-rust-slim.sh uartboot

# Build the open VPU bootcode skeleton (needs the VC4 toolchain: . build/tools/vc4-env.sh).
bootcode-build:
    just -f bootcode/justfile build

# Format, lint, test and document the bootcode Rust tooling (no VC4 toolchain needed).
bootcode-check:
    just -f bootcode/justfile check

# Build the pure-Rust AArch64 second-stage bootloader binary (build/rust-kernel/hatos-boot.img).
build-boot:
    mkdir -p build/rust-kernel
    dtc -I dts -O dtb -o build/rust-kernel/qemu-raspi3b.dtb kernel/dts/qemu-raspi3b.dts
    cargo build --manifest-path kernel/Cargo.toml --locked --release --target aarch64-unknown-none-softfloat -p hatos-boot
    aarch64-linux-gnu-objcopy -O binary kernel/target/aarch64-unknown-none-softfloat/release/hatos-boot build/rust-kernel/hatos-boot.img

# Boot hatos-boot in headless QEMU raspi3b and verify Phases 1-4 (EL1, MMU, SDHOST, ext4load, fdt, A/B autoboot + wdt rollback, booti).
smoke-boot: build-boot
    python3 scripts/smoke-hatos-boot.py

# Build an A/B (ab1) card image with hatos-image and boot both slots through hatos-boot in QEMU (test kernel).
smoke-ab1: build-boot
    python3 scripts/smoke-ab1-image.py

# Real kernel on an ab1 card in QEMU: signed update over SSH into slot B, bad bundles, trial fallback (needs HATOS_PI_LAYOUT=ab1 just sd-image-pi first).
smoke-ab-update:
    python3 scripts/smoke-ab-update.py

# Build a disposable headless QEMU card and run the signed A/B update smoke.
smoke-ab-update-fixture:
    #!/usr/bin/env bash
    set -euo pipefail
    mkdir -p build/fixtures
    fixture=$(mktemp -d build/fixtures/ab-update-card.XXXXXXXX)
    trap 'rm -rf -- "$fixture"' EXIT
    mkdir -p "$fixture/firmware/overlays"
    for file in bootcode.bin start.elf fixup.dat bcm2710-rpi-3-b.dtb overlays/disable-bt.dtbo; do
        printf 'QEMU fixture, not Pi firmware\n' > "$fixture/firmware/$file"
    done
    cargo run --locked --quiet -p hatos-image -- release keygen --out-dir "$fixture"
    export HATOS_SD_IMAGE="$fixture/card.img"
    export HATOS_UPDATE_SIGNING_KEY="$fixture/update.key"
    HATOS_SD_RESET=0 HATOS_RUST_KERNEL_HEADLESS=0 HATOS_OTEL=off HATOS_PI_LAYOUT=ab1 HATOS_PI_KERNEL8=hatos HATOS_PI_BOOT_DIR="$fixture/firmware" HATOS_UPDATE_KEY="$fixture/update.pub" just sd-image-pi
    just smoke-ab-update

# Boot the existing Rust kernel from the persistent SD image.
boot-rust-kernel:
    HATOS_KERNEL=rust just boot

# Verify 1000 repeated unimplemented syscalls return ENOSYS without per-call UART log lines.
smoke-rust-enosys: build-rust-kernel
    python3 scripts/smoke-rust-enosys.py

# Verify AArch64 Linux pselect6 (fd sets, validation, timeout writeback, atomic sigmask/EINTR) in QEMU.
smoke-rust-pselect6: build-rust-kernel-slim
    dtc -I dts -O dtb -o build/rust-kernel/qemu-raspi3b.dtb kernel/dts/qemu-raspi3b.dts
    python3 scripts/smoke-rust-pselect6.py

# Verify AArch64 edge-triggered epoll wakeups for eventfd and async child exits in QEMU.
smoke-rust-epoll-et: build-rust-kernel-slim
    dtc -I dts -O dtb -o build/rust-kernel/qemu-raspi3b.dtb kernel/dts/qemu-raspi3b.dts
    python3 scripts/smoke-rust-epoll-et.py

# Verify AArch64 stateless rt_sigreturn across >64 distinct siglongjmp frames and forged frames in QEMU.
smoke-rust-siglongjmp: build-rust-kernel-slim
    dtc -I dts -O dtb -o build/rust-kernel/qemu-raspi3b.dtb kernel/dts/qemu-raspi3b.dts
    python3 scripts/smoke-rust-siglongjmp.py

# Verify the AArch64 Linux signal frame, FP/NEON restore and forged rt_sigreturn frames in QEMU.
smoke-rust-sigframe: build-rust-kernel-slim
    dtc -I dts -O dtb -o build/rust-kernel/qemu-raspi3b.dtb kernel/dts/qemu-raspi3b.dts
    python3 scripts/smoke-rust-sigframe.py

# Verify AArch64 file-backed MAP_PRIVATE mmap, SIGBUS past EOF, PROT_EXEC, and validation in QEMU.
smoke-rust-file-mmap: build-rust-kernel-slim
    dtc -I dts -O dtb -o build/rust-kernel/qemu-raspi3b.dtb kernel/dts/qemu-raspi3b.dts
    python3 scripts/smoke-rust-file-mmap.py

# Build and verify the Rust kernel in headless QEMU.
smoke-rust-kernel: smoke-rust-enosys smoke-rust-pselect6 smoke-rust-epoll-et smoke-rust-siglongjmp smoke-rust-sigframe smoke-rust-file-mmap
    python3 scripts/smoke-rust-kernel.py

# Exercise mount syscalls and pivot_root in a disposable, drive-less QEMU guest.
smoke-rust-mounts: build-rust-kernel build-rust-kernel-slim
    python3 scripts/smoke-rust-mounts.py

# Mount and execute from an ext4 HATOS SD image in a disposable QEMU guest.
smoke-rust-ext4-ro: build-rust-kernel build-rust-kernel-slim
    python3 scripts/smoke-rust-ext4-ro.py

# Check journaled data persistence through the Rust guest VFS.
smoke-rust-sd: build-rust-kernel build-rust-kernel-slim
    python3 scripts/smoke-rust-sd.py

# Exercise SD swap under real memory pressure in QEMU.
smoke-rust-swap: build-rust-kernel build-rust-kernel-slim
    python3 scripts/smoke-rust-sd.py --swap-pressure

# Verify the A/B update nodes (/dev/watchdog, slot writes, /dev/hatos-bootenv) in QEMU.
smoke-rust-update-nodes: build-rust-kernel build-rust-kernel-slim
    python3 scripts/smoke-rust-update-nodes.py

# Build and verify hatos-uartboot + slim kernel + external initrd end-to-end in QEMU.
smoke-uartboot: build-rust-kernel build-rust-kernel-slim build-uartboot
    python3 scripts/deploy-pi3.py --qemu --smoke

# Stage standalone Pi 3 B SD-card boot files (kernel8.img + initramfs.cpio + config.txt + cmdline.txt).
install-pi3-sd boot_dir="build/pi3-sd" target="graphical.target": build-rust-kernel build-rust-kernel-slim
    extra="$(HATOS_KERNEL=rust bash scripts/otel-env.sh pi3 sd)"; python3 scripts/install-pi3-sd.py --boot-dir "{{boot_dir}}" --target "{{target}}" ${extra:+--cmdline-extra "$extra"}

# Build and verify full OpenSSH (key auth, PTY, pipelines, concurrency, stdin pipe) in QEMU or on Pi 3 B.
smoke-rust-ssh: build-rust-kernel
    python3 scripts/smoke-rust-ssh.py --target qemu

# Build and verify packaged POSIX utilities (diffutils diff/cmp, coreutils, Brush builtins) in QEMU.
smoke-posix-utilities: build-rust-kernel
    python3 scripts/smoke-posix-utilities.py

# Verify full OpenSSH (key auth, PTY, pipelines, concurrency, outbound TCP/UDP) against live Pi 3 B.
smoke-pi3-ssh host="192.168.1.91" peer="192.168.1.199":
    python3 scripts/smoke-rust-ssh.py --target pi3 --host "{{host}}" --peer-host "{{peer}}"

# Build and verify graphical.target (/dev/fb0, Wayland SCM_RIGHTS, Iced launcher) in QEMU.
smoke-rust-gui: build-rust-kernel
    python3 scripts/smoke-rust-gui.py --target qemu

# Verify graphical.target + Iced launcher on physical Pi 3 B HDMI via Flint capture card.
smoke-pi3-gui host="192.168.1.91":
    python3 scripts/smoke-rust-gui.py --target pi3 --host "{{host}}" --boards

# Build and verify DWC2 USB HID keyboard + evdev + compositor navigation in QEMU.
smoke-rust-hid: build-rust-kernel
    python3 scripts/smoke-rust-hid.py --target qemu

# Verify ESP32-S3 USB HID keyboard/mouse + hotplug on physical Pi 3 B via Flint HDMI capture.
smoke-pi3-hid host="192.168.1.91":
    python3 scripts/smoke-rust-hid.py --target pi3 --host "{{host}}"

# Build and verify /dev/audio + /proc/audio in QEMU.
smoke-rust-audio: build-rust-kernel
    python3 scripts/smoke-rust-audio.py --target qemu

# Verify 3.5 mm PWM+DMA analog audio on physical Pi 3 B via C920 webcam microphone.
smoke-pi3-audio host="192.168.1.91":
    python3 scripts/smoke-rust-audio.py --target pi3 --host "{{host}}"

# Build and verify BCM2835 SDHOST + MBR/FAT32 /data persistence across two QEMU boots (+ fsck.vfat).
smoke-rust-storage: build-rust-kernel
    python3 scripts/smoke-rust-storage.py --target qemu

# Verify persistent /data microSD storage on physical Pi 3 B (pass reboot="--reboot" for live reboot persistence).
smoke-pi3-storage host="192.168.1.91" reboot="--reboot":
    python3 scripts/smoke-rust-storage.py --target pi3 --host "{{host}}" {{reboot}}

# Verify CYW43438 Wi-Fi scan, WPA2-PSK join, DHCPv4, ping, and OpenSSH over wlan0 on Pi 3 B (requires SOPS env).
smoke-pi3-wifi host="192.168.1.91":
    sops exec-env "$HOME/secrets/secrets.env" 'python3 scripts/smoke-rust-wifi.py --host "{{host}}"'

# Build and verify VCHIQ/MMAL clean degradation in QEMU.
smoke-rust-video: build-rust-kernel
    python3 scripts/smoke-rust-video.py --target qemu

# Verify VideoCore IV MMAL hardware H.264 1080p playback + 48 kHz stereo audio on Pi 3 B (Flint HDMI + C920 mic).
smoke-pi3-video host="192.168.1.91" peer="192.168.1.199":
    python3 scripts/smoke-rust-video.py --target pi3 --host "{{host}}" --peer "{{peer}}"

# Connect to the physical Raspberry Pi 3 B over OpenSSH using the development key.
ssh-pi3 host="192.168.1.91":
    ssh -F /dev/null -i build/ssh/id_ed25519 -o IdentitiesOnly=yes -o HostKeyAlias=hatos -o UserKnownHostsFile=build/ssh/known_hosts -o StrictHostKeyChecking=yes hatos@{{host}}

# Power-cycle the Raspberry Pi 3 B via HatchHome Zigbee smart plug.
powercycle-pi3 relay="Office Work Light":
    hatchhome-cli set "{{relay}}" --power off
    sleep 1.5
    hatchhome-cli set "{{relay}}" --power on

# Build slim kernel, power-cycle Pi 3 B, upload over XIAO UART bridge, and boot to hatos>.
deploy-pi3 relay="Office Work Light" baud="921600": build-rust-kernel-slim
    python3 scripts/deploy-pi3.py --relay "{{relay}}" --baud "{{baud}}"

# Upload the generation-matched SD-root kernel to a Pi 3 B using the uartboot variant.
deploy-pi3-sdroot relay="Office Work Light" baud="921600":
    python3 scripts/hatos_launch.py lock python3 scripts/deploy-pi3.py --sdroot --relay "{{relay}}" --baud "{{baud}}" --wait-marker "HATOS PID 1 running from switched root" --boot-timeout 120

# Build slim kernel, power-cycle Pi 3 B, upload over UART, and run Milestone 1 + burst smoke check.
smoke-pi3 relay="Office Work Light" baud="921600": build-rust-kernel-slim
    python3 scripts/deploy-pi3.py --relay "{{relay}}" --baud "{{baud}}" --smoke

# Format and lint the Seeed XIAO RP2040 USB-to-UART bridge firmware.
check-uart-bridge:
    cargo fmt --manifest-path tools/xiao-uart-bridge/Cargo.toml --check
    cargo clippy --manifest-path tools/xiao-uart-bridge/Cargo.toml --target thumbv6m-none-eabi --locked -- -D warnings

# Build the Seeed XIAO RP2040 USB-to-UART bridge UF2 image under build/.
build-uart-bridge:
    cargo build --manifest-path tools/xiao-uart-bridge/Cargo.toml --target thumbv6m-none-eabi --release --locked
    mkdir -p build
    picotool uf2 convert -t elf tools/xiao-uart-bridge/target/thumbv6m-none-eabi/release/xiao-uart-bridge build/xiao-uart-bridge.uf2 --family rp2040

# Reboot a running XIAO RP2040 UART bridge into USB BOOTSEL mode without touching buttons.
bootsel-uart-bridge:
    picotool reboot -f -u

# Build and flash the XIAO RP2040 UART bridge (auto-resets into BOOTSEL once flashed).
flash-uart-bridge: build-uart-bridge
    @if lsusb -d 2e8a:000a >/dev/null 2>&1; then picotool reboot -f -u && sleep 1; fi
    picotool load -f build/xiao-uart-bridge.uf2 -x

# ESP32-S3 USB HID injector firmware (needs the `esp` toolchain from espup and ~/export-esp.sh).
# Format, test (host), and lint the ESP32-S3 HID injector.
check-hid-injector:
    cd tools/esp32s3-hid-injector && cargo fmt --check
    cd tools/esp32s3-hid-injector && cargo test --lib
    cd tools/esp32s3-hid-injector && cargo clippy --lib --tests -- -D warnings
    . ~/export-esp.sh && cd tools/esp32s3-hid-injector && cargo +esp clippy --release --features firmware --target xtensa-esp32s3-none-elf -Zbuild-std=core -- -D warnings

# Build the ESP32-S3 HID injector flash image under build/.
build-hid-injector:
    . ~/export-esp.sh && cd tools/esp32s3-hid-injector && cargo +esp build --release --features firmware --target xtensa-esp32s3-none-elf -Zbuild-std=core
    mkdir -p build
    espflash save-image --chip esp32s3 tools/esp32s3-hid-injector/target/xtensa-esp32s3-none-elf/release/esp32s3-hid-injector build/esp32s3-hid-injector.bin

# Build and flash the ESP32-S3 HID injector over its UART bridge (the CH340 port).
flash-hid-injector port="/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0": build-hid-injector
    espflash flash --chip esp32s3 --port "{{port}}" tools/esp32s3-hid-injector/target/xtensa-esp32s3-none-elf/release/esp32s3-hid-injector

# Record the current Linux-kernel QEMU UI baseline.
ui-baseline: build-linux
    python3 scripts/smoke-launcher.py --record-ui

# Compare the current Linux-kernel QEMU UI with the Slint baseline.
ui-compare: build-linux
    python3 scripts/smoke-launcher.py --compare

# List HATOS Imager media targets (pass args="--all" to include planned targets).
imager-targets *args:
    cargo run --locked -p hatos-imager-cli -- targets {{args}}

# List HATOS Imager catalog images (workspace default or pass --repo <path-or-url>).
imager-catalog *args:
    cargo run --locked -p hatos-imager-cli -- catalog {{args}}

# List eligible destination devices for a HATOS Imager target (default: rpi3b-sd).
imager-devices *args:
    cargo run --locked -p hatos-imager-cli -- devices {{args}}

# Format, lint, test, document, and self-check all HATOS Imager crates.
check-imager:
    cargo fmt --check
    cargo clippy -p hatos-imager-core -p hatos-imager-cli -p hatos-imager-gui --all-targets --locked -- -D warnings
    cargo nextest run -p hatos-imager-core -p hatos-imager-cli -p hatos-imager-gui --locked
    cargo test --doc -p hatos-imager-core -p hatos-imager-cli -p hatos-imager-gui --locked
    RUSTDOCFLAGS="-D warnings" cargo doc -p hatos-imager-core -p hatos-imager-cli -p hatos-imager-gui --no-deps --locked
    cargo run --locked -p hatos-imager-gui -- --self-check

# Build an RPM package for HATOS Imager under build/packages/ (also builds a DNF repo if createrepo_c is installed).
imager-package-rpm *args:
    bash scripts/package-imager-rpm.sh {{args}}

# Build an RPM package and local DNF repository under build/packages/dnf-repo/ (requires rpmbuild and createrepo_c).
imager-package-dnf:
    bash scripts/package-imager-rpm.sh --dnf-repo

# Build a Debian/Ubuntu .deb package for HATOS Imager under build/packages/ (uses dpkg-deb or ar+tar).
imager-package-deb:
    bash scripts/package-imager-deb.sh

# Build an AppImage for HATOS Imager under build/packages/ (pass --stage-only to stage and validate AppDir only).
imager-package-appimage *args:
    bash scripts/package-imager-appimage.sh {{args}}

# Build a Flatpak bundle for HATOS Imager under build/packages/ (pass --stage-only to stage manifest and binaries only).
imager-package-flatpak *args:
    bash scripts/package-imager-flatpak.sh {{args}}

# Build Windows x86_64 ZIP (and MSI when WiX v4 is installed) under build/packages/.
imager-package-windows *args:
    bash scripts/package-imager-windows.sh {{args}}

# Build macOS ARM64 (.app, .tar.gz, and .dmg on macOS) under build/packages/.
imager-package-macos-arm *args:
    bash scripts/package-imager-macos.sh {{args}}

# Sign and publish the built RPM to https://rpm.kerryhatcher.com (pass --dry-run to preview).
imager-publish-rpm *args:
    bash scripts/publish-imager-rpm.sh {{args}}

# Build RPM, DEB, AppImage, and Flatpak packages for HATOS Imager on Linux.
imager-packages: imager-package-rpm imager-package-deb imager-package-appimage imager-package-flatpak

# Validate HATOS Imager desktop/AppStream/Polkit/WiX/plist metadata and stage Linux package layouts.
check-imager-packaging:
    bash -n scripts/imager-package-common.sh scripts/package-imager-rpm.sh scripts/package-imager-deb.sh scripts/package-imager-appimage.sh scripts/package-imager-flatpak.sh scripts/package-imager-windows.sh scripts/package-imager-macos.sh scripts/publish-imager-rpm.sh
    python3 -c 'import xml.etree.ElementTree as ET; [ET.parse(p) for p in ("packaging/imager/Info.plist", "packaging/imager/hatos-imager.wxs", "packaging/imager/io.github.kerryhatcher.hatos-imager.policy")]'
    bash scripts/package-imager-deb.sh
    HATOS_IMAGER_SKIP_BUILD=1 bash scripts/package-imager-appimage.sh --stage-only
    HATOS_IMAGER_SKIP_BUILD=1 bash scripts/package-imager-flatpak.sh --stage-only

# Lint, test, and verify the userspace Windows compatibility layer and oracle tests.
check-wincompat:
    cargo clippy -p hatos-pe -p hatos-winsrv -p hatos-win32 --all-targets --locked -- -D warnings
    cargo nextest run -p hatos-pe -p hatos-winsrv -p hatos-win32 --locked
    python3 -m unittest tests/test_wincompat_oracle.py -v

# Firefox on HATOS (specs/001-firefox-on-hatos). Implemented: build-firefox-package, firefox-lock-check, build-firefox-throwaway, firefox-gaps, firefox-relocate-linux, the guest smoke (smoke-x86-firefox, T061) and the lifecycle smoke (smoke-x86-firefox-lifecycle, T091/T095; it passed on 2026-12-19 in one run). The crash and tabs scenarios (T062, T063) use the same harness.

# Build the Firefox ESR payload, the signed Hat Rack package and the offline catalog under build/firefox/ (T059, T060). Requires podman. The guest install is checked by the smoke test (T061).
build-firefox-package:
    bash scripts/build-firefox-package.sh

# Write the licence records and the per-package licence files from config/firefox/packages.lock (T097). Run after every lock change; `just check-python` fails while they are stale.
firefox-licences:
    python3 scripts/firefox_licences.py

# Check that every archive pinned in config/firefox/packages.lock is still served: a HEAD request per archive, exit 1 on any 404 or failed request (issue #513). Needs network, so it is not in `just check`. Run it before a package build.
firefox-lock-check:
    python3 scripts/firefox_lock_check.py

# THROWAWAY (T015, never shipped): build build/x86-cosmic/boot-firefox-throwaway.efi, a COSMIC VM image with the payload under /usr, the kernel option hatos.syscall-log=1 and a headless Firefox probe service. The guest password is random and discarded. Needs the built payload and HATOS_COSMIC_ROOT (default: the pinned COSMIC payload).
build-firefox-throwaway:
    @test -f build/firefox/payload/bin/firefox-esr || { echo "build-firefox-throwaway: run just build-firefox-package first" >&2; exit 1; }
    openssl rand -base64 24 | HATOS_FIREFOX_THROWAWAY=1 HATOS_COSMIC_ROOT="${HATOS_COSMIC_ROOT:-build/cosmic-payload-pinned}" bash scripts/build-x86-cosmic.sh

# SMOKE (T061, never shipped): build build/x86-cosmic/boot-data-firefox-smoke.efi, the COSMIC VM image with the data volume and the Firefox smoke probe. It holds no Firefox file: the package comes from the data volume at run time. The guest password is random and discarded. Needs HATOS_COSMIC_ROOT (default: the pinned COSMIC payload).
build-firefox-smoke-image:
    openssl rand -base64 24 | HATOS_X86_RUST_DATA=1 HATOS_FIREFOX_SMOKE=1 HATOS_COSMIC_ROOT="${HATOS_COSMIC_ROOT:-build/cosmic-payload-pinned}" bash scripts/build-x86-cosmic.sh

# In QEMU on the Rust kernel: import the signed Firefox catalog from the data volume, install it with rack, start Firefox headless against a local test page that the host serves, and check the two server requests, the base (FR-028) and that Firefox is still running after 120 s. The test server is at 10.0.2.2 in a new network namespace (T082). Writes build/firefox/smoke/<run>/. Needs KVM, OVMF and unshare. Passed in one run on 2026-12-19, before the namespace was added: see docs/firefox.md.
smoke-x86-firefox: build-firefox-package build-firefox-smoke-image
    python3 scripts/smoke-x86-firefox.py

# In QEMU (T062), install and start Firefox on the test page, then SIGSEGV one content process and SIGKILL the browser. After each failure a second application (rack list) must answer; the kernel must write a failure record for each; Firefox must start again and stay up 20 s. Writes build/firefox/smoke/<run>/. Needs KVM and OVMF. Not yet passing: see docs/firefox.md.
smoke-x86-firefox-crash: build-firefox-package build-firefox-smoke-image
    python3 scripts/smoke-x86-firefox.py --scenario crash --timeout 900

# In QEMU (T063), install and start Firefox on the tabs page: its script runs JavaScript and WebAssembly, opens two tabs and a second window, and one tab is forced to fail while the others stay open. Writes build/firefox/smoke/<run>/. Needs KVM and OVMF. Not yet passing: see docs/firefox.md.
smoke-x86-firefox-tabs: build-firefox-package build-firefox-smoke-image
    python3 scripts/smoke-x86-firefox.py --scenario tabs --timeout 900

# BOOT LOG (#588): in QEMU, boot the stock Rust desktop on a fresh data volume, wait for init to announce its boot log, force a reset through QMP, then boot again on the same volume. Passes when the first boot's log survives the reset with its records and the second boot writes its own log. Writes build/boot-log/run-<pid>/. Needs QEMU, mkfs.fat, mtools and debugfs.
smoke-x86-boot-log:
    HATOS_X86_RUST_DATA=1 just build-x86-rust-desktop
    python3 scripts/smoke-x86-boot-log.py

# SSH (#597): in QEMU with KVM, boot build/x86-cosmic/boot-data.efi (the COSMIC VM with the data volume) with the guest's SSH port forwarded to the host loopback, and run one remote command with the build's key. Needs HATOS_COSMIC_ROOT (default build/cosmic-payload-pinned) and a throwaway password for the image.
smoke-x86-ssh:
    openssl rand -base64 24 | HATOS_X86_RUST_DATA=1 HATOS_COSMIC_ROOT="${HATOS_COSMIC_ROOT:-build/cosmic-payload-pinned}" bash scripts/build-x86-cosmic.sh
    python3 scripts/smoke-x86-ssh.py

# LIFECYCLE (T091, never shipped): build build/x86-cosmic/boot-data-firefox-smoke-base2.efi, the same smoke image as build-firefox-smoke-image with base generation 2 (/etc/hatos/base-generation). It is the base after the base update of the lifecycle smoke. The guest password is random and discarded. Needs HATOS_COSMIC_ROOT (default: the pinned COSMIC payload).
build-firefox-smoke-base-image:
    openssl rand -base64 24 | HATOS_X86_RUST_DATA=1 HATOS_FIREFOX_SMOKE=1 HATOS_FIREFOX_SMOKE_BASE_GENERATION=2 HATOS_COSMIC_ROOT="${HATOS_COSMIC_ROOT:-build/cosmic-payload-pinned}" bash scripts/build-x86-cosmic.sh

# In QEMU on the Rust kernel, in two boots of one data volume (T091, T095): install Firefox version A, start it, update to version B (a repack of A's payload, built by scripts/rack-pack.py), start, roll back to A, start, then boot the second base generation (the base update), start and remove Firefox. Each start checks that Firefox is alive for --alive seconds and that the profile is intact; the base archives keep no Firefox file and the base update leaves the Rack store unchanged. Writes build/firefox/smoke/<run>/. Needs KVM and OVMF. Passed on 2026-12-19: see docs/firefox.md.
smoke-x86-firefox-lifecycle: build-firefox-package build-firefox-smoke-image build-firefox-smoke-base-image
    python3 scripts/smoke-x86-firefox-lifecycle.py

# In QEMU (T082), install and start Firefox on the HTTPS test pages: one from a server whose certificate the throwaway test CA signed (trusted in the smoke profile only), and one from a server whose self-signed certificate nothing trusts, which Firefox must refuse. The guest's name lookup and the package's fontconfig are checked too. The harness runs in a new network namespace with no route out (unshare -rn), and the test servers are at 10.0.2.2. Writes build/firefox/smoke/<run>/. Needs KVM, OVMF and unshare. Passed on 2026-12-19: see docs/firefox.md.
smoke-x86-firefox-tls: build-firefox-package build-firefox-smoke-image
    python3 scripts/smoke-x86-firefox.py --scenario tls --timeout 900


# Boot the throwaway image on the Rust kernel with hatos.syscall-log=1, wait for the 60 s headless Firefox probe (runner timeout 600 s, stops at a kernel exception) and write build/firefox/gaps/<run>.json, or <run>.partial.json when the probe did not end (T015). Needs KVM and OVMF. The Linux fallback has no gap log option, so it is not run here.
firefox-gaps: build-firefox-throwaway
    python3 scripts/firefox_gaps_run.py

# Run the payload from a store layout on the Linux fallback kernel (T016). A stand-in for a Rack store: rack-pack refuses the payload.
firefox-relocate-linux:
    python3 scripts/firefox_relocate_linux.py
