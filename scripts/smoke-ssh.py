#!/usr/bin/env python3
"""Prove OpenSSH can authenticate, execute commands, use a PTY, and reach outbound peers."""
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import re
import socket
import subprocess
import threading
import time

os.chdir(Path(__file__).resolve().parent.parent)
build = Path('build').resolve()
keys = build / 'ssh'
with socket.socket() as reserve:
    reserve.bind(('127.0.0.1', 0))
    port = reserve.getsockname()[1]
log_path = build / 'ssh-smoke.log'
log = log_path.open('wb')
args = ['qemu-system-aarch64', '-M', 'raspi3b', '-m', '1G', '-smp', '4',
        '-kernel', 'build/linux-qemu/arch/arm64/boot/Image',
        '-dtb', 'build/linux-qemu/arch/arm64/boot/dts/broadcom/bcm2837-rpi-3-b.dtb',
        '-device', 'usb-net,netdev=net0,mac=52:54:00:12:34:56',
        '-netdev', f'user,id=net0,hostfwd=tcp:127.0.0.1:{port}-10.0.2.15:22',
        '-append', 'console=ttyAMA0,115200 rdinit=/init',
        '-display', 'none', '-serial', 'stdio', '-monitor', 'none']
vm = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=log, stderr=subprocess.STDOUT)
base = ['ssh', '-F', '/dev/null', '-p', str(port), '-i', str(keys / 'id_ed25519'),
        '-o', 'IdentitiesOnly=yes', '-o', 'IdentityAgent=none', '-o', 'BatchMode=yes',
        '-o', 'ConnectTimeout=5', '-o', 'HostKeyAlias=hatos',
        '-o', f'UserKnownHostsFile={keys / "known_hosts"}', '-o', 'StrictHostKeyChecking=yes']
def ssh(command=None, *, user='hatos', identity=None, terminal=False, stdin=None, options=()):
    argv = list(base) + list(options)
    if identity:
        argv[argv.index('-i') + 1] = str(identity)
    if terminal:
        argv.append('-tt')
    argv.append(f'{user}@127.0.0.1')
    if command is not None:
        argv.append(command)
    return subprocess.run(argv, input=stdin, text=True, capture_output=True, timeout=30)
def success(result):
    if result.returncode:
        raise RuntimeError(f'SSH failed ({result.returncode}): {result.stderr}\n{result.stdout}')
    return result.stdout
