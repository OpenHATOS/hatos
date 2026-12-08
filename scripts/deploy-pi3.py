#!/usr/bin/env python3
"""Deploy and optionally smoke-test HATOS Rust kernels over hatos-uartboot (Pi 3 B or QEMU)."""
from __future__ import annotations

import argparse
import functools
import http.server
import os
import select
import struct
import subprocess
import sys
import termios
import threading
import time
import zlib
from pathlib import Path

DEFAULT_PORT = "/dev/serial/by-id/usb-HATOS_XIAO_RP2040_UART_Bridge_HATOS-UART0-if00"
KERNEL_LOAD_ADDR = 0x0008_0000
INITRD_LOAD_ADDR = 0x0800_0000
CHUNK_SIZE = 4096

BAUD_MAP = {
    115200: termios.B115200,
    230400: termios.B230400,
    460800: termios.B460800,
    921600: termios.B921600,
    1000000: termios.B1000000,
    1500000: termios.B1500000,
    2000000: termios.B2000000,
}


class Transport:
    """Thin byte stream wrapper supporting both real TTY serial ports and QEMU pipes."""

    def __init__(self, read_fd: int, write_fd: int, is_tty: bool) -> None:
        self.read_fd = read_fd
        self.write_fd = write_fd
        self.is_tty = is_tty
        self.rx_buf = bytearray()

    def set_baud(self, baud: int) -> None:
        if not self.is_tty:
            return
        if baud not in BAUD_MAP:
            raise ValueError(f"unsupported baud rate: {baud}")
        attrs = termios.tcgetattr(self.read_fd)
        attrs[0] = 0
        attrs[1] = 0
        attrs[2] = termios.CS8 | termios.CREAD | termios.CLOCAL
        attrs[3] = 0
        attrs[4] = BAUD_MAP[baud]
        attrs[5] = BAUD_MAP[baud]
        termios.tcsetattr(self.read_fd, termios.TCSADRAIN, attrs)

    def drain(self, quiet_s: float = 0.05) -> bytes:
        out = bytearray(self.rx_buf)
        self.rx_buf.clear()
        deadline = time.monotonic() + quiet_s
        while time.monotonic() < deadline:
            r, _, _ = select.select([self.read_fd], [], [], 0.01)
            if not r:
                continue
            chunk = os.read(self.read_fd, 4096)
            if not chunk:
                break
            out.extend(chunk)
            deadline = time.monotonic() + quiet_s
        return bytes(out)

    def write_all(self, data: bytes) -> None:
        view = memoryview(data)
        sent = 0
        while sent < len(view):
            _, w, _ = select.select([], [self.write_fd], [], 5.0)
            if not w:
                raise TimeoutError("serial write timed out")
            n = os.write(self.write_fd, view[sent:])
            sent += n

    def read_exact(self, count: int, timeout_s: float = 5.0) -> bytes:
        deadline = time.monotonic() + timeout_s
        while len(self.rx_buf) < count:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(
                    f"timed out reading {count} bytes (got {len(self.rx_buf)}: {bytes(self.rx_buf)!r})"
                )
            r, _, _ = select.select([self.read_fd], [], [], min(remaining, 0.2))
            if r:
                chunk = os.read(self.read_fd, 4096)
                if not chunk:
                    raise EOFError("serial stream closed unexpectedly")
                self.rx_buf.extend(chunk)
        out = bytes(self.rx_buf[:count])
        del self.rx_buf[:count]
        return out

    def read_until(
        self, marker: bytes, timeout_s: float = 20.0, echo: bool = False
    ) -> bytes:
        collected = bytearray()
        deadline = time.monotonic() + timeout_s
        while True:
            if self.rx_buf:
                idx = self.rx_buf.find(marker)
                if idx != -1:
                    take = idx + len(marker)
                    piece = bytes(self.rx_buf[:take])
                    del self.rx_buf[:take]
                    collected.extend(piece)
                    if echo:
                        sys.stdout.buffer.write(piece)
                        sys.stdout.buffer.flush()
                    return bytes(collected)
                keep = max(0, len(marker) - 1)
                if len(self.rx_buf) > keep:
                    flush_n = len(self.rx_buf) - keep
                    piece = bytes(self.rx_buf[:flush_n])
                    del self.rx_buf[:flush_n]
                    collected.extend(piece)
                    if echo:
                        sys.stdout.buffer.write(piece)
                        sys.stdout.buffer.flush()
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                collected.extend(self.rx_buf)
                self.rx_buf.clear()
                raise TimeoutError(
                    f"timed out waiting for {marker!r}; tail={bytes(collected[-400:])!r}"
                )
            r, _, _ = select.select([self.read_fd], [], [], min(remaining, 0.2))
            if r:
                chunk = os.read(self.read_fd, 4096)
                if not chunk:
                    raise EOFError("serial stream closed while waiting for marker")
                self.rx_buf.extend(chunk)


