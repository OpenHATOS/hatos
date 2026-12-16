#!/usr/bin/env python3
"""Install Firefox with Hat Rack in the COSMIC VM and load a local test page (specs/001-firefox-on-hatos, T061).

The steps, in QEMU on the Rust kernel (KVM and OVMF are needed):

1. Read the base archive of build/x86-cosmic/boot-data-firefox-smoke.efi and check that it holds
   no Firefox file (FR-028). The probe checks the guest file system again.
2. Build a data volume with the signed offline catalog (build/firefox/catalog/hatos-firefox.tar),
   its trust file, the page URL and the alive time. The guest sees it at /data.
3. Serve the test page from this host, on the loopback interface. The guest reaches it at
   10.0.2.2 through QEMU's user network. The page has one script, /app.js, so a load makes two
   server requests: the page and the script.
4. Boot the VM. The guest probe (config/firefox/smoke/hatos-firefox-smoke.sh) imports the catalog,
   installs Firefox with rack (the package goes to /var/lib/hatos/rack, which is /data/var on the
   data volume), starts it headless from rack and checks that it is still running after the alive
   time.
5. Read the serial log and the server log. Pass only when every check in evaluate() passes.

Outputs, all under build/firefox/smoke/:
    <run>/serial.log       the serial console of the run
    <run>/server.log       one JSON line per request the test page received
    <run>/summary.json     every check, its result and the reason; the run's inputs
    vm-<pid>/              VM artifacts (ESP, firmware variables, QMP socket); the short name keeps the
                           QMP socket path under the 108-byte limit. The data volume is removed after a
                           passing run and kept after a failing one.

Exit status: 0 every check passed; 1 a check failed or the run did not finish; 2 bad arguments or
missing inputs (nothing is booted).

This is a test harness. The probe and the data volume contents are not part of any shipped image.
"""
from __future__ import annotations

import argparse
import hashlib
import http.server
import importlib.util
import json
import mmap
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading
import time
from collections import namedtuple
from typing import Optional
from urllib.parse import urlsplit


ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
IMAGE = ROOT / "build/x86-cosmic/boot-data-firefox-smoke.efi"
CATALOG = ROOT / "build/firefox/catalog/hatos-firefox.tar"
TRUST = ROOT / "build/firefox/catalog/trust.json"
LOCK = ROOT / "config/firefox/packages.lock"
DATA_LAYOUT = ROOT / "config/data-layout"
OUTPUT = ROOT / "build/firefox/smoke"
MAX_ALIVE = 300  # seconds. The guest run must stay well inside the 15-minute budget.
PAGE_PATH = "/"
SCRIPT_PATH = "/app.js"
PAGE = (
    b"<!DOCTYPE html>\n"
    b"<html lang=\"en\"><head><meta charset=\"utf-8\"><title>HATOS Firefox smoke</title></head>\n"
    b"<body><h1>HATOS Firefox smoke test</h1><p id=\"status\">Waiting for the script.</p>\n"
    b"<script src=\"/app.js\"></script></body></html>\n"
)
SCRIPT = b'document.getElementById("status").textContent = "Script ran on HATOS.";\n'
# Files of the test harness. They are staged only into the smoke image, so they are not Firefox files.
HARNESS_FILES = frozenset({
    "usr/bin/hatos-firefox-smoke",
    "etc/hatos/units/firefox-smoke.service",
})
FAULT_MARKER = "HATOS x86 kernel: exception vector="
MARKER_LINE = re.compile(r"^FIREFOX SMOKE .*$", re.MULTILINE)
END_RE = re.compile(r"^FIREFOX SMOKE END status=([0-9]+)\s*$", re.MULTILINE)
ALIVE_RE = re.compile(r"^FIREFOX SMOKE ALIVE after=([0-9]+)s pid=[0-9]+\s*$", re.MULTILINE)
PID_RE = re.compile(r"^FIREFOX SMOKE FIREFOX START pid=([0-9]+)", re.MULTILINE)
NEWC_MAGIC = b"070701"
TRAILER = "TRAILER!!!"

Check = namedtuple("Check", "name passed detail")


# Markers and serial log.

def markers(text: str) -> list[str]:
    """Every guest marker line, in the order the guest printed them."""
    return MARKER_LINE.findall(text)


def alive_seconds(text: str) -> Optional[int]:
    """The alive time from the ALIVE marker, or None when Firefox was not seen alive."""
    matches = ALIVE_RE.findall(text)
    return int(matches[-1]) if matches else None


