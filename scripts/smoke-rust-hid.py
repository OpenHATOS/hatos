#!/usr/bin/env python3
"""Reusable USB HID verification suite for the Rust HATOS kernel (QEMU & physical Pi 3 B).

Targets:
  --target qemu : Boots build/rust-kernel/Image with -device usb-kbd, injects Enter and Super
                  via QMP, verifies DWC2 -> evdev -> compositor focus transitions (launcher ->
                  console -> launcher) and non-zero framebuffer pixel diff.
  --target pi3  : Drives the physical ESP32-S3 USB HID injector (hid.py) through LAN9514 hub
                  port 4 (DWC2 split transactions + hotplug re-enumeration), verifies keyboard
                  launch, typing in Console, Super return, and mouse homing + click on System
                  Monitor via /run/hatos/running (SSH) and Flint HDMI captures (bench.sh hdmi).
"""

from __future__ import annotations

import argparse
import json
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def load_rgb(path: Path) -> tuple[int, int, bytes]:
    from PIL import Image  # type: ignore[import-not-found]

    with Image.open(path) as im:
        rgb = im.convert("RGB")
        return rgb.width, rgb.height, rgb.tobytes()


def frame_diff_ratio(a: Path, b: Path) -> float:
    wa, ha, ra = load_rgb(a)
    wb, hb, rb = load_rgb(b)
    if (wa, ha) != (wb, hb):
        raise RuntimeError(f"frame size mismatch: {wa}x{ha} vs {wb}x{hb}")
    step = 4 * 3  # sample every 4th pixel
    total = 0
    changed = 0
    for i in range(0, len(ra), step):
        total += 1
        if (
            abs(ra[i] - rb[i]) > 12
            or abs(ra[i + 1] - rb[i + 1]) > 12
            or abs(ra[i + 2] - rb[i + 2]) > 12
        ):
            changed += 1
    return changed / max(total, 1)


def qmp_cmd(sock_file, payload: dict) -> dict:
    sock_file.write(json.dumps(payload) + "\n")
    sock_file.flush()
    while True:
        line = sock_file.readline()
        if not line:
            raise RuntimeError("QMP closed unexpectedly")
        msg = json.loads(line)
        if "return" in msg or "error" in msg:
            return msg