def _relay_set(relay: str, state: str, attempts: int = 5) -> None:
    for attempt in range(1, attempts + 1):
        res = subprocess.run(
            ["hatchhome-cli", "set", relay, "--power", state],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
        )
        if res.returncode == 0:
            return
        if attempt == attempts:
            raise RuntimeError(
                f"hatchhome-cli set {relay!r} --power {state} failed after {attempts} tries: {res.stderr.strip()}"
            )
        time.sleep(2.0)


def powercycle_relay(relay: str, off_seconds: float = 3.0) -> None:
    print(f"[deploy-pi3] Power-cycling Zigbee relay {relay!r}...", flush=True)
    _relay_set(relay, "off")
    time.sleep(off_seconds)
    _relay_set(relay, "on")


def upload_blob(io: Transport, label: str, addr: int, data: bytes) -> None:
    crc = zlib.crc32(data) & 0xFFFF_FFFF
    total = len(data)
    t0 = time.monotonic()
    io.write_all(b"L" + struct.pack("<QII", addr, total, crc))
    ack = io.read_exact(3, timeout_s=5.0)
    if ack != b"OK\n":
        raise RuntimeError(f"chainloader rejected load header for {label}: {ack!r}")

    sent = 0
    while sent < total:
        chunk = data[sent : sent + CHUNK_SIZE]
        io.write_all(chunk)
        k = io.read_exact(1, timeout_s=5.0)
        if k != b"K":
            raise RuntimeError(f"expected chunk ACK b'K' at offset {sent}, got {k!r}")
        sent += len(chunk)

    status = io.read_exact(3, timeout_s=5.0)
    remote_crc = struct.unpack("<I", io.read_exact(4, timeout_s=5.0))[0]
    if status != b"OK\n" or remote_crc != crc:
        raise RuntimeError(
            f"CRC mismatch for {label}: status={status!r} expected={crc:#010x} got={remote_crc:#010x}"
        )
    dt = max(time.monotonic() - t0, 1e-3)
    rate_kbs = (total / 1024.0) / dt
    print(
        f"[deploy-pi3] Loaded {label}: {total // 1024} KiB -> {addr:#x} "
        f"in {dt:.2f}s ({rate_kbs:.1f} KiB/s, crc32={crc:#010x})",
        flush=True,
    )


class PromptTimeout(TimeoutError):
    def __init__(self, marker: bytes, seconds: float):
        super().__init__(f"no {marker.rstrip().decode()} within {seconds:g} s")


def wait_and_sync(io: Transport, prompt_timeout_s: float) -> None:
    print("[deploy-pi3] Waiting for HATOS-UARTBOOT beacon...", flush=True)
    for marker, timeout in ((b"BOOT>\r\n", prompt_timeout_s), (b"RDY\n", 5.0)):
        try:
            io.read_until(marker, timeout_s=timeout, echo=marker.startswith(b"BOOT"))
        except TimeoutError as error:
            raise PromptTimeout(marker, timeout) from error
        if marker.startswith(b"BOOT"):
            io.write_all(b"HBT1")


