#!/usr/bin/env python3
"""Force a kernel panic (`hatos.test=panic`) and check the structured panic record.

Boots the default Rust kernel in headless QEMU raspi3b and asserts:

* serial carries exactly one record whose header starts with
  `HATOS1 kind=panic sev=fatal` and whose body has `msg=`, `loc=`, `build=`
  and at least one `bt=` line;
* `build=` is the build ID that `just build-rust-kernel` stamped
  (`build/rust-kernel/Image.build-id`), and `scripts/hatos_symbolize.py`
  resolves the first `bt=` frame to the kernel panic handler in
  `build/rust-kernel/Image.sym`;
* a QMP `screendump` of the framebuffer shows the panic screen: the hat logo
  region and the "HATOS kernel panic" title region hold foreground pixels.
"""
from __future__ import annotations

import json
import os
import re
from pathlib import Path
import select
import socket
import subprocess
import sys
import tempfile
import time

import hatos_symbolize
from rust_smoke_common import ROOT, read_until, spawn_qemu_console

HEADER = b"HATOS1 kind=panic sev=fatal"
# Panic-screen background 0x101828 after the RGB565 round trip.
BACKGROUND = (16, 24, 40)
# Layout as kernel-core `obs::screen::draw_panic` computes it (keep in step
# with `logo_scale` and `LOGO_TOP` there). The logo size is read from the
# generated bitmap so a regenerated logo needs no change here.
LOGO_DATA = ROOT / "kernel/crates/kernel-core/src/obs/logo_data.rs"
CELL_W, CELL_H = 8, 13
LOGO_TOP = CELL_H
TITLE = "HATOS kernel panic"
BUILD_LINE = re.compile(rb"build=[0-9a-f]{16}")
TEST_MSG = b"msg=hatos.test=panic"


def logo_size(path: Path = LOGO_DATA) -> tuple[int, int]:
    """`LOGO_W` and `LOGO_H` from the generated logo bitmap."""
    text = path.read_text()
    size = [re.search(rf"^pub const {name}: usize = (\d+);$", text, re.M) for name in ("LOGO_W", "LOGO_H")]
    if not all(size):
        raise RuntimeError(f"no LOGO_W/LOGO_H in {path}")
    return int(size[0].group(1)), int(size[1].group(1))


def panic_record(log: bytes) -> list[bytes]:
    """Return the lines of the single panic record in `log` (header first)."""
    return hatos_symbolize.panic_record(log)


def check_record(record: list[bytes]) -> None:
    """Require `msg=` naming the test option, `loc=` and at least one `bt=` line."""
    body = record[1:]
    msg = [line for line in body if line.startswith(b"msg=")]
    if msg != [TEST_MSG]:
        raise RuntimeError(f"panic record lacks msg=hatos.test=panic: {record!r}")
    if not any(line.startswith(b"loc=") for line in body):
        raise RuntimeError(f"panic record lacks loc=: {record!r}")
    if not any(line.startswith(b"bt=0x") for line in body):
        raise RuntimeError(f"panic record lacks bt=: {record!r}")
    if not any(BUILD_LINE.fullmatch(line) for line in body):
        raise RuntimeError(f"panic record lacks build=<16 hex digits>: {record!r}")


def check_build(record: list[bytes], build_id_file: Path, symbols: Path) -> str:
    """`build=` matches the stamped ID and the first frame is the panic handler."""
    expected = build_id_file.read_text().strip()
    build = next(line[6:].decode() for line in record if line.startswith(b"build="))
    if build != expected:
        raise RuntimeError(f"panic record build={build}, expected {expected} from {build_id_file}")
    text = b"\n".join(record).decode(errors="replace")
    frames = [line for line in hatos_symbolize.symbolize(text, hatos_symbolize.load_symbols(symbols))
              if line.startswith("bt=")]
    if not frames or "obs::panic+" not in frames[0]:
        raise RuntimeError(f"first frame does not resolve to the panic handler: {frames[:1]!r}")
    return frames[0].split(" ", 1)[1]


def read_ppm(path: Path) -> tuple[int, int, bytes]:
    """Parse a binary P6 PPM as written by QEMU `screendump`."""
    data = path.read_bytes()
    fields: list[bytes] = []
    pos = 0
    while len(fields) < 4:
        while data[pos : pos + 1].isspace():
            pos += 1
        if data[pos : pos + 1] == b"#":
            pos = data.index(b"\n", pos) + 1
            continue
        end = pos
        while not data[end : end + 1].isspace():
            end += 1
        fields.append(data[pos:end])
        pos = end
    if fields[0] != b"P6" or fields[3] != b"255":
        raise RuntimeError(f"unexpected PPM header {fields!r}")
    width, height = int(fields[1]), int(fields[2])
    return width, height, data[pos + 1 : pos + 1 + width * height * 3]


