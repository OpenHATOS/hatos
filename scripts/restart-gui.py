#!/usr/bin/env python3
"""Replace the GUI QEMU instance owned by this checkout."""
import fcntl
import os
from pathlib import Path
import select
import signal
import subprocess
import sys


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

        print(f'Stopping HATOS GUI VM (PID {pid})', flush=True)
        signal.pidfd_send_signal(fd, signal.SIGTERM)
        if not select.select([fd], [], [], 10)[0]:
            raise RuntimeError(f'QEMU PID {pid} did not exit within 10 seconds')
    except (FileNotFoundError, ProcessLookupError):
        pass
    finally:
        os.close(fd)


def main():
    pidfile = Path('build/qemu-gui.pid')
    with pidfile.with_suffix('.restart.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        stop_previous(pidfile)
        return subprocess.call([*sys.argv[1:], '-pidfile', str(pidfile)])


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (OSError, RuntimeError) as error:
        sys.exit(f'Could not replace the GUI VM: {error}')
