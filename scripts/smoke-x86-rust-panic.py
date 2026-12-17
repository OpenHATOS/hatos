#!/usr/bin/env python3
"""Force an x86-64 kernel panic (`hatos.test=panic`) and check the panic record.

Boots the x86-64 Rust UEFI kernel in headless QEMU q35 (OVMF, TCG, 4 CPUs)
four times and asserts each time that:

* COM1 carries exactly one record whose header starts with
  `HATOS1 kind=panic sev=fatal` and whose body has `msg=hatos.test=panic`,
  `loc=`, `build=` and at least one `bt=` line (decoded with
  `scripts/hatos_symbolize.py`);
* `build=` is the ID `scripts/kernel_build_id.py` stamped into the `.efi`;
* a QMP `screendump` of the UEFI GOP framebuffer shows the panic screen (hat
  logo and "HATOS kernel panic" title regions hold foreground pixels);
* the kernel then halts: QEMU is still running, no second record appears,
  `/init` never starts, and every vCPU is halted with interrupts masked (the
  other CPUs were parked by the stop NMI).

Runs 1 and 2 start a host UDP listener on a free loopback port, set
`hatos.panic=10.0.2.2:PORT` (QEMU user networking forwards 10.0.2.2 to the
host) and attach a NIC: VirtIO net in run 1, QEMU's `igb` (82576, the igc
driver) with the mini PC's `x86-hardware` drivers in run 2. With a target,
`hatos.test=panic` first waits for DHCP and a next hop. The listener must
receive exactly one datagram whose payload is the same record as on serial.
Run 3 sets no `hatos.panic=`: the VirtIO NIC is joined (QEMU `-netdev dgram`)
to a small LAN in this script. Its DHCP server hands out a lease whose
private option 224 carries the target (IPv4 address and big-endian port), and
the panic datagram must arrive on that LAN with the same record as serial;
serial must also log `panic target ... source=dhcp`.
Run 4 builds the `x86-hardware` drivers and sets no target and no NIC.
"""
from __future__ import annotations

import contextlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import struct
import tempfile
import threading
import time

SCRIPTS = Path(__file__).resolve().parent
ROOT = SCRIPTS.parent
BUILD = ROOT / "build/x86-rust-panic"
OVMF = Path(os.environ.get("OVMF_DIR", "/usr/share/edk2/ovmf"))
HEADER = b"HATOS1 kind=panic sev=fatal"
STOPPED = (b"HATOS x86 probe failed:", b"HATOS x86 kernel: exception vector=", b"/init exit=")

_SPEC = importlib.util.spec_from_file_location("smoke_rust_panic", SCRIPTS / "smoke-rust-panic.py")
assert _SPEC is not None and _SPEC.loader is not None
PANIC = importlib.util.module_from_spec(_SPEC)
sys.path.insert(0, str(SCRIPTS))
_SPEC.loader.exec_module(PANIC)
from hatos_launch import qmp_request  # noqa: E402  (needs SCRIPTS on sys.path)
import hatos_symbolize  # noqa: E402
import kernel_build_id  # noqa: E402

# QEMU user networking's address for the host's loopback interface.
GUEST_HOST = "10.0.2.2"
VIRTIO = "virtio-net-pci,disable-legacy=on"
RUNS = (
    # (name, kernel features, where the target comes from, NIC)
    ("target-virtio", "x86-uefi", "cmdline", VIRTIO),
    ("target-igb", "x86-uefi,x86-hardware", "cmdline", "igb"),
    ("target-dhcp-option", "x86-uefi", "dhcp", VIRTIO),
    ("no-target-hardware", "x86-uefi,x86-hardware", None, None),
)

# The script's own LAN for the DHCP run: the DHCP server is also the router
# and the panic target.
LAN_SERVER_IP = bytes([10, 0, 3, 1])
LAN_SERVER_MAC = bytes.fromhex("020000000301")
LAN_CLIENT_IP = bytes([10, 0, 3, 15])
LAN_TARGET_PORT = 6600
DHCP_OPTION = 224
BOOTP_COOKIE = bytes([99, 130, 83, 99])


