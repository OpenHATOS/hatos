#!/usr/bin/env python3
"""Check TLS syslog boot, delayed delivery, graceful shutdown, search, and archiving."""
import argparse
from contextlib import closing
import gzip
import json
import os
import signal
from pathlib import Path
import socket
import sqlite3
import ssl
import subprocess
import tempfile
import time

os.chdir(Path(__file__).resolve().parent.parent)
build = Path('build').resolve()
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--sdroot', action='store_true', help='test the standard Linux SD-root launcher')
args = parser.parse_args()
tls_dir = Path(os.environ.get('HATOS_JOURNAL_TLS_DIR') or
               Path(os.environ.get('XDG_CONFIG_HOME') or Path.home() / '.config') / 'hatos-logd/tls')
if not (tls_dir / 'client.key').is_file():
    raise SystemExit('Run just journal-install to provision the development TLS credentials.')
with socket.socket() as reserve:
    reserve.bind(('127.0.0.1', 0))
    port = reserve.getsockname()[1]


def wait_for(description, operation, timeout=30):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = operation()
        if value:
            return value
        time.sleep(0.1)
    raise RuntimeError(f'Timed out waiting for {description}')


def terminate(process, *, process_group=False):
    if process is None or process.poll() is not None:
        return
    def send(sig):
        try:
            if process_group:
                os.killpg(process.pid, sig)
            else:
                process.send_signal(sig)
        except ProcessLookupError:
            pass

    send(signal.SIGTERM)
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        send(signal.SIGKILL)
        process.wait()


def frame(message):
    encoded = message.encode()
    return str(len(encoded)).encode() + b' ' + encoded


def send_test_frame(context, message):
    with socket.create_connection(('127.0.0.1', port), timeout=3) as raw:
        with context.wrap_socket(raw, server_hostname='127.0.0.1') as secure:
            secure.sendall(frame(message))
            secure.unwrap()


