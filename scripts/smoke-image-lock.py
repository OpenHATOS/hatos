#!/usr/bin/env python3
"""Check that QEMU and the image builder exclude each other's writers."""
import os
from pathlib import Path
import subprocess
import tempfile

from hatos_launch import IMAGE_TOOL, ROOT, wait_for_qemu
from rust_smoke_common import read_until


def sha256(image):
    return subprocess.check_output(["openssl", "dgst", "-sha256", image], cwd=ROOT).split()[-1]


def qemu(image, monitor, snapshot):
    drive = f"if=sd,format=raw,file={str(image).replace(',', ',,')}"
    if snapshot:
        drive += ",snapshot=on"
    return [
        "qemu-system-aarch64", "-M", "raspi3b", "-m", "1G", "-smp", "4",
        "-S", "-display", "none", "-serial", "none", "-monitor", "none",
        "-qmp", f"unix:{monitor},server=on,wait=off", "-drive", drive,
    ]


def require_builder_refusal(command):
    refusal = subprocess.run(command, cwd=ROOT, capture_output=True, text=True, timeout=45)
    if refusal.returncode == 0 or "is in use" not in refusal.stderr:
        raise RuntimeError(f"image builder did not report the held lock: {refusal.stderr}")


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def check_qemu_lock(image, monitor, command, snapshot):
    with subprocess.Popen(qemu(image, monitor, snapshot), cwd=ROOT,
                          stdout=subprocess.DEVNULL, stderr=subprocess.PIPE) as guest:
        try:
            wait_for_qemu(guest, monitor, daemon=False)
            require_builder_refusal(command)
        finally:
            stop(guest)


def check_builder_lock(image, monitor, command, snapshot):
    with subprocess.Popen([*IMAGE_TOOL, "lock", "--image", image, "--hold-seconds", "120"],
                          cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as builder:
        try:
            read_until(builder, bytearray(), b"HATOS image locked\n", timeout=20)
            with subprocess.Popen(qemu(image, monitor, snapshot), cwd=ROOT,
                                  stdout=subprocess.DEVNULL, stderr=subprocess.PIPE) as guest:
                try:
                    _, stderr = guest.communicate(timeout=4)
                except subprocess.TimeoutExpired:
                    if not snapshot:
                        raise RuntimeError("writable QEMU drive opened an image held by hatos-image") from None
                    wait_for_qemu(guest, monitor, daemon=False)
                    stop(builder)
                    require_builder_refusal(command)
                    return "QEMU opened the snapshot and excluded the builder"
                finally:
                    stop(guest)
                lock_denied = b"Failed to lock byte" in stderr or (
                    b"Failed to get" in stderr and b"lock" in stderr
                )
                if guest.returncode == 0 or not lock_denied:
                    raise RuntimeError(f"QEMU did not report the held lock: {stderr.decode(errors='replace')}")
                return "QEMU refused the held image"
        finally:
            stop(builder)


def main():
    fixtures = ROOT / "build/fixtures"
    fixtures.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="sd-lock-", dir=fixtures) as directory:
        with tempfile.TemporaryDirectory(prefix="hatos-lock-qmp-") as monitors:
            image = Path(directory) / "card.img"
            env = {**os.environ, "HATOS_SD_IMAGE": str(image)}
            subprocess.run(["just", "sd-image-rust"], cwd=ROOT, env=env, check=True, timeout=900)
            command = [
                *IMAGE_TOOL, "build", "--image", image,
                "--rootfs-list", "build/rust-kernel/rootfs.list", "--data-layout", "config/data-layout",
                "--boot", "generation=build/rust-kernel/generation",
            ]
            original = sha256(image)
            for snapshot, label in ((False, "writable"), (True, "snapshot")):
                check_qemu_lock(image, Path(monitors) / f"{label}-running", command, snapshot)
                if sha256(image) != original:
                    raise RuntimeError(f"builder changed bytes while the {label} QEMU held the image")
                result = check_builder_lock(image, Path(monitors) / f"{label}-blocked", command, snapshot)
                print(f"PASS [{label}]: builder refused the running image; {result}", flush=True)
            if sha256(image) != original:
                raise RuntimeError("QEMU startup changed the protected image")


if __name__ == "__main__":
    main()