def end_status(text: str) -> Optional[int]:
    """The exit status from the last END marker, or None when the probe did not finish."""
    matches = END_RE.findall(text)
    return int(matches[-1]) if matches else None


def firefox_pid(text: str) -> Optional[str]:
    """The process id that the guest printed when it started Firefox."""
    matches = PID_RE.findall(text)
    return matches[-1] if matches else None


def kernel_faults(text: str) -> list[str]:
    """Serial lines that report an exception the kernel did not resolve."""
    return [line for line in text.splitlines() if line.startswith(FAULT_MARKER)]


def has(text: str, line: str) -> bool:
    return any(found == line or found.startswith(line + " ") for found in markers(text))


# The local test page: request counts and the server.

def check_requests(paths: list[str]) -> dict:
    """Count the requests by path (the query string does not count). Both paths must appear."""
    counts: dict[str, int] = {}
    for raw in paths:
        path = urlsplit(raw).path or "/"
        counts[path] = counts.get(path, 0) + 1
    return {
        "page": counts.get(PAGE_PATH, 0) >= 1,
        "subresource": counts.get(SCRIPT_PATH, 0) >= 1,
        "counts": counts,
    }


class PageServer:
    """Serves the test page and its script on the loopback interface, and logs each request."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._paths: list[str] = []
        paths, lock = self._paths, self._lock

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                with lock:
                    paths.append(self.path)
                if self.path == PAGE_PATH:
                    body, kind = PAGE, "text/html; charset=utf-8"
                elif self.path == SCRIPT_PATH:
                    body, kind = SCRIPT, "text/javascript; charset=utf-8"
                else:
                    self.send_error(404)
                    return
                self.send_response(200)
                self.send_header("Content-Type", kind)
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, format, *args) -> None:  # Keep the console quiet.
                return

        self._server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self._server.server_address[1]
        self.url = f"http://127.0.0.1:{self.port}/"
        self.guest_url = f"http://10.0.2.2:{self.port}/"
        self._thread = threading.Thread(target=self._server.serve_forever, kwargs={"poll_interval": 0.05},
                                        daemon=True)

    def paths(self) -> list[str]:
        with self._lock:
            return list(self._paths)

    def __enter__(self) -> "PageServer":
        self._thread.start()
        return self

    def __exit__(self, *exc) -> None:
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=5)


# The base archive (FR-028).

def cpio_names(data: bytes) -> list[str]:
    """The names in the newc cpio archive that the image embeds, or [] if it has no trailer.

    The archive is found by its entry headers, not by its position, so the scan does not depend on
    the layout of the EFI file. A candidate counts only when its header and name parse.
    """
    names: list[str] = []
    for match in re.finditer(re.escape(NEWC_MAGIC), data):
        offset = match.start()
        header = data[offset:offset + 110]
        if len(header) < 110:
            continue
        try:
            namesize = int(header[94:102], 16)
        except ValueError:
            continue
        if not 1 <= namesize <= 4096:
            continue
        raw = data[offset + 110:offset + 110 + namesize]
        if len(raw) != namesize or raw[-1:] != b"\x00" or b"\x00" in raw[:-1]:
            continue
        try:
            names.append(raw[:-1].decode("ascii"))
        except UnicodeDecodeError:
            continue
    if TRAILER not in names:
        return []
    return [name for name in names if name != TRAILER]


def firefox_files(names: list[str]) -> list[str]:
    """Archive names that are Firefox files: a path component starts with `firefox` or `libxul`.

    The smoke harness's own files are excluded by name, because they exist only in the smoke image.
    """
    found = []
    for name in names:
        if name in HARNESS_FILES:
            continue
        parts = [part.lower() for part in name.split("/")]
        if any(part.startswith("firefox") or part.startswith("libxul") for part in parts):
            found.append(name)
    return sorted(found)


def base_archive_firefox_files(image: Path) -> list[str]:
    with image.open("rb") as handle, mmap.mmap(handle.fileno(), 0, access=mmap.ACCESS_READ) as data:
        names = cpio_names(data)
    if not names:
        raise RuntimeError(f"no cpio archive with a trailer in {image}; the base cannot be checked")
    return firefox_files(names)


# Checks, from the serial log, the requests and the base.

def evaluate(serial: str, requests: list[str], base_firefox: list[str], *, expected_alive: int) -> list[Check]:
    """Every check of the run, in the order a reader should look at them."""
    counts = check_requests(requests)
    alive = alive_seconds(serial)
    faults = kernel_faults(serial)
    pid = firefox_pid(serial)
    status = end_status(serial)
    return [
        Check("base-image", not base_firefox,
              "no Firefox file in the base archive" if not base_firefox
              else f"Firefox files in the base: {', '.join(base_firefox)}"),
        Check("base-guest", has(serial, "FIREFOX SMOKE BASE PASS") and "FIREFOX SMOKE BASE FAIL" not in serial,
              "the guest found no Firefox file"),
        Check("import", has(serial, "FIREFOX SMOKE IMPORT PASS"), "rack import of the signed catalog"),
        Check("install", has(serial, "FIREFOX SMOKE INSTALL PASS"), "rack install firefox and rack verify"),
        Check("firefox-start", pid is not None, f"Firefox started from rack, pid {pid}" if pid
              else "Firefox did not start"),
        Check("alive", alive == expected_alive,
              f"Firefox alive after {alive}s" if alive is not None else "Firefox was not alive at the check"),
        Check("page-request", counts["page"], f"page requests: {counts['counts'].get(PAGE_PATH, 0)}"),
        Check("subresource-request", counts["subresource"],
              f"script requests: {counts['counts'].get(SCRIPT_PATH, 0)}"),
        Check("end", status == 0, f"probe end status {status}"),
        Check("kernel", not faults, "no kernel exception line" if not faults
              else f"kernel exception lines: {len(faults)}"),
    ]


def overall(checks: list[Check]) -> bool:
    return all(check.passed for check in checks)


# The VM wait.

def wait_for_end(vm, serial: Path, timeout: float, poll: float = 0.5) -> str:
    """Wait for the probe's end marker. Returns 'ended', 'kernel-fault', 'exited' or 'timeout'.

    A kernel exception halts the machine, so the run stops at the first one.
    """
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if serial.is_file():
            text = serial.read_text(errors="replace")
            if end_status(text) is not None:
                return "ended"
            if kernel_faults(text):
                return "kernel-fault"
        if vm.poll() is not None:
            return "exited"
        time.sleep(poll)
    return "timeout"


# Arguments and the data volume.

def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--image", type=Path, default=IMAGE, help="smoke COSMIC image to boot")
    parser.add_argument("--catalog", type=Path, default=CATALOG, help="signed offline catalog to import")
    parser.add_argument("--trust", type=Path, default=TRUST, help="trust file that verifies the catalog")
    parser.add_argument("--alive", type=int, default=60, help="seconds Firefox must still run (1 to %d)" % MAX_ALIVE)
    parser.add_argument("--timeout", type=float, default=600.0, help="seconds to wait for the probe to end")
    # Diagnostic only: load this URL instead of the host's test page, to see whether a crash
    # depends on the page load. A run with --url does not pass the request checks, by design.
    parser.add_argument("--url", help="DIAGNOSTIC: load this URL instead of the test page (for example about:blank)")
    args = parser.parse_args(argv)
    if not 1 <= args.alive <= MAX_ALIVE:
        parser.error(f"--alive must be between 1 and {MAX_ALIVE} seconds")
    if args.timeout <= 0:
        parser.error("--timeout must be positive")
    return args


def build_volume_command(disk: Path) -> list[str]:
    """The data volume: the layout of config/data-layout, sized for the package and the catalog."""
    return [
        "cargo", "run", "--locked", "--release", "-p", "hatos-image", "--",
        "build-volume", "--data-layout", str(DATA_LAYOUT), "--installed-volume", "data", "--out", str(disk),
    ]


def debugfs_writes(catalog: Path, trust: Path, url: str, alive: int, scratch: Path) -> list[str]:
    """debugfs commands that put the inputs at the guest paths the probe reads.

    The URL and the alive time are small files written into `scratch`. A path with a space is refused,
    because debugfs splits its command lines on spaces.
    """
    for path in (catalog, trust):
        if any(char.isspace() for char in str(path)):
            raise ValueError(f"path with a space cannot be given to debugfs: {path}")
    url_file = scratch / "smoke-url.txt"
    alive_file = scratch / "smoke-alive.txt"
    url_file.write_text(url + "\n")
    alive_file.write_text(f"{alive}\n")
    return [
        f"write {catalog} /hatos-firefox.tar",
        f"write {trust} /trust.json",
        f"write {url_file} /smoke-url.txt",
        f"write {alive_file} /smoke-alive.txt",
    ]


def firefox_version() -> str:
    for line in LOCK.read_text().splitlines():
        fields = line.split()
        if len(fields) >= 3 and fields[0] == "package" and fields[1] == "firefox-esr":
            return fields[2]
    raise ValueError("packages.lock has no firefox-esr package record")


def digest(path: Path) -> str:
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def run_name(when: float) -> str:
    stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime(when))
    return f"firefox-esr-{firefox_version()}-cosmic-smoke-{stamp}"


def relative(path: Path) -> str:
    """The path under the repository, for the summary. Other paths are printed as they are."""
    try:
        return str(path.relative_to(ROOT))
    except ValueError:
        return str(path)


def stop(vm) -> None:
    if vm.poll() is None:
        vm.terminate()
        try:
            vm.wait(timeout=10)
        except subprocess.TimeoutExpired:
            vm.kill()
            vm.wait()


def load_desktop_boot():
    """boot() from scripts/hatos-x86-rust-desktop.py, whose name has hyphens."""
    spec = importlib.util.spec_from_file_location("hatos_x86_rust_desktop", SCRIPTS / "hatos-x86-rust-desktop.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.boot


def make_data_volume(disk: Path, catalog: Path, trust: Path, url: str, alive: int, scratch: Path) -> None:
    subprocess.run(build_volume_command(disk), cwd=ROOT, check=True)
    script = scratch / "debugfs.txt"
    script.write_text("\n".join(debugfs_writes(catalog, trust, url, alive, scratch)) + "\n")
    subprocess.run(["debugfs", "-w", "-f", str(script), str(disk)], check=True,
                   stdout=subprocess.DEVNULL)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    image, catalog, trust = args.image.resolve(), args.catalog.resolve(), args.trust.resolve()
    for path, recipe in ((image, "just build-firefox-smoke-image"), (catalog, "just build-firefox-package"),
                         (trust, "just build-firefox-package")):
        if not path.is_file():
            print(f"smoke-x86-firefox: {path} is missing: run {recipe}", file=sys.stderr)
            return 2
    os.chdir(ROOT)  # QEMU's QMP socket path must stay short and relative (see firefox_gaps_run.py).
    started = time.time()
    run = run_name(started)
    run_dir = OUTPUT / run
    run_dir.mkdir(parents=True, exist_ok=False)
    base_firefox = base_archive_firefox_files(image)
    directory = Path("build/firefox/smoke") / f"vm-{os.getpid()}"
    scratch = directory / "scratch"
    scratch.mkdir(parents=True)
    disk = directory / "data.ext4"
    outcome = "not-run"
    with PageServer() as server, tempfile.TemporaryDirectory(dir=scratch) as inputs:
        url = args.url or server.guest_url
        make_data_volume(disk, catalog, trust, url, args.alive, Path(inputs))
        boot = load_desktop_boot()
        vm = boot(directory, scratch, graphical=False, kernel=image, cosmic=True,
                  data_disk=disk, network=True)
        try:
            outcome = wait_for_end(vm, directory / "serial.log", args.timeout)
            time.sleep(1)  # Let the last request reach the server log.
        finally:
            stop(vm)
    serial_text = (directory / "serial.log").read_text(errors="replace") if (directory / "serial.log").is_file() else ""
    (run_dir / "serial.log").write_text(serial_text, encoding="utf-8")
    requests = server.paths()
    (run_dir / "server.log").write_text(
        "".join(json.dumps({"path": path}) + "\n" for path in requests), encoding="utf-8")
    checks = evaluate(serial_text, requests, base_firefox, expected_alive=args.alive)
    passed = overall(checks) and outcome == "ended"
    summary = {
        "run": run,
        "url": url,
        "diagnostic": args.url is not None,
        "image": relative(image),
        "image_sha256": digest(image),
        "catalog_sha256": digest(catalog),
        "alive_seconds": args.alive,
        "probe_outcome": outcome,
        "wall_seconds": round(time.time() - started, 1),
        "requests": requests,
        "checks": [check._asdict() for check in checks],
        "passed": passed,
        "serial_log": relative(run_dir / "serial.log"),
    }
    (run_dir / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    for check in checks:
        print(f"{'PASS' if check.passed else 'FAIL'}: {check.name}: {check.detail}")
    print(f"probe outcome {outcome}; requests {len(requests)}; summary {relative(run_dir / 'summary.json')}")
    if passed:
        print("PASS: Firefox installed with rack, started in the COSMIC VM and loaded the test page")
        disk.unlink(missing_ok=True)
        return 0
    print("FAIL: Firefox smoke did not pass; the data volume is kept for inspection:", relative(disk),
          file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
