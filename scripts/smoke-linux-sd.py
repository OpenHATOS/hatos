#!/usr/bin/env python3
"""Check Linux SD support and the PID 1 handoff to an SD root."""
import argparse
from contextlib import contextmanager
from pathlib import Path
import socket
import subprocess
import tempfile
import time

from smoke_common import qemu_args, ssh_base, wait_ready

ROOT = Path(__file__).resolve().parent.parent
BUILD = ROOT / "build"


MARKER = "linux-sd-smoke"


def make_image(fixture: Path, bootable: bool, generation: str = MARKER, data_label=None) -> Path:
    marker = fixture / "generation"
    marker.write_text(f"{generation}\n")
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
        lines.extend(
            f"dir {path} 755 0 0"
            for path in [
                "/boot", "/data", "/home", "/var", "/usr", "/usr/local",
                "/etc/local", "/usr/share", "/usr/share/hatos",
            ]
        )
        lines.extend([
            "slink /root home/root 777 0 0",
            f"file /etc/fstab {ROOT / 'config/fstab'} 644 0 0",
            f"file /usr/share/hatos/data-layout {ROOT / 'config/data-layout'} 644 0 0",
        ])
    lines.append(f"file /etc/generation {marker} 644 0 0")
    manifest.write_text("\n".join(lines) + "\n")
    image = fixture / "card.img"
    build_args = [
        "cargo", "run", "--locked", "-p", "hatos-image", "--", "build",
        "--image", image, "--rootfs-list", manifest, "--data-layout", "config/data-layout",
        "--boot", f"generation={marker}",
    ]
    if data_label is not None:
        build_args.extend(["--data-label", data_label])
    subprocess.run(build_args, cwd=ROOT, check=True)
    return image


@contextmanager
def boot_image(
    image: Path, log: Path, options: str = "", *,
    hard_stop=False, display=False, shutdown: str | None = None,
):
    with socket.socket() as reserve:
        reserve.bind(("127.0.0.1", 0))
        port = reserve.getsockname()[1]
    mode = "snapshot=off,cache=writethrough" if hard_stop or shutdown else "snapshot=on"
    args = qemu_args(port) + ["-drive", f"if=sd,format=raw,file={image},{mode}"]
    if display:
        args[args.index("-dtb") + 1] = "build/qemu-pi3-display.dtb"
        args.extend(["-global", "bcm2835-fb.xres=1024", "-global", "bcm2835-fb.yres=768"])
    if shutdown == "reboot":
        args.append("-no-reboot")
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
            if shutdown:
                requested = ssh(f"hatosctl {shutdown}")
                # PID 1 stops sshd as soon as it handles the request.
                if requested.returncode not in (0, 255):
                    raise RuntimeError(f"hatosctl {shutdown}: {requested.stderr}")
                if vm.wait(timeout=20) != 0:
                    raise RuntimeError(f"QEMU did not exit cleanly after guest {shutdown}")
        finally:
            if hard_stop:
                vm.kill()
            else:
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


def check_storage_mounts(guest) -> None:
    mountinfo = guest("cat /proc/1/mountinfo")
    mounts = {line.split()[4]: line.split(" - ", 1)[1].split()[:2] for line in mountinfo.splitlines()}
    for path in ["/data", "/home", "/var", "/usr/local", "/etc/local"]:
        if mounts.get(path) != ["ext4", "/dev/mmcblk0p4"]:
            raise RuntimeError(f"{path} is not backed by the journaled data partition")
    if "/dev/mmcblk0p3" not in guest("cat /proc/swaps"):
        raise RuntimeError("SD swap is inactive")
    guest('test "$HOME" = /root && test -d "$HOME"')


def data_state(image: Path) -> str:
    return subprocess.check_output(
        ["cargo", "run", "--quiet", "--locked", "-p", "hatos-image", "--", "probe", "--image", image],
        cwd=ROOT,
        text=True,
    )


def check_shutdown(log: Path, message: str, image: Path) -> None:
    transcript = log.read_text(errors="replace")
    clean = transcript.find("HATOS storage teardown (userspace): clean")
    kernel = transcript.find(message)
    if clean < 0 or kernel <= clean:
        raise RuntimeError(f"Missing clean storage teardown before {message}; see {log}")
    if "state=Clean" not in data_state(image).splitlines():
        raise RuntimeError("Guest shutdown left a dirty data partition")


