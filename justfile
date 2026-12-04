ssh_port := env("HATOS_SSH_PORT", "2222")

# Build the ARM64 kernel, embedded applications, and board device trees.
build:
    bash scripts/build-qemu.sh

# Build and boot the emulated Raspberry Pi 3 B. Exit: Ctrl+A, X.
run: build
    just boot

# Boot existing build artifacts.
boot:
    bash scripts/qemu-journal.sh qemu-system-aarch64 -M raspi3b -m 1G -smp 4 -device usb-net,netdev=net0,mac=52:54:00:12:34:56 -netdev user,id=net0,hostfwd=tcp:127.0.0.1:{{ssh_port}}-10.0.2.15:22 -kernel build/linux-qemu/arch/arm64/boot/Image -dtb build/linux-qemu/arch/arm64/boot/dts/broadcom/bcm2837-rpi-3-b.dtb -append "console=ttyAMA0,115200 earlycon=pl011,mmio32,0x3f201000 rdinit=/init hatos.target=console.target" -display none -serial stdio -monitor none

# Boot and verify userspace, all four CPUs, and memory.
smoke: build
    python3 scripts/smoke-qemu.py

# Build and replace the GUI VM with the new image.
gui: build
    just boot-gui

# Replace the GUI VM using existing build artifacts.
boot-gui:
    python3 scripts/restart-gui.py bash scripts/qemu-journal.sh qemu-system-aarch64 -name "HATOS Wayland POC - Raspberry Pi 3 B" -M raspi3b -m 1G -smp 4 -device usb-net,netdev=net0,mac=52:54:00:12:34:56 -netdev user,id=net0,hostfwd=tcp:127.0.0.1:{{ssh_port}}-10.0.2.15:22 -kernel build/linux-qemu/arch/arm64/boot/Image -dtb build/qemu-pi3-display.dtb -global bcm2835-fb.xres=1024 -global bcm2835-fb.yres=768 -device usb-kbd -device usb-tablet -append "console=tty1 rdinit=/init hatos.target=graphical.target" -display gtk -serial none -monitor none -daemonize

# Format, lint, test, and document all workspace crates.
check:
    cargo fmt --check
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo test --workspace --locked
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked

# Verify the Wayland compositor, framebuffer rendering, and USB keyboard roundtrip.
smoke-wayland: build
    python3 scripts/smoke-wayland.py

# Verify launcher clicks, scrolling, Super navigation, and retained app state.
smoke-launcher: build
    python3 scripts/smoke-launcher.py

# Measure emulator idle CPU and cached focus latency with all six apps open.
bench-ui: build
    python3 scripts/smoke-launcher.py --benchmark --report build/launcher-performance.json

# Connect to a running network-enabled VM using the generated development key.
ssh:
    ssh -F /dev/null -p {{ssh_port}} -i build/ssh/id_ed25519 -o IdentitiesOnly=yes -o HostKeyAlias=hatos -o UserKnownHostsFile=build/ssh/known_hosts -o StrictHostKeyChecking=yes hatos@127.0.0.1

# Build and verify SSH authentication, remote exec, PTY shell, and outbound TCP/UDP.
smoke-ssh: build
    python3 scripts/smoke-ssh.py

# Verify PID 1 dependencies, GUI isolation/cleanup, and SSH service lifecycle.
smoke-services: build
    python3 scripts/smoke-services.py

# Install and start the local TLS syslog collector as a systemd user service.
journal-install:
    cargo build --locked --release -p hatos-logd
    bash scripts/install-journal.sh

# Build and boot a serial guest with forwarding to the local collector.
run-forwarding:
    HATOS_JOURNAL_FORWARD=10.0.2.2:6514 just run

# Build and boot a graphical guest with forwarding to the local collector.
gui-forwarding:
    HATOS_JOURNAL_FORWARD=10.0.2.2:6514 just gui

# Check forwarding and shutdown with a separate collector database.
smoke-forwarding: build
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
build-rust-kernel-slim:
    mkdir -p build/rust-kernel
    HATOS_INITRAMFS_CPIO="" cargo build --manifest-path kernel/Cargo.toml --locked --release --target aarch64-unknown-none-softfloat -p hatos-kernel
    aarch64-linux-gnu-objcopy -O binary kernel/target/aarch64-unknown-none-softfloat/release/hatos-kernel build/rust-kernel/Image-slim

# Build the self-relocating AArch64 UART chainloader (installed once as kernel8.img on Pi 3 B SD).
build-uartboot:
    mkdir -p build/rust-kernel
    cargo build --manifest-path kernel/Cargo.toml --locked --release --target aarch64-unknown-none-softfloat -p hatos-uartboot
    aarch64-linux-gnu-objcopy -O binary kernel/target/aarch64-unknown-none-softfloat/release/hatos-uartboot build/rust-kernel/uartboot.img

# Boot the existing Rust kernel build artifacts with serial output. Exit: Ctrl+A, X.
boot-rust-kernel:
    qemu-system-aarch64 -M raspi3b -m 1G -smp 4 -kernel build/rust-kernel/Image -dtb build/rust-kernel/qemu-raspi3b.dtb -append "console=ttyAMA0,115200 earlycon=pl011,mmio32,0x3f201000 rdinit=/init hatos.target=console.target" -display none -serial stdio -monitor none

# Build and verify the Rust kernel in headless QEMU.
smoke-rust-kernel: build-rust-kernel
    python3 scripts/smoke-rust-kernel.py

# Build and verify hatos-uartboot + slim kernel + external initrd end-to-end in QEMU.
smoke-uartboot: build-rust-kernel build-rust-kernel-slim build-uartboot
    python3 scripts/deploy-pi3.py --qemu --smoke

# Build and verify brush/coreutils pipelines, signals, and hatos-sshd epoll startup in QEMU.
smoke-rust-ssh: build-rust-kernel
    python3 scripts/smoke-rust-ssh.py --target qemu

# Verify full OpenSSH (key auth, PTY, pipelines, concurrency, outbound TCP/UDP) against live Pi 3 B.
smoke-pi3-ssh host="192.168.1.91" peer="192.168.1.199":
    python3 scripts/smoke-rust-ssh.py --target pi3 --host "{{host}}" --peer-host "{{peer}}"

# Build and verify graphical.target (/dev/fb0, Wayland SCM_RIGHTS, Slint launcher) in QEMU.
smoke-rust-gui: build-rust-kernel
    python3 scripts/smoke-rust-gui.py --target qemu

# Verify graphical.target + Slint launcher on physical Pi 3 B HDMI via Flint capture card.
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
