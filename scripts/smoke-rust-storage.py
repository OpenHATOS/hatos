#!/usr/bin/env python3
"""Verify persistent BCM2835 SDHOST + MBR/FAT32 /data storage across reboots (QEMU & Pi 3 B)."""
from __future__ import annotations

import argparse
from pathlib import Path
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time

from smoke_common import ssh_base, wait_ready

ROOT = Path(__file__).resolve().parent.parent


def create_mbr_fat32_image(path: Path, size_mib: int = 64) -> None:
    """Create a valid MBR + single FAT32 partition SD image (pure Python, no root needed)."""
    total_sectors = size_mib * 2048
    part_start = 2048
    part_sectors = total_sectors - part_start
    spc = 8  # 4 KiB clusters
    reserved = 32
    num_fats = 2
    # Approximate FAT32 table size in sectors (128 cluster entries per 512 B sector).
    approx_clusters = (part_sectors - reserved) // spc
    fat_sectors = (approx_clusters + 2 + 127) // 128

    with path.open("wb") as f:
        f.truncate(total_sectors * 512)
        # Sector 0: MBR with 1 FAT32 LBA (0x0c) partition starting at LBA 2048.
        mbr = bytearray(512)
        mbr[446 + 4] = 0x0C
        struct.pack_into("<II", mbr, 446 + 8, part_start, part_sectors)
        mbr[510] = 0x55
        mbr[511] = 0xAA
        f.seek(0)
        f.write(mbr)

        # Partition BPB at part_start.
        bpb = bytearray(512)
        bpb[0:3] = b"\xeb\x58\x90"
        bpb[3:11] = b"HATOSFAT"
        struct.pack_into("<H", bpb, 11, 512)
        bpb[13] = spc
        struct.pack_into("<H", bpb, 14, reserved)
        bpb[16] = num_fats
        bpb[21] = 0xF8
        struct.pack_into("<I", bpb, 28, part_start)
        struct.pack_into("<I", bpb, 32, part_sectors)
        struct.pack_into("<I", bpb, 36, fat_sectors)
        struct.pack_into("<I", bpb, 44, 2)  # root cluster 2
        struct.pack_into("<H", bpb, 48, 1)  # FSInfo sector
        struct.pack_into("<H", bpb, 50, 6)  # Backup boot sector
        bpb[66] = 0x29
        bpb[71:82] = b"NO NAME    "
        bpb[82:90] = b"FAT32   "
        bpb[510] = 0x55
        bpb[511] = 0xAA
        f.seek(part_start * 512)
        f.write(bpb)
        f.seek((part_start + 6) * 512)
        f.write(bpb)

        # Valid FSInfo sector at part_start + 1 (initial free clusters = total_clusters - 1 for root).
        total_clusters = (part_sectors - reserved - num_fats * fat_sectors) // spc
        fsinfo = bytearray(512)
        struct.pack_into("<I", fsinfo, 0, 0x41615252)
        struct.pack_into("<I", fsinfo, 484, 0x61417272)
        struct.pack_into("<II", fsinfo, 488, total_clusters - 1, 3)
        struct.pack_into("<I", fsinfo, 508, 0xAA550000)
        f.seek((part_start + 1) * 512)
        f.write(fsinfo)

        # Initialize FAT1 and FAT2 (clusters 0, 1, and root cluster 2 = EOC).
        fat0 = bytearray(512)
        struct.pack_into("<III", fat0, 0, 0x0FFFFFF8, 0x0FFFFFFF, 0x0FFFFFFF)
        for fat_i in range(num_fats):
            f.seek((part_start + reserved + fat_i * fat_sectors) * 512)
            f.write(fat0)