def check_persistence(fixture: Path) -> None:
    image = make_image(fixture, True)
    options = "hatos.root=LABEL=hatos-root hatos.target=multi-user.target"
    markers = ("/home/root/proof", "/var/proof", "/usr/local/proof", "/etc/local/proof")
    with boot_image(image, BUILD / "linux-sd-write.log", options, hard_stop=True) as guest:
        check_storage_mounts(guest)
        for path in markers:
            guest(f"printf '%s\\n' '{path}' | dd of={path} conv=fsync")
    state = data_state(image)
    if "state=NeedsRecovery" not in state.splitlines():
        raise RuntimeError(f"Hard stop did not leave the ext4 journal needing recovery:\n{state}")
    rebuilt = MARKER + "-rebuilt"
    make_image(fixture, True, generation=rebuilt)
    reboot_log = BUILD / "linux-sd-rebuilt.log"
    with boot_image(image, reboot_log, options, shutdown="reboot") as guest:
        check_storage_mounts(guest)
        if guest("cat /etc/generation /boot/generation").splitlines() != [rebuilt, rebuilt]:
            raise RuntimeError("Guest did not see the rebuilt boot and root partitions")
        for path in markers:
            if guest(f"cat {path}").strip() != path:
                raise RuntimeError(f"Persistent marker lost: {path}")
    check_shutdown(reboot_log, "reboot: Restarting system", image)
    poweroff_log = BUILD / "linux-sd-poweroff.log"
    with boot_image(image, poweroff_log, options, shutdown="poweroff") as guest:
        check_storage_mounts(guest)
        for path in markers:
            if guest(f"cat {path}").strip() != path:
                raise RuntimeError(f"Persistent marker lost after guest reboot: {path}")
    check_shutdown(poweroff_log, "reboot: Power down", image)
    subprocess.run(
        ["cargo", "run", "--quiet", "--locked", "-p", "hatos-image", "--", "fsck", "--image", image, "--check"],
        cwd=ROOT,
        check=True,
    )
    print("PASS [linux-persistence]: four directories survived a hard stop, rebuild, and guest reboot")
    print("PASS [linux-shutdown]: guest reboot and poweroff left clean storage")


def check_degraded(fixture: Path) -> None:
    image = make_image(fixture, True, data_label="missing-data")
    log = BUILD / "linux-sd-degraded.log"
    options = "hatos.root=LABEL=hatos-root hatos.target=graphical.target"
    with boot_image(image, log, options, display=True) as guest:
        if guest("cat /etc/generation").strip() != MARKER:
            raise RuntimeError("Storage failure caused a fallback to the initramfs")
        if "storage.service failed" not in guest("hatosctl status storage.service"):
            raise RuntimeError("Storage failure did not reach the final Failed state")
        if "storage.service: " not in guest("cat /run/hatos/degraded"):
            raise RuntimeError("The launcher has no storage degradation record")
        mountinfo = guest("cat /proc/1/mountinfo")
        if any(line.split()[4] in {"/data", "/home", "/var", "/usr/local", "/etc/local"} for line in mountinfo.splitlines()):
            raise RuntimeError("A persistent volume was mounted despite the missing data label")
        guest('test "$HOME" = / && touch /tmp/session-alive')
        deadline = time.monotonic() + 20
        while "launcher: degraded banner (storage.service)" not in log.read_text(errors="replace"):
            if time.monotonic() >= deadline:
                raise RuntimeError("Graphical session did not report storage degradation")
            time.sleep(0.1)
        guest("test -S /run/hatos/wayland-0")
        if "compositor.service active" not in guest("hatosctl status compositor.service"):
            raise RuntimeError("The degraded compositor is no longer active")
        if not guest("cat /run/hatos/running").startswith("launcher "):
            raise RuntimeError("The degraded launcher is not running")
    print("PASS [linux-degraded]: graphical session and SSH continue without persistent data")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--handoff", action="store_true")
    modes.add_argument("--persistence", action="store_true")
    options = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="linux-sd-", dir=BUILD) as directory:
        fixture = Path(directory)
        if options.persistence:
            check_persistence(fixture)
            failed = fixture / "degraded"
            failed.mkdir()
            check_degraded(failed)
        elif options.handoff:
            check_handoff(make_image(fixture, True))
        else:
            with boot_image(make_image(fixture, False), BUILD / "linux-sd-smoke.log") as guest:
                check_controller(guest)
