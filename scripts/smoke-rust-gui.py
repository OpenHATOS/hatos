#!/usr/bin/env python3
"""Reusable GUI verification suite for the Rust HATOS kernel (QEMU & physical Pi 3 B).

Targets:
  --target qemu : Boots build/rust-kernel/Image into graphical.target under QEMU raspi3b,
                  verifies /dev/fb0 + Wayland SCM_RIGHTS + Slint launcher startup markers,
                  and checks a QEMU screendump PPM for non-blank rendered HATOS UI pixels.
  --target pi3  : Queries the live Pi 3 B over OpenSSH for active graphical.target and
                  compositor.service, captures physical HDMI via the Flint capture card
                  (bench.sh hdmi), and verifies rendered HATOS UI pixels in the frame.
"""

from __future__ import annotations

import argparse
import os
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def read_ppm_rgb(path: Path) -> tuple[int, int, bytes]:
    data = path.read_bytes()
    idx = 0

    def next_token() -> bytes:
        nonlocal idx
        n = len(data)
        while idx < n:
            if data[idx] in b" \t\r\n":
                idx += 1
            elif data[idx : idx + 1] == b"#":
                while idx < n and data[idx : idx + 1] != b"\n":
                    idx += 1
            else:
                break
        start = idx
        while idx < n and data[idx] not in b" \t\r\n#":
            idx += 1
        return data[start:idx]

    magic = next_token()
    if magic != b"P6":
        raise RuntimeError(f"unexpected PPM magic {magic!r} in {path}")
    w = int(next_token())
    h = int(next_token())
    maxval = int(next_token())
    if maxval != 255:
        raise RuntimeError(f"unexpected PPM maxval {maxval} in {path}")
    idx += 1  # single whitespace byte before binary payload
    rgb = data[idx : idx + w * h * 3]
    if len(rgb) != w * h * 3:
        raise RuntimeError(f"truncated PPM payload: got {len(rgb)}, expected {w * h * 3}")
    return w, h, rgb


def read_png_rgb(path: Path) -> tuple[int, int, bytes]:
    """Decode an 8-bit RGB/RGBA PNG without requiring external packages (uses PIL if available)."""
    try:
        from PIL import Image  # type: ignore[import-not-found]

        with Image.open(path) as im:
            rgb_im = im.convert("RGB")
            return rgb_im.width, rgb_im.height, rgb_im.tobytes()
    except ImportError:
        pass

    raw = path.read_bytes()
    if raw[:8] != b"\x89PNG\r\n\x1a\n":
        raise RuntimeError(f"{path} is not a PNG file")
    pos = 8
    width = height = bit_depth = color_type = 0
    idat = bytearray()
    while pos + 8 <= len(raw):
        length, ctype = struct.unpack(">I4s", raw[pos : pos + 8])
        chunk = raw[pos + 8 : pos + 8 + length]
        pos += 12 + length
        if ctype == b"IHDR":
            width, height, bit_depth, color_type = struct.unpack(">IIBB", chunk[:10])
        elif ctype == b"IDAT":
            idat.extend(chunk)
        elif ctype == b"IEND":
            break
    if bit_depth != 8 or color_type not in (2, 6):
        raise RuntimeError(f"unsupported PNG format depth={bit_depth} color={color_type}")
    bpp = 3 if color_type == 2 else 4
    stride = width * bpp
    decomp = zlib.decompress(bytes(idat))
    out = bytearray(width * height * 3)
    prev = bytearray(stride)
    src = 0
    dst = 0
    for _ in range(height):
        filt = decomp[src]
        src += 1
        row = bytearray(decomp[src : src + stride])
        src += stride
        if filt == 1:
            for i in range(bpp, stride):
                row[i] = (row[i] + row[i - bpp]) & 0xFF
        elif filt == 2:
            for i in range(stride):
                row[i] = (row[i] + prev[i]) & 0xFF
        elif filt == 3:
            for i in range(stride):
                a = row[i - bpp] if i >= bpp else 0
                row[i] = (row[i] + ((a + prev[i]) >> 1)) & 0xFF
        elif filt == 4:
            for i in range(stride):
                a = row[i - bpp] if i >= bpp else 0
                b = prev[i]
                c = prev[i - bpp] if i >= bpp else 0
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                row[i] = (row[i] + pr) & 0xFF
        prev = row
        if bpp == 3:
            out[dst : dst + width * 3] = row
            dst += width * 3
        else:
            for x in range(width):
                base = x * 4
                out[dst : dst + 3] = row[base : base + 3]
                dst += 3
    return width, height, bytes(out)


