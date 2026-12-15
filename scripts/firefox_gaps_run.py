#!/usr/bin/env python3
"""Run the Firefox headless probe on the Rust kernel and write its gap list (specs/001-firefox-on-hatos, T015).

Boots the THROWAWAY image build/x86-cosmic/boot-firefox-throwaway.efi in QEMU with OVMF and KVM.
The image is built by `just build-firefox-throwaway`; it has Alpine's unmodified firefox-esr
under /usr, the kernel option hatos.syscall-log=1 (contract K8) and a headless probe service.
When the probe prints its end marker the VM is stopped, the serial log is turned into a gap
list with scripts/firefox_gaps.py, and the list is written. The list is not judged: every entry
keeps `disposition: null` until a person triages it.

Outputs, all under build/firefox/gaps/:
    <run>.json            the gap list, when the probe ended
    <run>.partial.json    the gap list of a run that did not end (a kernel exception, a timeout
                          or an early exit): the refusals seen before the run stopped
    <run>.summary.json    what happened: probe status, fault lines, timings, image digest
    <run>.serial.log      the serial log of the run
    vm-<pid>/             VM artifacts (ESP, firmware variables, QMP socket); short names keep the
                          QMP socket path under the 108-byte limit

Exit status: 0 the probe ended and the log has no kernel fault line; 1 the probe did not end
(no gap list is written) or the log has a kernel fault line (the gap list is written, and the
run is not a clean result); 2 bad arguments or a malformed gap line (nothing is written).
"""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
from typing import Optional


ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
sys.path.insert(0, str(SCRIPTS))

import firefox_gaps  # noqa: E402

IMAGE = ROOT / "build/x86-cosmic/boot-firefox-throwaway.efi"
GAPS = ROOT / "build/firefox/gaps"
LOCK = ROOT / "config/firefox/packages.lock"
PROBE_END = re.compile(r"^FIREFOX PROBE END status=([0-9]+)\s*$", re.MULTILINE)
# The x86 kernel reports every unresolved exception with this prefix, then halts (docs/firefox.md).
FAULT_MARKER = "HATOS x86 kernel: exception vector="


def probe_status(text: str) -> Optional[int]:
    """Exit status printed by the probe's last end marker, or None if it never ended."""
    matches = PROBE_END.findall(text)
    return int(matches[-1]) if matches else None


def fault_lines(text: str) -> list[str]:
    """Serial lines that report an exception the kernel did not resolve."""
    return [line for line in text.splitlines() if line.startswith(FAULT_MARKER)]


def firefox_version(lock_text: str) -> str:
    """The firefox-esr version recorded in packages.lock, for example 153.8.0-r0."""
    for line in lock_text.splitlines():
        fields = line.split()
        if len(fields) >= 3 and fields[0] == "package" and fields[1] == "firefox-esr":
            return fields[2]
    raise ValueError("packages.lock has no firefox-esr package record")


def run_name(version: str, revision: str, when: float) -> str:
    """Run identifier: package, kernel revision, scenario and time (checked by main)."""
    stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime(when))
    return f"firefox-esr-{version}-rust-headless-{revision}-{stamp}"


def wait_for_probe(vm, serial: Path, timeout: float, poll: float = 0.5) -> str:
    """Wait for the probe's end marker. Returns 'ended', 'kernel-fault', 'exited' or 'timeout'.

    A kernel exception halts the machine, so the run stops at the first one rather than waiting
    for the timeout. The gap lines before it are still kept.
    """
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if serial.is_file():
            text = serial.read_text(errors="replace")
            if probe_status(text) is not None:
                return "ended"
            if fault_lines(text):
                return "kernel-fault"
        if vm.poll() is not None:
            return "exited"
        time.sleep(poll)
    return "timeout"


def stop(vm) -> None:
    if vm.poll() is None:
        vm.terminate()
        try:
            vm.wait(timeout=10)
        except subprocess.TimeoutExpired:
            vm.kill()
            vm.wait()


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def revision() -> str:
    try:
        out = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "--short=12", "HEAD"],
                             capture_output=True, text=True, check=True)
        return out.stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return "unknown"


def load_desktop_boot():
    """Load boot() from scripts/hatos-x86-rust-desktop.py, whose name has hyphens."""
    spec = importlib.util.spec_from_file_location("hatos_x86_rust_desktop", SCRIPTS / "hatos-x86-rust-desktop.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.boot


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--image", type=Path, default=IMAGE, help="throwaway COSMIC image to boot")
    parser.add_argument("--run", help="run identifier; default is built from the package version, time and revision")
    parser.add_argument("--timeout", type=float, default=600.0, help="seconds to wait for the probe's end marker")
    args = parser.parse_args(argv)
    image = args.image.resolve()
    if not image.is_file():
        parser.error(f"{image} is missing: run just build-firefox-throwaway first")
    if args.timeout <= 0:
        parser.error("--timeout must be positive")
    run = args.run or run_name(firefox_version(LOCK.read_text()), revision(), time.time())
    if not firefox_gaps.RUN_RE.fullmatch(run):
        parser.error(f"invalid run identifier {run!r}")

    # QEMU's QMP socket path must stay under 108 bytes, so the VM directory is short and
    # relative to the repository root, which is also QEMU's working directory (see boot()).
    os.chdir(ROOT)
    GAPS.mkdir(parents=True, exist_ok=True)
    directory = Path("build/firefox/gaps") / f"vm-{os.getpid()}"
    scratch = directory / "scratch"
    scratch.mkdir(parents=True)  # Fails rather than reuse an earlier run's artifacts.
    boot = load_desktop_boot()
    started = time.monotonic()
    vm = boot(directory, scratch, graphical=False, kernel=image, cosmic=True)
    try:
        outcome = wait_for_probe(vm, directory / "serial.log", args.timeout)
    finally:
        stop(vm)
    elapsed = time.monotonic() - started
    serial_copy = GAPS / f"{run}.serial.log"
    serial_source = directory / "serial.log"
    serial_copy.write_text(serial_source.read_text(errors="replace") if serial_source.is_file() else "",
                           encoding="utf-8")
    text = serial_copy.read_text(errors="replace")
    status = probe_status(text)
    faults = fault_lines(text)
    summary = {
        "run": run,
        "kernel": "rust",
        "image": str(image.relative_to(ROOT)),
        "image_sha256": digest(image),
        "probe_outcome": outcome,
        "probe_status": status,
        "fault_lines": faults,
        "wall_seconds": round(elapsed, 1),
        "serial_log": str(serial_copy.relative_to(ROOT)),
    }
    (GAPS / f"{run}.summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    try:
        document = firefox_gaps.build_gap_list(run, "rust", text)
    except ValueError as error:  # GapLineError is a ValueError: a malformed gap line.
        print(f"firefox_gaps_run: {error}", file=sys.stderr)
        return 2
    ended = outcome == "ended"
    output = GAPS / (f"{run}.json" if ended else f"{run}.partial.json")
    output.write_text(json.dumps(document, indent=2) + "\n", encoding="utf-8")
    print(f"gap list: {output.relative_to(ROOT)} ({len(document['entries'])} entries; "
          f"outcome {outcome}; probe status {status}; fault lines {len(faults)})")
    return 0 if ended and not faults else 1


if __name__ == "__main__":
    sys.exit(main())