with tempfile.TemporaryDirectory(prefix='forwarding-', dir=build) as temp:
    state = Path(temp)
    database = state / 'recent.sqlite3'
    log_prefix = 'forwarding-sdroot' if args.sdroot else 'forwarding'
    collector_path = build / f'{log_prefix}-collector.log'
    vm_path = build / f'{log_prefix}-qemu.log'
    with collector_path.open('wb') as collector_output, vm_path.open('wb') as vm_output:
        collector = vm = None
        try:
            command = [
                'bash', 'scripts/qemu-journal.sh', 'qemu-system-aarch64',
                '-M', 'raspi3b', '-m', '1G', '-smp', '4',
                '-kernel', 'build/linux-qemu/arch/arm64/boot/Image',
                '-initrd', 'build/linux-qemu/initramfs-test.cpio',
                '-dtb', 'build/qemu-pi3.dtb',
                '-device', 'usb-net,netdev=net0,mac=52:54:00:12:34:56',
                '-netdev', 'user,id=net0',
                '-append', 'console=ttyAMA0,115200 rdinit=/init hatos.target=console.target',
                '-display', 'none', '-serial', 'stdio', '-monitor', 'none',
            ]
            env = {**os.environ, 'HATOS_JOURNAL_FORWARD': f'10.0.2.2:{port}',
                   'HATOS_JOURNAL_TLS_DIR': str(tls_dir)}
            if args.sdroot:
                with socket.socket() as reserve:
                    reserve.bind(('127.0.0.1', 0))
                    env['HATOS_SSH_PORT'] = str(reserve.getsockname()[1])
                env.update(HATOS_SD_IMAGE=str(state / 'card.img'), HATOS_KERNEL='linux')
                subprocess.run(['just', 'sd-image-linux'], env=env, check=True, timeout=900)
                command = ['just', 'boot-linux']
            vm = subprocess.Popen(
                command, stdin=subprocess.PIPE, stdout=vm_output,
                stderr=subprocess.STDOUT, env=env, start_new_session=True,
            )
            # Start the collector after the guest has already tried to forward.
            def first_retry():
                output = vm_path.read_bytes()
                if vm.poll() is not None or b'Syslog forwarding disabled:' in output:
                    raise RuntimeError(f'Guest forwarding failed to start. See {vm_path}.')
                return b'hatos>' in output and b'; retrying' in output

            wait_for('guest shell and initial failed send', first_retry, timeout=60)

            def start_collector():
                return subprocess.Popen(
                    ['target/release/hatos-logd', str(tls_dir), str(state), str(port)],
                    stdout=collector_output, stderr=subprocess.STDOUT,
                )

            collector = start_collector()
            wait_for('collector listening', lambda: b'Listening for syslog TLS' in collector_path.read_bytes())

            def search(term):
                with closing(sqlite3.connect(database)) as db:
                    return db.execute(
                        'SELECT logs.host, logs.unit, logs.timestamp, logs.message FROM logs '
                        'JOIN logs_fts ON logs.id = logs_fts.rowid WHERE logs_fts MATCH ? ORDER BY logs.id',
                        (term,),
                    ).fetchall()

            def manager_events(host):
                with closing(sqlite3.connect(database)) as db:
                    return db.execute(
                        "SELECT unit, message FROM logs WHERE host = ? AND kind = 'manager' ORDER BY id",
                        (host,),
                    ).fetchall()

            def storage_order(host, action):
                events = manager_events(host)
                start = events.index(('hatos-init', f'System {action} requested'))
                finish = events.index(('hatos-init', f'System {action} complete'))
                teardown = ('hatos-init', 'Storage teardown (userspace): clean')
                if teardown not in events[start + 1:finish]:
                    raise RuntimeError(f'Storage did not tear down before {action} completed')

            def verify_boot(event):
                host, unit, timestamp, message = event
                if not host.startswith('hatos-') or unit != 'hatos-init' or not timestamp.endswith('Z'):
                    raise RuntimeError(f'Incorrect boot metadata {event!r}')
                if args.sdroot:
                    events = manager_events(host)
                    before_boot = events[:events.index((unit, message))]
                    if not any(unit == 'hatos-init' and 'preflight passed' in message for unit, message in before_boot):
                        raise RuntimeError(f'SD root preflight was not forwarded before boot: {events}')
                wait_for('forwarded SSH readiness', lambda: any(
                    entry[0] == host for entry in search('"SSH READY"')
                ))
                return host

            def boots(count):
                events = search('"System boot started"')
                return events if len(events) == count else None

            boot = wait_for('forwarded boot event', lambda: boots(1))
            host = verify_boot(boot[0])
            boot_hosts = [host]

            context = ssl.create_default_context(cafile=str(tls_dir / 'ca.pem'))
            # TLS 1.2 surfaces client-certificate rejection during the handshake.
            context.maximum_version = ssl.TLSVersion.TLSv1_2
            message = '<14>1 - smoke-interop test 42 INFO - Standard syslog interoperability'
            try:
                send_test_frame(context, message.replace('interoperability', 'unauthenticated'))
            except (ssl.SSLError, ConnectionError):
                pass
            else:
                raise RuntimeError('Collector accepted a TLS connection without a client certificate')
            context.load_cert_chain(tls_dir / 'client.pem', tls_dir / 'client.key')
            send_test_frame(context, message)
            if len(search('interoperability')) != 1 or search('unauthenticated'):
                raise RuntimeError('RFC 5425 client record or TLS access check failed')

            if args.sdroot:
                vm.stdin.write(b'/bin/hatosctl reboot\n')
                vm.stdin.flush()
                wait_for('forwarded graceful reboot', lambda: search('"System reboot complete"'))
                storage_order(host, 'reboot')
                boot = wait_for('second forwarded boot', lambda: boots(2), timeout=90)
                host = verify_boot(boot[1])
                if host in boot_hosts:
                    raise RuntimeError('Reboot reused the previous boot identity')
                boot_hosts.append(host)
                wait_for('second guest console', lambda: vm_path.read_bytes().count(b'HATOS QEMU READY') == 2)

            vm.stdin.write(b'/bin/hatosctl poweroff\n')
            vm.stdin.flush()
            complete = wait_for('forwarded graceful shutdown', lambda: search('"System shutdown complete"'))
            requested = search('"System shutdown requested"')
            if len(complete) != 1 or len(requested) != 1 or complete[0][0] != host or requested[0][0] != host:
                raise RuntimeError('Shutdown events do not match the recorded boot')
            events = manager_events(host)
            if args.sdroot:
                storage_order(host, 'shutdown')
            start = events.index(('hatos-init', 'System shutdown requested'))
            finish = events.index(('hatos-init', 'System shutdown complete'))
            if not any(unit == 'sshd.service' and message.startswith('process exited:')
                       for unit, message in events[start + 1:finish]):
                raise RuntimeError('The shutdown completion record preceded SSH service exit')
            if vm.wait(timeout=15) != 0:
                raise RuntimeError('QEMU did not exit successfully after guest poweroff')
            if args.sdroot and b'shutdown forwarding deadline expired' in vm_path.read_bytes():
                raise RuntimeError('The SD root guest timed out while forwarding its shutdown journal')
            terminate(collector)
            collector = None

            with closing(sqlite3.connect(database)) as db:
                expires = int(time.time()) - 8 * 86400
                db.executemany('UPDATE logs SET received_at = ? WHERE host = ?',
                               [(expires, host) for host in boot_hosts])
                db.commit()
            collector = start_collector()
            archive = wait_for('compressed retention archive', lambda: list((state / 'archives').glob('*.jsonl.gz')))
            wait_for('archived boot removed from recent FTS', lambda: not search('"System boot started"'))
            rows = []
            for path in archive:
                with gzip.open(path, 'rt', encoding='utf-8') as stream:
                    rows.extend(json.loads(line) for line in stream)
            messages = [row['message'] for row in rows]
            if (not any('System boot started' in item for item in messages)
                    or 'System shutdown complete' not in messages
                    or len(search('interoperability')) != 1):
                raise RuntimeError('Archived lifecycle records or recent FTS data are missing')
            print('PASS: mutual TLS, standard syslog framing, retry, guest poweroff, SQLite FTS, gzip retention')
            if args.sdroot:
                print('PASS: forwarded SD preflight and storage teardown before guest reboot and poweroff')
        finally:
            terminate(vm, process_group=True)
            terminate(collector)
