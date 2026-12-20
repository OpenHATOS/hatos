#!/usr/bin/env python3
"""Boot the Linux live installer in OVMF, then boot the installed Rust EFI."""
import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import threading
import os
import re
from pathlib import Path
import shutil
import socket
import subprocess
import tempfile
import time

from hatos_launch import qmp_request

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / 'build/x86-installer'
OVMF = Path(os.environ.get('OVMF_DIR', '/usr/share/edk2/ovmf'))


def wait_for(vm, log, marker, seconds=120):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if log.exists():
            text = log.read_text(errors='replace')
            if marker in text:
                return text
            # The expected broken-slot diagnostic is itself a probe failure.
            # QEMU can flush the prefix before it writes the rest of the line.
            end = text.rfind('\n') + 1
            failures = ('HATOS installer: ERROR:', 'HATOS x86 probe failed:',
                        'Kernel panic', '/init exit=', 'hatosctl:',
                        'HATOS update: I/O error:', 'HATOS update: release is truncated')
            if any(text.find(s, 0, end) >= 0 for s in failures):
                break
        if vm.poll() is not None:
            break
        time.sleep(0.25)
    raise RuntimeError(f'Missing {marker!r}: see {log}')


def send(stream, keys):
    for key in keys:
        qmp_request(stream, 'send-key', {'keys': [{'type': 'qcode', 'data': key}], 'hold-time': 70})
        time.sleep(0.18)


