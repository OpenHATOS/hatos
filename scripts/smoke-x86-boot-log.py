#!/usr/bin/env python3
"""Boot-log persistence smoke (#588).

Boots the stock x86-64 Rust desktop on a fresh data volume and waits for init to
announce its per-boot log on the console (`HATOS boot log: <path>`). It lets the
log record for a while, forces a reset through QMP, then boots again on the same
volume. The volume is read back with debugfs after both boots stop. Passes when
the first boot's log, named on its console, still exists with its records, and
the second boot wrote its own log.

QEMU runs with -no-reboot, so the QMP system_reset ends the VM at once. That is a
forced reset from the harness, not a power cut: it shows that records synced
before the reset are on the volume, not that unsynced writes are lost.

Needs QEMU (TCG), mkfs.fat, mtools, debugfs and build/x86-rust-desktop/boot-data.efi
built with HATOS_X86_RUST_DATA=1. `just smoke-x86-boot-log` builds that image.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
import re
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Optional

ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
sys.path.insert(0, str(SCRIPTS))  # hatos-x86-rust-desktop.py imports hatos_launch.

KERNEL = ROOT / "build/x86-rust-desktop/boot-data.efi"
DATA_LAYOUT = ROOT / "config/data-layout"
OUTPUT = ROOT / "build/boot-log"
LOG_DIR = "/var/log/hatos"  # Inside the data volume: /data/var/log/hatos on the running system.
MARKER = "HATOS boot log: "
LOG_NAME = re.compile(r"boot-\d{6}-\d{20}\.log")
SETTLE_SECONDS = 20  # Time for the first boot's services to record before the reset.


def load_desktop_boot():
    spec = importlib.util.spec_from_file_location(
        "hatos_x86_rust_desktop", SCRIPTS / "hatos-x86-rust-desktop.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.boot


def qmp_command(connection: socket.socket, reader, command: str) -> None:
    # Send on the socket itself: a buffered writer on the same socket is not flushed by qmp_request.
    connection.sendall(json.dumps({"execute": command}).encode() + b"\n")
    while line := reader.readline():
        reply = json.loads(line)
        if "error" in reply:
            raise RuntimeError(f"QEMU rejected {command}: {reply['error']}")
        if "return" in reply:
            return
    raise RuntimeError(f"QEMU closed its QMP socket before answering {command}")


def qmp_reset(socket_path: Path) -> None:
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
        connection.settimeout(60)
        connection.connect(str(socket_path))
        reader = connection.makefile("rb")
        if "QMP" not in json.loads(reader.readline()):
            raise RuntimeError("QEMU did not greet on its QMP socket")
        qmp_command(connection, reader, "qmp_capabilities")
        qmp_command(connection, reader, "system_reset")


def announced_log(serial: Path) -> Optional[str]:
    if not serial.is_file():
        return None
    # Only complete lines: a poll can read the path before its last characters are written.
    for line in serial.read_text(errors="replace").split("\n")[:-1]:
        if MARKER in line:
            path = line.split(MARKER, 1)[1].strip()
            if LOG_NAME.fullmatch(Path(path).name):
                return path
    return None


def wait_for_log(process, serial: Path, timeout: float) -> str:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        name = announced_log(serial)
        if name is not None:
            return name
        if process.poll() is not None:
            raise RuntimeError(f"the VM exited (status {process.returncode}) before init announced its boot log")
        time.sleep(0.5)
    raise TimeoutError(f"init did not announce its boot log within {timeout:.0f} s")


def stop(process) -> None:
    # Only the VM this script started.
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def build_volume(disk: Path) -> None:
    subprocess.run([
        "cargo", "run", "--locked", "--release", "-p", "hatos-image", "--",
        "build-volume", "--data-layout", str(DATA_LAYOUT), "--installed-volume", "data", "--out", str(disk),
    ], cwd=ROOT, check=True)


def list_logs(disk: Path) -> list[str]:
    listing = subprocess.run(["debugfs", "-R", f"ls -p {LOG_DIR}", str(disk)],
                             check=True, capture_output=True, text=True).stdout
    names = {part for line in listing.splitlines() for part in line.split("/") if LOG_NAME.fullmatch(part)}
    return sorted(names)


def read_log(disk: Path, name: str, scratch: Path) -> str:
    target = scratch / name
    subprocess.run(["debugfs", "-R", f"dump {LOG_DIR}/{name} {target}", str(disk)],
                   check=True, capture_output=True, text=True)
    return target.read_text(errors="replace")


def valid_records(text: str) -> int:
    count = 0
    # Only newline-terminated records: a cut-off last line is not a complete record.
    for line in text.split("\n")[:-1]:
        fields = line.split("\t")
        if len(fields) == 6 and fields[0].isdigit() and fields[4] in ("true", "false"):
            count += 1
    return count


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--timeout", type=float, default=900.0,
                        help="seconds to wait for each boot to announce its log (default: 900)")
    return parser.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    if not KERNEL.is_file():
        print(f"smoke-x86-boot-log: {KERNEL} is missing: run `just smoke-x86-boot-log`", file=sys.stderr)
        return 2
    os.chdir(ROOT)  # QEMU's QMP socket path must stay short and relative.
    run = OUTPUT / f"run-{os.getpid()}"
    run.mkdir(parents=True, exist_ok=False)
    boot = load_desktop_boot()
    disk = run / "data.ext4"
    build_volume(disk)
    processes = []
    announced = []
    checks = []
    try:
        for index in (1, 2):
            directory = run / f"boot{index}"
            scratch = run / f"scratch{index}"
            directory.mkdir()
            scratch.mkdir()
            vm = boot(directory, scratch, graphical=False, kernel=KERNEL, data_disk=disk, network=False)
            processes.append(vm)
            name = wait_for_log(vm, directory / "serial.log", args.timeout)
            announced.append(name)
            time.sleep(SETTLE_SECONDS)
            if index == 1:
                qmp_reset(scratch / "qmp")
                try:
                    vm.wait(timeout=120)
                except subprocess.TimeoutExpired:
                    raise RuntimeError("QEMU did not exit after the forced reset") from None
                checks.append(("first boot ended by the forced reset", True, f"status {vm.returncode}"))
            else:
                stop(vm)
        names = list_logs(disk)
        # init announces the full path under /data; the volume lists bare file names.
        first, second = (Path(path).name for path in announced)
        with tempfile.TemporaryDirectory(dir=run) as scratch_dir:
            scratch_path = Path(scratch_dir)
            first_text = read_log(disk, first, scratch_path) if first in names else ""
            second_text = read_log(disk, second, scratch_path) if second in names else ""
        first_records = valid_records(first_text)
        second_records = valid_records(second_text)
        checks.append(("first boot's log survives the reset", first in names and first_records > 0,
                       f"{first}: {first_records} records"))
        checks.append(("second boot writes its own log", second in names and second_records > 0,
                       f"{second}: {second_records} records"))
        checks.append(("boot logs are ordered by boot time", first < second, f"{first} < {second}"))
        passed = all(ok for _, ok, _ in checks)
    finally:
        for vm in processes:
            stop(vm)
    summary = {
        "run": str(run.relative_to(ROOT)),
        "announced": announced,
        "logs_on_volume": names,
        "checks": [{"name": name, "passed": ok, "detail": detail} for name, ok, detail in checks],
        "passed": passed,
    }
    (run / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    for name, ok, detail in checks:
        print(f"{'PASS' if ok else 'FAIL'}: {name}: {detail}")
    print(f"summary {run.relative_to(ROOT)}/summary.json")
    if passed:
        print("PASS: the boot log written before a forced reset was still on the data volume, and the next boot wrote its own log")
        return 0
    print("FAIL: the boot log did not survive the forced reset; serial logs are kept in", run.relative_to(ROOT), file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
