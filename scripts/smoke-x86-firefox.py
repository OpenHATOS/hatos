#!/usr/bin/env python3
"""Install Firefox with Hat Rack in the COSMIC VM and check it in one of three scenarios (specs/001-firefox-on-hatos, T061 to T063).

The steps, in QEMU on the Rust kernel (KVM and OVMF are needed):

1. Read the base archive of build/x86-cosmic/boot-data-firefox-smoke.efi and check that it holds
   no Firefox file (FR-028). The probe checks the guest file system again.
2. Build a data volume with the signed offline catalog (build/firefox/catalog/hatos-firefox.tar),
   its trust file, the page URL, the alive time and the scenario. The guest sees it at /data.
3. Serve the test pages from this host, on the loopback interface. The guest reaches it at
   10.0.2.2 through QEMU's user network.
4. Boot the VM. The guest probe (config/firefox/smoke/hatos-firefox-smoke.sh) imports the catalog,
   installs Firefox with rack (the package goes to /var/lib/hatos/rack, which is /data/var on the
   data volume), and runs the scenario.
5. Read the serial log, the server log and the reports. Pass only when every check of the
   scenario passes.

Scenarios (`--scenario`, default `page`):

- `page` (T061): Firefox loads the test page; its script is requested too. Firefox stays alive.
- `tabs` (T063): the page's script runs a JavaScript test and a WebAssembly module and reports each
  result. It then opens two more tabs and a second window. The tab at /tab/fail is forced to fail (a
  WebAssembly trap and an uncaught error). This is a page-level failure: its content process is not
  killed. The other documents must still send a heartbeat after it fails.
- `crash` (T062): the probe sends SIGSEGV to one content process, then SIGKILL to the browser. After
  each failure a second application (`rack list`) answers, and Firefox starts again.
- `tls` (T082): Firefox loads a page over HTTPS from a host server whose certificate a throwaway test
  CA signed; the CA is trusted in the smoke profile only, and the package's own trust store is not
  changed. A second URL, on a server whose self-signed certificate no store trusts, must be refused:
  its handshake fails and no request reaches it. The guest's name lookup (`localhost`, through the
  resolver that DHCP gave) is measured with the package's own busybox.

The guest reaches the test servers at 10.0.2.2, on the ports the servers listen on (8080 for the pages,
8443 and 8444 for the HTTPS servers). The harness re-runs itself in a new user and network namespace whose
only interface is loopback (`unshare -rn`, see `isolation_command`): QEMU's 10.0.2.2 is that loopback, and
the namespace has no route to the outside. QEMU runs with restrict=off (`GUEST_RESTRICT`), because
restrict=on refuses every connection to the host. The package's fonts (T079) are checked
in the page and tls scenarios: the package's own fontconfig maps each generic family to its DejaVu face,
and the page measures text in each family.

Outputs, all under build/firefox/smoke/:
    <run>/serial.log       the serial console of the run
    <run>/server.log       one JSON line per request the test server received, and one per report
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
import shutil
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time
from collections import namedtuple
from contextlib import ExitStack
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
SCENARIOS = ("page", "tabs", "crash", "tls")
PAGE_PATH = "/"
SCRIPT_PATH = "/app.js"
TABS_PATH = "/tabs"
# Probe-only path: the guest probe fetches it to test the network. The page checks ignore it.
DIAG_PATH = "/diag"
TABS_SCRIPT_PATH = "/tabs.js"
TAB_PATHS = ("/tab/one", "/tab/fail", "/window/two")
REPORT_PATH = "/report"
TAB_ROLES = ("main", "tab-one", "tab-fail", "window-two")
# The documents that must still be open after the failing tab fails (their heartbeats).
STAYED_OPEN = ("main", "tab-one", "window-two")
RESTART_ALIVE = 20  # seconds the restarted browser must stay up; the probe's restart_alive
# The guest reaches the test servers at the QEMU gateway address 10.0.2.2, which QEMU maps to the host's
# loopback interface: a guest connection to 10.0.2.2:<port> is a connection to 127.0.0.1:<port> on the host.
# So each test server listens on the port the guest uses. GUEST_HOST is the host, not a guestfwd address:
# the `guestfwd` forwards used before lost every connection after the first (docs/firefox.md, #555).
GUEST_HOST = "10.0.2.2"
# The address of the lifecycle smoke's page server (smoke-x86-firefox-lifecycle.py keeps its default).
GUEST_SERVICE = "10.0.2.100"
GUEST_HTTP_PORT = 8080
GUEST_TLS_PORT = 8443
# The untrusted HTTPS server listens on its own host port, so the two servers can run together.
GUEST_TLS_BAD_PORT = 8444
# The isolated namespace runs a local UDP DNS server on 127.0.0.1:53 (reachable from the guest at
# 10.0.2.2:53) so the package's musl resolver resolves the test names over real DNS (#556).
GUEST_DNS_PORT = 53
# The test names (T082). DnsServer answers A queries for both names with GUEST_HOST (10.0.2.2), and
# the certificates carry the names, so a real DNS lookup is exercised. The port tells the servers apart.
TLS_NAME = "hatos-smoke.test"
BAD_TLS_NAME = "hatos-untrusted.test"
DNS_RECORDS = {TLS_NAME: GUEST_HOST, BAD_TLS_NAME: GUEST_HOST}
# QEMU restrict=on (the guest cannot contact the host). It was the first design of T082, and it is off now:
# with it the first fetch of the page to 10.0.2.2:8080 got "Connection refused" and so did every later try
# (run firefox-esr-153.8.0-r0-cosmic-smoke-20261219T101006Z). With restrict=off the guest reaches the host,
# but the DHCP reply then routes the outside too (525 packets to public addresses in run 102044Z). The
# namespace of isolation_command cuts the outside off instead. The guest's default route cannot be removed here:
# the kernel has no SIOCDELRT (run 103123Z). docs/firefox.md has the measurements.
GUEST_RESTRICT = False
PAGE = (
    b"<!DOCTYPE html>\n"
    b"<html lang=\"en\"><head><meta charset=\"utf-8\"><title>HATOS Firefox smoke</title></head>\n"
    b"<body><h1>HATOS Firefox smoke test</h1><p id=\"status\">Waiting for the script.</p>\n"
    b"<script src=\"/app.js\"></script></body></html>\n"
)
# T079: the page's script measures one sample in each generic family, in the DejaVu face each family is
# mapped to, and in a face that is not installed. Equal widths for a generic family and its face mean that
# Firefox resolves the family to that face. The missing face must measure differently, or the sample
# would measure the fallback face and prove nothing.
FONT_SAMPLE = "Hamburgefonstiv 0123456789 \u0391\u0392\u0393 \u0410\u0411\u0412 \u05d0\u05d1\u05d2"
GENERIC_FACES = {"sans-serif": "DejaVu Sans", "serif": "DejaVu Serif", "monospace": "DejaVu Sans Mono"}
NO_FACE = "HATOS-NoSuchFace"


def font_script() -> bytes:
    families = [[name, name in GENERIC_FACES] for name in (*GENERIC_FACES, *GENERIC_FACES.values(), NO_FACE)]
    return (
        'document.getElementById("status").textContent = "Script ran on HATOS.";\n'
        "(function () {\n"
        f"  var sample = {json.dumps(FONT_SAMPLE)};\n"
        f"  var families = {json.dumps(families)};\n"
        '  var context = document.createElement("canvas").getContext("2d");\n'
        "  var widths = {};\n"
        "  families.forEach(function (entry) {\n"
        "    var name = entry[0], generic = entry[1];\n"
        '    context.font = "64px " + (generic ? name : JSON.stringify(name));\n'
        "    widths[name] = context.measureText(sample).width;\n"
        "  });\n"
        '  fetch("/report", {method: "POST", headers: {"Content-Type": "application/json"},\n'
        '    body: JSON.stringify({event: "fonts", widths: widths})}).catch(function () {});\n'
        "})();\n"
    ).encode("utf-8")


SCRIPT = font_script()
TABS_PAGE = (
    b"<!DOCTYPE html>\n"
    b"<html lang=\"en\"><head><meta charset=\"utf-8\"><title>HATOS Firefox tabs smoke</title></head>\n"
    b"<body><h1>HATOS Firefox tabs smoke test</h1><p id=\"status\">Waiting for the script.</p>\n"
    b"<script src=\"/tabs.js\"></script></body></html>\n"
)
TLS_PAGE = (
    b"<!DOCTYPE html>\n"
    b"<html lang=\"en\"><head><meta charset=\"utf-8\"><title>HATOS Firefox TLS smoke</title></head>\n"
    b"<body><h1>HATOS Firefox TLS smoke test</h1></body></html>\n"
)
TABS_SCRIPT_FILE = ROOT / "config/firefox/smoke/tabs.js"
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
# Crash scenario markers (the probe's crash_run).
CONTENT_KILL_RE = re.compile(
    r"^FIREFOX SMOKE CONTENT KILL pid=([0-9]+) signal=SEGV browser=([0-9]+)\s*$", re.MULTILINE)
CONTENT_GONE_RE = re.compile(r"^FIREFOX SMOKE CONTENT GONE pid=([0-9]+)\s*$", re.MULTILINE)
CONTENT_UNKNOWN_RE = re.compile(r"^FIREFOX SMOKE CONTENT UNKNOWN browser=([0-9]+)\s*$", re.MULTILINE)
BROWSER_SURVIVED_RE = re.compile(r"^FIREFOX SMOKE BROWSER SURVIVED pid=([0-9]+)\s*$", re.MULTILINE)
SECOND_APP_RE = re.compile(
    r"^FIREFOX SMOKE SECOND APP after=(content|browser) status=([0-9]+)\s*$", re.MULTILINE)
BROWSER_KILL_RE = re.compile(r"^FIREFOX SMOKE BROWSER KILL pid=([0-9]+) signal=KILL\s*$", re.MULTILINE)
BROWSER_GONE_RE = re.compile(r"^FIREFOX SMOKE BROWSER GONE pid=([0-9]+) status=[0-9]+\s*$", re.MULTILINE)
RESTART_RE = re.compile(r"^FIREFOX SMOKE RESTART pid=([0-9]+)(?: url=\S*)?\s*$", re.MULTILINE)
RESTART_ALIVE_RE = re.compile(r"^FIREFOX SMOKE RESTART ALIVE after=([0-9]+)s pid=([0-9]+)\s*$", re.MULTILINE)
# The kernel's failure record (kernel-abi K1, data-model.md Failure record).
FAILURE_RE = re.compile(
    r"^HATOS failure: time=[0-9]+ pid=([0-9]+) tid=[0-9]+ command=(\S*) signal=([0-9]+) (\S+) "
    r"cause=\"([^\"]*)\" address=(\S+) pc=([0-9a-f]{16})\s*$",
    re.MULTILINE,
)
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


def failure_records(text: str) -> list[dict]:
    """The kernel's failure records in the serial log, each as a dict of its fields (FR-012)."""
    return [
        {"pid": int(match.group(1)), "command": match.group(2), "signal": int(match.group(3)),
         "signal_name": match.group(4), "cause": match.group(5), "address": match.group(6),
         "pc": match.group(7)}
        for match in FAILURE_RE.finditer(text)
    ]


