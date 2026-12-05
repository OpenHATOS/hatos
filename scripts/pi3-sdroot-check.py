#!/usr/bin/env python3
"""Verify two physical Pi 3 B SD-root boots over UART and Ethernet."""
import argparse
import hashlib
import importlib.util
from ipaddress import IPv4Address
import os
from pathlib import Path
import re
import secrets
import subprocess
import tempfile
import time
import tomllib

ROOT = Path(__file__).resolve().parents[1]
DEPLOY = ROOT / "scripts/deploy-pi3.py"
spec = importlib.util.spec_from_file_location("deploy_pi3", DEPLOY)
deploy = importlib.util.module_from_spec(spec)
spec.loader.exec_module(deploy)
BOOT_TIMEOUT = 60.0
SSH_TIMEOUT = 120.0
SSH_COMMAND_TIMEOUT = 25


def snapshot(path, generation):
    payload = path.read_bytes()
    tags = set(re.findall(rb"hatos\.generation=([0-9a-f]{32})(?![0-9a-f])", payload))
    if tags != {generation.encode("ascii")}:
        raise ValueError(
            f"{path} generation {sorted(tags)} does not match card generation {generation}"
        )
    print(f"UART payload {len(payload)} bytes, SHA256 {hashlib.sha256(payload).hexdigest()}")
    return payload


def wait_boot(io, number, deadline, generation, payload, baud):
    if payload is not None:
        try:
            deploy.wait_and_sync(io, max(0.0, deadline - time.monotonic()))
        except deploy.PromptTimeout as error:
            raise RuntimeError(f"uartboot boot {number}: {error}") from error
        deploy.upload_and_go(io, payload, "Image-sdroot", None, baud)
        # The 60-second prompt deadline excludes the serial payload transfer.
        deadline = time.monotonic() + BOOT_TIMEOUT
    log = bytearray()
    for marker in (f"HATOS generation {generation}".encode(), b"HATOS PID 1 running from switched root"):
        try:
            log.extend(io.read_until(marker, timeout_s=max(0.0, deadline - time.monotonic()), echo=True))
        except TimeoutError as error:
            raise RuntimeError(f"boot {number}: missing {marker.decode()}") from error
    if b"sdhost: mounted /data (ext2" in log:
        raise RuntimeError("legacy ext2 data mount appeared during SD root boot")


def ssh(host, command, *, check=True, timeout=SSH_COMMAND_TIMEOUT):
    return subprocess.run(
        ["ssh", "-F", "/dev/null", "-o", "BatchMode=yes", "-o", "ConnectTimeout=4",
         "-i", str(ROOT / "build/ssh/id_ed25519"), "-o", "IdentitiesOnly=yes",
         "-o", "HostKeyAlias=hatos", "-o", f"UserKnownHostsFile={ROOT / 'build/ssh/known_hosts'}",
         "-o", "StrictHostKeyChecking=yes", "--", f"hatos@{host}", command],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=check, timeout=timeout,
    )


def wait_ssh(host):
    deadline = time.monotonic() + SSH_TIMEOUT
    last_error = ""
    while (remaining := deadline - time.monotonic()) > 0:
        try:
            result = ssh(host, "/bin/true", check=False,
                         timeout=min(SSH_COMMAND_TIMEOUT, remaining))
            if result.returncode == 0:
                return
            last_error = result.stderr.strip()
        except subprocess.TimeoutExpired:
            last_error = "SSH attempt timed out"
        time.sleep(min(2, max(0.0, deadline - time.monotonic())))
    raise RuntimeError(f"SSH to {host} did not answer within {SSH_TIMEOUT:g} s: {last_error}")


def check_mounts(mountinfo, swaps):
    mounts = {}
    for line in mountinfo.splitlines():
        head, separator, tail = line.partition(" - ")
        fields = head.split()
        if separator and len(fields) >= 6 and tail.split():
            mounts[fields[4]] = (fields[2], fields[5].split(","), tail.split()[0])
    root = mounts.get("/")
    if root is None or root[0] != "179:2" or "ro" not in root[1] or root[2] != "ext4":
        raise RuntimeError(f"expected a read-only mmcblk0p2 ext4 root, found {root}")
    for path in ("/data", "/home", "/var", "/usr/local", "/etc/local"):
        mount = mounts.get(path)
        if mount is None or mount[0] != "179:4" or "rw" not in mount[1] or mount[2] != "ext4":
            raise RuntimeError(f"expected {path} on writable mmcblk0p4 ext4, found {mount}")
    if not any(line.split()[:1] == ["/dev/mmcblk0p3"] for line in swaps.splitlines()):
        raise RuntimeError("the Pi has not activated swap on mmcblk0p3")