def checksum(data: bytes) -> int:
    """Internet checksum (RFC 1071)."""
    if len(data) % 2:
        data += b"\0"
    total = sum(struct.unpack(f"!{len(data) // 2}H", data))
    while total >> 16:
        total = (total & 0xFFFF) + (total >> 16)
    return ~total & 0xFFFF


def ipv4_udp(src_ip: bytes, dst_ip: bytes, src_port: int, dst_port: int, payload: bytes) -> bytes:
    """An IPv4 packet holding one UDP datagram, both checksums set."""
    length = 8 + len(payload)
    pseudo = src_ip + dst_ip + struct.pack("!BBH", 0, 17, length)
    udp = struct.pack("!HHHH", src_port, dst_port, length, 0) + payload
    udp = udp[:6] + struct.pack("!H", checksum(pseudo + udp) or 0xFFFF) + udp[8:]
    header = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + length, 0, 0, 64, 17, 0, src_ip, dst_ip)
    header = header[:10] + struct.pack("!H", checksum(header)) + header[12:]
    return header + udp


def dhcp_options(data: bytes) -> dict[int, bytes]:
    """The options of a BOOTP/DHCP message (after the magic cookie)."""
    options, i = {}, 240
    while i < len(data) and data[i] != 255:
        if data[i] == 0:
            i += 1
            continue
        if i + 1 >= len(data):
            break
        length = data[i + 1]
        options[data[i]] = data[i + 2:i + 2 + length]
        i += 2 + length
    return options


def dhcp_reply(request: bytes, target_port: int) -> bytes | None:
    """The OFFER or ACK frame answering a DISCOVER or REQUEST, else None.

    The lease carries option 224: the server's address and `target_port`.
    """
    if len(request) < 240 or request[0] != 1 or request[236:240] != BOOTP_COOKIE:
        return None
    kind = dhcp_options(request).get(53, b"")
    reply_kind = {b"\x01": 2, b"\x03": 5}.get(kind)
    if reply_kind is None:
        return None
    bootp = bytearray(240)
    bootp[0:4] = bytes([2, 1, 6, 0])
    bootp[4:8] = request[4:8]  # xid
    bootp[16:20] = LAN_CLIENT_IP
    bootp[20:24] = LAN_SERVER_IP
    bootp[28:44] = request[28:44]  # chaddr
    bootp[236:240] = BOOTP_COOKIE
    options = [
        (53, bytes([reply_kind])),
        (54, LAN_SERVER_IP),
        (51, struct.pack("!I", 86400)),
        (1, bytes([255, 255, 255, 0])),
        (3, LAN_SERVER_IP),
        (DHCP_OPTION, LAN_SERVER_IP + struct.pack("!H", target_port)),
    ]
    bootp += b"".join(bytes([code, len(value)]) + value for code, value in options) + b"\xff"
    packet = ipv4_udp(LAN_SERVER_IP, b"\xff" * 4, 67, 68, bytes(bootp))
    return b"\xff" * 6 + LAN_SERVER_MAC + b"\x08\x00" + packet


def arp_reply(frame: bytes) -> bytes | None:
    """The reply to an ARP request for the server's address, else None."""
    arp = frame[14:42]
    if len(arp) < 28 or arp[6:8] != b"\x00\x01" or arp[24:28] != LAN_SERVER_IP:
        return None
    sender_mac, sender_ip = arp[8:14], arp[14:18]
    body = (b"\x00\x01\x08\x00\x06\x04\x00\x02" + LAN_SERVER_MAC + LAN_SERVER_IP
            + sender_mac + sender_ip)
    return sender_mac + LAN_SERVER_MAC + b"\x08\x06" + body


def udp_to(frame: bytes, ip: bytes, port: int) -> bytes | None:
    """The UDP payload of an Ethernet/IPv4 frame sent to `ip:port`, else None."""
    if frame[12:14] != b"\x08\x00" or len(frame) < 34:
        return None
    header = (frame[14] & 0x0F) * 4
    if frame[23] != 17 or frame[30:34] != ip:
        return None
    udp = frame[14 + header:]
    if len(udp) < 8 or struct.unpack("!H", udp[2:4])[0] != port:
        return None
    length = struct.unpack("!H", udp[4:6])[0]
    return udp[8:length]


