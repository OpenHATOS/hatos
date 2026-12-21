#!/usr/bin/env python3
"""Install the x86-64 desktop from its ISO, boot it from the disk and open slashdot.org in Firefox.

QEMU mode (default) boots build/x86-installer-iso/hatos-installer.iso on a disposable NVMe disk:

1. The ISO boots the Iced installer. The screen is captured and read (OCR) before the erase
   challenge "erase nvme0n1" is typed and Enter is sent.
2. The installer reports INSTALL OK. Its result page is captured and read, then Enter powers off.
3. The installed system boots from the disk alone (no ISO) with a VirtIO NIC whose frames are
   captured. The COSMIC greeter is captured; the guest password is typed to log in.
4. The COSMIC launcher is opened with Super, "terminal" is typed and COSMIC Terminal is started.
5. `rack run firefox https://slashdot.org` is typed in the terminal. Firefox loads the page; the
   screen is captured and read, and the guest capture must show slashdot.org (DNS query or TLS SNI).

The evidence of each attempt (serial logs, screenshots, OCR text, guest-net.pcap, summary.json)
stays under build/x86-installer-iso/runs/. Every step has a timeout and a check; a failed attempt
is retried up to the attempt cap (5 for QEMU, 3 for the mini PC via `--mode hardware`).

Exit status: 0 the attempt passed; 1 every attempt failed; 2 missing inputs (nothing was booted).
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time

from hatos_launch import qmp_request

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "build/x86-installer-iso"
ISO = OUT / "hatos-installer.iso"
PASSWORD_FILE = OUT / "guest-password"
OVMF = Path(os.environ.get("OVMF_DIR", "/usr/share/edk2/ovmf"))
URL = "https://slashdot.org"
CHALLENGE = "erase nvme0n1"
DISK_GIB = 12
QEMU_ATTEMPTS = 5
HARDWARE_ATTEMPTS = 3

# Serial console markers.
INSTALLER_CONFIRM = "HATOS installer: CONFIRM /dev/nvme0n1"
INSTALLER_OK = "HATOS installer: INSTALL OK Boot"
INSTALLED_TARGET = "HATOS system manager PID 1 target=cosmic-probe.target"
INSTALLED_ROOT = "ext4 root mounted read-only: hatos-system-a"
INSTALLED_DATA = "HATOS x86 ext4 /data mounted"
GREETER_LOG = "cosmic_greeter::greeter"
SESSION_LOGIN = "HATOS COSMIC authenticated session uid=1001"

# QMP qcode names for the characters the script types.
PUNCTUATION = {
    " ": ["spc"],
    ".": ["dot"],
    "/": ["slash"],
    ":": ["shift", "semicolon"],
    "-": ["minus"],
    "_": ["shift", "minus"],
    "=": ["equal"],
    "+": ["shift", "equal"],
    ",": ["comma"],
    "@": ["shift", "2"],
    "&": ["shift", "7"],
}


class Check:
    def __init__(self, name: str):
        self.name = name
        self.ok = False
        self.detail = ""

    def record(self, ok: bool, detail: str) -> "Check":
        self.ok = bool(ok)
        self.detail = detail
        return self


def ppm_frame(path: Path) -> tuple[int, int, bytes]:
    with path.open("rb") as frame:
        magic = frame.readline()
        if magic.strip() != b"P6":
            raise RuntimeError(f"Unexpected QEMU screenshot format in {path}: {magic!r}")
        width, height = map(int, frame.readline().split())
        levels = int(frame.readline())
        if levels != 255:
            raise RuntimeError(f"Unexpected QEMU screenshot levels in {path}: {levels}")
        rgb = frame.read()
    if len(rgb) != width * height * 3:
        raise RuntimeError(f"Truncated screenshot {path}: {len(rgb)} bytes for {width}x{height}")
    return width, height, rgb


def frames_differ(a: tuple[int, int, bytes], b: tuple[int, int, bytes]) -> float:
    """Fraction of sampled pixels that differ between two same-size RGB frames."""
    width, height, left = a
    if b[0] != width or b[1] != height:
        return 1.0
    right = b[2]
    step = 8
    total = different = 0
    for y in range(0, height, step):
        for x in range(0, width, step):
            i = 3 * (y * width + x)
            total += 1
            if max(abs(left[i] - right[i]), abs(left[i + 1] - right[i + 1]),
                   abs(left[i + 2] - right[i + 2])) > 24:
                different += 1
    return different / max(total, 1)


def ocr(image: Path) -> str:
    """Read the text in an image with tesseract; the text is kept beside the image."""
    result = subprocess.run(
        ["tesseract", str(image), "stdout"], capture_output=True, text=True, timeout=120,
    )
    text = result.stdout if result.returncode == 0 else f"tesseract failed: {result.stderr}"
    image.with_suffix(".txt").write_text(text)
    return text


def ocr_words(text: str) -> list[str]:
    return re.findall(r"[A-Za-z0-9][A-Za-z0-9'._/-]*", text)


def excerpt(text: str, limit: int = 16) -> str:
    return " | ".join(ocr_words(text)[:limit])


def flat(text: str) -> str:
    return " ".join(text.lower().split())


def launcher_open(text: str) -> bool:
    # OCR sometimes drops the leading T of "Type to search apps...".
    return "to search" in flat(text)


def wait_log(vm, log: Path, marker: str, seconds: float, fail: tuple[str, ...] = ()) -> str:
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if log.exists():
            text = log.read_text(errors="replace")
            if marker in text:
                return text
            end = text.rfind("\n") + 1
            for needle in ("Kernel panic", "/init exit=", "HATOS installer: ERROR:") + fail:
                if needle in text[:end]:
                    raise RuntimeError(f"Guest failure {needle!r} while waiting for {marker!r}: see {log}")
        if vm is not None and vm.poll() is not None:
            break
        time.sleep(0.25)
    raise RuntimeError(f"Missing {marker!r} after {seconds:.0f} s: see {log}")


def qmp_open(path: Path):
    deadline = time.monotonic() + 30
    while True:
        try:
            sock = socket.socket(socket.AF_UNIX)
            sock.settimeout(60)
            sock.connect(str(path))
            break
        except OSError:
            if time.monotonic() > deadline:
                raise
            time.sleep(0.1)
    stream = sock.makefile("rwb", buffering=0)
    stream.readline()
    qmp_request(stream, "qmp_capabilities")
    return sock, stream


class Qemu:
    """One QEMU process with its QMP connection (opened lazily)."""

    def __init__(self, args: list[str]):
        self.vm = subprocess.Popen(args, cwd=ROOT)
        self.sock = None
        self.stream = None

    def qmp(self, monitor: Path):
        if self.stream is None:
            self.sock, self.stream = qmp_open(monitor)
        return self.stream

    def send(self, keys: list[str], hold: int = 60) -> None:
        qmp_request(self.stream, "send-key", {
            "keys": [{"type": "qcode", "data": key} for key in keys],
            "hold-time": hold,
        })

    def press(self, *keys: str, pause: float = 0.15) -> None:
        self.send(list(keys))
        time.sleep(pause)

    def type_text(self, text: str, delay: float = 0.06) -> None:
        for character in text:
            self.send(key_codes(character))
            time.sleep(delay)

    def screenshot(self, path: Path, pause: float = 0.2) -> Path:
        if path.exists():
            path.unlink()
        qmp_request(self.stream, "screendump", {"filename": str(path)})
        deadline = time.monotonic() + 10
        while not path.exists() or path.stat().st_size == 0:
            if time.monotonic() > deadline:
                raise RuntimeError(f"QEMU wrote no screenshot to {path}")
            time.sleep(0.1)
        time.sleep(pause)
        return path

    def __enter__(self) -> "Qemu":
        return self

    def __exit__(self, *exc) -> None:
        if self.stream is not None:
            self.stream.close()
        if self.sock is not None:
            self.sock.close()
        if self.vm.poll() is None:
            self.vm.terminate()
            try:
                self.vm.wait(timeout=20)
            except subprocess.TimeoutExpired:
                self.vm.kill()
                self.vm.wait(timeout=10)


def key_codes(character: str) -> list[str]:
    if character.isascii() and character.isalpha():
        return [character.lower()] if character.islower() else ["shift", character.lower()]
    if character.isdigit():
        return [character]
    if character in PUNCTUATION:
        return PUNCTUATION[character]
    raise ValueError(f"no key mapping for {character!r}")


def firmware_images() -> tuple[Path, Path]:
    for suffix in ("", "_4M"):
        code = OVMF / f"OVMF_CODE{suffix}.fd"
        variables = OVMF / f"OVMF_VARS{suffix}.fd"
        if code.is_file() and variables.is_file():
            return code, variables
    raise FileNotFoundError(f"no matching OVMF code and variables images in {OVMF}")


def common_qemu_args(code: Path, variables: Path, target: Path, log: Path, monitor: Path) -> list[str]:
    return [
        "qemu-system-x86_64", "-machine", "q35,accel=kvm,max-ram-below-4g=3328M",
        "-cpu", "host", "-m", "4096", "-smp", "4", "-no-reboot",
        # Match the mini PC's low NVMe and xHCI register apertures.
        "-fw_cfg", "name=opt/ovmf/X-PciMmio64Mb,string=0",
        "-display", "none", "-vga", "none", "-device", "VGA,vgamem_mb=8,xres=1920,yres=1080",
        "-device", "qemu-xhci,id=xhci", "-device", "usb-kbd,bus=xhci.0",
        "-device", "usb-mouse,bus=xhci.0", "-monitor", "none", "-serial", f"file:{log}",
        "-qmp", f"unix:{monitor},server=on,wait=off",
        "-drive", f"if=pflash,format=raw,readonly=on,file={code}",
        "-drive", f"if=pflash,format=raw,file={variables}",
        "-drive", f"if=none,id=n0,format=raw,file={target},cache=none,discard=unmap,detect-zeroes=unmap",
        "-device", "nvme,id=ctrl0,serial=HATOS-ISO-0",
        "-device", "nvme-ns,bus=ctrl0,drive=n0,nsid=1,logical_block_size=512,physical_block_size=512",
    ]


def install_vm_args(code: Path, variables: Path, target: Path, iso: Path, log: Path,
                    monitor: Path) -> list[str]:
    return [
        *common_qemu_args(code, variables, target, log, monitor),
        "-nic", "none", "-cdrom", str(iso), "-boot", "order=d",
    ]


def installed_vm_args(code: Path, variables: Path, target: Path, log: Path,
                      monitor: Path, capture: Path) -> list[str]:
    return [
        *common_qemu_args(code, variables, target, log, monitor),
        "-netdev", "user,id=net0",
        "-device", "virtio-net-pci,disable-legacy=on,netdev=net0",
        "-object", f"filter-dump,id=capture0,netdev=net0,file={capture}",
    ]


def wait_rendered_greeter(qemu: Qemu, screenshot_path: Path, seconds: float = 300) -> None:
    """The greeter daemon logs before the compositor presents a frame; wait for its dark panel."""
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        qemu.screenshot(screenshot_path)
        width, height, pixels = ppm_frame(screenshot_path)
        center = [3 * (y * width + x)
                  for y in range(height // 5, height * 2 // 5, 8)
                  for x in range(width // 3, width * 2 // 3, 8)]
        if sum(max(pixels[i:i + 3]) < 60 for i in center) > len(center) * 0.7:
            for y in range(height // 4, height // 2):
                start = 3 * (y * width + width // 2)
                if sum(pixels[i + 1] > 150 and pixels[i + 2] > pixels[i] + 40
                       for i in range(start, start + 3 * (width // 4), 3)) > width // 16:
                    return
        time.sleep(1)
    raise RuntimeError(f"No rendered greeter: see {screenshot_path}")


def check_install_disk(target: Path) -> tuple[bool, str]:
    result = subprocess.run(["sgdisk", "-p", "-v", str(target)], capture_output=True, text=True)
    needed = ("No problems found", "HATOS-ESP", "hatos-system-a", "hatos-system-b", "hatos-data")
    ok = result.returncode == 0 and all(item in result.stdout for item in needed)
    return ok, "sgdisk -p -v target.img" if ok else (result.stdout + result.stderr)[-300:]


def install_phase(run: Path, scratch: Path, sockets: Path, code: Path, variables: Path, target: Path,
                  checks: list[Check]) -> bool:
    log = run / "install.log"
    monitor = sockets / "install"
    with Qemu(install_vm_args(code, variables, target, ISO, log, monitor)) as qemu:
        try:
            wait_log(qemu.vm, log, INSTALLER_CONFIRM, 300)
            qemu.qmp(monitor)
            time.sleep(8)  # the USB keyboard enumerates after the prompt is printed
            confirm = qemu.screenshot(run / "01-installer-confirm.ppm")
            text = ocr(confirm).lower()
            checks.append(Check("installer screen shows the target and the erase phrase").record(
                "install hatos" in text and "erase" in text and "nvme" in text and "target" in text,
                f"OCR: {excerpt(text)}"))
            qemu.type_text(CHALLENGE)
            time.sleep(0.5)
            qemu.press("ret")
            wait_log(qemu.vm, log, INSTALLER_OK, 600)
            # The serial line is printed before the final page is drawn.
            completed = ""
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                time.sleep(1.0)
                done = qemu.screenshot(run / "02-installer-complete.ppm")
                completed = ocr(done)
                if "installation complete" in completed.lower():
                    break
            checks.append(Check("installer reports completion").record(
                "installation complete" in completed.lower(), f"OCR: {excerpt(completed)}"))
            qemu.press("ret")
            status = qemu.vm.wait(timeout=60)
            if status:
                raise RuntimeError(f"Installer exited with {status}: see {log}")
            checks.append(Check("installer powered off after completion").record(True, "guest exited 0"))
        except Exception as error:
            checks.append(Check("QEMU installation from the ISO").record(False, str(error)))
            return False
    ok, detail = check_install_disk(target)
    checks.append(Check("installed disk has the HATOS GPT layout").record(ok, detail))
    return ok


def desktop_phase(run: Path, scratch: Path, sockets: Path, code: Path, variables: Path, target: Path,
                  password: str, checks: list[Check]) -> bool:
    log = run / "installed.log"
    monitor = sockets / "installed"
    capture = run / "guest-net.pcap"
    with Qemu(installed_vm_args(code, variables, target, log, monitor, capture)) as qemu:
        try:
            wait_log(qemu.vm, log, INSTALLED_TARGET, 300)
            for marker in (INSTALLED_ROOT, INSTALLED_DATA, GREETER_LOG):
                wait_log(qemu.vm, log, marker, 240)
            checks.append(Check("installed system boots from disk to the COSMIC greeter").record(
                True, "serial markers present"))
            qemu.qmp(monitor)
            greeter_shot = run / "03-greeter.ppm"
            wait_rendered_greeter(qemu, greeter_shot, 300)
            checks.append(Check("COSMIC greeter is drawn").record(
                True, "dark login panel and focus outline present"))
            qemu.type_text(password, delay=0.1)
            time.sleep(0.3)
            qemu.press("ret")
            wait_log(qemu.vm, log, SESSION_LOGIN, 600)
            checks.append(Check("COSMIC session accepted the guest password").record(
                True, SESSION_LOGIN))
            # The first login starts the session's applications slowly; wait for the top panel.
            panel = None
            deadline = time.monotonic() + 600
            desktop_frame = None
            while time.monotonic() < deadline:
                time.sleep(5)
                desktop_shot = qemu.screenshot(run / "04-session-start.ppm")
                text = ocr(desktop_shot)
                if "Applications" in text and ("Workspaces" in text or "Dec " in text or ":" in text):
                    panel = text
                    desktop_frame = ppm_frame(desktop_shot)
                    break
            checks.append(Check("COSMIC desktop panel is drawn").record(
                panel is not None, f"OCR: {excerpt(panel or '')}"))
            if panel is None or desktop_frame is None:
                return False
        except Exception as error:
            checks.append(Check("installed QEMU boot to a COSMIC session").record(False, str(error)))
            return False
        try:
            return firefox_phase(qemu, run, desktop_frame, capture, checks)
        except Exception as error:
            checks.append(Check("Firefox on the installed desktop").record(False, str(error)))
            return False


def wait_ocr(qemu: Qemu, path: Path, seconds: float, ready) -> str | None:
    """Screenshot and OCR until `ready(text)` holds. Returns the matching OCR text."""
    deadline = time.monotonic() + seconds
    text = ""
    while time.monotonic() < deadline:
        shot = qemu.screenshot(path)
        text = ocr(shot)
        if ready(text):
            return text
        time.sleep(1.5)
    return None


def launch_with_launcher(qemu: Qemu, run: Path, query: str, window_name: str,
                         window_ready, checks: list[Check]) -> bool:
    """Open COSMIC Terminal from the launcher, retrying with a clean launcher prompt."""
    qemu.press("meta_l", pause=2.0)
    launcher_text = wait_ocr(
        qemu, run / "05-launcher.ppm", 30, launcher_open,
    )
    if launcher_text is None:
        qemu.press("meta_l", pause=2.0)
        launcher_text = wait_ocr(
            qemu, run / "05-launcher.ppm", 30, launcher_open,
        )
    checks.append(Check("COSMIC launcher opens with Super after login").record(
        launcher_text is not None, f"OCR: {excerpt(launcher_text or '')}"))
    if launcher_text is None:
        return False
    for attempt in range(2):
        if attempt:
            # Close any leftover launcher or query, then wait for the empty prompt.
            qemu.press("esc", pause=0.8)
            qemu.press("meta_l", pause=2.0)
            if wait_ocr(qemu, run / "05-launcher.ppm", 20, launcher_open) is None:
                break
        qemu.type_text(query, delay=0.12)
        filtered = wait_ocr(
            qemu, run / "06-launcher-terminal.ppm", 45,
            lambda text: query in flat(text),
        )
        checks.append(Check(f"COSMIC launcher accepts {query!r}").record(
            filtered is not None, f"OCR: {excerpt(filtered or '')}"))
        if filtered is None:
            return False
        launcher_frame = ppm_frame(run / "06-launcher-terminal.ppm")
        time.sleep(1.5)
        qemu.press("ret")
        window_text = None
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline:
            shot = qemu.screenshot(run / "07-terminal.ppm")
            frame = ppm_frame(shot)
            text = ocr(shot)
            if frames_differ(launcher_frame, frame) > 0.15 and window_ready(text):
                window_text = text
                break
            time.sleep(1.5)
        if window_text is not None:
            checks.append(Check(f"{window_name} opens from the launcher").record(
                True, f"OCR: {excerpt(window_text)}"))
            return True
    checks.append(Check(f"{window_name} opens from the launcher").record(
        False, "no terminal window after two launcher attempts"))
    return False


def is_slashdot_page(text: str) -> bool:
    lower = flat(text)
    return "slashdot" in lower and any(marker in lower for marker in (
        "news for nerds", "featured content", "login or sign up", "stories",
        "topics:", "posted by", "read more"))


def firefox_phase(qemu: Qemu, run: Path, desktop_frame: tuple[int, int, bytes], capture: Path,
                  checks: list[Check]) -> bool:
    if not launch_with_launcher(
            qemu, run, "terminal", "COSMIC Terminal",
            lambda text: "terminal" in flat(text),
            checks):
        return False
    # A focus transition makes the new client receive a fresh keyboard enter after it maps.
    qemu.press("meta_l", pause=1.5)
    wait_ocr(qemu, run / "05-refocus.ppm", 20, launcher_open)
    qemu.press("esc", pause=1.5)
    time.sleep(1.0)
    command = "/bin/rack run firefox " + URL + " &"
    qemu.type_text(command, delay=0.1)
    terminal_text = wait_ocr(
        qemu, run / "07-terminal-command.ppm", 60,
        lambda text: all(word in flat(text) for word in ("rack", "firefox", "slashdot")),
    )
    checks.append(Check("COSMIC Terminal receives the Firefox command").record(
        terminal_text is not None, f"OCR: {excerpt(terminal_text or '')}"))
    if terminal_text is None:
        return False
    terminal_frame = ppm_frame(run / "07-terminal-command.ppm")
    qemu.press("ret")
    firefox_text = None
    deadline = time.monotonic() + 240
    while time.monotonic() < deadline:
        time.sleep(4)
        shot = qemu.screenshot(run / "08-firefox.ppm")
        frame = ppm_frame(shot)
        text = ocr(shot)
        lower = flat(text)
        if (frames_differ(terminal_frame, frame) > 0.20 and len(ocr_words(text)) >= 8
                and any(marker in lower for marker in (
                    "mozilla", "welcome to firefox", "firefox privacy notice", "slashdot"))):
            firefox_text = text
            break
    checks.append(Check("COSMIC Terminal launches Firefox").record(
        firefox_text is not None, f"OCR: {excerpt(firefox_text or '')}"))
    if firefox_text is None:
        return False
    page_text = None
    deadline = time.monotonic() + 240
    while time.monotonic() < deadline:
        time.sleep(6)
        shot = qemu.screenshot(run / "09-slashdot.ppm")
        frame = ppm_frame(shot)
        text = ocr(shot)
        captured = capture.exists() and b"slashdot.org" in capture.read_bytes()
        if (frames_differ(terminal_frame, frame) > 0.20 and is_slashdot_page(text)
                and captured and len(ocr_words(text)) >= 8):
            page_text = text
            break
    final = run / "09-slashdot.ppm"
    final_text = ocr(final) if final.exists() else ""
    final_changed = (final.exists()
                     and frames_differ(terminal_frame, ppm_frame(final)) > 0.20)
    captured = capture.exists() and b"slashdot.org" in capture.read_bytes()
    checks.append(Check("Firefox loaded slashdot.org").record(
        page_text is not None and captured and final_changed and is_slashdot_page(final_text),
        f"capture has slashdot.org: {captured}; frame changed: {final_changed}; "
        f"OCR: {excerpt(page_text or final_text, 20)}"))
    return page_text is not None


def qemu_attempt(run: Path, scratch: Path, sockets: Path, password: str) -> list[Check]:
    checks: list[Check] = []
    code, template = firmware_images()
    variables = scratch / "vars.fd"
    shutil.copyfile(template, variables)
    target = scratch / "target.img"
    with target.open("xb") as disk:
        disk.truncate(DISK_GIB << 30)
    if not install_phase(run, scratch, sockets, code, variables, target, checks):
        return checks
    desktop_phase(run, scratch, sockets, code, variables, target, password, checks)
    return checks


def qemu_mode(attempts: int) -> int:
    if not ISO.is_file():
        print(f"Missing {ISO.relative_to(ROOT)}; run just build-x86-installer-iso", file=sys.stderr)
        return 2
    if not PASSWORD_FILE.is_file():
        print(f"Missing {PASSWORD_FILE.relative_to(ROOT)}; rebuild the ISO", file=sys.stderr)
        return 2
    password = PASSWORD_FILE.read_text().strip()
    runs = OUT / "runs"
    runs.mkdir(parents=True, exist_ok=True)
    for attempt in range(1, attempts + 1):
        stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())
        run = runs / f"{stamp}-qemu-attempt{attempt}"
        run.mkdir(parents=True)
        print(f"Attempt {attempt}/{attempts}: evidence in {run.relative_to(ROOT)}", flush=True)
        # QMP socket paths must stay under 108 bytes, so they live in a short /tmp directory.
        with tempfile.TemporaryDirectory(prefix="scratch.", dir=OUT) as scratch_dir, \
                tempfile.TemporaryDirectory(prefix="hatos-iso-", dir="/tmp") as socket_dir:
            checks = qemu_attempt(run, Path(scratch_dir), Path(socket_dir), password)
        summary = {"attempt": attempt, "mode": "qemu", "checks": [
            {"name": check.name, "ok": check.ok, "detail": check.detail} for check in checks]}
        (run / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
        for check in checks:
            print(f"{'PASS' if check.ok else 'FAIL'}: {check.name}: {check.detail}", flush=True)
        if checks and all(check.ok for check in checks):
            print(f"PASS: installable desktop smoke (QEMU, attempt {attempt})")
            return 0
        print(f"FAIL: attempt {attempt} did not pass every check", flush=True)
    print(f"FAIL: installable desktop smoke did not pass in {attempts} attempt(s)")
    return 1


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--mode", choices=("qemu", "hardware"), default="qemu")
    parser.add_argument("--attempts", type=int, default=None,
                        help=f"attempts before failing (default: {QEMU_ATTEMPTS} QEMU, {HARDWARE_ATTEMPTS} hardware)")
    args = parser.parse_args()
    attempts = args.attempts if args.attempts is not None else (
        QEMU_ATTEMPTS if args.mode == "qemu" else HARDWARE_ATTEMPTS)
    if attempts < 1:
        parser.error("--attempts must be at least 1")
    if args.mode == "hardware":
        print("hardware mode is not implemented yet", file=sys.stderr)
        return 2
    return qemu_mode(attempts)


if __name__ == "__main__":
    sys.exit(main())
