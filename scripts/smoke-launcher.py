#!/usr/bin/env python3
"""Verify clickable launcher, scrolling, multi-app focus, and retained Notes state."""
import json
import argparse
import statistics
import os
from pathlib import Path
import socket
import subprocess
import time

os.chdir(Path(__file__).resolve().parent.parent)
build = Path('build').resolve()
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--benchmark', action='store_true', help='Measure idle emulator CPU and cached focus latency with all apps open')
parser.add_argument('--report', type=Path, default=build / 'launcher-performance.json')
options = parser.parse_args()
qmp_path = build / 'launcher-smoke.qmp'
qmp_path.unlink(missing_ok=True)
log_path = build / 'launcher-smoke.log'
log = log_path.open('wb')
args = ['qemu-system-aarch64', '-M', 'raspi3b', '-m', '1G', '-smp', '4',
        '-device', 'usb-net,netdev=net0,mac=52:54:00:12:34:56', '-netdev', 'user,id=net0',
        '-kernel', 'build/linux-qemu/arch/arm64/boot/Image',
        '-dtb', 'build/qemu-pi3-display.dtb',
        '-global', 'bcm2835-fb.xres=1024', '-global', 'bcm2835-fb.yres=768',
        '-device', 'usb-kbd', '-device', 'usb-tablet', '-append', 'console=ttyAMA0,115200 rdinit=/init hatos.gui=1',
        '-display', 'none', '-serial', 'stdio', '-monitor', 'none',
        '-qmp', f'unix:{qmp_path},server=on,wait=off']
process = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT)
qmp = None
try:
    deadline = time.monotonic() + 90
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
    def wait_for(marker, count=1):
        while log_path.read_bytes().count(marker.encode()) < count:
            if process.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError('Timed out waiting for ' + marker)
            time.sleep(0.005 if options.benchmark else 0.05)
    def key(code):
        command('human-monitor-command', {'command-line': f'sendkey {code} 40'})
        time.sleep(0.12)
    def text(value):
        codes = {' ': 'spc', '-': 'minus', '/': 'slash', '>': 'shift-dot',
                 'A': 'shift-a', 'M': 'shift-m'}
        for letter in value:
            key(codes.get(letter, letter))
    def move(x, y):
        command('input-send-event', {'events': [
            {'type': 'abs', 'data': {'axis': 'x', 'value': round(x / 1023 * 32767)}},
            {'type': 'abs', 'data': {'axis': 'y', 'value': round(y / 767 * 32767)}}]})
        time.sleep(0.15)
    def button(name):
        for down in [True, False]:
            command('input-send-event', {'events': [{'type': 'btn', 'data': {'button': name, 'down': down}}]})
            time.sleep(0.08)
    def click(x, y):
        move(x, y)
        button('left')
    def capture(name):
        time.sleep(0.25)
        path = build / f'launcher-{name}.ppm'
        command('screendump', {'filename': str(path)})
        return path.read_bytes().split(b'\n', 3)[3]
    def home(count):
        key('meta_l')
        wait_for('APP FOCUS: launcher', count)
        time.sleep(0.2)
    wait_for('APP FOCUS: launcher')
    wait_for('INPUT DEVICE READY: QEMU QEMU USB Keyboard')
    wait_for('QEMU USB Tablet')
    time.sleep(0.5)
    initial = capture('initial')
    # Top-left Console; prove click-to-launch and command input first.
    click(200, 220)
    wait_for('APP FOCUS: console')
    text('echo launcher-ok >/dev/ttyAMA0')
    key('ret')
    wait_for('\nlauncher-ok\r\n')
    home(2)
    # Second-row Notes; its editor is a separate process from Console.
    click(200, 440)
    wait_for('APP FOCUS: notes')
    text('retained-note')
    wait_for('NOTES EDIT: 13 bytes')
    before = capture('notes-before')
    note_edits = log_path.read_bytes().count(b'NOTES EDIT:')
    home(3)
    click(750, 220)
    wait_for('APP FOCUS: monitor')
    text('xyz')
    if log_path.read_bytes().count(b'NOTES EDIT:') != note_edits:
        raise RuntimeError('Background Notes received foreground keyboard input')
    home(4)
    # Scroll the grid, proving that the bottom apps can be reached by the pointer.
    move(700, 500)
    unscrolled = capture('before-scroll')
    button('wheel-down')
    button('wheel-down')
    button('wheel-down')
    scrolled = capture('scrolled')
    if sum(a != b for a, b in zip(unscrolled, scrolled)) < 10000:
        raise RuntimeError('Launcher grid did not visibly scroll')
    click(200, 600)
    wait_for('APP FOCUS: files')
    click(181, 132)
    text('bin')
    key('ret')
    listing = capture('files-listing')
    click(200, 182)
    text('htosshll')
    key('ret')
    time.sleep(0.5)
    results = capture('files-search')
    # Compare the results region below the input fields.
    start, stop = 220 * 1024 * 3, 445 * 1024 * 3
    if listing[start:stop] == results[start:stop]:
        raise RuntimeError('Files results did not change after fuzzy search')
    home(5)
    # Notes remains in row two after the launcher preserves its scroll position.
    click(200, 420)
    wait_for('APP RESUME: notes')
    wait_for('APP FOCUS: notes', 2)
    after = capture('notes-resumed')
    # Compare editor text region; tolerate only the blinking caret.
    def editor(pixels):
        return b''.join(pixels[(y*1024+60)*3:(y*1024+900)*3] for y in range(150, 250))
    left, right = editor(before), editor(after)
    if sum(a != b for a, b in zip(left, right)) > len(left) * 0.002:
        raise RuntimeError('Notes text changed across app switching')
    home(6)
    click(750, 420)
    wait_for('APP FOCUS: clock')
    capture('clock')
    home(7)
    click(750, 600)
    wait_for('APP FOCUS: about')
    capture('about')
    # The on-screen Apps control is an alternative when the host intercepts Super.
    click(930, 56)
    wait_for('APP FOCUS: launcher', 8)
    transcript = log_path.read_text(errors='replace')
    import re
    starts = re.findall(r'APP START: (\w+) pid=(\d+)', transcript)
    for name in ['launcher', 'console', 'notes', 'monitor', 'files', 'clock', 'about']:
        pids = [pid for app, pid in starts if app == name]
        if len(pids) != 1:
            raise RuntimeError(f'Expected one retained {name} process, got {pids}')
    if len({pid for _, pid in starts}) != len(starts):
        raise RuntimeError('Applications did not get separate processes')
    capture('final')
    if options.benchmark:
        def host_ticks():
            fields = Path(f'/proc/{process.pid}/stat').read_text().rsplit(')', 1)[1].split()
            return int(fields[11]) + int(fields[12])
        time.sleep(1)
        start_cpu, start_wall = host_ticks(), time.monotonic()
        time.sleep(3)
        cpu_percent = (host_ticks() - start_cpu) / os.sysconf('SC_CLK_TCK') / (time.monotonic() - start_wall) * 100
        delays = []
        for _ in range(4):
            move(200, 420)
            expected = log_path.read_bytes().count(b'APP FOCUS: notes') + 1
            start = time.monotonic()
            for down in [True, False]:
                command('input-send-event', {'events': [{'type': 'btn', 'data': {'button': 'left', 'down': down}}]})
            wait_for('APP FOCUS: notes', expected)
            delays.append((time.monotonic() - start) * 1000)
            expected = log_path.read_bytes().count(b'APP FOCUS: launcher') + 1
            start = time.monotonic()
            command('human-monitor-command', {'command-line': 'sendkey meta_l 10'})
            wait_for('APP FOCUS: launcher', expected)
            delays.append((time.monotonic() - start) * 1000)
        report = {'idle_host_cpu_percent': round(cpu_percent, 2),
                  'focus_latency_ms': [round(value, 2) for value in delays],
                  'focus_latency_median_ms': round(statistics.median(delays), 2),
                  'focus_latency_max_ms': round(max(delays), 2),
                  'latency_sampling_interval_ms': 5,
                  'scope': 'Headless QEMU TCG, all six apps open; focus diagnostics measure control-plane latency, not pixel-to-display latency'}
        options.report.write_text(json.dumps(report, indent=2) + '\n')
        print('PERFORMANCE:', json.dumps(report))
    print('PASS: app clicks, scrolling, Files fuzzy search, Super navigation, focus isolation, distinct PIDs, and Notes resume')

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