try:
    deadline = time.monotonic() + 90
    while True:
        journal = ssh('/bin/hatosctl logs')
        if journal.returncode == 0 and 'NETWORK READY:' in journal.stdout and 'SSH READY:' in journal.stdout:
            break
        if vm.poll() is not None or time.monotonic() > deadline:
            raise RuntimeError('Guest network/SSH readiness timeout')
        time.sleep(0.1)
    version = success(ssh('uname -sr'))
    if 'Linux 7.3.7-hatos-qemu' not in version:
        raise RuntimeError('SSH did not execute inside the expected guest: ' + version)
    matches = success(ssh('hff hatos-shell /bin')).splitlines()
    if not matches or matches[0] != 'hatos-shell':
        raise RuntimeError('hff did not rank the exact guest filename first: ' + repr(matches))
    if ssh('hff anything /no-such-directory').returncode == 0:
        raise RuntimeError('hff accepted a missing search directory')
    # hgit must commit, diff, branch and switch inside the guest.
    git_session = success(ssh(
        'rm -rf /tmp/hg && mkdir /tmp/hg && cd /tmp/hg && hgit init >/dev/null && echo one > a.txt'
        ' && hgit add . && export GIT_AUTHOR_NAME=T GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=T GIT_COMMITTER_EMAIL=t@t'
        ' && hgit commit -m first && echo two > a.txt && hgit status && hgit diff'
        ' && hgit checkout -b work && hgit add a.txt && hgit commit -m second'
        ' && hgit checkout main && cat a.txt && hgit log --oneline'
    ))
    for expected in ('[main ', ' M a.txt', '+two', '-one', "Switched to 'main'", '[work '):
        if expected not in git_session:
            raise RuntimeError(f'hgit session is missing {expected!r}: {git_session}')
    if 'second' in git_session.split("Switched to 'main'")[1]:
        raise RuntimeError('hgit checkout main still shows the work branch commit: ' + git_session)
    # The guest's pure Rust ciphers must interoperate with OpenSSH's own implementations.
    for cipher in ('chacha20-poly1305@openssh.com', 'aes256-gcm@openssh.com', 'aes256-ctr'):
        result = ssh('uname -s', options=['-v', '-o', f'Ciphers={cipher}'])
        if result.returncode or result.stdout.strip() != 'Linux' or f'cipher: {cipher}' not in result.stderr:
            raise RuntimeError(f'SSH did not work with the {cipher} cipher: {result.stderr[-600:]}')
    found = success(ssh('hrg -n address /run/network.ready'))
    if not re.fullmatch(r'\d+:address=10\.0\.2\.15/24\n', found):
        raise RuntimeError('hrg did not find the guest address line: ' + repr(found))
    if 'hrg 16.0.0 (HATOS build of ripgrep)' not in success(ssh('hrg --version')):
        raise RuntimeError('hrg did not report its HATOS/ripgrep version')
    units = success(ssh('hrg --files --sort path /etc/hatos/units')).splitlines()
    if '/etc/hatos/units/sshd.service' not in units:
        raise RuntimeError('hrg --files did not list the guest units: ' + repr(units))
    if ssh('hrg no-such-pattern /run/network.ready').returncode != 1:
        raise RuntimeError('hrg did not exit 1 for a pattern with no match')
    network = success(ssh('cat /run/network.ready'))
    if 'address=10.0.2.15/24' not in network or 'gateway=10.0.2.2' not in network:
        raise RuntimeError('Incorrect guest IPv4 configuration: ' + network)
    if ssh('cat /this-file-does-not-exist').returncode == 0:
        raise RuntimeError('SSH remote command failure did not propagate exit status')
    plain_stat = success(ssh('cat /proc/self/stat'))
    pty_stat = success(ssh('cat /proc/self/stat', terminal=True))
    def tty_number(stat):
        return int(stat.rsplit(')', 1)[1].split()[4])
    if tty_number(plain_stat) != 0 or tty_number(pty_stat) == 0:
        raise RuntimeError('PTY and non-PTY execution did not establish independent sessions')
    pipeline = success(ssh(
        """printf '%s\\n' 'two words' alpha | sort | tee '/tmp/ssh smoke' && cat < '/tmp/ssh smoke'"""
    ))
    if pipeline.splitlines() != ['alpha', 'two words'] * 2:
        raise RuntimeError('Quoting, pipeline, or coreutils failed: ' + pipeline)
    if ssh('exit 42').returncode != 42:
        raise RuntimeError('SSH did not preserve the shell exit status')
    interactive = success(ssh(
        terminal=True, stdin="cd /proc\nprintf 'directory=%s\\n' \"$PWD\"\nexit\n"
    ))
    if not re.search(r'directory=/proc\r?\n', interactive):
        raise RuntimeError('Interactive SSH shell or persistent cd failed: ' + interactive)
    with ThreadPoolExecutor(max_workers=3) as pool:
        results = list(pool.map(lambda index: success(ssh(f'echo connection-{index}')).strip(), range(3)))
    if results != ['connection-0', 'connection-1', 'connection-2']:
        raise RuntimeError('Concurrent SSH session output was mixed')
    if ssh('uname', user='root').returncode == 0:
        raise RuntimeError('Unauthorized username accepted')
    untrusted = build / 'ssh-untrusted'
    subprocess.run(['target/debug/hatos-sshd', '--keygen', str(untrusted)], check=True)
    if ssh('uname', identity=untrusted / 'id_ed25519').returncode == 0:
        raise RuntimeError('Unauthorized public key accepted')
    # Verify outgoing TCP and UDP to controlled fixtures on this workstation.
    for udp in [False, True]:
        listener = socket.socket(socket.AF_INET, socket.SOCK_DGRAM if udp else socket.SOCK_STREAM)
        listener.bind(('127.0.0.1', 0))
        listener.settimeout(20)
        if not udp:
            listener.listen(1)
        peer_port = listener.getsockname()[1]
        errors = []
        def peer():
            try:
                if udp:
                    data, address = listener.recvfrom(1024)
                    if data != b'HATOS UDP probe':
                        raise RuntimeError('Wrong UDP request')
                    listener.sendto(b'udp-roundtrip-ok', address)
                else:
                    connection, _ = listener.accept()
                    with connection:
                        if connection.recv(1024) != b'HATOS network probe\n':
                            raise RuntimeError('Wrong TCP request')
                        connection.sendall(b'tcp-roundtrip-ok\n')
            except Exception as error:
                errors.append(error)
            finally:
                listener.close()
        thread = threading.Thread(target=peer, daemon=True)
        thread.start()
        probe = '--udp-probe' if udp else '--probe'
        response = success(ssh(f'/bin/hatos-net {probe} 10.0.2.2:{peer_port}'))
        thread.join(20)
        expected = 'udp-roundtrip-ok' if udp else 'tcp-roundtrip-ok'
        if errors or expected not in response:
            raise RuntimeError(f'Outbound probe failed: {response} {errors}')
    (build / 'ssh-smoke-session.txt').write_text(version + '\n' + network + '\n' + interactive)
    print('PASS: pinned host key, key-only SSH, chacha20-poly1305/AES-256-GCM/AES-CTR ciphers, exec exit status, uutils pipeline, hff fuzzy file search, hgit commit/diff/branch/checkout, hrg content search, PTY login/cd, concurrent sessions, rejected identities, outbound TCP/UDP')
    print(f'Connected using OpenSSH on 127.0.0.1:{port} and executed uname in the ARM64 guest.')
finally:
    vm.terminate()
    try:
        vm.wait(timeout=5)
    except subprocess.TimeoutExpired:
        vm.kill()
        vm.wait()
    log.close()
    print(log_path.read_text(errors='replace')[-4500:])
