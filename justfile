# Build the ARM64 kernel, embedded applications, and board device trees.
build:
    bash scripts/build-qemu.sh

# Build and boot the emulated Raspberry Pi 3 B. Exit: Ctrl+A, X.
run: build
    just boot

# Boot existing build artifacts.
boot:
    qemu-system-aarch64 -M raspi3b -m 1G -smp 4 -kernel build/linux-qemu/arch/arm64/boot/Image -dtb build/linux-qemu/arch/arm64/boot/dts/broadcom/bcm2837-rpi-3-b.dtb -append "console=ttyAMA0,115200 earlycon=pl011,mmio32,0x3f201000 rdinit=/init" -display none -serial stdio -monitor none

# Boot and verify userspace, all four CPUs, and memory.
smoke: build
    python3 scripts/smoke-qemu.py

# Build and open the custom Wayland compositor and app launcher.
gui: build
    just boot-gui

# Open existing artifacts in the Wayland GUI.
boot-gui:
    qemu-system-aarch64 -name "HATOS Wayland POC - Raspberry Pi 3 B" -M raspi3b -m 1G -smp 4 -kernel build/linux-qemu/arch/arm64/boot/Image -dtb build/qemu-pi3-display.dtb -global bcm2835-fb.xres=1024 -global bcm2835-fb.yres=768 -device usb-kbd -device usb-tablet -append "console=tty1 rdinit=/init hatos.gui=1" -display gtk -serial none -monitor none -daemonize -pidfile build/qemu-gui.pid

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