def upload_and_go(
    io: Transport, kernel: bytes, label: str, initrd: bytes | None, upload_baud: int,
    *, initrd_label: str = "initramfs.cpio",
) -> None:
    print("[deploy-pi3] Chainloader synced.", flush=True)

    # Optionally negotiate higher upload baud rate on real serial ports.
    if io.is_tty and upload_baud != 115200:
        io.write_all(b"B" + struct.pack("<I", upload_baud))
        ack = io.read_exact(3, timeout_s=5.0)
        if ack != b"OK\n":
            raise RuntimeError(f"baud switch to {upload_baud} rejected: {ack!r}")
        time.sleep(0.05)
        io.set_baud(upload_baud)
        time.sleep(0.05)
        io.drain(0.05)
        io.write_all(b"P")
        pong = io.read_exact(3, timeout_s=3.0)
        if pong != b"OK\n":
            raise RuntimeError(f"ping failed after baud switch to {upload_baud}: {pong!r}")
        print(f"[deploy-pi3] Switched link to {upload_baud} baud.", flush=True)

    # Upload kernel image to 0x80000.
    upload_blob(io, label, KERNEL_LOAD_ADDR, kernel)

    # Optionally upload a replacement initramfs to 0x0800_0000 and patch DTB in place.
    if initrd is not None:
        upload_blob(io, initrd_label, INITRD_LOAD_ADDR, initrd)
        io.write_all(
            b"I" + struct.pack("<QQ", INITRD_LOAD_ADDR, INITRD_LOAD_ADDR + len(initrd))
        )
        ack = io.read_exact(3, timeout_s=5.0)
        if ack != b"OK\n":
            raise RuntimeError(f"DTB initrd patch rejected: {ack!r}")
        print("[deploy-pi3] Patched DTB /chosen/linux,initrd-* in place.", flush=True)

    # Switch cleanly back to 115200 baud and verify with a Ping BEFORE jumping to the kernel,
    # so zero early kernel boot lines are lost across the baud transition.
    if io.is_tty and upload_baud != 115200:
        io.write_all(b"B" + struct.pack("<I", 115200))
        ack = io.read_exact(3, timeout_s=5.0)
        if ack != b"OK\n":
            raise RuntimeError(f"baud switch back to 115200 rejected: {ack!r}")
        time.sleep(0.05)
        io.set_baud(115200)
        time.sleep(0.05)
        io.drain(0.05)
        io.write_all(b"P")
        pong = io.read_exact(3, timeout_s=3.0)
        if pong != b"OK\n":
            raise RuntimeError(f"ping failed after restoring 115200 baud: {pong!r}")

    # Boot loaded kernel at 115200 baud.
    io.write_all(b"G" + struct.pack("<Q", KERNEL_LOAD_ADDR))
    ack = io.read_exact(3, timeout_s=5.0)
    if ack != b"GO\n":
        raise RuntimeError(f"boot command failed: {ack!r}")
    print("[deploy-pi3] Jumping to kernel at 0x80000 (115200 baud)...", flush=True)


def run_protocol(
    io: Transport,
    kernel_path: Path,
    initrd_path: Path | None,
    upload_baud: int,
    smoke: bool,
    boot_timeout: float = 20.0,
    wait_marker: bytes = b"hatos> ",
    already_synced: bool = False,
) -> None:
    if not already_synced:
        wait_and_sync(io, 25.0)
    kernel = kernel_path.read_bytes()
    initrd = initrd_path.read_bytes() if initrd_path is not None else None
    upload_and_go(
        io, kernel, kernel_path.name, initrd, upload_baud,
        initrd_label=initrd_path.name if initrd_path else "initramfs.cpio",
    )

    if smoke:
        io.read_until(b"HATOS-kernel 0.1.0 (aarch64-rust)", timeout_s=15.0, echo=True)
        io.read_until(b"hatos> ", timeout_s=boot_timeout, echo=True)

        io.write_all(b"uname\n")
        io.read_until(b"HATOS-kernel 0.1.0 (aarch64-rust)", timeout_s=10.0, echo=True)
        io.read_until(b"hatos> ", timeout_s=10.0, echo=True)

        io.write_all(b"cpuinfo\n")
        io.read_until(b"processor\t: 3", timeout_s=10.0, echo=True)
        io.read_until(b"hatos> ", timeout_s=10.0, echo=True)

        io.write_all(b"/bin/hatosctl status\n")
        io.read_until(b"console.service active", timeout_s=10.0, echo=True)
        io.read_until(b"hatos> ", timeout_s=10.0, echo=True)

        burst = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ-irq-burst-ok"
        io.write_all(b"echo " + burst + b"\n")
        io.read_until(burst, timeout_s=10.0, echo=True)
        io.read_until(b"hatos> ", timeout_s=10.0, echo=True)
        print("\nPASS: UART chainloader deploy + full Milestone 1 smoke verified!", flush=True)
    else:
        io.read_until(wait_marker, timeout_s=boot_timeout, echo=True)
        print(f"\n[deploy-pi3] Kernel booted and reached marker {wait_marker!r}.", flush=True)


