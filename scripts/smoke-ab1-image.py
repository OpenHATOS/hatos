#!/usr/bin/env python3
"""Boot a hatos-image A/B card through hatos-boot on QEMU raspi3b.

The card is built by the real `hatos-image build --layout ab1` (MBR, FAT boot,
two ext4 slots, data partition, initial redundant boot environment). Both slots
hold a 130-byte test kernel as /boot/Image that prints BOOTI-OK, so the smoke
checks the image and the selector rather than the HATOS kernel. For ab1:

1. Autoboot with the initial environment boots confirmed slot A.
2. A serial trial of slot B (`setenv` + `saveenv`) loads slot B, consumes the
   trial and arms the watchdog; the unconfirmed reset returns to confirmed
   slot A. (In QEMU the reset follows the arming before the test kernel prints,
   as in `smoke-hatos-boot.py`, so BOOTI-OK of slot B is not observed.)

For ab2, QEMU loads the same selector directly with the bank role in the
emulated command line. This tests the logical roots and durable bootstrap
decision. The VideoCore firmware partition switch requires the physical Pi.
"""
import argparse
import os
import selectors
import shutil
import subprocess
import time
from pathlib import Path

os.chdir(Path(__file__).resolve().parent.parent)

BANNER = b"hatos-boot 0.1.0 (aarch64-rust)"
PROMPT = b"hatos-boot> "
WORK = Path("build/fixtures/smoke-ab1")
IMAGE = WORK / "ab1.img"
BOOT_IMG = Path("build/rust-kernel/hatos-boot.img")
DTB = Path("build/rust-kernel/qemu-raspi3b.dtb")

# 130-byte ARM64 Linux Image: checks [x0] == FDT_MAGIC and prints "BOOTI-OK\n" to the PL011.
TEST_KERNEL_IMAGE = bytes.fromhex(
    "1000001400000000000008000000000000100000000000000a00000000000000"
    "00000000000000000000000000000000000000000000000041524d6400000000"
    "010040b902ba8152c2bfbd723f00026b01010054030082d203e4a7f2e4000010"
    "8514403865000034650000b9fdffff175f2003d5ffffff17424f4f54492d4f4b0a00"
)


def build_image(layout: str) -> None:
    if WORK.exists():
        shutil.rmtree(WORK)
    WORK.mkdir(parents=True)
    (WORK / "root.list").write_text("dir /etc 755 0 0\n")
    (WORK / "data-layout").write_text("version 1\n")
    (WORK / "generation").write_text("ab1-smoke\n")
    (WORK / "slot-Image").write_bytes(TEST_KERNEL_IMAGE)
    (WORK / "trusted.pub").write_bytes(b"0" * 32)
    command = [
        "cargo", "run", "--locked", "--quiet", "-p", "hatos-image", "--", "build",
        "--image", str(IMAGE), "--rootfs-list", str(WORK / "root.list"),
        "--data-layout", str(WORK / "data-layout"),
        "--layout", layout, "--slot-kernel", str(WORK / "slot-Image"),
        "--update-key", str(WORK / "trusted.pub"),
        "--boot", f"generation={WORK / 'generation'}",
        "--boot", f"kernel8.img={BOOT_IMG}",
    ]
    for name in ("bootcode.bin", "start.elf", "fixup.dat", "bcm2710-rpi-3-b.dtb",
                 "overlays/disable-bt.dtbo", "config.txt"):
        source = WORK / name.replace("/", "_")
        source.write_text(f"smoke {name}\n")
        command += ["--boot", f"{name}={source}"]
    subprocess.run(command, check=True)


def qemu_args(role=None) -> list[str]:
    args = [
        "qemu-system-aarch64", "-M", "raspi3b", "-m", "1G", "-smp", "4",
        "-kernel", str(BOOT_IMG), "-dtb", str(DTB),
        "-drive", f"file={IMAGE},if=sd,format=raw",
        "-display", "none", "-serial", "stdio", "-monitor", "none",
    ]
    if role:
        args.extend(("-append", f"hatos.firmware={role}"))
    return args