def wait_for_greeter(stream, screenshot):
    """The greeter daemon logs well before the compositor presents a frame."""
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        qmp_request(stream, 'screendump', {'filename': str(screenshot)})
        with screenshot.open('rb') as frame:
            frame.readline()
            width, height = map(int, frame.readline().split())
            frame.readline()
            pixels = frame.read()
        # The first COSMIC frame is just the wallpaper. Wait for the dark
        # login panel and the cyan focus outline on its password field.
        center = [3 * (y * width + x)
                  for y in range(height // 5, height * 2 // 5, 8)
                  for x in range(width // 3, width * 2 // 3, 8)]
        if sum(max(pixels[i:i + 3]) < 60 for i in center) > len(center) * 0.7:
            for y in range(height // 4, height // 2):
                start = 3 * (y * width + width // 2)
                if sum(pixels[i + 1] > 150 and pixels[i + 2] > pixels[i] + 40
                       for i in range(start, start + 3 * (width // 4), 3)) > width // 16:
                    return
        time.sleep(1)
    raise RuntimeError(f'No rendered greeter: see {screenshot}')


def boot(run, scratch, case, code, variables, disks, generation=None):
    log = run / f'{case}.log'
    monitor = scratch / f'{case}.sock'
    args = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm,max-ram-below-4g=3328M',
            '-cpu', 'host', '-m', '4096', '-smp', '4', '-no-reboot', '-nic', 'none',
            # Match the mini PC's low NVMe and xHCI register apertures.
            '-fw_cfg', 'name=opt/ovmf/X-PciMmio64Mb,string=0',
            '-display', 'none', '-vga', 'none', '-device', 'VGA,vgamem_mb=8,xres=1920,yres=1080',
            '-device', 'qemu-xhci,id=xhci', '-device', 'usb-kbd,bus=xhci.0',
            '-device', 'usb-mouse,bus=xhci.0', '-monitor', 'none', '-serial', f'file:{log}',
            '-qmp', f'unix:{monitor},server=on,wait=off',
            '-drive', f'if=pflash,format=raw,readonly=on,file={code}',
            '-drive', f'if=pflash,format=raw,file={variables}']
    for i, disk in enumerate(disks):
        # The unrelated 4Kn drive must not veto a selected 512-byte target.
        sector = 512 if i == 0 else 4096
        args.extend(('-drive', f'if=none,id=n{i},format=raw,file={disk},cache=none,discard=unmap,detect-zeroes=unmap',
                     '-device', f'nvme,id=ctrl{i},serial=HATOS-TEST-{i}',
                     '-device', f'nvme-ns,bus=ctrl{i},drive=n{i},nsid=1,'
                                f'logical_block_size={sector},physical_block_size={sector}'))
    updates = {'stage': 'a', 'broken': 'b', 'rollback': 'a', 'trial': 'b', 'confirmed': 'b'}
    slot = {'installed': 'a', 'alternate': 'b', **updates}.get(case)
    if case in updates:
        args.extend(('-netdev', 'user,id=net0', '-device', 'virtio-net-pci,disable-legacy=on,netdev=net0'))
    if not slot:
        target = 'nvme9n1' if case == 'wrong' else 'nvme0n1'
        args.extend(('-kernel', OUT / 'installer.efi', '-initrd', OUT / 'installer.cpio',
                     '-append', f'console=ttyS0,115200 hatos.installer.target=/dev/{target}'))
    with subprocess.Popen(args) as vm:
        try:
            marker = 'CONFIRM /dev/nvme0n1'
            if slot:
                marker = 'HATOS system manager PID 1 target=cosmic-probe.target'
            elif case == 'wrong':
                marker = 'selected NVMe disk /dev/nvme9n1 not found'
            if case == 'broken':
                text = wait_for(vm, log, 'HATOS x86 probe failed: boot volume has no /init')
                if 'HATOS x86 trial consumed: b' not in text or 'mounted read-only: hatos-system-b' not in text:
                    raise RuntimeError(f'Did not consume the failing trial: {log}')
                return
            text = wait_for(vm, log, marker)
            with socket.socket(socket.AF_UNIX) as sock:
                sock.settimeout(25)
                sock.connect(str(monitor))
                stream = sock.makefile('rwb', buffering=0)
                stream.readline()
                qmp_request(stream, 'qmp_capabilities')
                if case in ('cancel', 'install'):
                    # The USB keyboard enumerates after the prompt is printed; keys sent earlier are lost.
                    time.sleep(8)
                if slot:
                    for expected in ('"HATOS"', 'HATOS x86 DRM scanout: firmware framebuffer',
                                     f'ext4 root mounted read-only: hatos-system-{slot}',
                                     'HATOS x86 ext4 /data mounted'):
                        if expected not in text:
                            raise RuntimeError(f'Missing {expected}: see {log}')
                    wait_for(vm, log, 'HATOS COSMIC nproc=4', 60)
                    wait_for(vm, log, 'cosmic_greeter::greeter', 180)
                    wait_for_greeter(stream, run / f'{case}.ppm')
                    if case in updates:
                        goal = {'stage': f'verified generation {generation or 1}; trial slot b on next boot',
                                'rollback': 'verified generation 2; trial slot b on next boot',
                                'trial': 'confirmed slot b', 'confirmed': 'no newer NVMe release'}[case]
                        text = wait_for(vm, log, 'HATOS update: ' + goal, 1800)
                        if case == 'rollback' and 'HATOS update: rolled back from b to a' not in text:
                            raise RuntimeError(f'No failed trial reported: {log}')
                        service = 'release-update.service' if generation else 'bench-update.service'
                        start = re.search(r'starting /bin/hatosctl pid=(\d+) unit=' + re.escape(service), text)
                        if not start:
                            raise RuntimeError(f'Missing update service PID: {log}')
                        wait_for(vm, log, f'UNIT EXIT {service} pid={start[1]}: exit status: 0', 30)
                        if case == 'confirmed' and ('HATOS x86 trial consumed:' in text or
                                                    f'generation: {generation or 2}\n' not in text):
                            raise RuntimeError(f'Confirmation was not durable: {log}')
                elif case == 'cancel':
                    send(stream, ['esc'])
                    wait_for(vm, log, 'HATOS installer: CANCELLED', 20)
                elif case == 'install':
                    qmp_request(stream, 'screendump', {'filename': str(run / 'confirm.ppm')})
                    send(stream, [*'erase', 'spc', *'nvme0n1'])
                    qmp_request(stream, 'screendump', {'filename': str(run / 'ready.ppm')})
                    send(stream, ['ret'])
                    wait_for(vm, log, 'HATOS installer: INSTALL OK Boot', 360)
                if not slot:
                    qmp_request(stream, 'screendump', {'filename': str(run / f'{case}.ppm')})
                    send(stream, ['ret'])
                    if vm.wait(timeout=30):
                        raise RuntimeError(f'Guest did not power down cleanly: {log}')
        finally:
            if vm.poll() is None:
                vm.terminate()
                vm.wait(timeout=20)


def check_home(disk, scratch):
    # Inspect a copy only after the VM has stopped. Replay pending ext4 writes
    # on the copy, not on the disk the next boot will use.
    data = scratch / 'home.ext4'
    subprocess.run(['dd', f'if={disk}', f'of={data}', 'bs=1M', 'skip=3073',
                    'count=8192', 'conv=sparse', 'status=none'], check=True)
    result = subprocess.run(['e2fsck', '-p', data], check=False)
    if result.returncode not in (0, 1):
        raise RuntimeError('Installed data filesystem failed e2fsck')
    stat = subprocess.check_output(['debugfs', '-R', 'stat /home/cosmic', data], text=True)
    if 'Type: directory' not in stat or not re.search(r'User:\s+1001\b', stat):
        raise RuntimeError(f'COSMIC home not persisted on the data partition: {stat}')
    data.unlink()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--update', action='store_true')
    mode.add_argument('--release', type=int, metavar='GENERATION')
    args = parser.parse_args()
    if args.release is not None and args.release < 1:
        parser.error('expected a positive release generation')
    OUT.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sign.', dir=OUT) as private:
        if not args.update:
            exercise(None, args.release)
            return
        release = Path(private) / 'release.hrel'

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path != '/release.hrel':
                    self.send_error(404)
                    return
                with release.open('rb') as bundle:
                    self.send_response(200)
                    self.send_header('Content-Length', str(os.fstat(bundle.fileno()).st_size))
                    self.end_headers()
                    try:
                        shutil.copyfileobj(bundle, self.wfile)
                    except (BrokenPipeError, ConnectionResetError):
                        # The confirmed guest rejects a replay at the signed header.
                        return

        with ThreadingHTTPServer(('127.0.0.1', 0), Handler) as server:
            subprocess.run(['cargo', 'run', '--locked', '--release', '-p', 'hatos-image', '--',
                            'release', 'keygen', '--out-dir', private], check=True)
            env = dict(os.environ, HATOS_X86_UPDATE_PUB=str(release.with_name('update.pub')),
                       HATOS_X86_UPDATE_URL=f'http://10.0.2.2:{server.server_port}/release.hrel')
            subprocess.run(['just', 'build-x86-installer'], check=True, env=env)
            thread = threading.Thread(target=server.serve_forever)
            thread.start()
            try:
                exercise(release)
            finally:
                server.shutdown()
                thread.join()


def publish(release, generation):
    image = OUT / 'update.img'
    if generation == 1:
        image = release.with_name('broken.img')
        subprocess.run(['cp', '--sparse=always', OUT / 'update.img', image], check=True)
        subprocess.run(['debugfs', '-w', '-R', 'unlink /init', image], check=True)
    efi = ROOT / 'build/x86-cosmic/kernel-target/x86_64-unknown-uefi/release/hatos-kernel-x86.efi'
    subprocess.run([ROOT / 'build/x86-linux/guest-target/release/hatos-image', 'release', 'build',
                    '--x86-installed', '--kernel', efi, '--root-image', image, '--key', release.with_name('update.key'),
                    '--version', f'vm-{generation}', '--generation', str(generation), '--out', release], check=True)


def exercise(release, generation=None):
    run = Path(tempfile.mkdtemp(prefix='proof.', dir=OUT))
    print(f'Installer evidence: {run}', flush=True)
    code = OVMF / 'OVMF_CODE.fd'
    if not code.is_file():
        code = OVMF / 'OVMF_CODE_4M.fd'
    with tempfile.TemporaryDirectory(prefix='hatos-install-') as temp:
        scratch = Path(temp)
        variables = run / 'vars.fd'
        shutil.copyfile(code.with_name(code.name.replace('CODE', 'VARS')), variables)
        disks = [run / f'{name}.img' for name in ('target', 'other')]
        for disk in disks:
            with disk.open('xb') as f:
                f.truncate(12 << 30)
        try:
            if generation:
                cases = ('install', 'stage', 'trial', 'confirmed')
            elif release:
                cases = ('install', 'stage', 'broken', 'rollback', 'trial', 'confirmed')
            else:
                cases = ('wrong', 'cancel', 'install', 'installed', 'alternate')
            for case in cases:
                if release and case in ('stage', 'rollback'):
                    publish(release, 1 if case == 'stage' else 2)
                if case == 'alternate':
                    subprocess.run(['sgdisk', '-A', '2:clear:48', '-A', '3:set:48', disks[0]], check=True)
                boot(run, scratch, case, code, variables, disks, generation)
                if disks[1].stat().st_blocks or (case in ('wrong','cancel') and disks[0].stat().st_blocks):
                    raise RuntimeError('Unexpected write to a disposable disk')
                if case == 'install':
                    result = subprocess.check_output(['sgdisk', '-p', '-v', disks[0]], text=True)
                    for item in ('No problems found', 'HATOS-ESP', 'hatos-system-a', 'hatos-system-b', 'hatos-data'):
                        if item not in result:
                            raise RuntimeError(result)
                    for start, label in ((1025, 'hatos-system-a'), (2049, 'hatos-system-b'), (3073, 'hatos-data')):
                        found = subprocess.check_output(['blkid', '-p', '-O', str(start << 20), '-s', 'LABEL', '-o', 'value', disks[0]], text=True)
                        if found.strip() != label:
                            raise RuntimeError(f'Invalid {label} filesystem')
                if case in ('installed', 'alternate', 'confirmed'):
                    check_home(disks[0], scratch)
                print(f'PASS: {case}', flush=True)
        finally:
            for disk in disks:
                disk.unlink()


if __name__ == '__main__':
    main()