def check_guest(host):
    check_mounts(ssh(host, "/bin/cat /proc/self/mountinfo").stdout,
                 ssh(host, "/bin/cat /proc/swaps").stdout)


def request_shutdown(host, verb):
    try:
        result = ssh(host, f"/bin/hatosctl {verb}", check=False)
    except subprocess.TimeoutExpired:
        # The serial marker or the next boot must confirm the request.
        return
    if result.returncode not in (0, 255):
        raise RuntimeError(f"Pi {verb} failed: {result.stderr.strip()}")


def run(io, args, generation, payload):
    deadline = time.monotonic() + BOOT_TIMEOUT
    subprocess.run(["just", "powercycle-pi3"], cwd=ROOT, check=True, timeout=25)
    wait_boot(io, 1, deadline, generation, payload, args.baud)
    wait_ssh(args.host)
    check_guest(args.host)
    if args.hdmi:
        capture = tempfile.mkdtemp(prefix="hatos-pi-sdroot-")
        try:
            result = subprocess.run(
                ["bash", ROOT / ".agents/skills/hatos-hardware-bench/scripts/bench.sh", "hdmi"],
                cwd=ROOT, env={**os.environ, "BENCH_OUT": capture}, check=False, timeout=25,
            )
            if result.returncode == 0:
                print(f"HDMI capture: {capture}/hdmi.png")
            else:
                print(f"HDMI capture exited {result.returncode}")
        except (OSError, subprocess.TimeoutExpired) as error:
            print(f"HDMI capture unavailable: {error}")
    token = secrets.token_hex(16)
    marker = f"/root/.hatos-sdroot-check-{token}"
    scratch = marker + ".source"
    ssh(args.host, f"/bin/printf %s {token} > {scratch}")
    ssh(args.host, f"/bin/dd if={scratch} of={marker} conv=fsync status=none")
    deadline = time.monotonic() + BOOT_TIMEOUT
    request_shutdown(args.host, "reboot")
    wait_boot(io, 2, deadline, generation, payload, args.baud)
    wait_ssh(args.host)
    check_guest(args.host)
    if ssh(args.host, f"/bin/cat {marker}").stdout.strip() != token:
        raise RuntimeError("the Pi's persistent marker did not survive reboot")
    ssh(args.host, f"/bin/rm -f {marker} {scratch}")
    request_shutdown(args.host, "poweroff")
    io.read_until(b"HATOS storage teardown (userspace): clean", timeout_s=60, echo=True)
    io.read_until(b"HATOS-kernel: powering off", timeout_s=20, echo=True)
    print("PASS: Pi 3 B SD root, data binds, swap, persistent reboot, and clean poweroff")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    state = Path(os.environ.get("XDG_STATE_HOME") or Path.home() / ".local/state")
    card = "usb-Generic_MassStorageClass_000000001538-0:1"
    parser.add_argument("--host", type=IPv4Address, default="192.168.1.91")
    parser.add_argument("--baud", type=int, default=921600)
    variant = parser.add_mutually_exclusive_group()
    variant.add_argument("--uartboot", action="store_true")
    variant.add_argument("--hdmi", action="store_true")
    args = parser.parse_args()
    record = state / f"hatos/cards/{card}.toml"
    generation = tomllib.loads(record.read_text())["generation"]
    if not isinstance(generation, str) or not re.fullmatch("[0-9a-f]{32}", generation):
        parser.error("the record does not contain a physical Pi build generation")
    payload = snapshot(ROOT / "build/rust-kernel/Image-sdroot", generation) if args.uartboot else None
    fd = os.open(deploy.DEFAULT_PORT, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    try:
        io = deploy.Transport(fd, fd, is_tty=True)
        io.set_baud(115200)
        io.drain()
        run(io, args, generation, payload)
    finally:
        os.close(fd)


if __name__ == "__main__":
    main()
