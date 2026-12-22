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

Exit status: 0 the probe ended and the log has no kernel exception or process signal failure line;
1 the probe did not end (writes <run>.partial.json) or the log has a fault/failure line (the gap
list is written, and the run is not a clean result); 2 bad arguments or a malformed gap line
(nothing is written). When the probe has ended, a final serial line with no trailing newline
(cut off when QEMU stopped) is ignored and reported so the gap list is still written.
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
# Unhandled user-mode signal death records written by the x86 kernel (contract K26).
FAILURE_RE = re.compile(r"^HATOS failure: .*\bsignal=[0-9]+\b")


def probe_status(text: str) -> Optional[int]:
    """Exit status printed by the probe's last end marker, or None if it never ended."""
    matches = PROBE_END.findall(text)
    return int(matches[-1]) if matches else None


def kernel_fault_lines(text: str) -> list[str]:
    """Serial lines that report an unresolved kernel exception (halts the VM)."""
    return [line for line in text.splitlines() if line.startswith(FAULT_MARKER)]


def fault_lines(text: str) -> list[str]:
    """Serial lines reporting an unresolved kernel exception or a signaled process failure."""
    return [
        line for line in text.splitlines()
        if line.startswith(FAULT_MARKER) or FAILURE_RE.match(line)
    ]


def strip_truncated_last_line(text: str, ended: bool) -> tuple[str, Optional[str]]:
    """Ignore an incomplete final serial line (no trailing newline) once the probe has ended.

    Stopping QEMU right after the probe's end marker can truncate a line in flight (such as
    `HATOS gap: kind=path na`). Complete lines ending with `\\n`, logs where the probe did not
    end, and a final `FIREFOX PROBE END` marker line are kept unchanged.
    """
    if not ended or not text or text.endswith("\n"):
        return text, None
    head, sep, tail = text.rpartition("\n")
    if PROBE_END.fullmatch(tail.rstrip("\r")):
        return text, None
    return (head + sep) if sep else "", tail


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
            if kernel_fault_lines(text):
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


def write_outputs(
    run: str,
    image: Path,
    outcome: str,
    elapsed: float,
    text: str,
    gaps_dir: Path = GAPS,
    root: Path = ROOT,
) -> int:
    """Write `<run>.serial.log`, `<run>.summary.json`, and the gap list; return the CLI exit code."""
    gaps_dir.mkdir(parents=True, exist_ok=True)
    serial_copy = gaps_dir / f"{run}.serial.log"
    serial_copy.write_text(text, encoding="utf-8")
    ended = outcome == "ended"
    parse_text, truncated = strip_truncated_last_line(text, ended)
    status = probe_status(text)
    faults = fault_lines(parse_text)
    image_label = str(image.relative_to(root)) if image.is_relative_to(root) else str(image)
    serial_label = str(serial_copy.relative_to(root)) if serial_copy.is_relative_to(root) else str(serial_copy)
    summary = {
        "run": run,
        "kernel": "rust",
        "image": image_label,
        "image_sha256": digest(image),
        "probe_outcome": outcome,
        "probe_status": status,
        "fault_lines": faults,
        "truncated_last_line": truncated,
        "wall_seconds": round(elapsed, 1),
        "serial_log": serial_label,
    }
    (gaps_dir / f"{run}.summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    if truncated is not None:
        print(f"firefox_gaps_run: ignored truncated final line without newline: {truncated!r}")
    try:
        document = firefox_gaps.build_gap_list(run, "rust", parse_text)
    except ValueError as error:  # GapLineError is a ValueError: a malformed gap line.
        print(f"firefox_gaps_run: {error}", file=sys.stderr)
        return 2
    output = gaps_dir / (f"{run}.json" if ended else f"{run}.partial.json")
    output.write_text(json.dumps(document, indent=2) + "\n", encoding="utf-8")
    out_label = str(output.relative_to(root)) if output.is_relative_to(root) else str(output)
    print(f"gap list: {out_label} ({len(document['entries'])} entries; "
          f"outcome {outcome}; probe status {status}; fault lines {len(faults)})")
    return 0 if ended and not faults else 1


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
    serial_source = directory / "serial.log"
    text = serial_source.read_text(errors="replace") if serial_source.is_file() else ""
    return write_outputs(run, image, outcome, elapsed, text)


if __name__ == "__main__":
    sys.exit(main())
