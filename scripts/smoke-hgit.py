#!/usr/bin/env python3
"""Run the new hgit commands in the QEMU guest, including clone/remote/fetch over HTTP.

The host serves a bare repository with `git http-backend` on loopback; the guest
reaches it as http://10.0.2.2:PORT/ through QEMU user networking.
"""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import shutil
import socket
import subprocess
import tempfile
import threading
import time

os.chdir(Path(__file__).resolve().parent.parent)
build = Path('build').resolve()
keys = build / 'ssh'
work = Path(tempfile.mkdtemp(prefix='hgit-smoke-', dir=build))
env = {**os.environ, 'GIT_AUTHOR_NAME': 'H', 'GIT_AUTHOR_EMAIL': 'h@h', 'GIT_COMMITTER_NAME': 'H', 'GIT_COMMITTER_EMAIL': 'h@h',
       'GIT_CONFIG_GLOBAL': '/dev/null', 'GIT_CONFIG_SYSTEM': '/dev/null'}
def git(*args, cwd=None):
    subprocess.run(['git', *args], cwd=cwd, env=env, check=True, capture_output=True)
src = work / 'src'
src.mkdir()
git('init', '-b', 'main', cwd=src)
(src / 'hello.txt').write_text('hello from host\n')
git('add', '.', cwd=src)
git('commit', '-m', 'host one', cwd=src)
git('tag', 'v0', cwd=src)
root = work / 'srv'
root.mkdir()
git('clone', '--bare', str(src), str(root / 'repo.git'))

class Handler(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.0'
    def log_message(self, *a):
        pass
    def body(self):
        if self.headers.get('Transfer-Encoding', '').lower() == 'chunked':
            out = b''
            while True:
                size = int(self.rfile.readline().split(b';')[0], 16)
                if size == 0:
                    self.rfile.readline()
                    return out
                out += self.rfile.read(size)
                self.rfile.readline()
        return self.rfile.read(int(self.headers.get('Content-Length') or 0))
    def handle_any(self):
        path, _, query = self.path.partition('?')
        data = self.body()
        cgi = {**env, 'GIT_PROJECT_ROOT': str(root), 'GIT_HTTP_EXPORT_ALL': '1', 'PATH_INFO': path, 'QUERY_STRING': query,
               'REQUEST_METHOD': self.command, 'CONTENT_TYPE': self.headers.get('Content-Type', ''),
               'CONTENT_LENGTH': str(len(data)), 'REMOTE_ADDR': '127.0.0.1'}
        if self.headers.get('Git-Protocol'):
            cgi['GIT_PROTOCOL'] = self.headers['Git-Protocol']
        if self.headers.get('Content-Encoding'):
            cgi['HTTP_CONTENT_ENCODING'] = self.headers['Content-Encoding']
        out = subprocess.run(['git', 'http-backend'], input=data, env=cgi, capture_output=True).stdout
        head, _, payload = out.partition(b'\r\n\r\n')
        status = 200
        headers = []
        for line in head.decode().split('\r\n'):
            k, _, v = line.partition(':')
            if k.lower() == 'status':
                status = int(v.split()[0])
            elif k:
                headers.append((k, v.strip()))
        self.send_response(status)
        for k, v in headers:
            self.send_header(k, v)
        self.send_header('Content-Length', str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)
    do_GET = do_POST = handle_any

server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
http_port = server.server_address[1]
threading.Thread(target=server.serve_forever, daemon=True).start()

with socket.socket() as reserve:
    reserve.bind(('127.0.0.1', 0))
    port = reserve.getsockname()[1]
log = (build / 'hgit-smoke.log').open('wb')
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
def ssh(command):
    return subprocess.run([*base, 'hatos@127.0.0.1', command], text=True, capture_output=True, timeout=120)
def run(command):
    result = ssh(command)
    if result.returncode:
        raise RuntimeError(f'guest command failed ({result.returncode}): {command}\n{result.stdout}\n{result.stderr}')
    return result.stdout
def expect(output, *needles):
    for needle in needles:
        if needle not in output:
            raise RuntimeError(f'missing {needle!r} in:\n{output}')
try:
    deadline = time.monotonic() + 90
    while True:
        journal = ssh('/bin/hatosctl logs')
        if journal.returncode == 0 and 'NETWORK READY:' in journal.stdout and 'SSH READY:' in journal.stdout:
            break
        if vm.poll() is not None or time.monotonic() > deadline:
            raise RuntimeError('Guest network/SSH readiness timeout')
        time.sleep(0.1)
    ident = 'export GIT_AUTHOR_NAME=T GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=T GIT_COMMITTER_EMAIL=t@t; '
    # Everyday commands.
    out = run(ident + 'rm -rf /tmp/e && mkdir /tmp/e && cd /tmp/e && hgit init >/dev/null'
        ' && echo one > a.txt && echo keep > b.txt && echo dir > c.txt && hgit add . && hgit commit -m first'
        ' && echo two > a.txt && hgit restore a.txt && cat a.txt'
        ' && hgit rm b.txt && hgit status'
        ' && hgit mv c.txt d.txt && hgit status'
        ' && hgit commit -m second && hgit tag v1 && hgit tag -a -m note v2 && hgit tag -l'
        ' && hgit commit --amend -m second-amended && hgit log --oneline'
        ' && hgit diff HEAD~1 && hgit show HEAD && hgit show v2 && hgit tag -d v1 && hgit tag -l'
        ' && hgit restore -s HEAD~1 b.txt && cat b.txt && hgit diff HEAD~1 HEAD')
    expect(out, 'one\n', 'D  b.txt', 'v1', 'v2', 'second-amended', '-keep', 'diff --git')
    if 'R  c.txt -> d.txt' not in out and 'D  c.txt' not in out:
        raise RuntimeError('mv status missing:\n' + out)
    # Network commands against the host http-backend.
    url = f'http://10.0.2.2:{http_port}/repo.git'
    out = run(ident + f'rm -rf /tmp/n && mkdir /tmp/n && cd /tmp/n && hgit clone {url} c 2>&1 && cd c && cat hello.txt && hgit remote -v && hgit log --oneline && hgit tag -l')
    expect(out, 'hello from host', 'origin', 'host one', 'v0')
    (src / 'hello.txt').write_text('hello again\n')
    git('commit', '-am', 'host two', cwd=src)
    git('tag', 'v1', cwd=src)
    git('push', str(root / 'repo.git'), 'main', 'v1', cwd=src)
    out = run(ident + f'cd /tmp/n/c && hgit fetch 2>&1 && hgit show origin/main && hgit tag -l && hgit remote add second {url} && hgit remote && hgit fetch second 2>&1')
    expect(out, 'host two', 'v1', 'origin', 'second')
    # Known integration finding: fetch without a committer identity fails (reflog needs one).
    print('note: fetch without committer identity is not exercised here')
    print('PASS: hgit restore/rm/mv/tag/amend/revision diff/show, and clone/remote/fetch over host git http-backend at 10.0.2.2')
finally:
    server.shutdown()
    vm.terminate()
    try:
        vm.wait(timeout=5)
    except subprocess.TimeoutExpired:
        vm.kill()
        vm.wait()
    shutil.rmtree(work, ignore_errors=True)
