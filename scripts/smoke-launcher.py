#!/usr/bin/env python3
"""Verify clickable launcher, scrolling, multi-app focus, and retained Notes state."""
import json
import importlib.util
import argparse
import statistics
import os
from pathlib import Path
import socket
import subprocess
import time
import sys

def compare_metrics(actual, baseline):
    """Return baseline violations; equal passes and half mint fails.

    >>> sample = {'apps': {'notes': {'mint_pixels': 100, 'light_text': 100, 'cold_start_ms': 10, 'focus_ms': 10}}}
    >>> compare_metrics(sample, sample)
    []
    >>> changed = {'apps': {'notes': {'mint_pixels': 50, 'light_text': 100, 'cold_start_ms': 10, 'focus_ms': 10}}}
    >>> bool(compare_metrics(changed, sample))
    True
    """
    if not baseline['apps']:
        return ['baseline has no apps']
    errors = []
    for name, expected in baseline['apps'].items():
        observed = actual['apps'].get(name)
        if observed is None:
            errors.append(f'{name}: missing app')
            continue
        for metric in ('mint_pixels', 'light_text'):
            if not 0.6 * expected[metric] <= observed.get(metric, -1) <= 1.6 * expected[metric]:
                errors.append(f'{name}: {metric} outside baseline range')
        for metric in ('cold_start_ms', 'focus_ms'):
            limit = max(1.5 * expected[metric], expected[metric] + 250)
            if observed.get(metric, float('inf')) > limit:
                errors.append(f'{name}: {metric} exceeds baseline')
    return errors


def measure_ui_pixels(width, height, pixels):
    """Measure every pixel for translation-stable baseline comparisons."""
    if len(pixels) != width * height * 3:
        raise ValueError('unexpected screenshot payload length')
    return ui_metrics.analyze_hatos_ui_pixels(width, height, pixels, step=1)


def median_metrics(samples):
    """Summarize three independent launches, including their pixel samples."""
    if len(samples) != 3:
        raise ValueError('expected three samples')
    names = set(samples[0]['apps'])
    if any(set(sample['apps']) != names for sample in samples):
        raise ValueError('app sets differ between samples')
    return {'apps': {name: {key: statistics.median(sample['apps'][name][key] for sample in samples)
                           for key in samples[0]['apps'][name]}
                     for name in samples[0]['apps']}}


SAMPLE_PREFIX = 'HATOS UI METRICS '

def collect_ui_sample():
    child = subprocess.run([sys.executable, __file__, '--sample'], stdout=subprocess.PIPE, text=True)
    sample = None
    for line in child.stdout.splitlines():
        if line.startswith(SAMPLE_PREFIX):
            sample = json.loads(line.removeprefix(SAMPLE_PREFIX))
        else:
            print(line)
    child.check_returncode()
    if sample is None:
        raise RuntimeError('QEMU run did not emit UI metrics')
    return sample


os.chdir(Path(__file__).resolve().parent.parent)
build = Path('build').resolve()
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--record-ui', action='store_true', help='Record current UI metrics under build/')
parser.add_argument('--compare', action='store_true', help='Compare with the saved Slint UI baseline')
parser.add_argument('--sample', action='store_true', help=argparse.SUPPRESS)
parser.add_argument('--benchmark', action='store_true', help='Measure idle emulator CPU and cached focus latency with all apps open')
parser.add_argument('--report', type=Path, default=build / 'launcher-performance.json')
options = parser.parse_args()
if options.record_ui or options.compare:
    samples = []
    for index in range(3):
        print(f'UI sample {index + 1}/3', flush=True)
        samples.append(collect_ui_sample())
    result = median_metrics(samples)
    (build / 'qemu-ui-current.json').write_text(json.dumps(result, indent=2) + '\n')
    if options.compare:
        baseline = Path('docs/baselines/qemu-ui-slint.json')
        errors = compare_metrics(result, json.loads(baseline.read_text()))
        if errors:
            raise RuntimeError('UI baseline comparison failed: ' + '; '.join(errors))
        print('PASS: UI baseline comparison')
    sys.exit(0)
if options.sample:
    spec = importlib.util.spec_from_file_location('smoke_rust_gui', Path('scripts/smoke-rust-gui.py'))
    ui_metrics = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(ui_metrics)
    measurements = {'apps': {}}
