#!/usr/bin/env python3
"""End-to-end A/B update check on QEMU raspi3b: real HATOS kernel, `hatos-boot`, `ab1` card.

Boots the card built by `HATOS_PI_LAYOUT=ab1 just sd-image-pi` through `hatos-boot`
into slot A, then drives `hatosctl update` over SSH:

1. `update status` reports slot A running and confirmed.
2. A truncated bundle and a bundle with a corrupted signature are rejected.
3. A valid signed bundle streamed over SSH stdin is written to slot B; after the
   guest stops, the on-card bytes of slot B equal the signed slot image.
4. `update trial` reboots into slot B; QEMU resets the machine as soon as the
   selector arms the watchdog (as in `smoke-boot`), so the card falls back to
   confirmed slot A and `update status` reports it.

A healthy trial, confirmation and the real watchdog window need the Pi 3 B bench.
"""
import hashlib
import os
import socket
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
os.chdir(ROOT)
WORK = ROOT / "build/fixtures/smoke-ab-update"
SOURCE = Path(os.environ.get("HATOS_SD_IMAGE", "build/hatos-sd-ab1.img"))
CARD = WORK / "card.img"
BOOT_IMG = ROOT / "build/rust-kernel/hatos-boot.img"
DTB = ROOT / "build/rust-kernel/qemu-raspi3b.dtb"
KERNEL = ROOT / "build/rust-kernel/Image"
KEY = Path(os.environ.get("HATOS_UPDATE_SIGNING_KEY", "build/update-keys/update.key"))
SSH_KEY = ROOT / "build/ssh/id_ed25519"
TOOL = ["cargo", "run", "--locked", "--quiet", "--release", "-p", "hatos-image", "--"]


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        while block := handle.read(1 << 20):
            digest.update(block)
    return digest.hexdigest()


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Guest:
    def __init__(self):
        self.port = free_port()
        self.log = open(WORK / "serial.log", "ab")
        self.process = subprocess.Popen(
            ["qemu-system-aarch64", "-M", "raspi3b", "-m", "1G", "-smp", "4",
             "-kernel", str(BOOT_IMG), "-dtb", str(DTB),
             "-drive", f"file={CARD},if=sd,format=raw",
             "-device", "usb-net,netdev=net0,mac=52:54:00:12:34:56",
             "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{self.port}-10.0.2.15:22",
             "-display", "none", "-serial", "stdio", "-monitor", "none"],
            stdin=subprocess.PIPE, stdout=self.log, stderr=subprocess.STDOUT)

    def headless(self):
        """Stop autoboot and store a multi-user target (the compositor is not needed here)."""
        time.sleep(0.8)
        for line in (b" ", b"setenv hatos_bootargs_extra hatos.target=multi-user.target\r",
                     b"saveenv\r", b"boot\r"):
            self.process.stdin.write(line)
            self.process.stdin.flush()
            time.sleep(1.0)

    def ssh(self, command, *, stdin=None, timeout=300):
        argv = ["ssh", "-F", "/dev/null", "-p", str(self.port), "-i", str(SSH_KEY),
                "-o", "IdentitiesOnly=yes", "-o", "IdentityAgent=none", "-o", "BatchMode=yes", "-o", "LogLevel=ERROR",
                "-o", "ConnectTimeout=240", "-o", "StrictHostKeyChecking=no",
                "-o", "UserKnownHostsFile=/dev/null", "hatos@127.0.0.1", command]
        return subprocess.run(argv, stdin=stdin, capture_output=True, text=True, timeout=timeout)

    def wait_ssh(self, timeout=600):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise RuntimeError("QEMU exited while waiting for SSH")
            try:
                result = self.ssh("/bin/hatosctl update status", timeout=280)
            except subprocess.TimeoutExpired:
                continue
            if result.returncode == 0:
                return result.stdout
            time.sleep(1)
        raise RuntimeError("guest SSH readiness timeout")

    def serial_text(self):
        self.log.flush()
        return (WORK / "serial.log").read_bytes().decode("utf-8", "replace")

    def stop(self):
        self.process.kill()
        self.process.wait()
        self.log.close()


def slot_bytes(part):
    out = WORK / f"p{part}.img"
    subprocess.run([*TOOL, "extract", "--image", str(CARD), "--part", str(part), "--out", str(out)],
                   check=True)
    return out