class _QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, format: str, *args: object) -> None:
        print(f"[deploy-pi3-http] {format % args}", flush=True)


def start_http_server(directory: Path, port: int) -> http.server.ThreadingHTTPServer:
    handler = functools.partial(_QuietHandler, directory=str(directory))
    http.server.ThreadingHTTPServer.allow_reuse_address = True
    server = http.server.ThreadingHTTPServer(("0.0.0.0", port), handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    print(f"[deploy-pi3] Serving {directory} on http://0.0.0.0:{port}/", flush=True)
    return server


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", default=DEFAULT_PORT, help="Serial port path")
    parser.add_argument(
        "--kernel",
        type=Path,
        default=None,
        help="Kernel Image binary to upload to 0x80000",
    )
    parser.add_argument(
        "--initrd",
        type=Path,
        default=None,
        help="Optional replacement initramfs.cpio to upload to 0x08000000",
    )
    parser.add_argument("--sdroot", action="store_true",
                        help="Upload the SD-root kernel for a staged uartboot card without an initramfs")
    parser.add_argument(
        "--baud",
        type=int,
        default=921600,
        help="High-speed upload baud rate (default: 921600)",
    )
    parser.add_argument(
        "--relay",
        default=None,
        help="Optional HatchHome Zigbee relay name to power-cycle before waiting for BOOT>",
    )
    parser.add_argument(
        "--smoke",
        action="store_true",
        help="Run Milestone 1 + 80-byte serial burst smoke check after booting",
    )
    parser.add_argument(
        "--qemu",
        action="store_true",
        help="Test hatos-uartboot + deploy protocol inside QEMU raspi3b instead of hardware",
    )
    parser.add_argument(
        "--serve-dir",
        type=Path,
        default=None,
        help="Optional directory to serve over HTTP for kernel hatos.net_initrd fetch",
    )
    parser.add_argument(
        "--serve-port",
        type=int,
        default=18080,
        help="TCP port for --serve-dir HTTP server (default: 18080)",
    )
    parser.add_argument(
        "--boot-timeout",
        type=float,
        default=None,
        help="Seconds to wait for guest boot marker (default: 90s with --serve-dir, else 20s)",
    )
    parser.add_argument(
        "--wait-marker",
        default="hatos> ",
        help="Serial text marker to wait for when not using --smoke (default: 'hatos> ')",
    )
    parser.add_argument(
        "--ssh-reboot",
        default=None,
        help="Try fast SSH '/bin/hatosctl reboot' against this Pi IP before falling back to --relay",
    )
    args = parser.parse_args()
    if args.sdroot:
        if args.initrd or args.qemu or args.serve_dir or args.kernel:
            parser.error("--sdroot uses the staged kernel with no external initramfs on the Pi")
        from hatos_launch import IMAGE_TOOL
        args.kernel = Path("build/rust-kernel/Image-sdroot")
        companion = args.kernel.with_suffix(".generation")
        image = os.environ.get("HATOS_SD_IMAGE", "build/hatos-sd.img")
        if not args.kernel.is_file() or not companion.is_file():
            parser.error("Stage an SD image with HATOS_PI_KERNEL8=uartboot just sd-image-pi first")
        # Developer bench tool invokes IMAGE_TOOL without a shell.
        found = subprocess.check_output(
            [*IMAGE_TOOL, "probe", "--image", image, "--p1-only"], text=True,  # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args
        ).strip()
        if found != f"generation={companion.read_text().strip()}":
            parser.error("Image-sdroot does not match the staged SD image generation")
    elif args.kernel is None:
        args.kernel = Path("build/rust-kernel/Image-slim")
    boot_timeout = args.boot_timeout if args.boot_timeout is not None else (90.0 if args.serve_dir else 20.0)
    wait_marker = args.wait_marker.encode("utf-8")

    if not args.kernel.is_file():
        print(f"ERROR: kernel image not found: {args.kernel}", file=sys.stderr)
        return 1

    if args.qemu:
        uartboot = Path("build/rust-kernel/uartboot.img")
        dtb = Path("build/rust-kernel/qemu-raspi3b.dtb")
        initrd = args.initrd or Path("build/rust-kernel/initramfs.cpio")
        cmd = [
            "qemu-system-aarch64",
            "-M",
            "raspi3b",
            "-m",
            "1G",
            "-smp",
            "4",
            "-kernel",
            str(uartboot),
            "-dtb",
            str(dtb),
            "-initrd",
            str(initrd),
            "-append",
            "console=ttyAMA0,115200 rdinit=/init hatos.target=console.target",
            "-display",
            "none",
            "-serial",
            "stdio",
            "-monitor",
            "none",
        ]
        # Developer bench tool invokes qemu-system-aarch64 without a shell.
        proc = subprocess.Popen(
            cmd,  # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            bufsize=0,
        )
        if proc.stdin is None or proc.stdout is None:
            raise RuntimeError("QEMU process pipes unavailable")
        try:
            io = Transport(proc.stdout.fileno(), proc.stdin.fileno(), is_tty=False)
            run_protocol(io, args.kernel, None, 115200, args.smoke)
            return 0
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()

    http_server = start_http_server(args.serve_dir, args.serve_port) if args.serve_dir else None
    fd = os.open(args.port, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    try:
        io = Transport(fd, fd, is_tty=True)
        io.set_baud(115200)
        io.drain(0.1)
        already_synced = False
        # First probe if HATOS-UARTBOOT is already waiting at BOOT> on the serial link.
        io.write_all(b"HBT1")
        try:
            io.read_until(b"RDY\n", timeout_s=0.4)
            already_synced = True
            print("[deploy-pi3] Detected active HATOS-UARTBOOT session (skipping reboot).", flush=True)
        except TimeoutError:
            io.drain(0.05)

        rebooted = already_synced
        if not rebooted and args.ssh_reboot:
            print(f"[deploy-pi3] Requesting clean watchdog reboot via SSH ({args.ssh_reboot})...", flush=True)
            try:
                res = subprocess.run(
                    [
                        "ssh",
                        "-F",
                        "/dev/null",
                        "-i",
                        "build/ssh/id_ed25519",
                        "-o",
                        "BatchMode=yes",
                        "-o",
                        "IdentitiesOnly=yes",
                        "-o",
                        "HostKeyAlias=hatos",
                        "-o",
                        "UserKnownHostsFile=build/ssh/known_hosts",
                        "-o",
                        "StrictHostKeyChecking=yes",
                        "-o",
                        "ConnectTimeout=4",
                        f"hatos@{args.ssh_reboot}",
                        "/bin/hatosctl reboot",
                    ],
                    capture_output=True,
                    text=True,
                    timeout=6,
                    check=False,
                )
                if res.returncode == 0 or "System reboot queued" in res.stdout:
                    rebooted = True
                else:
                    print(
                        f"[deploy-pi3] SSH reboot unavailable ({res.stderr.strip() or res.returncode}); "
                        "falling back to --relay if provided.",
                        flush=True,
                    )
            except subprocess.TimeoutExpired:
                # Reboot can drop TCP before sshd sends channel EOF; treat as rebooted.
                rebooted = True
        if not rebooted and args.relay:
            powercycle_relay(args.relay)
        run_protocol(
            io,
            args.kernel,
            args.initrd,
            args.baud,
            args.smoke,
            boot_timeout=boot_timeout,
            wait_marker=wait_marker,
            already_synced=already_synced,
        )
        return 0
    finally:
        os.close(fd)
        if http_server is not None:
            http_server.shutdown()
            http_server.server_close()


if __name__ == "__main__":
    raise SystemExit(main())
