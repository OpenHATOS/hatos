#!/usr/bin/env python3
"""Boot QEMU, exercise the guest prompt, and terminate our emulator."""
import os
import selectors
import subprocess
import time
from pathlib import Path
os.chdir(Path(__file__).resolve().parent.parent)
args = ['qemu-system-aarch64', '-M', 'raspi3b', '-m', '1G', '-smp', '4',
        '-device', 'usb-net,netdev=net0,mac=52:54:00:12:34:56', '-netdev', 'user,id=net0',
        '-kernel', 'build/linux-qemu/arch/arm64/boot/Image',
        '-initrd', 'build/linux-qemu/initramfs-test.cpio',
        '-dtb', 'build/qemu-pi3.dtb',
        '-append', 'console=ttyAMA0,115200 earlycon=pl011,mmio32,0x3f201000 rdinit=/init',
        '-display', 'none', '-serial', 'stdio', '-monitor', 'none']
p = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
s = selectors.DefaultSelector()
s.register(p.stdout, selectors.EVENT_READ)
log = b''
sent = False
try:
    deadline = time.monotonic() + 45
    while time.monotonic() < deadline:
        for key, _ in s.select(1):
            chunk = os.read(key.fileobj.fileno(), 65536)
            if not chunk:
                raise RuntimeError('QEMU exited before verification')
            log += chunk
            if not sent and b'hatos> ' in log:
                p.stdin.write(b'pid\nuname\ncpuinfo\nmeminfo\n')
                p.stdin.flush()
                sent = True
            if sent and b'PID 1' in log and b'Rust shell' in log and b'MemTotal:' in log and b'processor\t: 3' in log and b'Linux version' in log:
                Path('build/qemu-smoke.log').write_bytes(log)
                print('PASS: guest init, serial commands, four CPUs, and memory verified')
                raise SystemExit(0)
    raise RuntimeError('Guest boot timed out')
finally:
    p.terminate()
    try:
        p.wait(timeout=5)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait()
    Path('build/qemu-smoke.log').write_bytes(log)
    if b'MemTotal:' not in log:
        print(log.decode(errors='replace')[-6000:])
