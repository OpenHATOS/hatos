#!/usr/bin/env python3
"""Boot the HATOS Rust kernel on QEMU raspi3b and verify Phase 0 serial bring-up."""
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
required = [
    b"HATOS-kernel 0.1.0 (aarch64-rust)",
    b"EL=1",
    b'dtb: model="Raspberry Pi 3 Model B"',
    b"hatos.target=console.target",
    b"dtb: cpus=4",
    b"dtb: pl011=0x3f201000",
    b"initramfs:",
    b"cpio entries",
    b"HATOS-kernel Phase 0 boot OK",
]

try:
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        for key, _ in s.select(0.5):
            chunk = os.read(key.fileobj.fileno(), 65536)
            if not chunk:
                raise RuntimeError("QEMU exited before Phase 0 verification")
            log += chunk
            if all(token in log for token in required):
                Path("build/rust-kernel-smoke.log").write_bytes(log)
                print("PASS: Rust kernel Phase 0 boot, EL1, DTB, and initramfs verified")
                raise SystemExit(0)
    raise RuntimeError("Rust kernel Phase 0 boot timed out")
finally:
    p.terminate()
    try:
        p.wait(timeout=5)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait()
    Path("build/rust-kernel-smoke.log").write_bytes(log)
    if not all(token in log for token in required):
        print(log.decode(errors="replace")[-6000:])
