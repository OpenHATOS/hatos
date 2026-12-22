#!/usr/bin/env python3
"""SSH remote-command smoke for the x86-64 COSMIC VM (#597, #602).

Boots build/x86-cosmic/boot-data.efi (built with HATOS_X86_RUST_DATA=1) on a fresh data
volume with user-mode networking and the guest's SSH port forwarded to the host's loopback.
Once init starts hatos-sshd it runs `uname -a` and pipes a 512 KiB binary payload over stdin
into `sum -s` with the build's SSH key, checking the exit status, output, and checksum. The
mini PC's `brush` crashed on every remote command (#597) and x86 `EPOLLET` stalled stdin
pipes past 128 KiB (#602), so this is the regression check for both paths.

Needs QEMU with KVM, OVMF, mkfs.fat, mtools and the image above. `just smoke-x86-ssh`
builds the image first.
"""

from __future__ import annotations

import argparse
import importlib.util
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPTS = ROOT / "scripts"
sys.path.insert(0, str(SCRIPTS))  # hatos-x86-rust-desktop.py imports hatos_launch.
KERNEL = ROOT / "build/x86-cosmic/boot-data.efi"
KEY = ROOT / "build/x86-linux/ssh/id_ed25519"
DATA_LAYOUT = ROOT / "config/data-layout"
SSH_PORT = 2230
STARTED = "starting /bin/hatos-sshd"


def load_launcher():
    spec = importlib.util.spec_from_file_location("hatos_x86_rust_desktop", SCRIPTS / "hatos-x86-rust-desktop.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def ssh_command(known_hosts: Path, *remote: str) -> list[str]:
    return [
        "ssh", "-F", "/dev/null", "-i", str(KEY), "-o", "IdentitiesOnly=yes", "-o", "IdentityAgent=none",
        "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=no", "-o", f"UserKnownHostsFile={known_hosts}",
        "-o", "LogLevel=ERROR", "-o", "ConnectTimeout=8", "-p", str(SSH_PORT), "hatos@127.0.0.1", *remote,
    ]


def sysv_sum(data: bytes) -> str:
    total = sum(data)
    folded = (total & 0xFFFF) + ((total & 0xFFFFFFFF) >> 16)
    folded = (folded & 0xFFFF) + (folded >> 16)
    blocks = (len(data) + 511) // 512
    return f"{folded} {blocks}"


def wait_for(serial: Path, marker: str, timeout: float) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if serial.is_file() and marker in serial.read_text(errors="replace"):
            return True
        time.sleep(2)
    return False


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--timeout", type=float, default=300, help="seconds to wait for hatos-sshd to start")
    parser.add_argument("--settle", type=float, default=25, help="seconds between sshd starting and the first command")
    args = parser.parse_args()
    for needed in (KERNEL, KEY):
        if not needed.is_file():
            print(f"missing {needed.relative_to(ROOT)}; run just smoke-x86-ssh", file=sys.stderr)
            return 2
    launcher = load_launcher()
    build = ROOT / "build/ssh-smoke"
    build.mkdir(parents=True, exist_ok=True)
    run = Path(tempfile.mkdtemp(prefix="run-", dir=build))
    disk = run / "data.ext4"
    subprocess.run([
        "cargo", "run", "--locked", "--quiet", "--release", "-p", "hatos-image", "--",
        "build-volume", "--data-layout", str(DATA_LAYOUT), "--installed-volume", "data", "--out", str(disk),
    ], cwd=ROOT, check=True)
    scratch = run / "scratch"
    scratch.mkdir()
    vm = launcher.boot(run, scratch, graphical=False, kernel=KERNEL, cosmic=True, data_disk=disk,
                       network=True, forwards=[(SSH_PORT, 22)])
    checks: list[tuple[str, bool, str]] = []
    try:
        started = wait_for(run / "serial.log", STARTED, args.timeout)
        checks.append(("hatos-sshd started", started, STARTED))
        if started:
            time.sleep(args.settle)
            try:
                result = subprocess.run(ssh_command(run / "known_hosts", "uname", "-a"),
                                        capture_output=True, text=True, timeout=120)
                ok = result.returncode == 0 and "HATOS-kernel" in result.stdout
                detail = f"exit {result.returncode}: {result.stdout.strip()[:80] or result.stderr.strip()[:120]}"
            except subprocess.TimeoutExpired:
                ok, detail = False, "no answer within 120 s"
            checks.append(("remote command `uname -a` over SSH", ok, detail))
            payload = bytes(((i * 31 + 7) & 0xFF) for i in range(512 * 1024 + 17))
            expected_sum = sysv_sum(payload)
            try:
                piped = subprocess.run(ssh_command(run / "known_hosts", "sum", "-s"),
                                       input=payload, capture_output=True, timeout=120)
                got_sum = piped.stdout.decode(errors="replace").strip()
                ok = piped.returncode == 0 and got_sum == expected_sum
                detail = f"exit {piped.returncode}: {got_sum or piped.stderr.decode(errors='replace').strip()[:120]} (expected {expected_sum})"
            except subprocess.TimeoutExpired:
                ok, detail = False, "stdin pipe stalled (> 120 s)"
            checks.append(("512 KiB stdin pipe over SSH (#602)", ok, detail))
    finally:
        vm.terminate()
        try:
            vm.wait(timeout=30)
        except subprocess.TimeoutExpired:
            vm.kill()
    for name, ok, detail in checks:
        print(f"{'PASS' if ok else 'FAIL'}: {name}: {detail}")
    passed = bool(checks) and all(ok for _, ok, _ in checks)
    if not passed:
        print("serial log kept in", (run / "serial.log").relative_to(ROOT), file=sys.stderr)
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