def failure_record_for(text: str, pid: int) -> Optional[dict]:
    """The first failure record that names `pid`, or None."""
    return next((record for record in failure_records(text) if record["pid"] == pid), None)


def last_match(pattern: re.Pattern, text: str) -> Optional[tuple]:
    """The groups of the last line that matches `pattern`, or None."""
    matches = pattern.findall(text)
    if not matches:
        return None
    found = matches[-1]
    return found if isinstance(found, tuple) else (found,)


# The local test pages: request counts and the server.

def check_requests(paths: list[str], page: str = PAGE_PATH, script: str = SCRIPT_PATH) -> dict:
    """Count the requests by path (the query string does not count). Both paths must appear."""
    counts: dict[str, int] = {}
    for raw in paths:
        path = urlsplit(raw).path or "/"
        counts[path] = counts.get(path, 0) + 1
    return {
        "page": counts.get(page, 0) >= 1,
        "subresource": counts.get(script, 0) >= 1,
        "counts": counts,
    }


class PageServer:
    """Serves the test pages and their scripts on the loopback interface.

    Every request is logged. A POST to /report keeps its JSON body: the tabs pages send their results
    there, and the host checks them.
    """

    def __init__(self, port: int = 0, guest_address: str = GUEST_SERVICE) -> None:
        # `port` 0 picks a free loopback port (the unit tests and the lifecycle smoke). The Firefox smoke
        # passes GUEST_HTTP_PORT, because the guest connects to that port of GUEST_HOST, the host's loopback.
        self._lock = threading.Lock()
        self._log: list[dict] = []
        self._reports: list[dict] = []
        log, reports, lock = self._log, self._reports, self._lock
        html = "text/html; charset=utf-8"
        javascript = "text/javascript; charset=utf-8"
        routes = {
            PAGE_PATH: (PAGE, html),
            SCRIPT_PATH: (SCRIPT, javascript),
            TABS_PATH: (TABS_PAGE, html),
            TABS_SCRIPT_PATH: (TABS_SCRIPT, javascript),
            DIAG_PATH: (b"ok\n", "text/plain; charset=utf-8"),
        }
        for tab in TAB_PATHS:
            routes[tab] = (TABS_PAGE, html)

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                with lock:
                    # "t": the host's clock when the request arrived (issue #512; the guest's clock is the same).
                    log.append({"path": self.path, "t": round(time.time(), 1)})
                route = routes.get(urlsplit(self.path).path)
                if route is None:
                    self.send_error(404)
                    return
                body, kind = route
                self.send_response(200)
                self.send_header("Content-Type", kind)
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(body)

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length") or 0)
                raw = self.rfile.read(length) if length > 0 else b""
                if urlsplit(self.path).path != REPORT_PATH:
                    with lock:
                        log.append({"path": self.path, "t": round(time.time(), 1)})
                    self.send_error(404)
                    return
                try:
                    report = json.loads(raw.decode("utf-8"))
                except ValueError:
                    report = {"unparsed": raw[:200].decode("utf-8", "replace")}
                if not isinstance(report, dict):
                    report = {"unparsed": str(report)[:200]}
                with lock:
                    log.append({"path": self.path, "report": report, "t": round(time.time(), 1)})
                    reports.append(report)
                self.send_response(204)
                self.send_header("Content-Length", "0")
                self.end_headers()

            def log_message(self, format, *args) -> None:  # Keep the console quiet.
                return

        self._server = http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler)
        self.port = self._server.server_address[1]
        self.url = f"http://127.0.0.1:{self.port}/"
        self.guest_url = f"http://{guest_address}:{GUEST_HTTP_PORT}/"
        self._thread = threading.Thread(target=self._server.serve_forever, kwargs={"poll_interval": 0.05},
                                        daemon=True)

    def paths(self) -> list[str]:
        with self._lock:
            return [entry["path"] for entry in self._log]

    def entries(self) -> list[dict]:
        with self._lock:
            return list(self._log)

    def reports(self) -> list[dict]:
        with self._lock:
            return list(self._reports)

    def __enter__(self) -> "PageServer":
        self._thread.start()
        return self

    def __exit__(self, *exc) -> None:
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=5)


