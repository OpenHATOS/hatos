#!/usr/bin/env python3
"""Check TLS syslog boot, delayed delivery, graceful shutdown, search, and archiving."""
from contextlib import closing
import gzip
import json
import os
from pathlib import Path
import socket
import sqlite3
import ssl
import subprocess
import tempfile
import time

os.chdir(Path(__file__).resolve().parent.parent)
build = Path('build').resolve()
tls_dir = (Path(os.environ.get('XDG_CONFIG_HOME') or Path.home() / '.config')
           / 'hatos-logd' / 'tls')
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


def terminate(process):
    if process is None or process.poll() is not None:
        return
    process.terminate()
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        process.kill()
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
    collector_path = build / 'forwarding-collector.log'
    vm_path = build / 'forwarding-qemu.log'
    with collector_path.open('wb') as collector_output, vm_path.open('wb') as vm_output:
        collector = vm = None
        try:
            vm = subprocess.Popen([
                'bash', 'scripts/qemu-journal.sh', 'qemu-system-aarch64',
                '-M', 'raspi3b', '-m', '1G', '-smp', '4',
                '-kernel', 'build/linux-qemu/arch/arm64/boot/Image',
                '-initrd', 'build/linux-qemu/initramfs-test.cpio',
                '-dtb', 'build/qemu-pi3.dtb',
                '-device', 'usb-net,netdev=net0,mac=52:54:00:12:34:56',
                '-netdev', 'user,id=net0',
                '-append', 'console=ttyAMA0,115200 rdinit=/init hatos.target=console.target',
                '-display', 'none', '-serial', 'stdio', '-monitor', 'none',
            ], stdin=subprocess.PIPE, stdout=vm_output, stderr=subprocess.STDOUT, env={
                **os.environ,
                'HATOS_JOURNAL_FORWARD': f'10.0.2.2:{port}',
                'HATOS_JOURNAL_TLS_DIR': str(tls_dir),
            })
            # Start the collector after the guest has already tried to forward.
            def first_retry():
                output = vm_path.read_bytes()
                if vm.poll() is not None or b'Syslog forwarding disabled:' in output:
                    raise RuntimeError('Guest forwarding failed to start. See forwarding-qemu.log.')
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

            boot = wait_for('forwarded boot event', lambda: search('"System boot started"'))
            host, unit, timestamp, _ = boot[0]
            if len(boot) != 1 or not host.startswith('hatos-') or unit != 'hatos-init' or not timestamp.endswith('Z'):
                raise RuntimeError(f'Incorrect boot metadata {boot!r}')
            wait_for('forwarded SSH readiness', lambda: search('"SSH READY"'))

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

            vm.stdin.write(b'/bin/hatosctl poweroff\n')
            vm.stdin.flush()
            complete = wait_for('forwarded graceful shutdown', lambda: search('"System shutdown complete"'))
            requested = search('"System shutdown requested"')
            if len(complete) != 1 or len(requested) != 1 or complete[0][0] != host or requested[0][0] != host:
                raise RuntimeError('Shutdown events do not match the recorded boot')
            with closing(sqlite3.connect(database)) as db:
                events = db.execute(
                    "SELECT unit, message FROM logs WHERE host = ? AND kind = 'manager' ORDER BY id",
                    (host,),
                ).fetchall()
            start = events.index(('hatos-init', 'System shutdown requested'))
            finish = events.index(('hatos-init', 'System shutdown complete'))
            if not any(unit == 'sshd.service' and message.startswith('process exited:')
                       for unit, message in events[start + 1:finish]):
                raise RuntimeError('The shutdown completion record preceded SSH service exit')
            if vm.wait(timeout=15) != 0:
                raise RuntimeError('QEMU did not exit successfully after guest poweroff')
            terminate(collector)
            collector = None

            with closing(sqlite3.connect(database)) as db:
                db.execute('UPDATE logs SET received_at = ? WHERE host = ?', (int(time.time()) - 8 * 86400, host))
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
        finally:
            terminate(vm)
            terminate(collector)