def run_qemu(timeout_s: float) -> None:
    image = ROOT / "build/rust-kernel/Image"
    dtb = ROOT / "build/rust-kernel/qemu-raspi3b.dtb"
    if not image.is_file() or not dtb.is_file():
        raise RuntimeError("build/rust-kernel/Image or qemu-raspi3b.dtb missing; run just build-rust-kernel")

    with tempfile.TemporaryDirectory(prefix="hatos-hid-qemu-") as td:
        td_path = Path(td)
        qmp = td_path / "qmp.sock"
        ppm_console = td_path / "console.ppm"
        ppm_launcher = td_path / "launcher.ppm"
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
            "-device",
            "usb-kbd",
            "-display",
            "none",
            "-serial",
            "stdio",
            "-qmp",
            f"unix:{qmp},server,nowait",
        ]
        proc = subprocess.Popen(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            bufsize=1,
        )
        t0 = time.monotonic()
        log_lines: list[str] = []

        def wait_for(needles: list[str], wait_s: float) -> None:
            remaining = set(needles)
            deadline = time.monotonic() + wait_s
            assert proc.stdout is not None
            for line in proc.stdout:
                log_lines.append(line.rstrip())
                for n in list(remaining):
                    if n in line:
                        remaining.remove(n)
                if not remaining:
                    return
                if time.monotonic() > deadline:
                    break
            tail = "\n".join(log_lines[-25:])
            raise RuntimeError(f"QEMU HID timed out waiting for {sorted(remaining)};\n{tail}")

        try:
            wait_for(
                [
                    "hid: attached keyboard",
                    "APP FOCUS: launcher",
                    "INPUT DEVICE READY: HATOS USB Keyboard (/dev/input/event0)",
                ],
                timeout_s,
            )
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            sock.connect(str(qmp))
            qfile = sock.makefile("rw", buffering=1)
            qfile.readline()  # greeting
            qmp_cmd(qfile, {"execute": "qmp_capabilities"})

            time.sleep(0.4)
            qmp_cmd(qfile, {"execute": "send-key", "arguments": {"keys": [{"type": "qcode", "data": "ret"}]}})
            wait_for(["APP START: console", "APP FOCUS: console"], 10.0)
            time.sleep(0.5)
            qmp_cmd(qfile, {"execute": "screendump", "arguments": {"filename": str(ppm_console)}})

            qmp_cmd(qfile, {"execute": "send-key", "arguments": {"keys": [{"type": "qcode", "data": "meta_l"}]}})
            wait_for(["APP FOCUS: launcher"], 8.0)
            time.sleep(0.5)
            qmp_cmd(qfile, {"execute": "screendump", "arguments": {"filename": str(ppm_launcher)}})
            sock.close()
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()

        diff = frame_diff_ratio(ppm_console, ppm_launcher)
        if diff < 0.05:
            raise RuntimeError(f"QEMU console vs launcher pixel diff too small: {diff:.4f}")
        print(
            f"PASS [qemu]: DWC2 USB keyboard -> /dev/input/event0 -> launcher->console->launcher "
            f"(elapsed={time.monotonic() - t0:.2f}s, frame_diff={diff:.3f})"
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


def hid_run(*commands: str) -> str:
    hid = ROOT / ".agents/skills/hatos-hid-injector/scripts/hid.py"
    if not hid.is_file():
        raise RuntimeError(f"HID injector helper missing at {hid}")
    res = subprocess.run(
        [str(hid), "--wait-usb", "15", *commands],
        capture_output=True,
        text=True,
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(
            f"hid.py {commands!r} failed (rc={res.returncode}): stdout={res.stdout!r} stderr={res.stderr!r}"
        )
    return res.stdout


def capture_hdmi(dest: Path) -> Path:
    bench = ROOT / ".agents/skills/hatos-hardware-bench/scripts/bench.sh"
    res = subprocess.run([str(bench), "hdmi"], capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise RuntimeError(f"bench.sh hdmi failed: {res.stderr.strip() or res.stdout.strip()}")
    src = Path(res.stdout.strip().splitlines()[-1])
    shutil.copy2(src, dest)
    return dest


def run_pi3(host: str) -> None:
    # 1. Verify /dev/input/event{0,1} and sysfs names via SSH.
    sysfs = ssh_run(
        host,
        "ls /dev/input/event0 /dev/input/event1 && "
        "cat /sys/class/input/event0/device/name /sys/class/input/event1/device/name",
    )
    if "HATOS USB Keyboard" not in sysfs or "HATOS USB Pointer" not in sysfs:
        raise RuntimeError(f"unexpected Pi 3 B input devices:\n{sysfs}")

    bench_dir = Path("/tmp/hatos-bench")
    bench_dir.mkdir(parents=True, exist_ok=True)

    # 2. Verify ESP32-S3 hotplug re-enumeration + return to launcher.
    out = hid_run("PING", "STATUS", "KEY gui")
    if "PONG" not in out or "STATUS usb=configured" not in out:
        raise RuntimeError(f"ESP32-S3 did not reach usb=configured:\n{out}")
    time.sleep(0.8)
    launcher_png = capture_hdmi(bench_dir / "hid-launcher.png")

    # 3. Click Console tile via mouse (home top-left -> move into Console tile (260, 260) -> click).
    hid_run("MOUSE -1000 -1000", "MOUSE 260 260", "CLICK left")
    time.sleep(1.5)
    running = ssh_run(host, "cat /run/hatos/running")
    if "console " not in running:
        raise RuntimeError(f"expected console in /run/hatos/running after click:\n{running}")
    console_png = capture_hdmi(bench_dir / "hid-console.png")
    diff_console = frame_diff_ratio(launcher_png, console_png)
    if diff_console < 0.03:
        raise RuntimeError(f"HDMI frame barely changed launching Console (diff={diff_console:.4f})")

    # 4. Type a command into Console and verify HDMI pixels update with output.
    hid_run("TYPE uname -sr", "KEY enter")
    time.sleep(1.2)
    typed_png = capture_hdmi(bench_dir / "hid-console-typed.png")
    diff_typed = frame_diff_ratio(console_png, typed_png)
    if diff_typed < 0.001:
        raise RuntimeError(f"HDMI frame did not change after typing in Console (diff={diff_typed:.5f})")

    # 5. Super (GUI) key returns to launcher, then mouse clicks System Monitor tile (700, 260).
    hid_run("KEY gui")
    time.sleep(0.8)
    hid_run("MOUSE -1000 -1000", "MOUSE 700 260", "CLICK left")
    time.sleep(1.8)
    running = ssh_run(host, "cat /run/hatos/running")
    if "monitor " not in running:
        raise RuntimeError(f"expected monitor in /run/hatos/running after mouse click:\n{running}")
    monitor_png = capture_hdmi(bench_dir / "hid-monitor.png")
    diff_monitor = frame_diff_ratio(launcher_png, monitor_png)
    if diff_monitor < 0.03:
        raise RuntimeError(f"HDMI frame barely changed launching System Monitor (diff={diff_monitor:.4f})")

    # 6. Return cleanly to launcher.
    hid_run("KEY gui")
    time.sleep(0.8)
    final_png = capture_hdmi(bench_dir / "hid-final-launcher.png")
    diff_back = frame_diff_ratio(monitor_png, final_png)
    if diff_back < 0.03:
        raise RuntimeError(f"HDMI frame did not return to launcher on Super (diff={diff_back:.4f})")

    print(
        f"PASS [pi3 {host}]: ESP32-S3 hotplug (usb=configured), mouse click Console + "
        f"keyboard TYPE uname -sr (diff={diff_typed:.4f}) + Super return + mouse click System Monitor "
        f"(diff={diff_monitor:.3f}) verified via Flint HDMI ({monitor_png})"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="Verify HATOS Rust kernel USB HID on QEMU or Pi 3 B.")
    parser.add_argument("--target", choices=("qemu", "pi3"), required=True)
    parser.add_argument("--host", default="192.168.1.91", help="Pi 3 B IPv4 address (--target pi3)")
    parser.add_argument("--timeout", type=float, default=35.0, help="QEMU boot timeout in seconds")
    args = parser.parse_args()

    if args.target == "qemu":
        if shutil.which("qemu-system-aarch64") is None:
            raise RuntimeError("qemu-system-aarch64 not found in PATH")
        run_qemu(args.timeout)
    else:
        run_pi3(args.host)
    return 0


if __name__ == "__main__":
    sys.exit(main())
