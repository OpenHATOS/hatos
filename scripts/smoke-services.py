#!/usr/bin/env python3
"""Exercise PID 1 unit lifecycle, target isolation, readiness, and GUI cleanup over SSH."""
import os
from pathlib import Path
import re
import socket
import subprocess
import tempfile
import time

os.chdir(Path(__file__).resolve().parent.parent)
build = Path('build').resolve()
with socket.socket() as reserve:
    reserve.bind(('127.0.0.1', 0))
    port = reserve.getsockname()[1]
log_path = build / 'services-smoke.log'
log = log_path.open('wb')
vm = subprocess.Popen([
    'qemu-system-aarch64', '-M', 'raspi3b', '-m', '1G', '-smp', '4',
    '-kernel', 'build/linux-qemu/arch/arm64/boot/Image', '-dtb', 'build/qemu-pi3-display.dtb',
    '-device', 'usb-net,netdev=net0,mac=52:54:00:12:34:56',
    '-netdev', f'user,id=net0,hostfwd=tcp:127.0.0.1:{port}-10.0.2.15:22',
    '-global', 'bcm2835-fb.xres=1024', '-global', 'bcm2835-fb.yres=768',
    '-device', 'usb-kbd', '-device', 'usb-tablet',
    '-append', 'console=ttyAMA0,115200 rdinit=/init hatos.target=graphical.target',
    '-display', 'none', '-serial', 'stdio', '-monitor', 'none',
], stdin=subprocess.PIPE, stdout=log, stderr=subprocess.STDOUT)
base = ['ssh', '-F', '/dev/null', '-p', str(port), '-i', str(build / 'ssh/id_ed25519'),
        '-o', 'IdentitiesOnly=yes', '-o', 'IdentityAgent=none', '-o', 'BatchMode=yes',
        '-o', 'ConnectTimeout=3', '-o', 'HostKeyAlias=hatos',
        '-o', f'UserKnownHostsFile={build / "ssh/known_hosts"}', '-o', 'StrictHostKeyChecking=yes',
        'hatos@127.0.0.1']
transcript = []
def ssh(command, check=True):
    result = subprocess.run([*base, command], text=True, capture_output=True, timeout=15)
    transcript.append(f'$ {command}\n{result.stdout}{result.stderr}')
    if check and result.returncode:
        raise RuntimeError(f'{command}: {result.stderr}\n{result.stdout}')
    return result

def wait_unit(name, state, previous_pid=None):
    deadline = time.monotonic() + 45
    while time.monotonic() < deadline:
        result = ssh(f'/bin/hatosctl status {name}', check=False)
        match = re.search(rf'^{re.escape(name)} {state} pid=(\d+|-) starts=(\d+)', result.stdout, re.M)
        if result.returncode == 0 and match and (previous_pid is None or match[1] != str(previous_pid)):
            return match[1], int(match[2])
        if vm.poll() is not None:
            raise RuntimeError('VM exited')
        time.sleep(0.1)
    raise RuntimeError(f'Timed out waiting for {name} {state}')

def wait_launcher(previous=None):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        result = ssh('cat /run/hatos/running', check=False)
        match = re.search(r'^launcher (\d+)$', result.stdout, re.M)
        if match and match[1] != previous:
            return match[1]
        time.sleep(0.1)
    raise RuntimeError('Launcher did not restart')