def minimized(source, target):
    """Shrink an ext4 image to its smallest size (a release needs no free space to write)."""
    subprocess.run(["cp", "--sparse=always", str(source), str(target)], check=True)
    subprocess.run(["e2fsck", "-f", "-y", str(target)], stdout=subprocess.DEVNULL, check=False)
    subprocess.run(["resize2fs", "-M", str(target)], stdout=subprocess.DEVNULL, check=True)
    header = subprocess.run(["dumpe2fs", "-h", str(target)], capture_output=True, text=True,
                            check=True).stdout
    fields = dict(line.split(":", 1) for line in header.splitlines() if ":" in line)
    size = int(fields["Block count"]) * int(fields["Block size"])
    os.truncate(target, size)
    return size


def head_sha256(path, length):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        remaining = length
        while remaining:
            block = handle.read(min(1 << 20, remaining))
            digest.update(block)
            remaining -= len(block)
    return digest.hexdigest()


def check(condition, message):
    print(("ok: " if condition else "FAIL: ") + message, flush=True)
    if not condition:
        raise SystemExit(1)


def confirmed_a(status):
    fields = dict(line.split(":", 1) for line in status.splitlines() if ":" in line)
    return all(fields.get(name, "").strip() == "a" for name in ("running", "confirmed"))


def main():
    for needed in (SOURCE, BOOT_IMG, DTB, KERNEL, KEY, SSH_KEY):
        if not Path(needed).is_file():
            sys.exit(f"missing {needed}; build the ab1 image first (see docs/storage.md)")
    WORK.mkdir(parents=True, exist_ok=True)
    (WORK / "serial.log").write_bytes(b"")
    subprocess.run(["cp", "--sparse=always", str(SOURCE), str(CARD)], check=True)

    # Release: the slot image of slot B, signed with the development key.
    slot_image = WORK / "slot-min.img"
    image_len = minimized(slot_bytes(3), slot_image)
    print(f"release slot image: {image_len} bytes", flush=True)
    bundle = WORK / "release.hrel"
    # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args -- smoke test invokes fixed TOOL subcommand without a shell
    subprocess.run([*TOOL, "release", "build", "--root-image", str(slot_image), "--kernel", str(KERNEL),
                    "--key", str(KEY), "--out", str(bundle), "--version", "0.0.1-smoke",
                    "--generation", "1"], check=True)
    data = bundle.read_bytes()
    truncated = WORK / "truncated.hrel"
    truncated.write_bytes(data[: len(data) // 2])
    flipped = bytearray(data)
    manifest_len = int.from_bytes(flipped[9:13], "little")
    flipped[13 + manifest_len + 3] ^= 0xFF  # inside the 64-byte signature
    badsig = WORK / "badsig.hrel"
    badsig.write_bytes(flipped)
    before = sha256(slot_image)

    guest = Guest()
    try:
        guest.headless()
        status = guest.wait_ssh()
        print(status, flush=True)
        check(confirmed_a(status), "slot A is running and confirmed")
        for name, path in (("truncated", truncated), ("bad-signature", badsig)):
            with open(path, "rb") as handle:
                result = guest.ssh("/bin/hatosctl update stage -", stdin=handle, timeout=600)
            check(result.returncode != 0, f"{name} bundle is rejected: {result.stderr.strip()[-300:]!r}")
        with open(bundle, "rb") as handle:
            result = guest.ssh("/bin/hatosctl update stage -", stdin=handle, timeout=900)
        check(result.returncode == 0, f"valid bundle staged: rc={result.returncode} out={result.stdout.strip()[-300:]!r} err={result.stderr.strip()[-400:]!r}")
        print(guest.ssh("/bin/hatosctl update status").stdout, flush=True)
        guest.ssh("/bin/sync")
        trial = guest.ssh("/bin/hatosctl update trial", timeout=30)
        print("trial:", trial.stdout.strip(), trial.stderr.strip(), flush=True)
        # QEMU resets as the selector arms the watchdog: expect slot b loaded, then slot a again.
        deadline = time.monotonic() + 240
        while time.monotonic() < deadline:
            text = guest.serial_text()
            if "loaded slot b" in text and text.count("loaded slot a") >= 2:
                break
            time.sleep(2)
        text = guest.serial_text()
        check("loaded slot b" in text, "selector loaded the trial slot B")
        check(text.count("loaded slot a") >= 2, "reset returned to the confirmed slot A")
        status = guest.wait_ssh()
        print(status, flush=True)
        check(confirmed_a(status) and "failed: never confirmed" in status,
              "slot A resumed after the unconfirmed slot B trial")
    finally:
        guest.stop()

    check(head_sha256(slot_bytes(3), image_len) == before,
          "slot B on the card starts with the signed slot image, byte for byte")
    print("PASS: A/B update (QEMU: stage, reject bad bundles, trial fallback).", flush=True)


if __name__ == "__main__":
    main()
