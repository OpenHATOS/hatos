#!/usr/bin/env python3
"""Verify real Wayland IPC, a rendered frame, and USB keyboard command entry."""
import json
import os
from pathlib import Path
import socket
import subprocess
import time

os.chdir(Path(__file__).resolve().parent.parent)
build = Path('build').resolve()
qmp_path = build / 'wayland-smoke.qmp'
qmp_path.unlink(missing_ok=True)
log_path = build / 'wayland-smoke.log'
log = log_path.open('wb')
args = ['qemu-system-aarch64', '-M', 'raspi3b', '-m', '1G', '-smp', '4',
        '-device', 'usb-net,netdev=net0,mac=52:54:00:12:34:56', '-netdev', 'user,id=net0',
        '-kernel', 'build/linux-qemu/arch/arm64/boot/Image',
        '-initrd', 'build/linux-qemu/initramfs-test.cpio',
        '-dtb', 'build/qemu-pi3-display.dtb',
        '-global', 'bcm2835-fb.xres=1024', '-global', 'bcm2835-fb.yres=768',
        '-device', 'usb-kbd', '-device', 'usb-tablet', '-append', 'console=ttyAMA0,115200 rdinit=/init hatos.gui=1',
        '-display', 'none', '-serial', 'stdio', '-monitor', 'none',
        '-qmp', f'unix:{qmp_path},server=on,wait=off']
process = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT)
qmp = None
try:
    deadline = time.monotonic() + 60
    while not qmp_path.exists():
        if process.poll() is not None or time.monotonic() > deadline:
            raise RuntimeError('QEMU did not create QMP socket')
        time.sleep(0.05)
    qmp = socket.socket(socket.AF_UNIX)
    qmp.settimeout(10)
    qmp.connect(str(qmp_path))
    stream = qmp.makefile('rwb', buffering=0)
    json.loads(stream.readline())
    def command(name, arguments=None):
        stream.write((json.dumps({'execute': name, 'arguments': arguments or {}}) + '\n').encode())
        while True:
            result = json.loads(stream.readline())
            if 'error' in result:
                raise RuntimeError(result)
            if 'return' in result:
                return result['return']
    command('qmp_capabilities')
    while b'WAYLAND FRAME PRESENTED' not in log_path.read_bytes():
        if process.poll() is not None or time.monotonic() > deadline:
            raise RuntimeError('Wayland first-frame timeout')
        time.sleep(0.1)
    # Wait until the compositor has opened the asynchronously enumerated keyboard.
    while b'INPUT DEVICE READY: QEMU QEMU USB Keyboard' not in log_path.read_bytes():
        if time.monotonic() > deadline:
            raise RuntimeError('Compositor keyboard discovery timeout')
        time.sleep(0.1)
    time.sleep(0.3)
    command('human-monitor-command', {'command-line': 'sendkey ret 40'})
    while b'APP FOCUS: console' not in log_path.read_bytes():
        if process.poll() is not None or time.monotonic() > deadline:
            raise RuntimeError('Console launch from launcher timed out')
        time.sleep(0.1)
    time.sleep(0.2)
    def key(code):
        command('human-monitor-command', {'command-line': f'sendkey {code} 40'})
        time.sleep(0.12)

    def type_command(line):
        keys = {' ': 'spc', '-': 'minus', '/': 'slash', '|': 'shift-backslash',
                '>': 'shift-dot', 'A': 'shift-a', 'M': 'shift-m', '%': 'shift-5'}
        for letter in line:
            key(keys.get(letter, letter))
        key('ret')

    type_command('cd /tmp')
    type_command('sleep 90')
    key('ctrl-c')
    type_command('pwd | sort >/dev/ttyAMA0')
    # Check the new cwd and pipeline ran in the same keyboard-driven shell.
    expected = b'\n/tmp\r\n'
    while expected not in log_path.read_bytes():
        if process.poll() is not None or time.monotonic() > deadline:
            raise RuntimeError('Wayland keyboard/command roundtrip timeout')
        time.sleep(0.1)
    type_command('readlink /proc/self/fd/0 >/dev/ttyAMA0')
    while b'\n/dev/pts/' not in log_path.read_bytes():
        if process.poll() is not None or time.monotonic() > deadline:
            raise RuntimeError('Console shell has no PTY')
        time.sleep(0.1)
    type_command('stat -c %a /run/user/0 >/dev/ttyAMA0')
    while b'\n700\r\n' not in log_path.read_bytes():
        if process.poll() is not None or time.monotonic() > deadline:
            raise RuntimeError('XDG_RUNTIME_DIR /run/user/0 mode 700 check timed out')
        time.sleep(0.1)
    type_command('seq 40')
    type_command('ls -l /bin/brush')
    time.sleep(0.25)
    command('screendump', {'filename': str(build / 'wayland-smoke.ppm')})
    screenshot = (build / 'wayland-smoke.ppm').read_bytes()
    if len(set(screenshot[-1024*768*3:])) < 10:
        raise RuntimeError('Framebuffer screenshot is blank')
    if b'TELEMETRY UPDATE ' in log_path.read_bytes():
        raise RuntimeError('Console unexpectedly sampled System Monitor gauges')
    key('meta_l')
    key('right')
    key('ret')
    while b'TELEMETRY UPDATE 3:' not in log_path.read_bytes():
        if process.poll() is not None or time.monotonic() > deadline:
            raise RuntimeError('Live telemetry update timeout')
        time.sleep(0.1)
    telemetry = [line for line in log_path.read_text(errors='replace').splitlines() if line.startswith('TELEMETRY UPDATE 3:')][-1]
    for name in ['SoC temperature', 'CPU usage', 'RAM usage', 'Runtime filesystem']:
        value = telemetry.split(name + '=', 1)[1].split(';', 1)[0]
        if '(true)' not in value or 'Unavailable' in value:
            raise RuntimeError('Missing guest reading: ' + name + ': ' + value)
    time.sleep(0.4)
    command('screendump', {'filename': str(build / 'wayland-monitor-smoke.ppm')})
    print('PASS: compositor socket, xdg-shell/wl_shm frame, USB→Wayland→Iced terminal command roundtrip, four live System Monitor gauges')
finally:
    if qmp is not None:
        qmp.close()
    process.terminate()
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait()
    log.close()
    qmp_path.unlink(missing_ok=True)
    print(log_path.read_text(errors='replace')[-4000:])