class Lan:
    """A one-host LAN for QEMU's `-netdev dgram`: DHCP server, ARP, panic sink.

    Each UDP datagram between QEMU and this socket is one Ethernet frame.
    """

    def __init__(self) -> None:
        self.socket = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.socket.bind(("127.0.0.1", 0))
        self.socket.settimeout(0.2)
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as probe:
            probe.bind(("127.0.0.1", 0))
            self.qemu_port = probe.getsockname()[1]
        self.datagrams: list[bytes] = []
        self.stopping = threading.Event()
        self.thread = threading.Thread(target=self.serve, daemon=True)

    def netdev(self) -> str:
        return (f"dgram,id=net0,local.type=inet,local.host=127.0.0.1,local.port={self.qemu_port},"
                f"remote.type=inet,remote.host=127.0.0.1,remote.port={self.socket.getsockname()[1]}")

    def handle(self, frame: bytes) -> bytes | None:
        """Answer one frame from the guest; keep panic datagrams."""
        if frame[12:14] == b"\x08\x06":
            return arp_reply(frame)
        request = udp_to(frame, b"\xff" * 4, 67)
        if request is not None:
            return dhcp_reply(request, LAN_TARGET_PORT)
        payload = udp_to(frame, LAN_SERVER_IP, LAN_TARGET_PORT)
        if payload is not None:
            self.datagrams.append(payload)
        return None

    def serve(self) -> None:
        while not self.stopping.is_set():
            try:
                frame, peer = self.socket.recvfrom(65536)
            except TimeoutError:
                continue
            reply = self.handle(frame)
            if reply is not None:
                self.socket.sendto(reply, peer)

    def __enter__(self) -> "Lan":
        self.thread.start()
        return self

    def __exit__(self, *_exc) -> None:
        self.stopping.set()
        self.thread.join()
        self.socket.close()


def run(*args, **kwargs) -> None:
    kwargs.setdefault("cwd", ROOT)
    subprocess.run(args, check=True, **kwargs)


def cmdline(target: str | None) -> str:
    """The `/etc/hatos/x86-cmdline` text for one run."""
    options = ["hatos.target=console.target", "hatos.test=panic"]
    if target:
        options.append(f"hatos.panic={target}")
    return " ".join(options) + "\n"


def check_halted(log: bytes) -> None:
    """After the record: no kernel failure line and no user space."""
    for marker in STOPPED:
        if marker in log:
            raise RuntimeError(f"unexpected {marker.decode()!r} on serial")
    if b"HATOS x86 kernel: kernel CR3=" not in log:
        raise RuntimeError("kernel did not reach the forced panic point")


def receive_datagrams(listener: socket.socket, seconds: float) -> list[bytes]:
    """Every datagram that arrives on `listener` within `seconds`."""
    received = []
    deadline = time.monotonic() + seconds
    while (left := deadline - time.monotonic()) > 0:
        listener.settimeout(left)
        try:
            received.append(listener.recv(65536))
        except TimeoutError:
            break
    return received


def check_datagram(datagrams: list[bytes], record: list[bytes]) -> str:
    """Exactly one datagram, holding the same record as serial."""
    if len(datagrams) != 1:
        raise RuntimeError(f"expected exactly one panic datagram, received {len(datagrams)}")
    payload = datagrams[0]
    if not payload.startswith(HEADER):
        raise RuntimeError(f"panic datagram does not start with {HEADER.decode()!r}: {payload[:64]!r}")
    decoded = hatos_symbolize.panic_record(payload)
    if decoded != record:
        raise RuntimeError(f"panic datagram record {decoded!r} differs from serial {record!r}")
    return f"one {len(payload)}-byte datagram matching serial"


def check_dhcp_target(log: bytes) -> None:
    """Serial names the target from option 224 as the one in effect."""
    ip = ".".join(str(octet) for octet in LAN_SERVER_IP)
    line = f"panic target {ip}:{LAN_TARGET_PORT} source=dhcp".encode()
    if line not in log:
        raise RuntimeError(f"serial does not log {line.decode()!r}")


