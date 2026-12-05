#!/usr/bin/env python3
"""Replace the GUI QEMU instance owned by this checkout."""
import fcntl
import os
from pathlib import Path
import select
import re
import signal
import subprocess
import sys

from smoke_common import ssh_base


def forwarded_ssh_port(args):
    for option, settings in zip(args, args[1:]):
        if option == b"-netdev":
            match = re.search(rb"(?:^|,)hostfwd=tcp:127\.0\.0\.1:([0-9]+)-10\.0\.2\.15:22(?:,|$)", settings)
            if match:
                return int(match.group(1))
    return None


def request_poweroff(port):
    command = [*ssh_base(port, Path("build/ssh")), "hatos@127.0.0.1", "hatosctl poweroff"]
    try:
        # sshd can exit before it returns the result if PID 1 acted on the request.
        return subprocess.run(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                              timeout=10, check=False).returncode in (0, 255)
    except (OSError, subprocess.TimeoutExpired):
        return False


def stop_previous(pidfile):
    try:
        pid = int(pidfile.read_text().strip())
        if pid <= 0:
            return
        fd = os.pidfd_open(pid)
    except (FileNotFoundError, ProcessLookupError, ValueError, OverflowError):
        return

    try:
        process = Path(f'/proc/{pid}')
        args = (process / 'cmdline').read_bytes().split(b'\0')
        if (Path(os.fsdecode(args[0])).name != 'qemu-system-aarch64'
                or b'-pidfile' not in args
                or args[args.index(b'-pidfile') + 1:][:1] != [os.fsencode(pidfile)]):
            return

        # Daemonized QEMU changes its cwd. Match the open PID file by inode.
        target = pidfile.stat()
        for entry in (process / 'fd').iterdir():
            try:
                opened = entry.stat()
            except FileNotFoundError:
                continue
            if (opened.st_dev, opened.st_ino) == (target.st_dev, target.st_ino):
                break
        else:
            return

        port = forwarded_ssh_port(args)
        if port is not None and request_poweroff(port) and select.select([fd], [], [], 15)[0]:
            print('HATOS GUI VM powered off', flush=True)
            return
        print(f'Stopping HATOS GUI VM (PID {pid}) with SIGTERM', flush=True)
        signal.pidfd_send_signal(fd, signal.SIGTERM)
        if not select.select([fd], [], [], 10)[0]:
            raise RuntimeError(f'QEMU PID {pid} did not exit within 10 seconds')
    except (FileNotFoundError, ProcessLookupError):
        pass
    finally:
        os.close(fd)


def main():
    pidfile = Path('build/qemu-gui.pid')
    pidfile.parent.mkdir(parents=True, exist_ok=True)
    with pidfile.with_suffix('.restart.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        stop_previous(pidfile)
        return subprocess.call([*sys.argv[1:], '-pidfile', str(pidfile)])


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (OSError, RuntimeError) as error:
        sys.exit(f'Could not replace the GUI VM: {error}')
