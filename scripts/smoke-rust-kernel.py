#!/usr/bin/env python3
"""Boot the HATOS Rust kernel on QEMU raspi3b and verify Milestone 1 (PID 1, shell, 4 CPUs, hatosctl)."""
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
    b"HGIT_RUST_KERNEL_PASS",
]

hgit_cmd = (
    b"mkdir -p /tmp/hgit-smoke && cd /tmp/hgit-smoke && "
    b"/bin/hgit init && "
    b'printf "[user]\\n\\tname = Test\\n\\temail = test@hatos.local\\n" >> .git/config && '
    b'printf "hello-mmap\\n" > note.txt && '
    b"/bin/hgit add note.txt && "
    b"/bin/hgit status && "
    b"/bin/hgit commit -m initial && "
    b'printf "modified\\n" > note.txt && '
    b"/bin/hgit status && "
    b"/bin/hgit restore note.txt && "
    b'test "$(cat note.txt)" = "hello-mmap" && '
    b'printf "%s_%s\\n" HGIT RUST_KERNEL_PASS\n'
)


def write_paced(stream, payload: bytes) -> None:
    """Feed serial input in small chunks so QEMU's 16-byte PL011 RX FIFO never drops bytes."""
    for off in range(0, len(payload), 12):
        stream.write(payload[off : off + 12])
        stream.flush()
        time.sleep(0.02)


try:
    deadline = time.monotonic() + 60
    brush_sent = False
    while time.monotonic() < deadline:
        for key, _ in s.select(0.5):
            chunk = os.read(key.fileobj.fileno(), 65536)
            if not chunk:
                raise RuntimeError("QEMU exited before Milestone 1 verification")
            log += chunk
            if not sent and b"hatos> " in log:
                write_paced(
                    p.stdin,
                    b"pid\nuname\ncpuinfo\nmeminfo\n/bin/hatosctl status\n/bin/brush --input-backend=basic\n",
                )
                sent = True
            if sent and not brush_sent and b"brush-0.6# " in log:
                write_paced(p.stdin, hgit_cmd)
                brush_sent = True
            if sent and all(token in log for token in required):
                Path("build/rust-kernel-smoke.log").write_bytes(log)
                print(
                    "PASS: Milestone 1 Rust kernel verified (PID 1, serial shell, 4 CPUs, memory, hatosctl, hgit status/commit/restore)"
                )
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