class TlsServer:
    """A test HTTPS server on the host's loopback (T082). Each connection is logged: a handshake that
    completed, a handshake the client refused (a TLS alert, because the certificate was not trusted),
    and each request that got through. The guest reaches it at GUEST_HOST:<port>, the host's loopback."""

    def __init__(self, certificate: Path, key: Path, port: int = 0) -> None:
        self._lock = threading.Lock()
        self._events: list[dict] = []
        events, lock = self._events, self._lock
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(certificate, key)

        class Server(http.server.ThreadingHTTPServer):
            def get_request(self):
                sock, address = self.socket.accept()
                sock.settimeout(10)
                try:
                    conn = context.wrap_socket(sock, server_side=True)
                except OSError as error:
                    with lock:
                        events.append({"event": "handshake-failed", "detail": str(error)[:200]})
                    sock.close()
                    raise
                with lock:
                    events.append({"event": "handshake-ok"})
                return conn, address

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                with lock:
                    events.append({"event": "request", "path": self.path})
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Length", str(len(TLS_PAGE)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(TLS_PAGE)

            def log_message(self, format, *args) -> None:  # Keep the console quiet.
                return

        self._server = Server(("127.0.0.1", port), Handler)
        self.port = self._server.server_address[1]
        self._thread = threading.Thread(target=self._server.serve_forever, kwargs={"poll_interval": 0.05},
                                        daemon=True)

    def events(self) -> list[dict]:
        with self._lock:
            return list(self._events)

    def __enter__(self) -> "TlsServer":
        self._thread.start()
        return self

    def __exit__(self, *exc) -> None:
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=5)


def build_dns_response(packet: bytes, records: dict[str, str]) -> Optional[tuple[bytes, dict]]:
    """Build a minimal RFC 1035 UDP DNS reply for `packet` using `records` (name -> IPv4, #556).

    Answers A/ANY queries for configured names with `NOERROR` and one A record, AAAA/other qtypes
    for configured names with `NOERROR` and zero answers (RFC 4074 NODATA so musl's parallel A+AAAA
    getaddrinfo succeeds), and unknown names with `NXDOMAIN`. Returns None on malformed queries.
    """
    if len(packet) < 12:
        return None
    txid, flags, qdcount, _ancount, _nscount, _arcount = struct.unpack("!HHHHHH", packet[:12])
    if qdcount < 1 or (flags & 0x8000) != 0:
        return None
    pos = 12
    labels: list[str] = []
    while True:
        if pos >= len(packet):
            return None
        length = packet[pos]
        if length == 0:
            pos += 1
            break
        if (length & 0xC0) != 0 or pos + 1 + length > len(packet):
            return None
        labels.append(packet[pos + 1 : pos + 1 + length].decode("ascii", errors="replace"))
        pos += 1 + length
    if pos + 4 > len(packet):
        return None
    qtype, qclass = struct.unpack("!HH", packet[pos : pos + 4])
    question = packet[12 : pos + 4]
    qname = ".".join(labels).lower()
    ip = records.get(qname)
    rd = flags & 0x0100
    base_flags = 0x8400 | rd | 0x0080  # QR=1, AA=1, RA=1
    if ip is None:
        rcode, ancount, answer, answered_ip = 3, 0, b"", None  # NXDOMAIN
    elif qclass == 1 and qtype in (1, 255):
        rcode, ancount, answered_ip = 0, 1, ip
        answer = struct.pack("!HHHIH", 0xC00C, 1, 1, 60, 4) + socket.inet_aton(ip)
    else:
        rcode, ancount, answer, answered_ip = 0, 0, b"", None  # NOERROR / NODATA
    header = struct.pack("!HHHHHH", txid, base_flags | rcode, 1, ancount, 0, 0)
    event = {"t": round(time.time(), 3), "name": qname, "qtype": qtype, "rcode": rcode, "answer": answered_ip}
    return header + question + answer, event


