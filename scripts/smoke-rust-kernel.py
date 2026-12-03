#!/usr/bin/env python3
"""Boot the HATOS Rust kernel on QEMU raspi3b and verify Phase 1A bring-up."""
import os
import re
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
    b"mm: frames total=",
    b"mm: ttbr0_pmap=ok",
    b"mm: heap=16 MiB alloc_check=ok",
    b"rng: ok",
    b"smp: online_cpus=4",
    b"initramfs:",
    b"cpio entries",
    b"el0: launching /bin/hatos-shell",
    b"PID 1",
    b"el0: process exited with status 0",
    b"HATOS-kernel Phase 1B EL0 boot OK",
]

def verified(buf: bytes) -> bool:
    if not all(token in buf for token in required):
        return False
    m = re.search(rb"smp: online_cpus=4 self_cpu=0 ticks=\[(\d+), (\d+), (\d+), (\d+)\]", buf)
    if not m:
        return False
    return all(int(g) > 0 for g in m.groups())

try:
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        for key, _ in s.select(0.5):
            chunk = os.read(key.fileobj.fileno(), 65536)
            if not chunk:
                raise RuntimeError("QEMU exited before Phase 1B verification")
            log += chunk
            if verified(log):
                Path("build/rust-kernel-smoke.log").write_bytes(log)
                print("PASS: Rust kernel Phase 1B EL0 execution of unmodified musl /bin/hatos-shell verified")
                raise SystemExit(0)
    raise RuntimeError("Rust kernel Phase 1B boot timed out")
finally:
    p.terminate()
    try:
        p.wait(timeout=5)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait()
    Path("build/rust-kernel-smoke.log").write_bytes(log)
    if not verified(log):
        print(log.decode(errors="replace")[-6000:])