def check_cpus_stopped(qmp: Path, cpus: int) -> str:
    """Every vCPU halted with interrupts masked.

    Idle APs wait in `sti; hlt` (IF set), so IF clear on all of them means the
    stop NMI reached each one and parked it in the NMI handler.
    """
    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(10)
        connection.connect(str(qmp))
        with connection.makefile("rwb", buffering=0) as stream:
            json.loads(stream.readline())
            qmp_request(stream, "qmp_capabilities")
            text = qmp_request(stream, "human-monitor-command",
                               {"command-line": "info registers -a"})
    return stopped_summary(text, cpus)


def stopped_summary(text: str, cpus: int) -> str:
    """Check `info registers -a` output: `cpus` CPUs, all HLT=1 with IF clear."""
    flags = [int(value, 16) for value in re.findall(r"[ER]FL=([0-9a-f]+)", text)]
    halted = re.findall(r"HLT=(\d)", text)
    if len(flags) != cpus or len(halted) != cpus:
        raise RuntimeError(f"expected {cpus} CPUs in info registers, found {len(flags)}")
    running = [i for i, (efl, hlt) in enumerate(zip(flags, halted)) if hlt != "1" or efl & 0x200]
    if running:
        raise RuntimeError(f"CPUs {running} are not halted with interrupts masked")
    return f"{cpus} CPUs halted with IF=0"


def check_build_id(record: list[bytes], expected: str) -> None:
    """The record's `build=` line is the ID stamped into the booted image."""
    build = next((line[6:].decode() for line in record if line.startswith(b"build=")), None)
    if build != expected:
        raise RuntimeError(f"panic record build={build}, expected {expected} stamped into the image")


def build_kernel(work: Path, features: str, target: str | None) -> tuple[Path, str]:
    """Build and stamp the kernel; return the ESP disk image and the build ID."""
    init = work / "init"
    run("rustc", "--edition=2024", "--target=x86_64-unknown-linux-musl", "-C", "panic=abort",
        "-C", "opt-level=2", "-D", "warnings", "-o", init, "tests/x86-uefi-init.rs")
    line = work / "cmdline"
    line.write_text(cmdline(target))
    manifest = work / "initramfs.list"
    manifest.write_text(
        "".join(f"dir /{name} 755 0 0\n" for name in ("proc", "sys", "dev", "run"))
        + f"file /init {init} 755 0 0\n"
        + f"file /etc/hatos/x86-cmdline {line} 644 0 0\n"
    )
    archive = work / "initramfs.cpio"
    run("python3", "scripts/pack-initramfs.py", manifest, archive)
    target_dir = work / "target"
    hardware = "x86-hardware" in features
    run("cargo", "build", "--manifest-path", str(ROOT / "kernel/Cargo.toml"), "--locked",
        "--release", "--target", "x86_64-unknown-uefi", "-p", "hatos-kernel",
        "--features", features, "--bin", "hatos-kernel-x86",
        env=os.environ | {"CARGO_TARGET_DIR": str(target_dir), "HATOS_INITRAMFS_CPIO": str(archive)},
        # Same as smoke-x86-rust-uefi: the mini PC build uses kernel/.cargo/config.toml.
        cwd=ROOT / ("kernel" if hardware else "."))
    efi = work / "boot.efi"
    shutil.copyfile(target_dir / "x86_64-unknown-uefi/release/hatos-kernel-x86.efi", efi)
    build_id = kernel_build_id.stamp(efi)
    disk = work / "esp.raw"
    with disk.open("wb") as handle:
        handle.truncate(64 << 20)
    run("mkfs.fat", "-F", "32", disk)
    run("mmd", "-i", disk, "::/EFI", "::/EFI/BOOT")
    run("mcopy", "-i", disk, efi, "::/EFI/BOOT/BOOTX64.EFI")
    return disk, build_id