class DnsServer:
    """Loopback UDP DNS responder for the isolated smoke namespace (guest reaches it at 10.0.2.2:53, #556)."""

    def __init__(self, records: Optional[dict[str, str]] = None, port: int = 0):
        source = DNS_RECORDS if records is None else records
        self._records = {name.lower(): ip for name, ip in source.items()}
        self._lock = threading.Lock()
        self._queries: list[dict] = []
        self._stop = threading.Event()
        self._sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self._sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self._sock.bind(("127.0.0.1", port))
        self._sock.settimeout(0.1)
        self.port = self._sock.getsockname()[1]
        self._thread = threading.Thread(target=self._serve, daemon=True)

    def _serve(self) -> None:
        while not self._stop.is_set():
            try:
                packet, peer = self._sock.recvfrom(4096)
            except TimeoutError:
                continue
            except OSError:
                break
            built = build_dns_response(packet, self._records)
            if built is None:
                continue
            reply, event = built
            with self._lock:
                self._queries.append(event)
            try:
                self._sock.sendto(reply, peer)
            except OSError:
                break

    def queries(self) -> list[dict]:
        with self._lock:
            return list(self._queries)

    def __enter__(self) -> "DnsServer":
        self._thread.start()
        return self

    def __exit__(self, *exc) -> None:
        self._stop.set()
        self._sock.close()
        self._thread.join(timeout=5)


TlsPki = namedtuple("TlsPki", "good_cert good_key bad_cert bad_key profile_cert9 profile_key4")


