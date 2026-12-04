ssh_port := env("HATOS_SSH_PORT", "2222")
# Select the active kernel backend: "rust" (default) or "linux" (upstream submodule fallback).
kernel := env("HATOS_KERNEL", "rust")

# Build the active ARM64 kernel (Rust by default; set HATOS_KERNEL=linux for Linux), userspace, and DTB.
build:
    @if [ "{{kernel}}" = "linux" ]; then just build-linux; else just build-rust-kernel; fi

# Build and boot the active kernel in headless QEMU Raspberry Pi 3 B. Exit: Ctrl+A, X.
run: build
    just boot

# Boot existing build artifacts for the active kernel in headless QEMU.
boot:
    @if [ "{{kernel}}" = "linux" ]; then just boot-linux; else just boot-rust-kernel; fi

# Build and verify the active kernel in headless QEMU (PID 1, shell, four CPUs, memory).
smoke: build
    @if [ "{{kernel}}" = "linux" ]; then python3 scripts/smoke-qemu.py; else python3 scripts/smoke-rust-kernel.py; fi

# Build and replace the graphical QEMU VM using the active kernel.
gui: build
    just boot-gui

# Replace the graphical QEMU VM using existing build artifacts for the active kernel.
boot-gui:
    @if [ "{{kernel}}" = "linux" ]; then just boot-gui-linux; else just boot-gui-rust; fi

# Replace the graphical QEMU VM using the Rust kernel artifacts.
boot-gui-rust:
    python3 scripts/restart-gui.py qemu-system-aarch64 -name "HATOS (Rust kernel) - Raspberry Pi 3 B" -M raspi3b -m 1G -smp 4 -device usb-net,netdev=net0,mac=52:54:00:12:34:56 -netdev user,id=net0,hostfwd=tcp:127.0.0.1:{{ssh_port}}-10.0.2.15:22 -kernel build/rust-kernel/Image -dtb build/rust-kernel/qemu-raspi3b.dtb -global bcm2835-fb.xres=1024 -global bcm2835-fb.yres=768 -device usb-kbd -device usb-mouse -append "console=tty1 rdinit=/init hatos.target=graphical.target $(HATOS_KERNEL=rust bash scripts/otel-env.sh qemu {{ssh_port}})" -display gtk -serial none -monitor none -daemonize

# Export host-rendered UI frames for side-by-side visual inspection.
ui-snapshots:
    cargo nextest run -p hatos-ui --run-ignored only snapshots

# Check userspace, kernel, and dependency licences.
check: check-userspace check-kernel check-licenses check-python

# Test host-side smoke-script comparison logic.
check-python:
    python3 -m unittest discover -s tests -p "test_*.py"

# Check dependency licence policy and its positive and negative fixtures.
check-licenses:
    ./scripts/check-licenses.sh

# Format, lint, test, and document the userspace workspace crates.
check-userspace:
    cargo fmt --check
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo nextest run --workspace --locked
    cargo test --doc --workspace --exclude hatos-russh --locked
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked

# Verify the guest packages and crates.io guest tools still compile no C code.
check-no-c:
    python3 scripts/check-no-c.py --tools hatos-apps hatos-compositor hatos-console hatos-ff hatos-ff-search hatos-fsprobe hatos-git hatos-graphics hatos-init hatos-mount hatos-net hatos-otel hatos-rg hatos-russh hatos-service hatos-shell hatos-sshd hatos-syslog hatos-telemetry hatos-ui hatosctl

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

# Build and boot the Linux kernel in headless QEMU. Exit: Ctrl+A, X.
run-linux: build-linux
    just boot-linux

# Boot existing Linux kernel artifacts in headless QEMU.
boot-linux:
    bash scripts/qemu-journal.sh qemu-system-aarch64 -M raspi3b -m 1G -smp 4 -device usb-net,netdev=net0,mac=52:54:00:12:34:56 -netdev user,id=net0,hostfwd=tcp:127.0.0.1:{{ssh_port}}-10.0.2.15:22 -kernel build/linux-qemu/arch/arm64/boot/Image -dtb build/qemu-pi3.dtb -append "console=ttyAMA0,115200 earlycon=pl011,mmio32,0x3f201000 rdinit=/init hatos.target=console.target" -display none -serial stdio -monitor none

# Build and replace the graphical QEMU VM using the Linux kernel.
gui-linux: build-linux
    just boot-gui-linux

# Replace the graphical QEMU VM using existing Linux kernel artifacts.
boot-gui-linux:
    python3 scripts/restart-gui.py bash scripts/qemu-journal.sh qemu-system-aarch64 -name "HATOS Wayland POC (Linux) - Raspberry Pi 3 B" -M raspi3b -m 1G -smp 4 -device usb-net,netdev=net0,mac=52:54:00:12:34:56 -netdev user,id=net0,hostfwd=tcp:127.0.0.1:{{ssh_port}}-10.0.2.15:22 -kernel build/linux-qemu/arch/arm64/boot/Image -dtb build/qemu-pi3-display.dtb -global bcm2835-fb.xres=1024 -global bcm2835-fb.yres=768 -device usb-kbd -device usb-tablet -append "console=tty1 rdinit=/init hatos.target=graphical.target" -display gtk -serial none -monitor none -daemonize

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

