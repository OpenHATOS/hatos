#!/usr/bin/env python3
"""Boot the HATOS Rust kernel on QEMU raspi3b and verify Milestone 1 (PID 1, shell, 4 CPUs, hatosctl, obsd)."""
import os
import selectors
import subprocess
import time
from pathlib import Path

os.chdir(Path(__file__).resolve().parent.parent)
args = [
    "qemu-system-aarch64",
    "-M", "raspi3b",
    "-m", "1G",
    "-smp", "4",
    "-kernel", "build/rust-kernel/Image",
    "-initrd", "build/rust-kernel/initramfs.cpio",
    "-dtb", "build/rust-kernel/qemu-raspi3b.dtb",
    "-append", "console=ttyAMA0,115200 earlycon=pl011,mmio32,0x3f201000 rdinit=/init hatos.target=console.target",
    "-display", "none",
    "-serial", "stdio",
    "-monitor", "none",
]

p = subprocess.Popen(
    args,
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.STDOUT,
)
s = selectors.DefaultSelector()
s.register(p.stdout, selectors.EVENT_READ)
log = b""
sent = False

required = [
    b"HATOS-kernel 0.1.0 (aarch64-rust)",
    b"HATOS system manager PID 1 target=console.target",
    b"Rust shell",
    b"MemTotal:",
    b"MemAvailable:",
    b"processor\t: 3",
    b"HATOS PID 1 target=console.target",
    b"console.service active",
    b"obsd.service active",
]

try:
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        for key, _ in s.select(0.5):
            chunk = os.read(key.fileobj.fileno(), 65536)
            if not chunk:
                raise RuntimeError("QEMU exited before Milestone 1 verification")
            log += chunk
            if not sent and b"hatos> " in log:
                p.stdin.write(b"pid\nuname\ncpuinfo\nmeminfo\n/bin/hatosctl status\n")
                p.stdin.flush()
                sent = True
            if sent and all(token in log for token in required):
                Path("build/rust-kernel-smoke.log").write_bytes(log)
                print("PASS: Milestone 1 Rust kernel verified (PID 1, serial shell, 4 CPUs, memory, hatosctl, obsd.service)")
                raise SystemExit(0)
    raise RuntimeError("Milestone 1 Rust kernel boot timed out")
finally:
    p.terminate()
    try:
        p.wait(timeout=5)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait()
    Path("build/rust-kernel-smoke.log").write_bytes(log)
    if not (sent and all(token in log for token in required)):
        print(log.decode(errors="replace")[-6000:])