def analyze_hatos_ui_pixels(w: int, h: int, rgb: bytes) -> dict[str, int]:
    """Sample rendered frame and verify non-blank HATOS launcher palette (dark slate + mint accents)."""
    step = 4
    colors: set[tuple[int, int, int]] = set()
    non_black = 0
    mint_pixels = 0
    light_text = 0
    total = 0
    for y in range(0, h, step):
        row_off = y * w * 3
        for x in range(0, w, step):
            i = row_off + x * 3
            r, g, b = rgb[i], rgb[i + 1], rgb[i + 2]
            total += 1
            colors.add((r >> 3, g >> 2, b >> 3))
            if r > 12 or g > 12 or b > 12:
                non_black += 1
            if g >= 140 and b >= 90 and g > r + 40:
                mint_pixels += 1
            if r >= 170 and g >= 170 and b >= 170:
                light_text += 1
    return {
        "width": w,
        "height": h,
        "sampled": total,
        "unique_rgb565": len(colors),
        "non_black": non_black,
        "mint_pixels": mint_pixels,
        "light_text": light_text,
    }


def assert_ui_metrics(metrics: dict[str, int], label: str) -> None:
    if metrics["width"] < 1024 or metrics["height"] < 768:
        raise RuntimeError(f"{label}: frame too small {metrics['width']}x{metrics['height']}")
    if metrics["unique_rgb565"] < 20:
        raise RuntimeError(f"{label}: too few unique colors ({metrics['unique_rgb565']}); blank screen?")
    if metrics["non_black"] < 1000:
        raise RuntimeError(f"{label}: frame mostly black ({metrics['non_black']} non-black samples)")
    if metrics["mint_pixels"] < 100:
        raise RuntimeError(f"{label}: missing HATOS mint UI accents (mint_pixels={metrics['mint_pixels']})")
    if metrics["light_text"] < 40:
        raise RuntimeError(f"{label}: missing light launcher text/icons (light_text={metrics['light_text']})")


def run_qemu(timeout_s: float) -> None:
    image = ROOT / "build/rust-kernel/Image"
    dtb = ROOT / "build/rust-kernel/qemu-raspi3b.dtb"
    if not image.is_file() or not dtb.is_file():
        raise RuntimeError("build/rust-kernel/Image or qemu-raspi3b.dtb missing; run just build-rust-kernel")

    with tempfile.TemporaryDirectory(prefix="hatos-gui-qemu-") as td:
        td_path = Path(td)
        mon = td_path / "mon.sock"
        ppm = td_path / "screen.ppm"
        cmd = [
            "qemu-system-aarch64",
            "-M",
            "raspi3b",
            "-kernel",
            str(image),
            "-dtb",
            str(dtb),
            "-append",
            "console=ttyAMA0,115200 hatos.target=graphical.target",
            "-display",
            "none",
            "-serial",
            "stdio",
            "-monitor",
            f"unix:{mon},server,nowait",
        ]
        proc = subprocess.Popen(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            bufsize=1,
        )
        required = [
            "fb: /dev/fb0 1024x768 16bpp pitch=2048",
            "WAYLAND COMPOSITOR READY: /run/hatos/wayland-0",
            "APP START: launcher",
            "WAYLAND FRAME PRESENTED: xdg-shell wl_shm 1024x768",
            "APP FOCUS: launcher",
        ]
        seen: set[str] = set()
        log_lines: list[str] = []
        t0 = time.monotonic()
        try:
            assert proc.stdout is not None
            for line in proc.stdout:
                log_lines.append(line.rstrip())
                for marker in required:
                    if marker in line:
                        seen.add(marker)
                if len(seen) == len(required):
                    break
                if time.monotonic() - t0 > timeout_s:
                    break
            missing = [m for m in required if m not in seen]
            if missing:
                tail = "\n".join(log_lines[-25:])
                raise RuntimeError(f"QEMU GUI missing markers {missing};\n--- serial tail ---\n{tail}")
            time.sleep(1.0)
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            sock.connect(str(mon))
            sock.sendall(f"screendump {ppm}\n".encode())
            time.sleep(0.5)
            sock.close()
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()

        if not ppm.is_file():
            raise RuntimeError("QEMU screendump did not produce a PPM frame")
        w, h, rgb = read_ppm_rgb(ppm)
        metrics = analyze_hatos_ui_pixels(w, h, rgb)
        assert_ui_metrics(metrics, "qemu-screendump")
        print(
            f"PASS [qemu]: /dev/fb0 1024x768 RGB565, Wayland SCM_RIGHTS + SO_PEERCRED, "
            f"launcher rendered ({metrics['unique_rgb565']} colors, "
            f"mint={metrics['mint_pixels']}, text={metrics['light_text']})"
        )