# Format, lint, test, and document the Rust kernel workspace.
check-kernel:
    cargo fmt --manifest-path kernel/Cargo.toml --check
    cargo clippy --manifest-path kernel/Cargo.toml --target x86_64-unknown-linux-gnu -p kernel-core --all-targets --locked -- -D warnings
    cargo clippy --manifest-path kernel/Cargo.toml --target aarch64-unknown-none-softfloat --workspace --locked -- -D warnings
    cargo test --manifest-path kernel/Cargo.toml --target x86_64-unknown-linux-gnu -p kernel-core --locked
    RUSTDOCFLAGS="-D warnings" cargo doc --manifest-path kernel/Cargo.toml --target aarch64-unknown-none-softfloat --workspace --no-deps --locked

# Build the ARM64 Rust kernel Image, embedded initramfs, and standalone QEMU DTB.
build-rust-kernel:
    bash scripts/build-rust-kernel.sh

# Fast kernel-only slim Image (~245 KiB, no embedded initramfs) for UART chainloader deploys.
build-rust-kernel-slim extra="":
    mkdir -p build/rust-kernel
    HATOS_EXTRA_CMDLINE="{{extra}}" HATOS_INITRAMFS_CPIO="" cargo build --manifest-path kernel/Cargo.toml --locked --release --target aarch64-unknown-none-softfloat -p hatos-kernel
    aarch64-linux-gnu-objcopy -O binary kernel/target/aarch64-unknown-none-softfloat/release/hatos-kernel build/rust-kernel/Image-slim

# Build the self-relocating AArch64 UART chainloader (installed once as kernel8.img on Pi 3 B SD).
build-uartboot:
    mkdir -p build/rust-kernel
    cargo build --manifest-path kernel/Cargo.toml --locked --release --target aarch64-unknown-none-softfloat -p hatos-uartboot
    aarch64-linux-gnu-objcopy -O binary kernel/target/aarch64-unknown-none-softfloat/release/hatos-uartboot build/rust-kernel/uartboot.img

# Boot the existing Rust kernel build artifacts with serial output. Exit: Ctrl+A, X.
boot-rust-kernel:
    qemu-system-aarch64 -M raspi3b -m 1G -smp 4 -device usb-net,netdev=net0,mac=52:54:00:12:34:56 -netdev user,id=net0,hostfwd=tcp:127.0.0.1:{{ssh_port}}-10.0.2.15:22 -kernel build/rust-kernel/Image -dtb build/rust-kernel/qemu-raspi3b.dtb -append "console=ttyAMA0,115200 earlycon=pl011,mmio32,0x3f201000 rdinit=/init hatos.target=console.target $(HATOS_KERNEL=rust bash scripts/otel-env.sh qemu {{ssh_port}})" -display none -serial stdio -monitor none

# Build and verify the Rust kernel in headless QEMU.
smoke-rust-kernel: build-rust-kernel
    python3 scripts/smoke-rust-kernel.py

# Exercise mount syscalls and pivot_root in a disposable, drive-less QEMU guest.
smoke-rust-mounts: build-rust-kernel build-rust-kernel-slim
    python3 scripts/smoke-rust-mounts.py

# Mount and execute from an ext4 HATOS SD image in a disposable QEMU guest.
smoke-rust-ext4-ro: build-rust-kernel build-rust-kernel-slim
    python3 scripts/smoke-rust-ext4-ro.py

# Build and verify hatos-uartboot + slim kernel + external initrd end-to-end in QEMU.
smoke-uartboot: build-rust-kernel build-rust-kernel-slim build-uartboot
    python3 scripts/deploy-pi3.py --qemu --smoke

# Stage standalone Pi 3 B SD-card boot files (kernel8.img + initramfs.cpio + config.txt + cmdline.txt).
install-pi3-sd boot_dir="build/pi3-sd" target="graphical.target": build-rust-kernel build-rust-kernel-slim
    extra="$(HATOS_KERNEL=rust bash scripts/otel-env.sh pi3 sd)"; python3 scripts/install-pi3-sd.py --boot-dir "{{boot_dir}}" --target "{{target}}" ${extra:+--cmdline-extra "$extra"}

# Build and verify full OpenSSH (key auth, PTY, pipelines, concurrency, stdin pipe) in QEMU or on Pi 3 B.
smoke-rust-ssh: build-rust-kernel
    python3 scripts/smoke-rust-ssh.py --target qemu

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
deploy-pi3 relay="Office Work Light" baud="921600": (build-rust-kernel-slim `HATOS_KERNEL=rust bash scripts/otel-env.sh pi3`)
    python3 scripts/deploy-pi3.py --relay "{{relay}}" --baud "{{baud}}"

# Build slim kernel, power-cycle Pi 3 B, upload over UART, and run Milestone 1 + burst smoke check.
smoke-pi3 relay="Office Work Light" baud="921600": (build-rust-kernel-slim `HATOS_KERNEL=rust bash scripts/otel-env.sh pi3`)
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