started = time.monotonic()
qmp_path = build / 'launcher-smoke.qmp'
qmp_path.unlink(missing_ok=True)
log_path = build / 'launcher-smoke.log'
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
            time.sleep(0.005 if options.benchmark or options.sample else 0.05)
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
    def timed_click(x, y):
        if not options.sample:
            click(x, y)
            return time.monotonic()
        move(x, y)
        start = time.monotonic()
        for down in [True, False]:
            command('input-send-event', {'events': [{'type': 'btn', 'data': {'button': 'left', 'down': down}}]})
        return start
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
    launcher_start = (time.monotonic() - started) * 1000
    wait_for('INPUT DEVICE READY: QEMU QEMU USB Keyboard')
    wait_for('QEMU USB Tablet')
    time.sleep(0.5)
    initial = capture('initial')
    if options.sample:
        measurements['apps']['launcher'] = measure_ui_pixels(1024, 768, initial)
        measurements['apps']['launcher']['cold_start_ms'] = round(launcher_start, 2)
    # Top-left Console; prove click-to-launch and command input first.
    start = timed_click(200, 220)
    wait_for('APP FOCUS: console')
    cold = (time.monotonic() - start) * 1000
    if options.sample:
        pixels = capture('baseline-console')
        measurements['apps']['console'] = measure_ui_pixels(1024, 768, pixels)
        measurements['apps']['console']['cold_start_ms'] = round(cold, 2)
    text('echo launcher-ok >/dev/ttyAMA0')
    key('ret')
    wait_for('\nlauncher-ok\r\n')
    home(2)
    # Second-row Notes; its editor is a separate process from Console.
    start = timed_click(200, 440)
    wait_for('APP FOCUS: notes')
    cold = (time.monotonic() - start) * 1000
    if options.sample:
        pixels = capture('baseline-notes')
        measurements['apps']['notes'] = measure_ui_pixels(1024, 768, pixels)
        measurements['apps']['notes']['cold_start_ms'] = round(cold, 2)
    text('retained-note')
    wait_for('NOTES EDIT: 13 bytes')
    before = capture('notes-before')
    note_edits = log_path.read_bytes().count(b'NOTES EDIT:')
    home(3)
    start = timed_click(750, 220)
    wait_for('APP FOCUS: monitor')
    cold = (time.monotonic() - start) * 1000
    if options.sample:
        pixels = capture('baseline-monitor')
        measurements['apps']['monitor'] = measure_ui_pixels(1024, 768, pixels)
        measurements['apps']['monitor']['cold_start_ms'] = round(cold, 2)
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
    scroll_deadline = time.monotonic() + 3
    scrolled = capture('scrolled')
    while sum(a != b for a, b in zip(unscrolled, scrolled)) < 10000:
        if time.monotonic() >= scroll_deadline:
            raise RuntimeError('Launcher grid did not visibly scroll')
        scrolled = capture('scrolled')
    start = timed_click(200, 600)
    wait_for('APP FOCUS: files')
    cold = (time.monotonic() - start) * 1000
    if options.sample:
        pixels = capture('baseline-files')
        measurements['apps']['files'] = measure_ui_pixels(1024, 768, pixels)
        measurements['apps']['files']['cold_start_ms'] = round(cold, 2)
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
    start = timed_click(750, 420)
    wait_for('APP FOCUS: clock')
    cold = (time.monotonic() - start) * 1000
    if options.sample:
        pixels = capture('baseline-clock')
        measurements['apps']['clock'] = measure_ui_pixels(1024, 768, pixels)
        measurements['apps']['clock']['cold_start_ms'] = round(cold, 2)
    capture('clock')
    home(7)
    start = timed_click(750, 600)
    wait_for('APP FOCUS: about')
    cold = (time.monotonic() - start) * 1000
    if options.sample:
        pixels = capture('baseline-about')
        measurements['apps']['about'] = measure_ui_pixels(1024, 768, pixels)
        measurements['apps']['about']['cold_start_ms'] = round(cold, 2)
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
    if options.sample:
        # Return to the top row before measuring cached focus.
        move(700, 500)
        for _ in range(3):
            button('wheel-up')
        # Measure cached focus through the same launcher and marker path for each app.
        for name, x, y in [('console', 200, 220), ('monitor', 750, 220),
                           ('notes', 200, 420), ('clock', 750, 420),
                           ('files', 200, 600), ('about', 750, 600)]:
            if name == 'notes':
                move(700, 500)
                for _ in range(3):
                    button('wheel-down')
            move(x, y)
            expected = log_path.read_bytes().count(f'APP FOCUS: {name}'.encode()) + 1
            start = time.monotonic()
            for down in [True, False]:
                command('input-send-event', {'events': [{'type': 'btn', 'data': {'button': 'left', 'down': down}}]})
            wait_for(f'APP FOCUS: {name}', expected)
            measurements['apps'][name]['focus_ms'] = round((time.monotonic() - start) * 1000, 2)
            expected = log_path.read_bytes().count(b'APP FOCUS: launcher') + 1
            start = time.monotonic()
            command('human-monitor-command', {'command-line': 'sendkey meta_l 40'})
            wait_for('APP FOCUS: launcher', expected)
            measurements['apps']['launcher']['focus_ms'] = round((time.monotonic() - start) * 1000, 2)
        print(SAMPLE_PREFIX + json.dumps(measurements))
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
