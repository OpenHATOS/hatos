#!/usr/bin/env python3
"""Boot hatos-boot on QEMU raspi3b and verify Phase 1 (EL1, MMU, DTB, env, run, md/mw, wdt reset)."""
import os
import selectors
import subprocess
import time
from pathlib import Path

os.chdir(Path(__file__).resolve().parent.parent)

BANNER = b"hatos-boot 0.1.0 (aarch64-rust)"
PROMPT = b"hatos-boot> "

args = [
    "qemu-system-aarch64",
    "-M", "raspi3b",
    "-m", "1G",
    "-smp", "4",
    "-kernel", "build/rust-kernel/hatos-boot.img",
    "-dtb", "build/rust-kernel/qemu-raspi3b.dtb",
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

# Phase 1 verification sequence:
# 1. Inspect bdinfo (EL1, MMU on, DTB model, timer freq).
# 2. Test setenv / printenv / run with variable expansion and ';' chaining.
# 3. Test mw.l + md.l round-trip in scratch RAM (0x00200000).
# 4. Trigger wdt start 9000 (resets QEMU immediately) and wait for a second boot banner.
commands = (
    b"bdinfo\n"
    b"setenv test_addr 0x00200000\n"
    b"setenv test_script 'mw.l $test_addr 0xcafebabe; md.l $test_addr 1'\n"
    b"printenv test_addr\n"
    b"run test_script\n"
    b"wdt start 9000\n"
)

required = [
    BANNER,
    b"EL1 mmu=on",
    b"model       = Raspberry Pi 3 Model B",
    b"test_addr=0x00200000",
    b"00200000: cafebabe",
    b"wdt: armed for 9000 ms (589824 ticks)",
]

sent = False
passed = False

try:
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        for key, _ in s.select(0.25):
            chunk = os.read(key.fileobj.fileno(), 65536)
            if not chunk:
                raise RuntimeError("QEMU exited before hatos-boot Phase 1 verification completed")
            log += chunk
            if not sent and PROMPT in log:
                p.stdin.write(commands)
                p.stdin.flush()
                sent = True
            if sent and all(token in log for token in required) and log.count(BANNER) >= 2:
                passed = True
                Path("build/hatos-boot-smoke.log").write_bytes(log)
                print(
                    "PASS: hatos-boot Phase 1 verified in QEMU "
                    "(EL1, MMU+caches, DTB, env/run, mw/md, BCM2837 watchdog reset)"
                )
                raise SystemExit(0)
    raise RuntimeError("hatos-boot Phase 1 smoke test timed out")
finally:
    p.terminate()
    try:
        p.wait(timeout=5)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait()
    Path("build/hatos-boot-smoke.log").write_bytes(log)
    if not passed:
        print(log.decode(errors="replace")[-6000:])
