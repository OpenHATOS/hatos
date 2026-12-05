"""Shared QEMU and SSH setup for host-side smoke checks."""
import time


def qemu_args(port):
    return ['qemu-system-aarch64', '-M', 'raspi3b', '-m', '1G', '-smp', '4',
            '-kernel', 'build/linux-qemu/arch/arm64/boot/Image',
            '-initrd', 'build/linux-qemu/initramfs-test.cpio',
            '-dtb', 'build/qemu-pi3.dtb',
            '-device', 'usb-net,netdev=net0,mac=52:54:00:12:34:56',
            '-netdev', f'user,id=net0,hostfwd=tcp:127.0.0.1:{port}-10.0.2.15:22',
            '-append', 'console=ttyAMA0,115200 rdinit=/init',
            '-display', 'none', '-serial', 'stdio', '-monitor', 'none']


def ssh_base(port, keys):
    return ['ssh', '-F', '/dev/null', '-p', str(port), '-i', str(keys / 'id_ed25519'),
            '-o', 'IdentitiesOnly=yes', '-o', 'IdentityAgent=none', '-o', 'BatchMode=yes',
            '-o', 'ConnectTimeout=5', '-o', 'HostKeyAlias=hatos',
            '-o', f'UserKnownHostsFile={keys / "known_hosts"}', '-o', 'StrictHostKeyChecking=yes']


def wait_ready(vm, ssh):
    deadline = time.monotonic() + 90
    while True:
        journal = ssh('/bin/hatosctl logs')
        if journal.returncode == 0 and 'NETWORK READY:' in journal.stdout and 'SSH READY:' in journal.stdout:
            return
        if vm.poll() is not None or time.monotonic() > deadline:
            raise RuntimeError('Guest network/SSH readiness timeout')
        time.sleep(0.1)
