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
    cargo nextest run --workspace --locked
    cargo test --doc --workspace --exclude hatos-russh --locked
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked

# Verify the guest packages and crates.io guest tools still compile no C code.
check-no-c:
    python3 scripts/check-no-c.py --tools hatos-apps hatos-compositor hatos-console hatos-ff hatos-ff-search hatos-git hatos-graphics hatos-init hatos-net hatos-rg hatos-russh hatos-service hatos-shell hatos-sshd hatos-syslog hatos-telemetry hatos-ui hatosctl

# Generate LCOV coverage for SonarCloud (needs cargo-nextest, cargo-llvm-cov, and llvm-tools-preview).
coverage:
    mkdir -p build/sonar
    cargo llvm-cov nextest --workspace --locked --lcov --output-path build/sonar/lcov.info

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

# Run the new hgit commands in the guest, including clone/remote/fetch against a host git http-backend.
smoke-hgit: build
    python3 scripts/smoke-hgit.py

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
