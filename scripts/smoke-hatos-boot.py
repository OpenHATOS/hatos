#!/usr/bin/env python3
"""Boot hatos-boot on QEMU raspi3b and verify Phases 1-4 (EL1, MMU, SDHOST, MBR, ext4load, redundant saveenv, fdt, A/B trial consumption, watchdog fallback, autoboot, booti)."""
import hashlib
import os
import selectors
import shutil
import struct
import subprocess
import time
from pathlib import Path

os.chdir(Path(__file__).resolve().parent.parent)

BANNER = b"hatos-boot 0.1.0 (aarch64-rust)"
PROMPT = b"hatos-boot> "
SECTOR_SIZE = 512
SD_IMG = Path("build/hatos-boot-smoke-sd.img")
STAGING_DIR = Path("build/hatos-boot-smoke-stage")

# 130-byte ARM64 Linux Image: verifies [x0] == FDT_MAGIC (0xd00dfeed) and prints "BOOTI-OK\n" to PL011 (0x3f201000).
TEST_KERNEL_IMAGE = bytes.fromhex(
    "1000001400000000000008000000000000100000000000000a00000000000000"
    "00000000000000000000000000000000000000000000000041524d6400000000"
    "010040b902ba8152c2bfbd723f00026b01010054030082d203e4a7f2e4000010"
    "8514403865000034650000b9fdffff175f2003d5ffffff17424f4f54492d4f4b0a00"
)

EXT4_FEATURES = (
    "none,has_journal,ext_attr,filetype,extent,flex_bg,"
    "sparse_super,large_file,huge_file,dir_nlink,extra_isize,metadata_csum"
)


def make_ext4_slot(root_dir: Path, out_img: Path) -> bytes:
    subprocess.run(
        [
            "mke2fs",
            "-q",
            "-t",
            "ext4",
            "-b",
            "4096",
            "-I",
            "256",
            "-O",
            EXT4_FEATURES,
            "-J",
            "size=4",
            "-d",
            str(root_dir),
            str(out_img),
            "16M",
        ],
        check=True,
    )
    return out_img.read_bytes()


def make_fit_itb(kernel_bytes: bytes, out_itb: Path) -> bytes:
    digest = hashlib.sha256(kernel_bytes).digest()
    k_hex = " ".join(f"{b:02x}" for b in kernel_bytes)
    h_hex = " ".join(f"{b:02x}" for b in digest)
    its = (
        "/dts-v1/;\n"
        "/ {\n"
        '    description = "HATOS smoke FIT";\n'
        "    #address-cells = <1>;\n"
        "    images {\n"
        "        kernel-1 {\n"
        f"            data = [{k_hex}];\n"
        '            type = "kernel";\n'
        '            arch = "arm64";\n'
        "            load = <0x00080000>;\n"
        "            hash-1 {\n"
        '                algo = "sha256";\n'
        f"                value = [{h_hex}];\n"
        "            };\n"
        "        };\n"
        "    };\n"
        "    configurations {\n"
        '        default = "conf-1";\n'
        "        conf-1 {\n"
        '            kernel = "kernel-1";\n'
        "        };\n"
        "    };\n"
        "};\n"
    )
    its_path = out_itb.with_suffix(".its")
    its_path.write_text(its, encoding="utf-8")
    subprocess.run(["dtc", "-q", "-I", "dts", "-O", "dtb", "-o", str(out_itb), str(its_path)], check=True)
    return out_itb.read_bytes()


