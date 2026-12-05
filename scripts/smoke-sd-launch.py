#!/usr/bin/env python3
"""Exercise the standard SD image and boot recipes on both kernels."""
import os
from pathlib import Path
import signal
import socket
import subprocess
import tempfile

from rust_smoke_common import read_until

ROOT = Path(__file__).resolve().parents[1]


def boot(recipe, kernel, commands, env, artifacts):
    with subprocess.Popen(
        ["just", recipe], cwd=ROOT, env=env, start_new_session=True,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    ) as guest:
        log = bytearray()
        try:
            read_until(guest, log, b"HATOS PID 1 running from switched root", timeout=180)
            if kernel == "rust" and b"vfs: using embedded boot initramfs" not in log:
                raise RuntimeError("Rust did not use its embedded boot archive")
            read_until(guest, log, b"hatos> ", timeout=40)
            for command, marker in commands:
                start = len(log)
                guest.stdin.write(command + b"\n")
                guest.stdin.flush()
                read_until(guest, log, marker, timeout=25, start=start)
            guest.stdin.write(b"/bin/hatosctl poweroff\n")
            guest.stdin.flush()
            read_until(guest, log, b"HATOS storage teardown (userspace): clean", timeout=40)
            marker = b"HATOS-kernel: powering off" if kernel == "rust" else b"reboot: Power down"
            read_until(guest, log, marker, timeout=25)
            if guest.wait(timeout=15):
                raise RuntimeError(f"just {recipe}: QEMU did not exit cleanly")
        except BaseException:
            artifacts.mkdir(parents=True, exist_ok=True)
            (artifacts / f"{recipe}.log").write_bytes(log)
            print(f"Serial log: {artifacts / f'{recipe}.log'}", flush=True)
            raise
        finally:
            if guest.poll() is None:
                os.killpg(guest.pid, signal.SIGKILL)
                guest.wait()
    print(f"PASS: just {recipe} reached the {kernel} SD root and powered off", flush=True)


def main():
    fixtures = ROOT / "build/fixtures"
    fixtures.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="sd-launch-", dir=fixtures) as temporary:
        directory = Path(temporary)
        artifacts = fixtures / f"{directory.name}-failure"
        with socket.socket() as reserve:
            reserve.bind(("127.0.0.1", 0))
            port = reserve.getsockname()[1]
        env = {**os.environ, "HATOS_SD_IMAGE": str(directory / "card.img"),
               "HATOS_SSH_PORT": str(port), "HATOS_KERNEL": "rust"}

        def run(recipe):
            subprocess.run(["just", recipe], cwd=ROOT, env=env, check=True, timeout=900)

        home = b"/home/sd-recipe-marker"
        local = b"/etc/local/sd-linux-marker"
        swap = (b"/bin/cat /proc/swaps", b"/dev/mmcblk0p3")
        run("sd-image-rust")
        boot("boot", "rust", [
            swap, (b"/bin/touch " + home, b"hatos> "), (b"/bin/stat " + home, b"File: " + home),
        ], env, artifacts)
        run("sd-image-linux")
        mismatch = subprocess.run(["just", "boot"], cwd=ROOT, env=env,
                                  capture_output=True, text=True, timeout=30)
        if not (mismatch.returncode and "holds generation" in mismatch.stderr
                and "sd-image-rust" in mismatch.stderr):
            raise RuntimeError(f"Rust boot did not refuse the Linux generation: {mismatch}")
        print("PASS: Rust boot refused the Linux generation", flush=True)
        boot("boot-linux", "linux", [
            swap, (b"/bin/stat " + home, b"File: " + home),
            (b"/bin/touch " + local, b"hatos> "),
        ], env, artifacts)
        run("sd-image-rust")
        boot("boot-rust-kernel", "rust", [
            (b"/bin/stat " + home, b"File: " + home),
            (b"/bin/stat " + local, b"File: " + local),
        ], env, artifacts)
        run("sd-fsck-check")


if __name__ == "__main__":
    main()