def add_ext_partition(sd_img: Path, ext_img: Path, filesystem: str) -> int:
    """Add an ext volume after FAT32 and return its byte offset."""
    start = sd_img.stat().st_size
    size = 32 * 1024 * 1024
    with ext_img.open("wb") as volume:
        volume.truncate(size)
    features = ["-O", "none,filetype,sparse_super,large_file,dir_index"] if filesystem == "ext2" else []
    subprocess.run(["mke2fs", "-q", "-F", "-t", filesystem, *features, str(ext_img)], check=True)

    with sd_img.open("r+b") as card, ext_img.open("rb") as volume:
        card.truncate(2 * start)  # QEMU's SD controller requires a power-of-two card size.
        card.seek(446 + 16 + 4)
        card.write(struct.pack("<B3xII", 0x83, start // 512, size // 512))
        card.seek(start)
        shutil.copyfileobj(volume, card)
    return start


def run_qemu_session(
    image: Path, dtb: Path, sd_img: Path, commands: list[str], *, snapshot: bool = False
) -> str:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    ssh_args = [*ssh_base(port, ROOT / "build/ssh"), "hatos@127.0.0.1"]

    def ssh(command: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([*ssh_args, command], capture_output=True, text=True, timeout=20)

    drive = f"file={sd_img},if=sd,format=raw,snapshot={'on' if snapshot else 'off'}"
    with tempfile.TemporaryFile() as serial:
        proc = subprocess.Popen(
            [
                "qemu-system-aarch64", "-M", "raspi3b", "-m", "1G", "-smp", "4",
                "-kernel", str(image), "-dtb", str(dtb),
                "-initrd", str(image.with_name("initramfs.cpio")),
                "-drive", drive,
                "-device", "usb-net,netdev=net0,mac=52:54:00:12:34:56",
                "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{port}-10.0.2.15:22",
                "-append", "console=ttyAMA0,115200 rdinit=/init hatos.target=multi-user.target",
                "-display", "none", "-serial", "stdio", "-monitor", "none",
            ],
            stdin=subprocess.DEVNULL,
            stdout=serial,
            stderr=subprocess.STDOUT,
        )
        outputs = []
        try:
            wait_ready(proc, ssh)
            for command in commands:
                result = ssh(command)
                if result.returncode:
                    raise RuntimeError(f"Guest command {command!r} failed:\n{result.stderr}")
                outputs.append(result.stdout)
        except Exception as error:
            serial.seek(0)
            tail = serial.read()[-4096:].decode("utf-8", "replace")
            raise RuntimeError(f"QEMU SD session failed:\n{tail}") from error
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        serial.seek(0)
        return serial.read().decode("utf-8", "replace") + "".join(outputs)


def check_legacy_ext2_card(image: Path, dtb: Path, fixture: Path) -> None:
    card = fixture / "ext2-card.img"
    create_mbr_fat32_image(card, size_mib=64)
    volume = fixture / "ext2.img"
    start = add_ext_partition(card, volume, "ext2")
    size = volume.stat().st_size
    payload = fixture / "indexed-payload"
    payload.write_text("indexed fixture\n")
    commands = fixture / "indexed.debugfs"
    commands.write_text(
        "mkdir /indexed\n" + "".join(f"write {payload} /indexed/filler-{n:03}\n" for n in range(200))
    )
    subprocess.run(["debugfs", "-w", "-f", commands, volume], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    result = subprocess.run(["e2fsck", "-fyD", volume], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if result.returncode not in (0, 1):
        raise RuntimeError(f"Could not index the ext2 fixture: e2fsck returned {result.returncode}")
    indexed = subprocess.check_output(["debugfs", "-R", "stat /indexed", volume], text=True, stderr=subprocess.DEVNULL)
    if "Flags: 0x1000" not in indexed:
        raise RuntimeError("Ext2 fixture did not acquire an HTree index")
    with card.open("r+b") as destination, volume.open("rb") as source:
        destination.seek(start)
        shutil.copyfileobj(source, destination)
    out = run_qemu_session(
        image, dtb, card,
        ["cat /proc/storage", "printf legacy-ext2 > /data/block-smoke",
         "printf indexed-vm > /data/indexed/new && mv /data/indexed/new /data/indexed/renamed && rm /data/indexed/filler-000",
         "mkdir /data/indexed/sub && printf cross-parent-ok > /data/indexed/sub/hello && mv /data/indexed/sub /data/moved-sub",
         "mkdir /data/dest && mkdir /data/dest/replace-me && mv -T /data/moved-sub /data/dest/replace-me",
         "if mv -T /data/dest /data/dest/replace-me/cycle 2>/dev/null; then exit 1; fi",
         "mkdir /data/nonempty && printf keep > /data/nonempty/f && mkdir /data/src-dir && if mv -T /data/src-dir /data/nonempty 2>/dev/null; then exit 1; fi",
         "printf DIND_OK | dd of=/data/dind.bin bs=1024 seek=268 status=none && test \"$(dd if=/data/dind.bin bs=1024 skip=268 count=1 status=none)\" = DIND_OK",
         "printf TIND_OK | dd of=/data/tind.bin bs=1024 seek=65804 status=none && test \"$(dd if=/data/tind.bin bs=1024 skip=65804 count=1 status=none)\" = TIND_OK",
         "printf TIND_RM | dd of=/data/tind-rm.bin bs=1024 seek=65804 status=none && rm /data/tind-rm.bin"],
    )
    if "mounted=true driver=bcm2835-sdhost mount=/data fs=ext2 part=2" not in out:
        raise RuntimeError(f"Legacy ext2 did not auto-mount:\n{out[-2500:]}")
    with card.open("rb") as source, volume.open("wb") as destination:
        source.seek(start)
        for _ in range(0, size, 1024 * 1024):
            destination.write(source.read(min(1024 * 1024, size - (source.tell() - start))))
    marker = subprocess.check_output(
        ["debugfs", "-R", "cat /block-smoke", volume], text=True, stderr=subprocess.PIPE
    )
    if marker != "legacy-ext2":
        raise RuntimeError("Legacy ext2 write did not reach the selected partition")
    marker = subprocess.check_output(
        ["debugfs", "-R", "cat /indexed/renamed", volume], text=True, stderr=subprocess.PIPE
    )
    if marker != "indexed-vm":
        raise RuntimeError("Indexed ext2 mutation did not persist")
    marker = subprocess.check_output(
        ["debugfs", "-R", "cat /dest/replace-me/hello", volume], text=True, stderr=subprocess.PIPE
    )
    if marker != "cross-parent-ok":
        raise RuntimeError("Cross-parent ext2 directory rename did not persist")
    dind_stat = subprocess.check_output(
        ["debugfs", "-R", "stat /dind.bin", volume], text=True, stderr=subprocess.PIPE
    )
    if "DIND" not in dind_stat:
        raise RuntimeError(f"Expected double-indirect block on /dind.bin:\n{dind_stat}")
    tind_stat = subprocess.check_output(
        ["debugfs", "-R", "stat /tind.bin", volume], text=True, stderr=subprocess.PIPE
    )
    if "TIND" not in tind_stat:
        raise RuntimeError(f"Expected triple-indirect block on /tind.bin:\n{tind_stat}")
    subprocess.run(["e2fsck", "-fn", volume], check=True, stdout=subprocess.DEVNULL)
    print("PASS [qemu]: ext2 auto-mount, indexed/indirect mutations, cross-parent directory renames and e2fsck")


def check_hatos_card(image: Path, dtb: Path, fixture: Path) -> None:
    root_list = fixture / "root.list"
    root_list.write_text("dir /etc 755 0 0\n")
    generation = fixture / "generation"
    generation.write_text("rust-block-smoke\n")
    card = fixture / "hatos-card.img"
    subprocess.run(
        [
            "cargo", "run", "--locked", "-p", "hatos-image", "--", "build",
            "--image", card, "--rootfs-list", root_list, "--data-layout", "config/data-layout",
            "--boot", f"generation={generation}",
        ],
        cwd=ROOT,
        check=True,
    )
    out = run_qemu_session(
        image,
        dtb,
        card,
        [
            "cat /proc/storage /proc/partitions",
            "test -b /dev/mmcblk0 && test -b /dev/mmcblk0p1 && test -b /dev/mmcblk0p2 "
            "&& test -b /dev/mmcblk0p3 && test -b /dev/mmcblk0p4",
            'test ! -e /dev/mmcblk0p5 && test -z "$(ls -A /data)"',
            'test "$(cat /sys/class/block/mmcblk0p2/dev)" = 179:2 && '
            'test "$(cat /sys/class/block/mmcblk0p2/size)" = 16777216 && '
            'test "$(cat /sys/class/block/mmcblk0p2/partition)" = 2',
            'test "$(dd if=/dev/mmcblk0p2 bs=1 skip=1144 count=10)" = hatos-root',
            'test "$(dd if=/dev/mmcblk0p2 bs=512 skip=16777215 count=2 | wc -c)" = 512',
            "if printf x > /dev/mmcblk0p2; then exit 1; fi",
        ],
        snapshot=True,
    )
    for expected in [
        "mounted=false driver=bcm2835-sdhost",
        "partitions=4 layout=hatos",
        " 179       2    8388608 mmcblk0p2",
    ]:
        if expected not in out:
            raise RuntimeError(f"Missing HATOS block status {expected!r}:\n{out[-2500:]}")
    print("PASS [qemu]: HATOS card exposes read-only block nodes and skips the legacy mount")


def run_qemu_check() -> int:
    image = ROOT / "build/rust-kernel/Image"
    dtb = ROOT / "build/rust-kernel/qemu-raspi3b.dtb"
    if not image.is_file() or not dtb.is_file():
        raise RuntimeError("Missing build/rust-kernel/Image or dtb; run just build-rust-kernel first")

    with tempfile.TemporaryDirectory(prefix="hatos-sd-") as tmp:
        sd_img = Path(tmp) / "sdcard.img"
        create_mbr_fat32_image(sd_img, size_mib=64)
        ext_img = Path(tmp) / "journaled.img"
        ext_start = add_ext_partition(sd_img, ext_img, "ext4")

        # Boot 1: verify SDHOST mount, write LFN file + subdir + multi-cluster file, rename/delete.
        out1 = run_qemu_session(
            image,
            dtb,
            sd_img,
            [
                "cat /proc/storage",
                "mkdir /data/persist-dir",
                "echo 'HATOS_SD_PERSIST_OK_42' > /data/persist-dir/long-filename-test.txt",
                "dd if=/bin/hatosctl of=/data/persist-dir/chunk.bin bs=4096 count=4 conv=fsync",
                "echo 'temp' > /data/ephemeral.tmp && mv /data/ephemeral.tmp /data/moved.tmp && rm /data/moved.tmp",
                "ls /data /data/persist-dir",
            ],
        )
        if "mounted=true driver=bcm2835-sdhost" not in out1 or "boot_safe_subdir=true" not in out1:
            raise RuntimeError(f"Expected boot-safe SDHOST mount in /proc/storage:\n{out1[-800:]}")

        if "sdhost: part2 is not a legacy ext2 volume (has_journal); trying FAT32" not in out1:
            raise RuntimeError(f"Expected journaled ext4 refusal:\n{out1[-2500:]}")

        # Boot 2 (fresh QEMU on same SD image): verify files survived full power-off & reboot.
        out2 = run_qemu_session(
            image,
            dtb,
            sd_img,
            [
                "cat /proc/storage",
                "cat /data/persist-dir/long-filename-test.txt",
                "wc -c /data/persist-dir/chunk.bin",
                "ls /data",
            ],
        )
        if "HATOS_SD_PERSIST_OK_42" not in out2:
            raise RuntimeError(f"Persisted file content missing after reboot:\n{out2[-800:]}")
        if "16384" not in out2:
            raise RuntimeError(f"Persisted 16 KiB multi-cluster file size mismatch:\n{out2[-800:]}")

        with sd_img.open("rb") as card, ext_img.open("rb") as original:
            card.seek(ext_start)
            while chunk := original.read(1024 * 1024):
                if card.read(len(chunk)) != chunk:
                    raise RuntimeError("Guest modified the journaled ext4 partition")

        # Optional host fsck.vfat check on the partition if dosfstools is installed.
        fsck = shutil.which("fsck.vfat") or shutil.which("fsck.fat")
        if fsck:
            part_img = Path(tmp) / "part1.img"
            with sd_img.open("rb") as src, part_img.open("wb") as dst:
                src.seek(2048 * 512)
                remaining = ext_start - src.tell()
                while remaining:
                    chunk = src.read(min(remaining, 1024 * 1024))
                    if not chunk:
                        raise RuntimeError("Truncated FAT32 partition")
                    dst.write(chunk)
                    remaining -= len(chunk)
            res = subprocess.run([fsck, "-n", str(part_img)], capture_output=True, text=True, check=False)
            if res.returncode != 0:
                raise RuntimeError(f"fsck.vfat reported issues:\n{res.stdout}\n{res.stderr}")
            print(f"[qemu-storage] fsck.vfat clean: {res.stdout.strip().splitlines()[-1]}")

        check_legacy_ext2_card(image, dtb, Path(tmp))
        check_hatos_card(image, dtb, Path(tmp))

    print("PASS [qemu]: journaled ext4 untouched across both boots")
    print("PASS [qemu]: BCM2835 SDHOST + MBR/FAT32 /data persisted LFN + 16 KiB multi-cluster files across reboot")
    return 0


def run_pi3_check(host: str, port: int, reboot_test: bool) -> int:
    keys = ROOT / "build/ssh"
    ssh_base = [
        "ssh",
        "-F",
        "/dev/null",
        "-p",
        str(port),
        "-i",
        str(keys / "id_ed25519"),
        "-o",
        "IdentitiesOnly=yes",
        "-o",
        "IdentityAgent=none",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=5",
        "-o",
        "HostKeyAlias=hatos",
        "-o",
        f"UserKnownHostsFile={keys / 'known_hosts'}",
        "-o",
        "StrictHostKeyChecking=yes",
        f"hatos@{host}",
    ]

    def ssh(cmd: str) -> str:
        res = subprocess.run([*ssh_base, cmd], capture_output=True, text=True, timeout=20, check=False)
        if res.returncode != 0:
            raise RuntimeError(f"SSH command failed ({cmd!r}, rc={res.returncode}): {res.stderr} {res.stdout}")
        return res.stdout

    storage = ssh("cat /proc/storage")
    print(f"[pi3-storage]\n{storage.strip()}")
    if "mounted=true driver=bcm2835-sdhost" not in storage:
        raise RuntimeError(f"SDHOST /data not mounted on Pi 3 B:\n{storage}")

    token = f"HATOS_PI3_PERSIST_{int(time.time())}"
    ssh(
        f"mkdir -p /data/smoke && "
        f"printf '%s\\n' '{token}' > /data/smoke/persist-check.txt && "
        f"dd if=/bin/hatosctl of=/data/smoke/blob.bin bs=4096 count=8"
    )
    readback = ssh("cat /data/smoke/persist-check.txt && wc -c /data/smoke/blob.bin")
    if token not in readback or "32768" not in readback:
        raise RuntimeError(f"Immediate SD readback failed:\n{readback}")

    if reboot_test:
        print("[pi3-storage] Rebooting Pi 3 B via deploy-pi3.py --ssh-reboot to verify persistence across real reboot...")
        subprocess.run(
            [
                sys.executable,
                str(ROOT / "scripts/deploy-pi3.py"),
                "--ssh-reboot",
                host,
                "--kernel",
                str(ROOT / "build/rust-kernel/Image-slim"),
                "--serve-dir",
                str(ROOT / "build/rust-kernel"),
                "--wait-marker",
                "unit=sshd.service",
            ],
            check=True,
            timeout=90,
        )
        # Wait for SSH to accept connections after reboot.
        deadline = time.monotonic() + 30.0
        while True:
            try:
                post = ssh("cat /data/smoke/persist-check.txt && wc -c /data/smoke/blob.bin")
                break
            except RuntimeError:
                if time.monotonic() > deadline:
                    raise
                time.sleep(0.5)
        if token not in post or "32768" not in post:
            raise RuntimeError(f"Post-reboot SD persistence verification failed:\n{post}")
        print(f"[pi3-storage] Post-reboot verified token={token} + 32768 B blob intact!")

    print(
        f"PASS [pi3 {host}]: BCM2835 SDHOST + FAT32 /data verified "
        f"(reboot_persistence={reboot_test}, token={token})"
    )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Smoke-test HATOS Rust kernel SDHOST /data storage")
    parser.add_argument("--target", choices=("qemu", "pi3"), default="qemu")
    parser.add_argument("--host", default="192.168.1.91")
    parser.add_argument("--port", type=int, default=22)
    parser.add_argument(
        "--reboot",
        action="store_true",
        help="On pi3, perform a real watchdog reboot + redeploy and verify /data survives",
    )
    args = parser.parse_args()
    if args.target == "qemu":
        return run_qemu_check()
    return run_pi3_check(args.host, args.port, args.reboot)


if __name__ == "__main__":
    raise SystemExit(main())
