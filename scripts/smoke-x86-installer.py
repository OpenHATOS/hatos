#!/usr/bin/env python3
"""Boot the Linux live installer in OVMF, then boot the installed Rust EFI."""
import os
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
            if any(s in text for s in ('HATOS installer: ERROR:', 'Kernel panic', '/init exit=')):
                break
        if vm.poll() is not None:
            break
        time.sleep(0.25)
    raise RuntimeError(f'Missing {marker!r}: see {log}')


def send(stream, keys):
    for key in keys:
        qmp_request(stream, 'send-key', {'keys': [{'type': 'qcode', 'data': key}], 'hold-time': 70})
        time.sleep(0.18)


def boot(run, scratch, case, code, variables, disks):
    log = run / f'{case}.log'
    monitor = scratch / f'{case}.sock'
    args = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm,max-ram-below-4g=3328M',
            '-cpu', 'host', '-m', '8192', '-smp', '1', '-no-reboot', '-nic', 'none',
            '-display', 'none', '-vga', 'none', '-device', 'VGA,vgamem_mb=8,xres=1920,yres=1080',
            '-device', 'qemu-xhci,id=xhci', '-device', 'usb-kbd,bus=xhci.0',
            '-device', 'usb-mouse,bus=xhci.0', '-monitor', 'none', '-serial', f'file:{log}',
            '-qmp', f'unix:{monitor},server=on,wait=off',
            '-drive', f'if=pflash,format=raw,readonly=on,file={code}',
            '-drive', f'if=pflash,format=raw,file={variables}']
    for i, disk in enumerate(disks):
        # The unrelated 4Kn drive must not veto a selected 512-byte target.
        sector = 512 if i == 0 else 4096
        args.extend(('-drive', f'if=none,id=n{i},format=raw,file={disk}',
                     '-device', f'nvme,id=ctrl{i},serial=HATOS-TEST-{i}',
                     '-device', f'nvme-ns,bus=ctrl{i},drive=n{i},nsid=1,'
                                f'logical_block_size={sector},physical_block_size={sector}'))
    if case != 'installed':
        target = 'nvme9n1' if case == 'wrong' else 'nvme0n1'
        args.extend(('-kernel', OUT / 'installer.efi', '-initrd', OUT / 'installer.cpio',
                     '-append', f'console=ttyS0,115200 hatos.installer.target=/dev/{target}'))
    with subprocess.Popen(args) as vm:
        try:
            marker = {'wrong': 'selected NVMe disk /dev/nvme9n1 not found',
                      'installed': 'HATOS system manager PID 1 target=cosmic-probe.target'}.get(case, 'CONFIRM /dev/nvme0n1')
            text = wait_for(vm, log, marker)
            with socket.socket(socket.AF_UNIX) as sock:
                sock.settimeout(25)
                sock.connect(str(monitor))
                stream = sock.makefile('rwb', buffering=0)
                stream.readline()
                qmp_request(stream, 'qmp_capabilities')
                if case == 'installed':
                    if '"HATOS"' not in text or 'HATOS x86 DRM scanout: firmware framebuffer' not in text:
                        raise RuntimeError(f'Expected registered Boot#### entry and native GOP: see {log}')
                    wait_for(vm, log, 'cosmic_greeter', 90)
                elif case == 'cancel':
                    send(stream, ['esc'])
                    wait_for(vm, log, 'HATOS installer: CANCELLED', 20)
                elif case == 'install':
                    qmp_request(stream, 'screendump', {'filename': str(run / 'confirm.ppm')})
                    send(stream, [*'erase', 'spc', *'nvme0n1'])
                    qmp_request(stream, 'screendump', {'filename': str(run / 'ready.ppm')})
                    send(stream, ['ret'])
                    wait_for(vm, log, 'HATOS installer: INSTALL OK Boot', 360)
                qmp_request(stream, 'screendump', {'filename': str(run / f'{case}.ppm')})
                if case != 'installed':
                    send(stream, ['ret'])
                    if vm.wait(timeout=30):
                        raise RuntimeError(f'Guest did not power down cleanly: {log}')
        finally:
            if vm.poll() is None:
                vm.terminate()
                vm.wait(timeout=20)


def main():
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
            for case in ('wrong', 'cancel', 'install', 'installed'):
                boot(run, scratch, case, code, variables, disks)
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
                print(f'PASS: {case}', flush=True)
        finally:
            for disk in disks:
                disk.unlink()


if __name__ == '__main__':
    main()
