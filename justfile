# Build the minimal ARM64 kernel and embedded serial command prompt.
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