try:
    wait_unit('graphical.target', 'active')
    ssh_pid, _ = wait_unit('sshd.service', 'active')
    compositor_pid, _ = wait_unit('compositor.service', 'active')
    old_launcher = wait_launcher()
    trace = ssh('/bin/hatosctl logs').stdout
    if trace.index('NETWORK READY:') > trace.index('SSH READY:'):
        raise RuntimeError('SSH started before successful network setup')
    filtered = ssh('/bin/hatosctl logs sshd.service').stdout
    if f'sshd.service[{ssh_pid}] stderr: SSH READY:' not in filtered or 'network.service' in filtered:
        raise RuntimeError('Journal did not preserve or filter unit metadata')
    if ssh('/bin/hatosctl logs not-a-unit.service', check=False).returncode == 0:
        raise RuntimeError('Journal accepted an unknown unit')

    def wait_log(output, marker):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if marker in os.pread(output.fileno(), 1024 * 1024, 0).decode(errors='replace'):
                return
            time.sleep(0.1)
        raise RuntimeError(f'Live journal did not report {marker}')

    # Restart graphics while following its journal over SSH.
    with tempfile.TemporaryFile() as output:
        follow = subprocess.Popen([*base, '/bin/hatosctl logs compositor.service --follow'],
                                  stdout=output, stderr=subprocess.STDOUT)
        try:
            wait_log(output, f'compositor.service[{compositor_pid}] stderr: WAYLAND COMPOSITOR READY:')
            ssh('/bin/hatosctl restart compositor.service')
            new_compositor, starts = wait_unit('compositor.service', 'active', compositor_pid)
            if starts != 2:
                raise RuntimeError('Compositor restart counter incorrect')
            wait_log(output, f'compositor.service[{new_compositor}] stderr: WAYLAND COMPOSITOR READY:')
        finally:
            follow.terminate()
            follow.wait(timeout=5)
            transcript.append('$ /bin/hatosctl logs compositor.service --follow\n' +
                              os.pread(output.fileno(), 1024 * 1024, 0).decode(errors='replace'))
    wait_launcher(old_launcher)
    if ssh(f'cat /proc/{old_launcher}/status', check=False).returncode == 0:
        raise RuntimeError('Old launcher survived compositor process-group teardown')
    if wait_unit('sshd.service', 'active')[0] != ssh_pid:
        raise RuntimeError('GUI restart restarted SSH')
    ssh('/bin/hatosctl isolate multi-user.target')
    wait_unit('multi-user.target', 'active')
    wait_unit('compositor.service', 'inactive')
    if ssh(f'cat /proc/{new_compositor}/status', check=False).returncode == 0:
        raise RuntimeError('Graphics survived headless target isolation')
    if wait_unit('sshd.service', 'active')[0] != ssh_pid:
        raise RuntimeError('Headless target lost SSH')
    ssh('/bin/hatosctl isolate console.target')
    wait_unit('console.service', 'active')
    wait_unit('console.target', 'active')
    ssh('/bin/hatosctl isolate graphical.target')
    wait_unit('console.service', 'inactive')
    wait_unit('graphical.target', 'active')
    # Control requests that would stop SSH itself are issued through the serial console.
    # Start that console independently without disturbing the network.
    ssh('/bin/hatosctl isolate console.target')
    wait_unit('console.target', 'active')
    vm.stdin.write(b'/bin/hatosctl stop sshd.service\n')
    vm.stdin.flush()
    deadline = time.monotonic() + 20
    marker = f'UNIT EXIT sshd.service pid={ssh_pid}'.encode()
    while marker not in log_path.read_bytes():
        if time.monotonic() > deadline:
            raise RuntimeError('Serial control failed to stop SSH')
        time.sleep(0.1)
    # Stop is persistent, not an automatic restart.
    time.sleep(1.2)
    if ssh('uname', check=False).returncode == 0:
        raise RuntimeError('Stopped SSH restarted automatically')
    vm.stdin.write(b'/bin/hatosctl start sshd.service\n')
    vm.stdin.flush()
    wait_unit('sshd.service', 'active', ssh_pid)
    if ssh('/bin/hatosctl restart not-a-unit.service', check=False).returncode == 0:
        raise RuntimeError('Unknown control unit accepted')
    ssh('/bin/hatosctl isolate graphical.target')
    wait_unit('graphical.target', 'active')
    print('PASS: PID 1 lifecycle, service journal filtering and live follow, GUI/SSH independence')
finally:
    vm.terminate()
    try:
        vm.wait(timeout=5)
    except subprocess.TimeoutExpired:
        vm.kill()
        vm.wait()
    log.close()
    (build / 'services-smoke-session.txt').write_text('\n'.join(transcript))
