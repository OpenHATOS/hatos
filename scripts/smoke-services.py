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
    '-kernel', 'build/linux-qemu/arch/arm64/boot/Image',
    '-initrd', 'build/linux-qemu/initramfs-test.cpio', '-dtb', 'build/qemu-pi3-display.dtb',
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
        result = ssh('cat /run/user/0/running', check=False)
        match = re.search(r'^launcher (\d+)$', result.stdout, re.M)
        if match and match[1] != previous:
            return match[1]
        time.sleep(0.1)
    raise RuntimeError('Launcher did not restart')

try:
    wait_unit('graphical.target', 'active')
    ssh_pid, _ = wait_unit('sshd.service', 'active')
    compositor_pid, _ = wait_unit('compositor.service', 'active')
    # Linux has no /proc/hatos/events: the drainer must still be ready and say why.
    wait_unit('obsd.service', 'active')
    if 'kernel event ring absent' not in ssh('/bin/hatosctl logs obsd.service').stdout:
        raise RuntimeError('obsd.service did not report the absent kernel event ring')
    old_launcher = wait_launcher()
    trace = ssh('/bin/hatosctl logs').stdout
    if trace.index('NETWORK READY:') > trace.index('SSH READY:'):
        raise RuntimeError('SSH started before successful network setup')
    filtered = ssh('/bin/hatosctl logs sshd.service').stdout
    if f'sshd.service[{ssh_pid}] stderr: SSH READY:' not in filtered or 'network.service' in filtered:
        raise RuntimeError('Journal did not preserve or filter unit metadata')
    if ssh('/bin/hatosctl logs not-a-unit.service', check=False).returncode == 0:
        raise RuntimeError('Journal accepted an unknown unit')

    ready = ssh("/bin/hatosctl logs sshd.service --grep 'SSH READY:' -n 1").stdout
    if len(ready.splitlines()) != 1 or f'sshd.service[{ssh_pid}] stderr: SSH READY:' not in ready:
        raise RuntimeError('Filtered SSH ready entry is missing or duplicated')
    network = ssh('/bin/hatosctl logs network.service -n 3').stdout.splitlines()
    if len(network) > 3 or any(' network.service[' not in line for line in network):
        raise RuntimeError('Network tail contains unexpected entries')
    for command in ["/bin/hatosctl logs --grep 'SSH READY:'", "/bin/hatosctl logs --grep 'ssh ready:' -i"]:
        result = ssh(command).stdout
        if 'SSH READY:' not in result or 'NETWORK READY:' in result:
            raise RuntimeError('Journal regex filter failed')
    if ssh("/bin/hatosctl logs --grep '('", check=False).returncode == 0:
        raise RuntimeError('Invalid regex accepted')
    manager = ssh('/bin/hatosctl logs --stream manager').stdout.splitlines()
    if not manager or any('] manager: ' not in line for line in manager):
        raise RuntimeError('Journal stream filter failed')
    stamp = ready.split()[0]
    seconds, millis = map(int, stamp.split('.'))
    before = seconds * 1000 + millis - 1
    previous = f'{before // 1000}.{before % 1000:03d}'
    if ready.strip() not in ssh(f'/bin/hatosctl logs sshd.service --since {stamp} --until {stamp}').stdout:
        raise RuntimeError('Inclusive time bounds omitted ready entry')
    if 'SSH READY:' in ssh(f"/bin/hatosctl logs sshd.service --grep 'SSH READY:' --until {previous}").stdout:
        raise RuntimeError('Upper time bound included ready entry')
    if ssh('/bin/hatosctl logs --since 10 --until 5', check=False).returncode == 0:
        raise RuntimeError('Reversed time bounds accepted')

    def wait_log(output, marker):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if marker in os.pread(output.fileno(), 1024 * 1024, 0).decode(errors='replace'):
                return
            time.sleep(0.1)
        raise RuntimeError(f'Live journal did not report {marker}')

    # Restart graphics while both ordinary and filtered followers are running.
    commands = ['/bin/hatosctl logs compositor.service --follow',
                "/bin/hatosctl logs compositor.service -n 1 --grep 'WAYLAND COMPOSITOR READY' --stream stderr --follow"]
    with tempfile.TemporaryFile() as output, tempfile.TemporaryFile() as errors, \
            tempfile.TemporaryFile() as filtered_output, tempfile.TemporaryFile() as filtered_errors:
        outputs = [output, filtered_output]
        error_files = [errors, filtered_errors]
        followers = []
        try:
            for command, out, err in zip(commands, outputs, error_files):
                followers.append(subprocess.Popen([*base, command], stdout=out, stderr=err))
            for out in outputs:
                wait_log(out, f'compositor.service[{compositor_pid}] stderr: WAYLAND COMPOSITOR READY:')
            ssh('/bin/hatosctl restart compositor.service')
            new_compositor, starts = wait_unit('compositor.service', 'active', compositor_pid)
            if starts != 2:
                raise RuntimeError('Compositor restart counter incorrect')
            for out in outputs:
                wait_log(out, f'compositor.service[{new_compositor}] stderr: WAYLAND COMPOSITOR READY:')
            lines = os.pread(filtered_output.fileno(), 1024 * 1024, 0).decode(errors='replace').splitlines()
            for pid in [compositor_pid, new_compositor]:
                if sum(f'compositor.service[{pid}] stderr: WAYLAND COMPOSITOR READY:' in line for line in lines) != 1:
                    raise RuntimeError('Filtered follower missed or duplicated a ready marker')
            if any('WAYLAND COMPOSITOR READY' not in line for line in lines):
                raise RuntimeError('Filtered follower included an unrelated entry')
        finally:
            for follower in followers:
                follower.terminate()
            for follower in followers:
                try:
                    follower.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    follower.kill()
                    follower.wait(timeout=5)
            for command, out, err in zip(commands, outputs, error_files):
                transcript.append(f'$ {command}\n' + os.pread(out.fileno(), 1024 * 1024, 0).decode(errors='replace') +
                                  os.pread(err.fileno(), 1024 * 1024, 0).decode(errors='replace'))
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