def wait_for_record(vm: subprocess.Popen, serial: Path, timeout: float) -> bytes:
    """Poll the serial file until a complete record (through `bt=`) appears."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if vm.poll() is not None:
            raise RuntimeError(f"QEMU exited with {vm.returncode} before the panic record")
        log = serial.read_bytes() if serial.is_file() else b""
        start = log.find(HEADER)
        if start >= 0 and b"\nbt=" in log[start:] and log.endswith(b"\n"):
            return log
        if any(marker in log for marker in STOPPED[:2]):
            raise RuntimeError("kernel stopped without a panic record")
        time.sleep(0.5)
    raise RuntimeError("no panic record on serial")


def boot(name: str, features: str, source: str | None, nic: str | None) -> str:
    results = BUILD / name
    shutil.rmtree(results, ignore_errors=True)
    results.mkdir(parents=True)
    with (tempfile.TemporaryDirectory(dir=BUILD) as tmp,
          tempfile.TemporaryDirectory(prefix="hatos-x86-panic-") as qmp_dir,
          socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as listener,
          # Only the DHCP-option run needs the script's own LAN.
          (Lan() if source == "dhcp" else contextlib.nullcontext()) as lan):
        listener.bind(("127.0.0.1", 0))
        cmdline_target = source == "cmdline"
        target = f"{GUEST_HOST}:{listener.getsockname()[1]}" if cmdline_target else None
        work = Path(tmp)
        disk, build_id = build_kernel(work, features, target)
        variables = work / "vars.fd"
        shutil.copyfile(OVMF / "OVMF_VARS.fd", variables)
        serial = results / "serial.log"
        ppm = results / "panic.ppm"
        qmp = Path(qmp_dir) / "qmp.sock"
        args = [
            "qemu-system-x86_64", "-machine", "q35,accel=tcg", "-cpu", "max",
            "-smp", "4", "-m", "1536", "-display", "none", "-monitor", "none",
            "-no-reboot", "-serial", f"file:{serial}",
            "-qmp", f"unix:{qmp},server=on,wait=off",
            "-drive", f"if=pflash,format=raw,readonly=on,file={OVMF / 'OVMF_CODE.fd'}",
            "-drive", f"if=pflash,format=raw,file={variables}",
            "-drive", f"if=none,id=efi,format=raw,file={disk}",
            "-device", "ide-hd,drive=efi,bootindex=0",
        ]
        if nic:
            netdev = lan.netdev() if source == "dhcp" else "user,id=net0"
            args += ["-netdev", netdev, "-device", f"{nic},netdev=net0"]
        else:
            args += ["-nic", "none"]
        with subprocess.Popen(args, cwd=ROOT) as vm:
            try:
                wait_for_record(vm, serial, timeout=180)
                screen = PANIC.check_screen(qmp, ppm)
                # Give a duplicate record (re-entry, another CPU) time to show up.
                time.sleep(2)
                if vm.poll() is not None:
                    raise RuntimeError(f"QEMU exited with {vm.returncode}: the kernel did not halt")
                log = serial.read_bytes()
                record = hatos_symbolize.panic_record(log)
                PANIC.check_record(record)
                check_build_id(record, build_id)
                check_halted(log)
                cpus = check_cpus_stopped(qmp, 4)
                if cmdline_target:
                    sent = check_datagram(receive_datagrams(listener, 3), record)
                elif source == "dhcp":
                    time.sleep(3)
                    check_dhcp_target(log)
                    sent = check_datagram(lan.datagrams, record) + " (target from DHCP option 224)"
                else:
                    sent = "no target"
            except RuntimeError as error:
                raise RuntimeError(f"{name}: {error}. See {serial}") from error
            finally:
                vm.terminate()
                try:
                    vm.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    vm.kill()
    return (f"{name}: one record ({len(record) - 1} body lines, build={build_id}), panic screen {screen}, "
            f"{cpus}, {sent}")


def main() -> None:
    BUILD.mkdir(parents=True, exist_ok=True)
    for name, features, source, nic in RUNS:
        print(f"PASS: {boot(name, features, source, nic)}", flush=True)


if __name__ == "__main__":
    try:
        main()
    except RuntimeError as error:
        print(f"FAIL: {error}", file=sys.stderr)
        sys.exit(1)