def run(name, required, timeout, *, interrupt=None, banners=1, role=None):
    """Start QEMU, optionally interrupt autoboot and send `interrupt`, wait for `required`."""
    process = subprocess.Popen(qemu_args(role), stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                               stderr=subprocess.STDOUT)
    selector = selectors.DefaultSelector()
    selector.register(process.stdout, selectors.EVENT_READ)
    log = b""
    interrupted = False
    typed = False
    started = time.monotonic()
    try:
        while time.monotonic() - started < timeout:
            for key, _ in selector.select(0.25):
                chunk = os.read(key.fileobj.fileno(), 65536)
                if not chunk:
                    raise RuntimeError(f"{name}: QEMU exited early")
                log += chunk
                if interrupt and not interrupted and b"Hit any key to stop autoboot" in log:
                    process.stdin.write(b"\n")
                    process.stdin.flush()
                    interrupted = True
                if interrupt and interrupted and not typed and PROMPT in log:
                    process.stdin.write(interrupt)
                    process.stdin.flush()
                    typed = True
            if log.count(BANNER) >= banners and all(token in log for token in required):
                return log
        missing = [token for token in required if token not in log]
        raise RuntimeError(f"{name}: timed out; missing {missing}\n{log.decode(errors='replace')[-4000:]}")
    finally:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        Path("build").mkdir(exist_ok=True)
        (WORK / f"{name}.log").write_bytes(log)


def smoke_ab2():
    run("bank-a", [
        b"firmware bank a loaded paired root kernel",
        b"BOOTI-OK",
    ], 30, role="a")
    run("bootstrap-fallback", [
        b"boot: bootstrap routing to firmware bank b",
        b"Env:   loaded Some(Primary) copy (flags=3)",
        b"boot: bootstrap routing to firmware bank a",
    ], 30, banners=2, role="bootstrap", interrupt=(
        b"setenv hatos_trial_slot b\n"
        b"setenv hatos_trial_left 1\n"
        b"saveenv\n"
        b"boot\n"
    ))
    run("bank-b", [
        b"firmware bank b loaded paired root kernel",
        b"BOOTI-OK",
    ], 30, role="b", interrupt=(
        b"setenv hatos_confirmed_slot b\n"
        b"saveenv\n"
        b"boot\n"
    ))
    print("PASS: ab2 boots both logical roots and returns to the confirmed routing after a consumed trial")


def main() -> int:
    global WORK, IMAGE
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--layout", choices=("ab1", "ab2"), default="ab1")
    layout = parser.parse_args().layout
    WORK = Path("build/fixtures") / f"smoke-{layout}"
    IMAGE = WORK / f"{layout}.img"
    for needed in (BOOT_IMG, DTB):
        if not needed.is_file():
            raise SystemExit(f"Missing {needed}; run just build-boot")
    build_image(layout)
    if layout == "ab2":
        smoke_ab2()
        return 0

    run("slot-a", [
        b"Env:   loaded Some(Primary) copy (flags=1)",
        b"boot: loaded slot a (130 bytes from /boot/Image)",
        b"Starting kernel at 0x00080000",
        b"BOOTI-OK",
    ], 30)

    run("slot-b", [
        b"autoboot stopped",
        b"saveenv: wrote Redundant copy (flags=2)",
        b"boot: trial slot b consumed",
        b"boot: loaded slot b (130 bytes from /boot/Image)",
        # The 9 s watchdog resets the unconfirmed trial; the next boot is slot A again.
        b"Env:   loaded Some(Primary) copy (flags=3)",
        b"boot: loaded slot a (130 bytes from /boot/Image)",
        b"BOOTI-OK",
    ], 60, banners=2, interrupt=(
        b"setenv hatos_trial_slot b\n"
        b"setenv hatos_trial_left 1\n"
        b"saveenv\n"
        b"boot\n"
    ))
    print("PASS: ab1 image boots slot A by autoboot, slot B as a trial, and rolls back to slot A")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