def foreground(img: tuple[int, int, bytes], box: tuple[int, int, int, int]) -> int:
    """Count pixels in `box` (x0, y0, x1, y1) that differ clearly from the background."""
    width, _, rgb = img
    x0, y0, x1, y1 = box
    count = 0
    for y in range(y0, y1):
        for x in range(x0, x1):
            i = (y * width + x) * 3
            if max(abs(rgb[i + c] - BACKGROUND[c]) for c in range(3)) > 24:
                count += 1
    return count


def regions(width: int, height: int) -> tuple[tuple[int, ...], tuple[int, ...]]:
    """Return the hat and title boxes as `obs::screen::draw_panic` lays them out."""
    logo_w, logo_h = logo_size()
    scale = max(min(height // 4 // logo_h, width // logo_w), 1)
    hat_w, hat_h = logo_w * scale, logo_h * scale
    hat_x = max(width - hat_w, 0) // 2
    hat = (hat_x, LOGO_TOP, hat_x + hat_w, LOGO_TOP + hat_h)
    title_scale = 2 if width >= 800 else 1
    title_w = len(TITLE) * CELL_W * title_scale
    y = LOGO_TOP + hat_h + CELL_H
    title = ((width - title_w) // 2, y, (width - title_w) // 2 + title_w, y + CELL_H * title_scale)
    return hat, title


def drain(proc: subprocess.Popen[bytes], buf: bytearray, seconds: float) -> None:
    """Append everything the guest prints in the next `seconds` to `buf`."""
    assert proc.stdout is not None
    deadline = time.monotonic() + seconds
    while (left := deadline - time.monotonic()) > 0:
        ready, _, _ = select.select([proc.stdout], [], [], left)
        if ready:
            chunk = os.read(proc.stdout.fileno(), 4096)
            if not chunk:
                return
            buf.extend(chunk)


def qmp_cmd(qfile, payload: dict) -> dict:
    qfile.write(json.dumps(payload) + "\n")
    qfile.flush()
    while True:
        line = qfile.readline()
        if not line:
            raise RuntimeError("QMP closed unexpectedly")
        msg = json.loads(line)
        if "error" in msg:
            raise RuntimeError(f"QMP error: {msg}")
        if "return" in msg:
            return msg


def check_screen(qmp: Path, ppm: Path) -> str:
    """Screendump until the panic screen appears (it is drawn after serial)."""
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.connect(str(qmp))
    try:
        qfile = sock.makefile("rw", buffering=1)
        qfile.readline()  # greeting
        qmp_cmd(qfile, {"execute": "qmp_capabilities"})
        deadline = time.monotonic() + 15
        while True:
            qmp_cmd(qfile, {"execute": "screendump", "arguments": {"filename": str(ppm)}})
            img = read_ppm(ppm)
            hat, title = regions(img[0], img[1])
            hat_px, title_px = foreground(img, hat), foreground(img, title)
            if hat_px > 500 and title_px > 200:
                return f"{img[0]}x{img[1]} hat={hat_px}px title={title_px}px"
            if time.monotonic() > deadline:
                raise RuntimeError(
                    f"panic screen not drawn: {img[0]}x{img[1]} hat={hat_px}px title={title_px}px"
                )
            time.sleep(0.5)
    finally:
        sock.close()


def main() -> None:
    build = ROOT / "build"
    build.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="hatos-panic-") as directory:
        qmp = Path(directory) / "qmp.sock"
        ppm = Path(directory) / "panic.ppm"
        guest, log = spawn_qemu_console(
            extra_cmdline="hatos.test=panic",
            qmp=qmp,
        )
        ok = False
        try:
            read_until(guest, log, HEADER, timeout=60)
            read_until(guest, log, b"\nbt=", timeout=10, start=log.find(HEADER))
            screen = check_screen(qmp, ppm)
            # Give a duplicate record (re-entry, second CPU) time to show up.
            drain(guest, log, 2.0)
            record = panic_record(bytes(log))
            check_record(record)
            kernel = ROOT / "build/rust-kernel"
            frame = check_build(record, kernel / "Image.build-id", kernel / "Image.sym")
            ok = True
        finally:
            guest.terminate()
            try:
                guest.wait(timeout=5)
            except subprocess.TimeoutExpired:
                guest.kill()
                guest.wait()
            log_bytes = bytes(log)
            (build / "rust-panic-smoke.log").write_bytes(log_bytes)
            if ppm.is_file():
                (build / "rust-panic-smoke.ppm").write_bytes(ppm.read_bytes())
            if not ok:
                print(log_bytes.decode(errors="replace")[-6000:])
    print(
        f"PASS: forced kernel panic wrote one HATOS1 panic record "
        f"({len(record) - 1} body lines, first frame {frame}) and drew the panic screen ({screen})"
    )


if __name__ == "__main__":
    try:
        main()
    except RuntimeError as error:
        print(f"FAIL: {error}", file=sys.stderr)
        sys.exit(1)