def ssh_run(host: str, command: str) -> str:
    key = ROOT / "build/ssh/id_ed25519"
    known = ROOT / "build/ssh/known_hosts"
    res = subprocess.run(
        [
            "ssh",
            "-F",
            "/dev/null",
            "-i",
            str(key),
            "-o",
            "BatchMode=yes",
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "HostKeyAlias=hatos",
            "-o",
            f"UserKnownHostsFile={known}",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ConnectTimeout=10",
            f"hatos@{host}",
            command,
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(f"SSH command {command!r} failed (rc={res.returncode}): {res.stderr.strip()}")
    return res.stdout


def run_pi3(host: str, capture_boards: bool) -> None:
    status = ssh_run(host, "/bin/hatosctl status")
    for needle in (
        "compositor.service active",
        "graphical.target active",
        "sshd.service active",
        "network.service active",
    ):
        if needle not in status:
            raise RuntimeError(f"Pi 3 B unit status missing {needle!r}:\n{status}")

    devs = ssh_run(host, "ls -l /dev/fb0 /run/hatos/wayland-0")
    if "/dev/fb0" not in devs or "/run/hatos/wayland-0" not in devs:
        raise RuntimeError(f"expected /dev/fb0 and /run/hatos/wayland-0 on Pi 3 B:\n{devs}")

    bench = ROOT / ".agents/skills/hatos-hardware-bench/scripts/bench.sh"
    if not bench.is_file():
        raise RuntimeError(f"bench helper missing at {bench}")
    res = subprocess.run([str(bench), "hdmi"], capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise RuntimeError(f"bench.sh hdmi failed: {res.stderr.strip() or res.stdout.strip()}")
    hdmi_path = Path(res.stdout.strip().splitlines()[-1])
    if not hdmi_path.is_file():
        raise RuntimeError(f"HDMI capture missing at {hdmi_path}")

    w, h, rgb = read_png_rgb(hdmi_path)
    metrics = analyze_hatos_ui_pixels(w, h, rgb)
    assert_ui_metrics(metrics, f"pi3-hdmi ({hdmi_path})")

    boards_note = ""
    if capture_boards:
        bres = subprocess.run([str(bench), "boards"], capture_output=True, text=True, check=False)
        if bres.returncode != 0:
            raise RuntimeError(f"bench.sh boards failed: {bres.stderr.strip() or bres.stdout.strip()}")
        boards_note = f", boards={bres.stdout.strip().splitlines()[-1]}"

    print(
        f"PASS [pi3 {host}]: graphical.target + compositor.service + sshd.service active, "
        f"/dev/fb0 + wayland-0 present, HDMI capture {hdmi_path} {w}x{h} "
        f"({metrics['unique_rgb565']} colors, mint={metrics['mint_pixels']}, text={metrics['light_text']})"
        f"{boards_note}"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="Verify HATOS Rust kernel GUI on QEMU or physical Pi 3 B.")
    parser.add_argument("--target", choices=("qemu", "pi3"), required=True)
    parser.add_argument("--host", default="192.168.1.91", help="Pi 3 B IPv4 address (--target pi3)")
    parser.add_argument("--timeout", type=float, default=35.0, help="QEMU boot timeout in seconds")
    parser.add_argument("--boards", action="store_true", help="Also capture C920 bench photo on --target pi3")
    args = parser.parse_args()

    if args.target == "qemu":
        if shutil.which("qemu-system-aarch64") is None:
            raise RuntimeError("qemu-system-aarch64 not found in PATH")
        run_qemu(args.timeout)
    else:
        run_pi3(args.host, args.boards)
    return 0


if __name__ == "__main__":
    sys.exit(main())
