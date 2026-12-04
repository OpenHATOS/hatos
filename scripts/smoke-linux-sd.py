#!/usr/bin/env python3
"""Check the Linux fallback's SD controller, journaled filesystems, and swap."""
from pathlib import Path
import socket
import subprocess
import tempfile

from smoke_common import qemu_args, ssh_base, wait_ready

ROOT = Path(__file__).resolve().parent.parent
BUILD = ROOT / "build"


def run_smoke(fixture: Path) -> None:
    marker = fixture / "generation"
    marker.write_text("linux-sd-smoke\n")
    manifest = fixture / "root.list"
    manifest.write_text(f"dir /etc 755 0 0\nfile /etc/generation {marker} 644 0 0\n")
    image = fixture / "card.img"
    subprocess.run(
        [
            "cargo", "run", "--locked", "-p", "hatos-image", "--", "build",
            "--image", image, "--rootfs-list", manifest, "--data-layout", "config/data-layout",
            "--boot", f"generation={marker}",
        ],
        cwd=ROOT,
        check=True,
    )
    with socket.socket() as reserve:
        reserve.bind(("127.0.0.1", 0))
        port = reserve.getsockname()[1]
    args = qemu_args(port) + ["-drive", f"if=sd,format=raw,file={image},snapshot=on"]
    base = [*ssh_base(port, BUILD / "ssh"), "hatos@127.0.0.1"]

    def ssh(command: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([*base, command], capture_output=True, text=True, timeout=20)

    def guest(command: str) -> str:
        result = ssh(command)
        if result.returncode:
            raise RuntimeError(f"{command}: {result.stderr}\n{result.stdout}")
        return result.stdout

    serial_path = BUILD / "linux-sd-smoke.log"
    with serial_path.open("wb") as serial:
        vm = subprocess.Popen(
            args, cwd=ROOT, stdin=subprocess.DEVNULL, stdout=serial, stderr=subprocess.STDOUT
        )
        try:
            wait_ready(vm, ssh)
            controller = guest(
                "test -b /dev/mmcblk0 && test ! -e /dev/mmcblk1 && /bin/check-mmc-driver"
            )
            if "driver sdhost-bcm2835 " not in controller:
                raise RuntimeError(f"Unexpected Linux MMC controller:\n{controller}")
            print(controller.strip())
            guest(
                "mkdir -p /mnt/boot /mnt/root /mnt/data && "
                "printf '%s\\n' "
                "'LABEL=HATOS-BOOT /mnt/boot vfat ro 0 0' "
                "'LABEL=hatos-root /mnt/root ext4 ro 0 0' "
                "'LABEL=hatos-data /mnt/data ext4 rw 0 0' "
                "'LABEL=hatos-swap none swap defaults 0 0' "
                "> /run/test-sd.fstab && /bin/hatos-mount /run/test-sd.fstab"
            )
            for path in ["/mnt/boot/generation", "/mnt/root/etc/generation"]:
                if guest(f"cat {path}").strip() != "linux-sd-smoke":
                    raise RuntimeError(f"Unexpected contents for {path}")
            guest("test -d /mnt/data/home && echo writable > /mnt/data/smoke-marker")
            if guest("cat /mnt/data/smoke-marker").strip() != "writable":
                raise RuntimeError("The journaled data mount did not retain the write")
            swaps = guest("cat /proc/swaps")
            if "/dev/mmcblk0p3" not in swaps:
                raise RuntimeError(f"HATOS swap is inactive:\n{swaps}")
        finally:
            vm.terminate()
            try:
                vm.wait(timeout=5)
            except subprocess.TimeoutExpired:
                vm.kill()
                vm.wait()
    print("PASS [linux-sd]: SDHOST, FAT32 boot, ext4 root and data, and active swap")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="linux-sd-", dir=BUILD) as directory:
        run_smoke(Path(directory))