def make_test_pki(directory: Path) -> TlsPki:
    """A throwaway test CA, a server certificate it signs for GUEST_HOST and TLS_NAME, and a self-signed
    certificate for BAD_TLS_NAME that no store trusts (T082). The CA is trusted only in a new smoke profile,
    which the probe copies into place. Every file is new and lives in `directory`, and nothing is contacted."""
    not_before, not_after = "20000101000000Z", "20991231000000Z"
    ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"]
    ca_key, ca_cert = directory / "ca.key", directory / "ca.pem"
    good_key, good_csr, good_cert = directory / "good.key", directory / "good.csr", directory / "good.pem"
    bad_key, bad_cert = directory / "bad.key", directory / "bad.pem"
    extensions = directory / "server.ext"
    extensions.write_text(f"subjectAltName=IP:{GUEST_HOST},DNS:{TLS_NAME}\nbasicConstraints=CA:FALSE\n"
                          "keyUsage=digitalSignature\nextendedKeyUsage=serverAuth\n"
                          "subjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n")

    def openssl(*arguments: str) -> None:
        subprocess.run(["openssl", *arguments], cwd=directory, check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    openssl("req", "-x509", *ec, "-keyout", str(ca_key), "-out", str(ca_cert),
            "-subj", "/CN=HATOS smoke test CA", "-not_before", not_before, "-not_after", not_after,
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign", "-addext", "subjectKeyIdentifier=hash")
    openssl("req", "-new", *ec, "-keyout", str(good_key), "-out", str(good_csr),
            "-subj", "/CN=HATOS smoke test server")
    openssl("x509", "-req", "-in", str(good_csr), "-CA", str(ca_cert), "-CAkey", str(ca_key),
            "-CAcreateserial", "-out", str(good_cert), "-extfile", str(extensions),
            "-not_before", not_before, "-not_after", not_after)
    openssl("req", "-x509", *ec, "-keyout", str(bad_key), "-out", str(bad_cert),
            "-subj", f"/CN={BAD_TLS_NAME}", "-not_before", not_before, "-not_after", not_after,
            "-addext", f"subjectAltName=IP:{GUEST_HOST},DNS:{BAD_TLS_NAME}",
            "-addext", "basicConstraints=critical,CA:FALSE")
    profile = directory / "profile"
    profile.mkdir()
    profile_db = f"sql:{profile}"
    subprocess.run(["certutil", "-N", "-d", profile_db, "--empty-password"], check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    subprocess.run(["certutil", "-A", "-d", profile_db, "-n", "HATOS smoke test CA", "-t", "CT,C,C",
                    "-i", str(ca_cert)], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return TlsPki(good_cert, good_key, bad_cert, bad_key, profile / "cert9.db", profile / "key4.db")


TABS_SCRIPT = TABS_SCRIPT_FILE.read_bytes()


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

def common_checks(serial: str, base_firefox: list[str], expected_alive: int) -> list[Check]:
    """The checks every scenario shares: the base, the install, the start and the alive time."""
    alive = alive_seconds(serial)
    pid = firefox_pid(serial)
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
    ]


def evaluate(serial: str, requests: list[str], base_firefox: list[str], *, expected_alive: int) -> list[Check]:
    """The checks of the page scenario (T061), in the order a reader should look at them."""
    counts = check_requests(requests)
    faults = kernel_faults(serial)
    status = end_status(serial)
    return common_checks(serial, base_firefox, expected_alive) + [
        Check("page-request", counts["page"], f"page requests: {counts['counts'].get(PAGE_PATH, 0)}"),
        Check("subresource-request", counts["subresource"],
              f"script requests: {counts['counts'].get(SCRIPT_PATH, 0)}"),
        Check("end", status == 0, f"probe end status {status}"),
        Check("kernel", not faults, "no kernel exception line" if not faults
              else f"kernel exception lines: {len(faults)}"),
    ]


FONT_LINE = re.compile(r"^FIREFOX SMOKE FONTCONFIG generic=(\S+) match=(.*?)\s*$", re.MULTILINE)
NAME_LINE = re.compile(r"^FIREFOX SMOKE NAME host=(\S+) status=([0-9]+) via=(\S+) ", re.MULTILINE)


def font_checks(serial: str) -> list[Check]:
    """T079: the package's own fontconfig (the probe's fc-match, with the launcher's environment) maps
    each generic family to its DejaVu face, and that face file is in the package (/share/fonts)."""
    matches = dict(FONT_LINE.findall(serial))
    checks = []
    for generic, face in GENERIC_FACES.items():
        family, _, path = matches.get(generic, "|").partition("|")
        in_package = path.startswith("/var/lib/hatos/rack/objects/") and "/payload/share/fonts/" in path
        checks.append(Check(f"font-{generic}", family == face and in_package,
                            f"package fontconfig: {generic} -> {family or 'no family'} {path}".rstrip()))
    return checks


def page_font_checks(reports: list[dict]) -> list[Check]:
    """T079: the text Firefox measures in each generic family matches the family's DejaVu face, and the
    missing face measures differently, so the comparison is not the fallback face against itself."""
    widths = [report["widths"] for report in reports
              if report.get("event") == "fonts" and isinstance(report.get("widths"), dict)]
    if not widths:
        return [Check("font-page", False, "the page reported no text widths")]
    measured = widths[-1]
    same = all(measured.get(generic) == measured.get(face) for generic, face in GENERIC_FACES.items())
    distinct = NO_FACE in measured and measured[NO_FACE] != measured.get("DejaVu Sans")
    shown = ", ".join(f"{name} {measured.get(name)}" for name in (*GENERIC_FACES, *GENERIC_FACES.values(), NO_FACE))
    return [Check("font-page", same and distinct, f"text widths in the page: {shown}")]


def name_check(serial: str) -> Check:
    """T082 (#556): the package's own libc (musl) resolves the test name over DNS, and the test page
    is fetched by that name."""
    found = last_match(NAME_LINE, serial)
    if found is None:
        return Check("name-resolution", False, "the probe measured no name lookup")
    host, status, via = found
    return Check("name-resolution", status == "0" and via == "package-libc-dns",
                 f"{host} through the package's libc ({via}): status {status}")


def tls_checks(good: list[dict], bad: list[dict]) -> list[Check]:
    """T082: Firefox accepts the certificate the test CA signed (the page is requested over that handshake),
    and refuses the one nothing trusts: no request reaches that server and no handshake completes."""
    good_requests = sum(1 for event in good if event.get("event") == "request")
    good_handshakes = sum(1 for event in good if event.get("event") == "handshake-ok")
    bad_requests = sum(1 for event in bad if event.get("event") == "request")
    bad_accepted = sum(1 for event in bad if event.get("event") == "handshake-ok")
    # HATOS: a refusal is a handshake that failed for a reason other than a timeout. The 2026-12-19 run
    # had both handshakes time out (no ClientHello arrived), and counting those as refusals passed the check.
    bad_refused = sum(1 for event in bad if event.get("event") == "handshake-failed"
                      and "timed out" not in str(event.get("detail", "")))
    return [
        Check("tls-trusted", good_handshakes >= 1 and good_requests >= 1,
              f"CA-signed server: {good_handshakes} handshakes completed, {good_requests} requests"),
        Check("tls-untrusted-refused", bad_accepted == 0 and bad_requests == 0 and bad_refused >= 1,
              f"untrusted server: {bad_refused} handshakes refused, {bad_accepted} completed, "
              f"{bad_requests} requests"),
    ]


def evaluate_tls(serial: str, good: list[dict], bad: list[dict], base_firefox: list[str], *,
                 expected_alive: int) -> list[Check]:
    """The checks of the tls scenario (T082): the shared checks, the name lookup, and the two handshakes."""
    faults = kernel_faults(serial)
    status = end_status(serial)
    return common_checks(serial, base_firefox, expected_alive) + [
        name_check(serial),
        *tls_checks(good, bad),
        Check("end", status == 0, f"probe end status {status}"),
        Check("kernel", not faults, "no kernel exception line" if not faults
              else f"kernel exception lines: {len(faults)}"),
    ]


def evaluate_crash(serial: str, requests: list[str], base_firefox: list[str], *,
                   expected_alive: int) -> list[Check]:
    """The checks of the crash scenario (T062): a content failure, then a browser failure (FR-012, FR-028).

    A check that depends on a kernel record names the record it needs, so a missing record shows as
    a failed check and not as a missing marker.
    """
    counts = check_requests(requests)
    faults = kernel_faults(serial)
    status = end_status(serial)
    unknown = last_match(CONTENT_UNKNOWN_RE, serial)
    kill = last_match(CONTENT_KILL_RE, serial)
    content_pid = int(kill[0]) if kill else None
    browser_pid = int(kill[1]) if kill else None
    gone = last_match(CONTENT_GONE_RE, serial)
    survived = last_match(BROWSER_SURVIVED_RE, serial)
    second = {scope: status_code for scope, status_code in SECOND_APP_RE.findall(serial)}
    browser_kill = last_match(BROWSER_KILL_RE, serial)
    browser_killed_pid = int(browser_kill[0]) if browser_kill else None
    gone_browser = last_match(BROWSER_GONE_RE, serial)
    browser_gone = (gone_browser is not None and browser_killed_pid is not None
                    and int(gone_browser[0]) == browser_killed_pid)
    restart = last_match(RESTART_RE, serial)
    restart_pid = int(restart[0]) if restart else None
    restart_alive = last_match(RESTART_ALIVE_RE, serial)
    content_record = failure_record_for(serial, content_pid) if content_pid is not None else None
    browser_record = failure_record_for(serial, browser_killed_pid) if browser_killed_pid is not None else None
    return common_checks(serial, base_firefox, expected_alive) + [
        Check("page-request", counts["page"], f"page requests: {counts['counts'].get(PAGE_PATH, 0)}"),
        Check("subresource-request", counts["subresource"],
              f"script requests: {counts['counts'].get(SCRIPT_PATH, 0)}"),
        Check("content-kill", content_pid is not None and browser_pid is not None,
              f"SIGSEGV to content process {content_pid} of browser {browser_pid}"
              if content_pid is not None else
              "no content process was identified: the guest cannot read another process's command line"
              if unknown is not None else "the content step did not run"),
        Check("content-gone", gone is not None and content_pid is not None and int(gone[0]) == content_pid,
              f"content process {content_pid} exited" if gone else "content process still running"),
        Check("browser-survives-content", survived is not None and browser_pid is not None
              and int(survived[0]) == browser_pid,
              f"browser {browser_pid} still running after the content failure" if survived
              else "browser did not survive the content failure"),
        Check("second-app-after-content", second.get("content") == "0",
              f"second application status after the content failure: {second.get('content')}"),
        Check("failure-record-content", content_record is not None,
              f"kernel failure record for content process {content_pid}" if content_record
              else f"no kernel failure record for content process {content_pid}"),
        Check("browser-killed", browser_killed_pid is not None and browser_gone,
              f"SIGKILL to browser {browser_killed_pid}" if browser_killed_pid is not None
              else "the browser was not killed"),
        Check("second-app-after-browser", second.get("browser") == "0",
              f"second application status after the browser failure: {second.get('browser')}"),
        Check("failure-record-browser", browser_record is not None,
              f"kernel failure record for browser {browser_killed_pid}" if browser_record
              else f"no kernel failure record for browser {browser_killed_pid}"),
        Check("restart", restart_pid is not None and restart_pid != browser_pid and restart_alive is not None
              and int(restart_alive[0]) == RESTART_ALIVE and int(restart_alive[1]) == restart_pid,
              f"Firefox started again (pid {restart_pid}) and was alive after {RESTART_ALIVE}s"
              if restart_alive else "Firefox did not start again"),
        Check("end", status == 0, f"probe end status {status}"),
        Check("kernel", not faults, "no kernel exception line" if not faults
              else f"kernel exception lines: {len(faults)}"),
    ]


def evaluate_tabs(serial: str, requests: list[str], reports: list[dict], base_firefox: list[str], *,
                  expected_alive: int) -> list[Check]:
    """The checks of the tabs scenario (T063): three tabs and a second window, one tab forced to fail."""
    counts = check_requests(requests, page=TABS_PATH, script=TABS_SCRIPT_PATH)
    requested = {path: counts["counts"].get(path, 0) for path in TAB_PATHS}
    faults = kernel_faults(serial)
    status = end_status(serial)
    load: dict[str, dict] = {}
    for report in reports:
        if report.get("event") == "load" and report.get("role") in TAB_ROLES:
            load.setdefault(report["role"], report)
    failing = next((index for index, report in enumerate(reports)
                    if report.get("role") == "tab-fail" and report.get("event") == "failing"), None)
    after = reports[failing + 1:] if failing is not None else []
    stayed = [role for role in STAYED_OPEN
              if any(report.get("role") == role and report.get("event") == "heartbeat" for report in after)]
    js_wasm = {role: (load[role].get("js"), load[role].get("wasm")) for role in load}
    js_wasm_ok = all(js_wasm.get(role) == ("pass", "pass") for role in TAB_ROLES)
    toolbars = {role: load[role].get("toolbar") for role in load}
    window_ok = toolbars.get("window-two") is False and toolbars.get("main") is True
    return common_checks(serial, base_firefox, expected_alive) + [
        Check("page-request", counts["page"], f"tabs page requests: {counts['counts'].get(TABS_PATH, 0)}"),
        Check("subresource-request", counts["subresource"],
              f"tabs script requests: {counts['counts'].get(TABS_SCRIPT_PATH, 0)}"),
        Check("tabs-requested", all(requested.values()),
              "the tabs and the window were requested: " + ", ".join(
                  f"{path} {count}" for path, count in requested.items())),
        Check("js-and-wasm", js_wasm_ok,
              "each document ran JavaScript and WebAssembly: " + ", ".join(
                  f"{role} js={js_wasm.get(role, (None, None))[0]} wasm={js_wasm.get(role, (None, None))[1]}"
                  for role in TAB_ROLES)),
        Check("window-kind", window_ok,
              f"toolbar visible: main {toolbars.get('main')}, window-two {toolbars.get('window-two')}"),
        Check("forced-failure", failing is not None,
              "tab-fail reported its failure before its WebAssembly trap" if failing is not None
              else "tab-fail never reported its failure"),
        Check("others-open-after-failure", set(stayed) == set(STAYED_OPEN),
              "after the failing tab: heartbeats from " + ", ".join(stayed)),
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
    parser.add_argument("--scenario", choices=SCENARIOS, default="page",
                        help="page (T061), tabs (T063), crash (T062) or tls (T082); see the module documentation")
    parser.add_argument("--alive", type=int, default=120, help="seconds Firefox must still run (1 to %d)" % MAX_ALIVE)
    # 3600 s: on 2026-12-18 the import, install and verify took 1500 to 2300 guest seconds at host
    # load 20 to 40 (issue #567). The old 600 s default ended the probe during the install.
    parser.add_argument("--timeout", type=float, default=3600.0, help="seconds to wait for the probe to end")
    # Diagnostic only: load this URL instead of the host's test page, to see whether a crash
    # depends on the page load. A run with --url does not pass the request checks, by design.
    parser.add_argument("--url", help="DIAGNOSTIC: load this URL instead of the test page (for example about:blank)")
    # Diagnostic only (issue #512): run Firefox with a Gecko log of these MOZ_LOG modules, written to
    # /firefox-moz-log on the data volume, and keep the data volume whatever the result. The probe
    # also prints the log's size and the guest clock every second. The request checks still apply.
    parser.add_argument("--moz-log", metavar="MODULES",
                        help="DIAGNOSTIC: MOZ_LOG modules for Firefox, for example cache2:5,nsHttp:5")
    # Diagnostic only (issue #512): start from a kept data volume whose store already holds Firefox
    # (a run with --moz-log or a failing run keeps it), so the 25-minute import and install are skipped.
    # Not a substitute for the default run: the default run installs from the catalog.
    parser.add_argument("--reuse-volume", type=Path, metavar="DATA_EXT4",
                        help="DIAGNOSTIC: start from this kept data volume, which already has Firefox installed")
    parser.add_argument("--net-capture", action="store_true",
                        help="diagnostic: write every frame of the guest NIC to guest-net.pcap (QEMU filter-dump)")
    parser.add_argument("--user-js", type=Path, metavar="FILE",
                        help="DIAGNOSTIC: this file becomes the test profile's user.js (prefs for an experiment)")
    args = parser.parse_args(argv)
    if args.user_js is not None and not args.user_js.is_file():
        parser.error(f"--user-js: no file at {args.user_js}")
    if args.reuse_volume is not None and not args.reuse_volume.is_file():
        parser.error(f"--reuse-volume: no data volume at {args.reuse_volume}")
    if args.reuse_volume is not None and args.scenario == "tls":
        parser.error("--reuse-volume cannot run the tls scenario: its certificate files go only into a new data volume")
    if args.moz_log is not None and not re.fullmatch(r"[A-Za-z0-9_]+:[0-9](,[A-Za-z0-9_]+:[0-9])*", args.moz_log):
        parser.error("--moz-log must be module:level pairs separated by commas, for example cache2:5,nsHttp:5")
    if not 1 <= args.alive <= MAX_ALIVE:
        parser.error(f"--alive must be between 1 and {MAX_ALIVE} seconds")
    if args.timeout <= 0:
        parser.error("--timeout must be positive")
    if args.url is not None and args.scenario != "page":
        parser.error("--url is a diagnostic for the page scenario only")
    return args


def build_volume_command(disk: Path) -> list[str]:
    """The data volume: the layout of config/data-layout, sized for the package and the catalog."""
    return [
        "cargo", "run", "--locked", "--release", "-p", "hatos-image", "--",
        "build-volume", "--data-layout", str(DATA_LAYOUT), "--installed-volume", "data", "--out", str(disk),
    ]


def debugfs_writes(catalog: Path, trust: Path, url: str, alive: int, scratch: Path,
                   scenario: str = "page", moz_log: Optional[str] = None,
                   user_js: Optional[Path] = None, bad_url: Optional[str] = None,
                   tls_files: tuple = ()) -> list[str]:
    """debugfs commands that put the inputs at the guest paths the probe reads.

    The URL, the alive time, the scenario and the Gecko log modules are small files written into
    `scratch`. A path with a space is refused, because debugfs splits its command lines on spaces.
    """
    for path in (catalog, trust):
        if any(char.isspace() for char in str(path)):
            raise ValueError(f"path with a space cannot be given to debugfs: {path}")
    url_file = scratch / "smoke-url.txt"
    alive_file = scratch / "smoke-alive.txt"
    scenario_file = scratch / "smoke-scenario.txt"
    url_file.write_text(url + "\n")
    alive_file.write_text(f"{alive}\n")
    scenario_file.write_text(f"{scenario}\n")
    writes = [
        f"write {catalog} /hatos-firefox.tar",
        f"write {trust} /trust.json",
        f"write {url_file} /smoke-url.txt",
        f"write {alive_file} /smoke-alive.txt",
        f"write {scenario_file} /smoke-scenario.txt",
    ]
    if moz_log is not None:
        moz_file = scratch / "smoke-moz-log.txt"
        moz_file.write_text(moz_log + "\n")
        writes.append(f"write {moz_file} /smoke-moz-log.txt")
    if user_js is not None:
        writes.append(f"write {user_js} /smoke-user.js")
    if bad_url is not None:
        bad_file = scratch / "smoke-url-bad.txt"
        bad_file.write_text(bad_url + "\n")
        writes.append(f"write {bad_file} /smoke-url-bad.txt")
    for host_path, guest_path in tls_files:
        if any(char.isspace() for char in str(host_path)):
            raise ValueError(f"path with a space cannot be given to debugfs: {host_path}")
        writes.append(f"write {host_path} {guest_path}")
    return writes


def firefox_version() -> str:
    for line in LOCK.read_text().splitlines():
        fields = line.split()
        if len(fields) >= 3 and fields[0] == "package" and fields[1] == "firefox-esr":
            return fields[2]
    raise ValueError("packages.lock has no firefox-esr package record")


def digest(path: Path) -> str:
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def run_name(when: float, scenario: str = "page") -> str:
    stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime(when))
    if scenario == "page":
        return f"firefox-esr-{firefox_version()}-cosmic-smoke-{stamp}"
    return f"firefox-esr-{firefox_version()}-cosmic-{scenario}-smoke-{stamp}"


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


def make_data_volume(disk: Path, catalog: Path, trust: Path, url: str, alive: int, scratch: Path,
                     scenario: str = "page", moz_log: Optional[str] = None,
                     user_js: Optional[Path] = None, bad_url: Optional[str] = None,
                     tls_files: tuple = ()) -> None:
    subprocess.run(build_volume_command(disk), cwd=ROOT, check=True)
    script = scratch / "debugfs.txt"
    script.write_text("\n".join(debugfs_writes(catalog, trust, url, alive, scratch, scenario, moz_log,
                                                user_js, bad_url, tls_files)) + "\n")
    subprocess.run(["debugfs", "-w", "-f", str(script), str(disk)], check=True,
                   stdout=subprocess.DEVNULL)


# Names of the smoke inputs the probe reads from the data volume root. A reused volume already holds
# these from an earlier run, so each is removed before it is written again (debugfs cannot overwrite).
SMOKE_INPUTS = ("smoke-url.txt", "smoke-alive.txt", "smoke-scenario.txt", "smoke-moz-log.txt",
                "smoke-skip-install.txt", "smoke-user.js")


def reused_volume_writes(url: str, alive: int, scratch: Path, scenario: str = "page",
                         moz_log: Optional[str] = None, user_js: Optional[Path] = None) -> list[str]:
    """debugfs commands for a reused data volume: each smoke input is removed, then written again.

    The skip marker tells the probe that the store already holds Firefox (issue #512).
    """
    url_file = scratch / "smoke-url.txt"
    alive_file = scratch / "smoke-alive.txt"
    scenario_file = scratch / "smoke-scenario.txt"
    url_file.write_text(url + "\n")
    alive_file.write_text(f"{alive}\n")
    scenario_file.write_text(f"{scenario}\n")
    skip_file = scratch / "smoke-skip-install.txt"
    skip_file.write_text("skip\n")
    commands = [f"rm /{name}" for name in SMOKE_INPUTS]
    commands += [
        f"write {url_file} /smoke-url.txt",
        f"write {alive_file} /smoke-alive.txt",
        f"write {scenario_file} /smoke-scenario.txt",
        f"write {skip_file} /smoke-skip-install.txt",
    ]
    if moz_log is not None:
        moz_file = scratch / "smoke-moz-log.txt"
        moz_file.write_text(moz_log + "\n")
        commands.append(f"write {moz_file} /smoke-moz-log.txt")
    if user_js is not None:
        commands.append(f"write {user_js} /smoke-user.js")
    return commands


def make_reused_volume(disk: Path, reused: Path, url: str, alive: int, scratch: Path,
                       scenario: str = "page", moz_log: Optional[str] = None,
                       user_js: Optional[Path] = None) -> None:
    """DIAGNOSTIC (issue #512): a copy of an earlier run's data volume, whose store already holds
    Firefox, with the smoke inputs replaced. The probe then skips the import and install."""
    subprocess.run(["cp", "--sparse=always", str(reused), str(disk)], check=True)
    commands = reused_volume_writes(url, alive, scratch, scenario, moz_log, user_js)
    script = scratch / "debugfs-reuse.txt"
    script.write_text("\n".join(commands) + "\n")
    # debugfs -f goes on after an error and exits 0 even when a `write` fails, so the `rm` before
    # each write is what keeps every input current. The probe's checks catch a stale input.
    subprocess.run(["debugfs", "-w", "-f", str(script), str(disk)], check=True, stdout=subprocess.DEVNULL)


SUCCESS = {
    "page": "Firefox installed with rack, started in the COSMIC VM and loaded the test page",
    "tabs": "Firefox in the COSMIC VM ran JavaScript and WebAssembly in three tabs and a second window, and one tab failed without closing the others",
    "crash": "Firefox in the COSMIC VM survived a content-process failure, a browser failure answered by a second application, and started again",
    "tls": "Firefox in the COSMIC VM loaded a page over HTTPS from a server the test CA signed, and refused a server whose certificate nothing trusts",
}


# The harness and QEMU run in a new user and network namespace whose only interface is loopback (T082). QEMU's
# user network maps 10.0.2.2 to the loopback of the namespace it runs in, so the test servers are still reached
# at 10.0.2.2, and the namespace has no route to the outside: a guest connection to a public address fails.
# This replaces the isolation that restrict=on gave, and QEMU's restrict=on would also refuse the host itself.
ISOLATED_MARK = "HATOS_SMOKE_ISOLATED"


def isolation_command(argv: list[str]) -> list[str]:
    """The command that runs this harness again in a new user and network namespace (unshare -r -n)."""
    script = ('ip link set lo up || { echo "smoke-x86-firefox: cannot bring up loopback in the namespace" >&2; '
              'exit 2; }; exec "$0" "$@"')
    return ["unshare", "-r", "-n", "sh", "-c", script, sys.executable, str(Path(__file__).resolve()), *argv]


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
    scenario = args.scenario
    run = run_name(started, scenario)
    run_dir = OUTPUT / run
    run_dir.mkdir(parents=True, exist_ok=False)
    base_firefox = base_archive_firefox_files(image)
    directory = Path("build/firefox/smoke") / f"vm-{os.getpid()}"
    scratch = directory / "scratch"
    scratch.mkdir(parents=True)
    disk = directory / "data.ext4"
    outcome = "not-run"
    tls_good = tls_bad = None
    dns_server = None
    with PageServer(port=GUEST_HTTP_PORT, guest_address=GUEST_HOST) as server, \
            tempfile.TemporaryDirectory(dir=scratch) as inputs, ExitStack() as stack:
        dns_server = stack.enter_context(DnsServer(DNS_RECORDS, port=GUEST_DNS_PORT))
        inputs_dir = Path(inputs)
        bad_url, tls_files = None, ()
        if scenario == "tabs":
            url = server.guest_url + TABS_PATH.lstrip("/")
        else:
            url = args.url or server.guest_url
        if scenario == "tls":
            pki = make_test_pki(inputs_dir)
            tls_good = stack.enter_context(TlsServer(pki.good_cert, pki.good_key, GUEST_TLS_PORT))
            tls_bad = stack.enter_context(TlsServer(pki.bad_cert, pki.bad_key, GUEST_TLS_BAD_PORT))
            url = f"https://{TLS_NAME}:{GUEST_TLS_PORT}/"
            bad_url = f"https://{BAD_TLS_NAME}:{GUEST_TLS_BAD_PORT}/"
            tls_files = ((pki.profile_cert9, "/tls-cert9.db"), (pki.profile_key4, "/tls-key4.db"))
        if args.reuse_volume is not None:
            make_reused_volume(disk, args.reuse_volume, url, args.alive, inputs_dir, scenario, args.moz_log,
                               args.user_js)
        else:
            make_data_volume(disk, catalog, trust, url, args.alive, inputs_dir, scenario, args.moz_log,
                             args.user_js, bad_url, tls_files)
        boot = load_desktop_boot()
        # HATOS diagnostic: --net-capture writes the guest NIC's frames to guest-net.pcap in the run's VM directory.
        capture = directory / "guest-net.pcap" if args.net_capture else None
        vm = boot(directory, scratch, graphical=False, kernel=image, cosmic=True,
                  data_disk=disk, network=True, restrict=GUEST_RESTRICT, capture=capture)
        try:
            outcome = wait_for_end(vm, directory / "serial.log", args.timeout)
            time.sleep(1)  # Let the last request reach the server log.
        finally:
            stop(vm)
    serial_text = (directory / "serial.log").read_text(errors="replace") if (directory / "serial.log").is_file() else ""
    (run_dir / "serial.log").write_text(serial_text, encoding="utf-8")
    requests = server.paths()
    reports = server.reports()
    (run_dir / "server.log").write_text(
        "".join(json.dumps(entry) + "\n" for entry in server.entries()), encoding="utf-8")
    good_events = tls_good.events() if tls_good else []
    bad_events = tls_bad.events() if tls_bad else []
    dns_queries = dns_server.queries() if dns_server else []
    (run_dir / "dns.log").write_text(
        "".join(json.dumps(event) + "\n" for event in dns_queries), encoding="utf-8")
    if scenario == "tls":
        (run_dir / "tls.log").write_text(
            "".join(json.dumps({"server": name, **event}) + "\n"
                    for name, events in (("trusted", good_events), ("untrusted", bad_events))
                    for event in events), encoding="utf-8")
    if scenario == "page":
        checks = (evaluate(serial_text, requests, base_firefox, expected_alive=args.alive)
                  + font_checks(serial_text) + page_font_checks(reports))
    elif scenario == "tls":
        checks = evaluate_tls(serial_text, good_events, bad_events, base_firefox, expected_alive=args.alive)
        checks += font_checks(serial_text)
    elif scenario == "crash":
        checks = evaluate_crash(serial_text, requests, base_firefox, expected_alive=args.alive)
    else:
        checks = evaluate_tabs(serial_text, requests, reports, base_firefox, expected_alive=args.alive)
    passed = overall(checks) and outcome == "ended"
    summary = {
        "run": run,
        "scenario": scenario,
        "url": url,
        "diagnostic": args.url is not None,
        "moz_log": args.moz_log,
        "reused_volume": relative(args.reuse_volume) if args.reuse_volume is not None else None,
        "user_js": relative(args.user_js) if args.user_js is not None else None,
        "image": relative(image),
        "image_sha256": digest(image),
        "catalog_sha256": digest(catalog),
        "alive_seconds": args.alive,
        "probe_outcome": outcome,
        "wall_seconds": round(time.time() - started, 1),
        "bad_url": bad_url,
        "requests": requests,
        "reports": reports,
        "dns_queries": dns_queries,
        "tls": {"trusted": good_events, "untrusted": bad_events} if scenario == "tls" else None,
        "checks": [check._asdict() for check in checks],
        "passed": passed,
        "serial_log": relative(run_dir / "serial.log"),
    }
    (run_dir / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    for check in checks:
        print(f"{'PASS' if check.passed else 'FAIL'}: {check.name}: {check.detail}")
    print(f"probe outcome {outcome}; requests {len(requests)}; reports {len(reports)}; "
          f"summary {relative(run_dir / 'summary.json')}")
    if passed:
        print(f"PASS: {SUCCESS[scenario]}")
        if args.moz_log is not None or args.reuse_volume is not None:
            print("data volume kept:", relative(disk))
        else:
            disk.unlink(missing_ok=True)
        return 0
    print("FAIL: Firefox smoke did not pass; the data volume is kept for inspection:", relative(disk),
          file=sys.stderr)
    return 1


if __name__ == "__main__":
    if os.environ.get(ISOLATED_MARK) != "1":
        if shutil.which("unshare") is None:
            print("smoke-x86-firefox: unshare (util-linux) is needed for the isolated network namespace",
                  file=sys.stderr)
            sys.exit(2)
        os.environ[ISOLATED_MARK] = "1"
        os.execvp("unshare", isolation_command(sys.argv[1:]))  # Does not return.
    sys.exit(main())