def build_disposable_sd_image() -> None:
    """Build a 128 MiB raw MBR SD image with p1=FAT32, p2=ext4 (slot A + FIT), p3=ext4 (slot B)."""
    if STAGING_DIR.exists():
        shutil.rmtree(STAGING_DIR)
    slot_a_root = STAGING_DIR / "slot-a"
    slot_b_root = STAGING_DIR / "slot-b"
    (slot_a_root / "boot").mkdir(parents=True)
    (slot_b_root / "boot").mkdir(parents=True)

    # 0xdeadbeef little-endian = ef be ad de
    (slot_a_root / "boot" / "payload.bin").write_bytes(b"\xef\xbe\xad\xdeHATOS-EXT4-OK")
    (slot_a_root / "boot" / "Image").write_bytes(TEST_KERNEL_IMAGE)
    (slot_b_root / "boot" / "Image").write_bytes(TEST_KERNEL_IMAGE)

    valid_itb = make_fit_itb(TEST_KERNEL_IMAGE, STAGING_DIR / "kernel.itb")
    (slot_a_root / "boot" / "kernel.itb").write_bytes(valid_itb)
    tampered = bytearray(valid_itb)
    pos = tampered.find(TEST_KERNEL_IMAGE)
    tampered[pos + 8] ^= 0x01
    (slot_a_root / "boot" / "tampered.itb").write_bytes(bytes(tampered))

    p1_path = STAGING_DIR / "p1.vfat"
    with p1_path.open("wb") as f:
        f.truncate(34 * 1024 * 1024)
    subprocess.run(["mkfs.vfat", "-F", "32", str(p1_path)], check=True, stdout=subprocess.DEVNULL)

    p1_bytes = p1_path.read_bytes()
    p2_bytes = make_ext4_slot(slot_a_root, STAGING_DIR / "p2.ext4")
    p3_bytes = make_ext4_slot(slot_b_root, STAGING_DIR / "p3.ext4")
    shutil.rmtree(STAGING_DIR)

    p1_start = 2048
    p1_sectors = len(p1_bytes) // SECTOR_SIZE
    p2_start = p1_start + p1_sectors
    p2_sectors = len(p2_bytes) // SECTOR_SIZE
    p3_start = p2_start + p2_sectors
    p3_sectors = len(p3_bytes) // SECTOR_SIZE

    # QEMU raspi3b SD card requires a power-of-two image size (128 MiB).
    total_size = 128 * 1024 * 1024
    mbr = bytearray(SECTOR_SIZE)
    struct.pack_into("<B3xB3xII", mbr, 446, 0, 0x0C, p1_start, p1_sectors)
    struct.pack_into("<B3xB3xII", mbr, 462, 0, 0x83, p2_start, p2_sectors)
    struct.pack_into("<B3xB3xII", mbr, 478, 0, 0x83, p3_start, p3_sectors)
    mbr[510] = 0x55
    mbr[511] = 0xAA

    with SD_IMG.open("wb") as img:
        img.truncate(total_size)
        img.seek(0)
        img.write(mbr)
        img.seek(p1_start * SECTOR_SIZE)
        img.write(p1_bytes)
        img.seek(p2_start * SECTOR_SIZE)
        img.write(p2_bytes)
        img.seek(p3_start * SECTOR_SIZE)
        img.write(p3_bytes)


build_disposable_sd_image()

args = [
    "qemu-system-aarch64",
    "-M", "raspi3b",
    "-m", "1G",
    "-smp", "4",
    "-kernel", "build/rust-kernel/hatos-boot.img",
    "-dtb", "build/rust-kernel/qemu-raspi3b.dtb",
    "-drive", f"file={SD_IMG},if=sd,format=raw",
    "-display", "none",
    "-serial", "stdio",
    "-monitor", "none",
]

p = subprocess.Popen(
    args,
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.STDOUT,
)
s = selectors.DefaultSelector()
s.register(p.stdout, selectors.EVENT_READ)
log = b""

# Boot 1: verify Phases 1-3 commands, then stage a trial boot of slot B with autoboot enabled.
# `boot` consumes the trial into the Redundant copy, loads slot B, arms the watchdog (which resets QEMU),
# and Boot 2 automatically boots confirmed slot A via autoboot -> booti -> BOOTI-OK.
boot1_cmds = (
    b"bdinfo\n"
    b"mmc info\n"
    b"mmc part\n"
    b"ext4load mmc 0:2 0x00200000 /boot/payload.bin\n"
    b"md.l 0x00200000 1\n"
    b"printenv filesize\n"
    b"ext4load mmc 0:2 0x01000000 /boot/tampered.itb\n"
    b"bootm 0x01000000\n"
    b"fdt set /chosen bootargs 'console=ttyAMA0,115200 hatos.root=LABEL=hatos-root-b'\n"
    b"fdt print /chosen bootargs\n"
    b"setenv hatos_confirmed_slot a\n"
    b"setenv hatos_trial_slot b\n"
    b"setenv hatos_trial_left 1\n"
    b"setenv hatos_autoboot 1\n"
    b"setenv bootdelay 0\n"
    b"saveenv\n"
    b"boot\n"
)

