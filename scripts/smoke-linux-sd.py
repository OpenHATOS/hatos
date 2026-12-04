#!/usr/bin/env python3
"""Check Linux SD support and the PID 1 handoff to an SD root."""
import argparse
from contextlib import contextmanager
from pathlib import Path
import socket
import subprocess
import tempfile

from smoke_common import qemu_args, ssh_base, wait_ready

ROOT = Path(__file__).resolve().parent.parent
BUILD = ROOT / "build"


MARKER = "linux-sd-smoke"


def make_image(fixture: Path, bootable: bool) -> Path:
    marker = fixture / "generation"
    marker.write_text(f"{MARKER}\n")
    manifest = fixture / "root.list"
    lines = ["dir /etc 755 0 0"]
    if bootable:
        lines = ["dir /sbin 755 0 0"]
        for line in (BUILD / "initramfs.list").read_text().splitlines():
            if line.startswith("file /init "):
                line = line.replace("file /init ", "file /sbin/init ", 1)
            if line.startswith("file /etc/resolv.conf "):
                line = "slink /etc/resolv.conf ../run/hatos/resolv.conf 777 0 0"
            lines.append(line)
        lines.append(f"file /etc/fstab {ROOT / 'config/fstab'} 644 0 0")
    lines.append(f"file /etc/generation {marker} 644 0 0")
    manifest.write_text("\n".join(lines) + "\n")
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
    return image


@contextmanager
def boot_image(image: Path, log: Path, options: str = ""):
    with socket.socket() as reserve:
        reserve.bind(("127.0.0.1", 0))
        port = reserve.getsockname()[1]
    args = qemu_args(port) + ["-drive", f"if=sd,format=raw,file={image},snapshot=on"]
    args[args.index("-append") + 1] += f" {options}"
    base = [*ssh_base(port, BUILD / "ssh"), "hatos@127.0.0.1"]

    def ssh(command: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([*base, command], capture_output=True, text=True, timeout=20)

    def guest(command: str) -> str:
        result = ssh(command)
        if result.returncode:
            raise RuntimeError(f"{command}: {result.stderr}\n{result.stdout}")
        return result.stdout

    with log.open("wb") as serial:
        vm = subprocess.Popen(
            args, cwd=ROOT, stdin=subprocess.DEVNULL, stdout=serial, stderr=subprocess.STDOUT
        )
        try:
            wait_ready(vm, ssh)
            yield guest
        finally:
            vm.terminate()
            try:
                vm.wait(timeout=5)
            except subprocess.TimeoutExpired:
                vm.kill()
                vm.wait()



def check_controller(guest):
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
    print("PASS [linux-sd]: SDHOST, FAT32 boot, ext4 root and data, and active swap")


def root_mount(mountinfo: str) -> tuple[list[str], list[str]]:
    roots = [line.split() for line in mountinfo.splitlines() if line.split()[4] == "/"]
    if len(roots) != 1:
        raise RuntimeError(f"Expected one root mount, got {roots!r}")
    fields = roots[0]
    return fields[:fields.index("-")], fields[fields.index("-") + 1:]


def check_handoff(image: Path) -> None:
    switched_log = BUILD / "linux-root-handoff.log"
    with boot_image(
        image, switched_log, "hatos.root=LABEL=hatos-root hatos.target=multi-user.target"
    ) as guest:
        if guest("cat /etc/generation").strip() != MARKER:
            raise RuntimeError("The session did not start from the SD root")
        mount, backing = root_mount(guest("cat /proc/1/mountinfo"))
        if backing[:2] != ["ext4", "/dev/mmcblk0p2"] or "ro" not in mount[5].split(","):
            raise RuntimeError(f"PID 1 does not have the read-only SD root: {mount} {backing}")
        if "--switched-root" not in guest("cat /proc/1/cmdline").split("\0"):
            raise RuntimeError("PID 1 did not re-execute init on the SD root")
        journal = guest("hatosctl logs")
        if journal.count("Root LABEL=hatos-root mounted read-only; preflight passed") != 1:
            raise RuntimeError(f"Bad stage-1 journal import:\n{journal}")
        guest("test ! -e /run/hatos/stage1.log")
    if "HATOS PID 1 running from switched root" not in switched_log.read_text(errors="replace"):
        raise RuntimeError("PID 1 did not report the root handoff")

    recovery_log = BUILD / "linux-root-recovery.log"
    with boot_image(
        image, recovery_log, "hatos.root=LABEL=hatos-data hatos.target=graphical.target"
    ) as guest:
        guest("test ! -e /etc/generation")
        if "console.target active" not in guest("hatosctl status console.target"):
            raise RuntimeError("Preflight failure did not activate the recovery console")
        _, backing = root_mount(guest("cat /proc/1/mountinfo"))
        if backing[0] == "ext4":
            raise RuntimeError("Recovery console started on the invalid SD root")
    recovery = recovery_log.read_text(errors="replace")
    if "Preflight:" not in recovery or "starting recovery" not in recovery:
        raise RuntimeError("Recovery did not report the failed root preflight")
    print("PASS [linux-root]: read-only root handoff, stage-1 journal, and failed-root recovery")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--handoff", action="store_true")
    options = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="linux-sd-", dir=BUILD) as directory:
        image = make_image(Path(directory), options.handoff)
        if options.handoff:
            check_handoff(image)
        else:
            with boot_image(image, BUILD / "linux-sd-smoke.log") as guest:
                check_controller(guest)