required = [
    BANNER,
    b"EL1 mmu=on",
    b"model       = Raspberry Pi 3 Model B",
    b"part 1: type=0x0c",
    b"part 2: type=0x83",
    b"part 3: type=0x83",
    b"17 bytes read (0x200000)",
    b"00200000: deadbeef",
    b"filesize=11",
    b"bootm: FIT verification failed: HashMismatch",
    b'/chosen/bootargs = "console=ttyAMA0,115200 hatos.root=LABEL=hatos-root-b"',
    b"saveenv: wrote Primary copy (flags=1)",
    b"boot: trial slot b consumed (saved Some(Redundant) copy, flags=2)",
    b"boot: loaded slot b (130 bytes from /boot/Image)",
    b"boot: arming watchdog for 9000 ms (589824 ticks)",
    b"Env:   loaded Some(Redundant) copy (flags=2)",
    b"boot: loaded slot a (130 bytes from /boot/Image)",
    b"Starting kernel at 0x00080000",
    b"BOOTI-OK",
]

sent_boot1 = False
passed = False

try:
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        for key, _ in s.select(0.25):
            chunk = os.read(key.fileobj.fileno(), 65536)
            if not chunk:
                raise RuntimeError("QEMU exited before hatos-boot verification completed")
            log += chunk
            if not sent_boot1 and PROMPT in log:
                p.stdin.write(boot1_cmds)
                p.stdin.flush()
                sent_boot1 = True
            if sent_boot1 and log.count(BANNER) >= 2 and all(token in log for token in required):
                passed = True
                Path("build/hatos-boot-smoke.log").write_bytes(log)
                break
    if not passed:
        raise RuntimeError("hatos-boot A/B smoke test timed out")
finally:
    p.terminate()
    try:
        p.wait(timeout=5)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait()
    Path("build/hatos-boot-smoke.log").write_bytes(log)
    if not passed:
        print(log.decode(errors="replace")[-6000:])

# Second quick QEMU pass: boot a valid SHA-256-verified FIT (.itb) image via `bootm`.
# Zero out MMC env copies first so hatos-boot enters the prompt directly.
with SD_IMG.open("r+b") as img:
    img.seek(0x20000)
    img.write(b"\x00" * 16384)
    img.seek(0x80000)
    img.write(b"\x00" * 16384)

p2 = subprocess.Popen(
    args,
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.STDOUT,
)
s2 = selectors.DefaultSelector()
s2.register(p2.stdout, selectors.EVENT_READ)
fit_log = b""
fit_sent = False
fit_passed = False
fit_required = [
    b"bootm: FIT sha256 verified (130 bytes -> 0x00080000)",
    b"Starting kernel at 0x00080000",
    b"BOOTI-OK",
]

try:
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        for key, _ in s2.select(0.25):
            chunk = os.read(key.fileobj.fileno(), 65536)
            if not chunk:
                raise RuntimeError("QEMU exited before FIT bootm verification completed")
            fit_log += chunk
            if not fit_sent and PROMPT in fit_log:
                p2.stdin.write(
                    b"ext4load mmc 0:2 0x01000000 /boot/kernel.itb\n"
                    b"bootm 0x01000000\n"
                )
                p2.stdin.flush()
                fit_sent = True
            if fit_sent and all(token in fit_log for token in fit_required):
                fit_passed = True
                print(
                    "PASS: hatos-boot Phases 1-5 verified in QEMU "
                    "(EL1, MMU, SDHOST, MBR, ext4load, fdt, A/B wdt rollback, FIT sha256 bootm)"
                )
                raise SystemExit(0)
    raise RuntimeError("hatos-boot FIT bootm smoke test timed out")
finally:
    p2.terminate()
    try:
        p2.wait(timeout=5)
    except subprocess.TimeoutExpired:
        p2.kill()
        p2.wait()
    if not fit_passed:
        print(fit_log.decode(errors="replace")[-6000:])
