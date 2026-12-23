#!/usr/bin/env python3
"""Boot the experimental x86-64 HATOS kernel and check a static musl /init.

A plain run (no HATOS_X86_SMOKE_* option set) boots the UEFI init fixture and then each
contract fixture in CONTRACT_FIXTURES, one boot each. A contract fixture is selected with
HATOS_X86_SMOKE_CONTRACT=<name>.
"""
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import re
import shutil
import array
import socket
import struct
from socketserver import BaseRequestHandler, UDPServer
from threading import Thread
import subprocess
import sys
import tempfile
import zlib
import time
import wave

from firefox_gaps import GapLineError, build_gap_list
from hatos_launch import finalize_qemu_wav, qmp_request

ROOT = Path(__file__).resolve().parents[1]
BUILD = ROOT / "build/x86-rust-kernel"
OVMF = Path(os.environ.get("OVMF_DIR", "/usr/share/edk2/ovmf"))


def run(*args, **kwargs):
    kwargs.setdefault("cwd", ROOT)
    subprocess.run(args, check=True, **kwargs)


def ring_body():
    return (bytes(range(251)) * 523)[:131072]


class RingDownload(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != "/hatos-net-385.bin" or self.headers.get("Host") != "hatos.test":
            self.send_error(404)
            return
        body = ring_body()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class TestZone(BaseRequestHandler):
    """One authoritative A record. No outside DNS or Internet access needed."""

    def handle(self):
        query, sock = self.request
        if (query[2:12] != struct.pack("!5H", 0x0100, 1, 0, 0, 0)
                or query[12:] != b"\x05hatos\x04test\x00\x00\x01\x00\x01"):
            return
        header = query[:2] + struct.pack("!5H", 0x8500, 1, 1, 0, 0)
        answer = struct.pack("!HHHIH", 0xc00c, 1, 1, 30, 4) + socket.inet_aton("10.0.2.2")
        sock.sendto(header + query[12:] + answer, self.client_address)


def network_services(stack):
    http = stack.enter_context(HTTPServer(("127.0.0.1", 0), RingDownload))
    dns = stack.enter_context(UDPServer(http.server_address, TestZone))
    for server in (http, dns):
        thread = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        stack.callback(thread.join)
        stack.callback(server.shutdown)
    return str(http.server_port)


def write_gpt(disk, sectors, first, last, ext4):
    """Writes the installed HATOS GPT layout with one hatos-data partition."""
    count, entry_size = 128, 128
    entries = bytearray(count * entry_size)
    entry = 0
    entries[entry:entry + 16] = bytes.fromhex("af3df60f838472478e793d69d8477de4")
    entries[entry + 16:entry + 32] = bytes(range(16, 32))
    entries[entry + 32:entry + 40] = first.to_bytes(8, "little")
    entries[entry + 40:entry + 48] = last.to_bytes(8, "little")
    entries[entry + 56:entry + 76] = "hatos-data".encode("utf-16-le")
    entries_crc = zlib.crc32(entries)

    def header(current, backup, table):
        block = bytearray(512)
        block[0:8] = b"EFI PART"
        block[8:12] = (0x00010000).to_bytes(4, "little")
        block[12:16] = (92).to_bytes(4, "little")
        block[24:32] = current.to_bytes(8, "little")
        block[32:40] = backup.to_bytes(8, "little")
        block[40:48] = (34).to_bytes(8, "little")
        block[48:56] = (sectors - 34).to_bytes(8, "little")
        block[56:72] = bytes(range(1, 17))
        block[72:80] = table.to_bytes(8, "little")
        block[80:84] = count.to_bytes(4, "little")
        block[84:88] = entry_size.to_bytes(4, "little")
        block[88:92] = entries_crc.to_bytes(4, "little")
        block[16:20] = zlib.crc32(block[:92]).to_bytes(4, "little")
        return block

    table = 2
    backup_table = sectors - 33
    mbr = bytearray(512)
    mbr[446 + 4] = 0xEE
    mbr[446 + 8:446 + 12] = (1).to_bytes(4, "little")
    mbr[446 + 12:446 + 16] = (sectors - 1).to_bytes(4, "little")
    mbr[510:512] = b"\x55\xaa"
    with disk.open("r+b") as handle:
        handle.write(mbr)
        handle.seek(table * 512)
        handle.write(entries)
        handle.seek(512)
        handle.write(header(1, sectors - 1, table))
        handle.seek(backup_table * 512)
        handle.write(entries)
        handle.seek((sectors - 1) * 512)
        handle.write(header(sectors - 1, 1, backup_table))
        handle.seek(first * 512)
        handle.write(ext4.read_bytes())


def qemu_path(path):
    return str(path).replace(",", ",,")


def send_test_input(path, events):
    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(5)
        connection.connect(str(path))
        with connection.makefile("rwb") as qmp:
            json.loads(qmp.readline())
            commands = [
                {"execute": "qmp_capabilities"},
                {"execute": "input-send-event", "arguments": {"events": events}},
            ]
            for command in commands:
                qmp.write(json.dumps(command).encode() + b"\n")
                qmp.flush()
                while True:
                    reply = json.loads(qmp.readline())
                    if "error" in reply:
                        raise RuntimeError(f"QEMU key injection failed: {reply['error']}")
                    if "return" in reply:
                        break


def verify_scanout(qmp: Path, screenshot: Path, width: int, height: int) -> None:
    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(5)
        connection.connect(str(qmp))
        with connection.makefile("rwb", buffering=0) as stream:
            json.loads(stream.readline())
            qmp_request(stream, "qmp_capabilities")
            qmp_request(stream, "screendump", {"filename": str(screenshot)})
    magic, dimensions, depth, pixels = screenshot.read_bytes().split(b"\n", 3)
    if ((magic, dimensions, depth) != (b"P6", f"{width} {height}".encode(), b"255")
            or len(pixels) != width * height * 3):
        raise RuntimeError(f"Unexpected scanout bounds. See {screenshot}")
    for x, color in ((width // 4, bytes((41, 179, 83))), (3 * width // 4, bytes((178, 63, 145)))):
        offset = (height // 2 * width + x) * 3
        if pixels[offset:offset + 3] != color:
            raise RuntimeError(f"Wrong scanout color at x={x}. See {screenshot}")


def verify_sound(recording, periods, *, idle_probe=False):
    finalize_qemu_wav(recording)
    with wave.open(str(recording), "rb") as audio:
        if (audio.getnchannels(), audio.getsampwidth(), audio.getframerate()) != (2, 2, 48000):
            raise RuntimeError(f"Unexpected PCM recording format. See {recording}")
        frames = audio.readframes(audio.getnframes())
    # QEMU may prepend or append silence. Each 4096-byte period has 16
    # complete cycles with 32 positive and 32 negative stereo frames.
    positive = struct.pack("<hh", 4096, 4096)
    negative = struct.pack("<hh", -4096, -4096)
    expected = (positive * 32 + negative * 32) * (16 * periods)
    first_sample = frames.find(expected)
    if first_sample < 0 or first_sample % 4:
        raise RuntimeError(f"PCM recording lacks the complete test tone. See {recording}")
    prefix = frames[:first_sample]
    if idle_probe:
        burst = expected[:4 * 4096]
        start = prefix.find(burst)
        gap = prefix[start + len(burst):]
        # QEMU records only while RUN is set. Of the two-second idle
        # interval, expect the silent tail before the 250 ms timer stop,
        # not two seconds of samples. No repeated burst may precede resume.
        if (start < 0 or start % 4 or any(prefix[:start]) or any(gap)
                or not 2 * 4096 <= len(gap) < 24 * 4096):
            raise RuntimeError(f"Missing HDA burst, idle silence or DMA stop. See {recording}")
    elif any(prefix):
        raise RuntimeError(f"PCM recording contains unexpected leading audio. See {recording}")
    if any(frames[first_sample + len(expected):]):
        raise RuntimeError(f"PCM recording contains extra non-silent samples. See {recording}")


def verify_usb_sound(recording, periods):
    """Check the USB Audio recording: exact timing and sign pattern, gain read from the file.

    QEMU's usb-audio applies a default playback volume, so full scale 4096 is recorded as
    about 3855 (measured 2026-12-18). The amplitude is therefore read from the recording and
    must lie between 0.7 and 1.0 of full scale. Every other sample must match the square
    wave exactly: the same 32-frame half cycles, no gap, repeat or lost packet.
    """
    finalize_qemu_wav(recording)
    with wave.open(str(recording), "rb") as audio:
        if (audio.getnchannels(), audio.getsampwidth(), audio.getframerate()) != (2, 2, 48000):
            raise RuntimeError(f"Unexpected PCM recording format. See {recording}")
        frames = audio.readframes(audio.getnframes())
    first = next((i for i in range(0, len(frames), 4) if any(frames[i:i + 4])), None)
    if first is None:
        raise RuntimeError(f"USB audio recording is silent. See {recording}")
    high = struct.unpack_from("<h", frames, first)[0]
    low = struct.unpack_from("<h", frames, first + 4 * 32)[0]
    if not (0.7 * 4096 <= high <= 4096 and -4096 <= low <= -0.7 * 4096):
        raise RuntimeError(f"USB audio amplitude {high}/{low} is outside the tolerated gain. See {recording}")
    expected = (struct.pack("<hh", high, high) * 32 + struct.pack("<hh", low, low) * 32) * (16 * periods)
    if frames[first:first + len(expected)] != expected:
        raise RuntimeError(f"USB audio recording lacks the complete test tone. See {recording}")
    if any(frames[first + len(expected):]):
        raise RuntimeError(f"USB audio recording contains extra non-silent samples. See {recording}")


# Contract fixtures (specs/001-firefox-on-hatos/contracts/kernel-abi.md). Each entry names the
# fixture source, the line it prints on success, and the signals of the failure records the
# kernel must write, in order. Records are written only for faults that end a process.
CONTRACT_FIXTURES = {
    "k1": ("tests/x86-k1-fault-survive.rs", "HATOS K1 fault survive: PASS", [11, 11, 4, 8, 5]),
    "k2": ("tests/x86-k2-signal-handler.rs", "HATOS K2 signal handler: PASS", [11, 11]),
    "k5": ("tests/x86-k5-stack.rs", "HATOS K5 stack: PASS", [11, 11, 11]),
    "k5-heavy": ("tests/x86-k5-stack-heavy.rs", "HATOS K5 stack heavy: PASS", []),
    "k7": ("tests/x86-k7-probes.rs", "HATOS K7 probes: PASS", []),
    "k3": ("tests/x86-k3-address-space.rs", "HATOS K3 address space: PASS", [11]),
    "k4": ("tests/x86-k4-shared-memory.rs", "HATOS K4 shared memory: PASS", []),
    "k6": ("tests/x86-k6-procfs.rs", "HATOS K6 procfs: PASS", []),
    "shared-file-map": ("tests/x86-shared-file-map.rs", "HATOS shared file map: PASS", [7, 7]),
    "k10": ("tests/x86-k10-advisory.rs", "HATOS K10 advisory and barrier: PASS", []),
    "k13": ("tests/x86-k13-socket-options.rs", "HATOS K13 socket options: PASS", []),
    "k14": ("tests/x86-k14-blocking-receive.rs", "HATOS K14 blocking receive: PASS", []),
    "k15": ("tests/x86-k15-gs-base.rs", "HATOS K15 GS base: PASS", []),
    "k18": ("tests/x86-k18-sigsuspend.rs", "HATOS K18 sigsuspend: PASS", [15]),
    "k19": ("tests/x86-k19-pwritev2.rs", "HATOS K19 pwritev2: PASS", []),
    "k20": ("tests/x86-k20-fork-zombies.rs", "HATOS K20 fork zombies: PASS", []),
    "k21": ("tests/x86-k21-process-state.rs", "HATOS K21 process state: PASS", []),
    "k22": ("tests/x86-k22-wait-epoll.rs", "HATOS K22 wait epoll: PASS", [9]),
    "k23": ("tests/x86-k23-device-paths.rs", "HATOS K23 device paths: PASS", []),
    "k24": ("tests/x86-k24-interp-fallback.rs", "HATOS K24 interp fallback: PASS", []),
    "k25": ("tests/x86-k25-ipc-sockets.rs", "HATOS K25 IPC sockets: PASS", []),
    "k26": ("tests/x86-k26-signal-failure-record.rs", "HATOS K26 signal failure record: PASS", [11, 9, 6, 15]),
    "k27": ("tests/x86-k27-proc-other.rs", "HATOS K27 proc other: PASS", [9]),
    "k28": ("tests/x86-k28-fileops.rs", "HATOS K28 file operations: PASS", []),
    "k28-process": ("tests/x86-k28-process.rs", "HATOS K28 process: PASS", []),
    "k29": ("tests/x86-k29-itimer.rs", "HATOS K29 itimer: PASS", [14]),
    "k30": ("tests/x86-k30-userns.rs", "HATOS K30 user namespaces: PASS", []),
    "k31": ("tests/x86-k31-mountns.rs", "HATOS K31 mount namespaces: PASS", []),
}
# Contracts that also run under the COSMIC or desktop memory profile, which the Firefox smoke boots
# (HATOS_X86_SMOKE_COSMIC_MEMORY=1 or HATOS_X86_SMOKE_DESKTOP_MEMORY=1 with the contract).
MEMORY_CONTRACTS = {"k5-heavy"}
# Contracts whose failure records all end by a signal that `kill` delivered (K26): every
# record names the cause `killed`.
KILL_CONTRACTS = {"k18", "k22", "k26", "k27"}
# K24 (ADR 0008): helper programs and the directory layout the fixture execs. The programs'
# PT_INTERP is K24_MISSING_INTERP, which is never created, or K24_PRESENT_INTERP, which the
# fixture's case C creates as a poison loader. K24_ROLES are the --cfg roles of the helper source.
K24_MISSING_INTERP = "/k24/missing/ld-k24.so.1"
K24_PRESENT_INTERP = "/k24/abs/ld-k24.so.1"
K24_ROLES = ("k24_program", "k24_loader", "k24_poison")
K24_DIRS = ("k24", "k24/a", "k24/b", "k24/b/bin", "k24/b/lib", "k24/c", "k24/abs", "k24/d",
            "k24/e", "k24/f", "k24/f/x", "k24/f/x/y", "k24/f/lib")


def build_k24_helpers(work):
    """Compile tests/x86-k24-interp-helpers.rs once per role and link each program with ld.

    Returns (program with a missing PT_INTERP, program with a present PT_INTERP, good loader,
    poison loader) as paths under `work`. No C runtime is linked, so each PT_INTERP is exact.
    """
    objects = {}
    for role in K24_ROLES:
        objects[role] = work / f"{role}.o"
        run("rustc", "--edition=2024", "--target=x86_64-unknown-linux-musl", "--crate-type=bin",
            "--emit=obj", "-C", "panic=abort", "-C", "relocation-model=pic", "-C", "opt-level=2",
            "-D", "warnings", "--check-cfg=cfg(k24_program,k24_loader,k24_poison)", "--cfg", role,
            "-o", objects[role], "tests/x86-k24-interp-helpers.rs")

    def link(name, role, interpreter=None):
        image = work / name
        # A loader has no PT_INTERP. ld would otherwise name its own host dynamic linker.
        options = ["--dynamic-linker", interpreter] if interpreter else ["--no-dynamic-linker"]
        run("ld", "-pie", "-z", "noexecstack", "-e", "_start", "--gc-sections", *options,
            "-o", image, objects[role])
        return image

    return (link("k24-prog-missing", "k24_program", K24_MISSING_INTERP),
            link("k24-prog-present", "k24_program", K24_PRESENT_INTERP),
            link("k24-loader", "k24_loader"),
            link("k24-poison", "k24_poison"))


def k24_manifest_lines(work):
    """The initramfs entries for K24: directories first, then the files and one symbolic link."""
    prog_missing, prog_present, loader, poison = build_k24_helpers(work)

    def rel(path):
        return path.relative_to(ROOT)

    lines = [f"dir /{name} 755 0 0\n" for name in K24_DIRS]
    files = (
        ("/k24/a/prog", prog_missing, "755"),
        ("/k24/a/ld-k24.so.1", loader, "755"),
        ("/k24/b/bin/prog", prog_missing, "755"),
        ("/k24/b/lib/ld-k24.so.1", loader, "755"),
        ("/k24/c/prog-abs", prog_present, "755"),
        ("/k24/c/ld-k24.so.1", loader, "755"),
        ("/k24/abs/ld-k24.so.1", poison, "755"),
        ("/k24/d/prog", prog_missing, "755"),
        ("/k24/e/prog", prog_missing, "755"),
        ("/k24/f/x/y/prog", prog_missing, "755"),
        ("/k24/f/lib/ld-k24.so.1", loader, "755"),
    )
    lines += [f"file {name} {rel(source)} {mode} 0 0\n" for name, source, mode in files]
    # Case E: a symbolic link beside the program is not followed (ADR 0008, rule 3).
    lines.append("slink /k24/e/ld-k24.so.1 /k24/c/ld-k24.so.1 777 0 0\n")
    return "".join(lines)


# Contracts that map a file from the ext4 data volume. Such a run attaches the volume (as
# HATOS_X86_SMOKE_NVME=1 does) and holds the file the fixture maps: `/data/shared/large.bin`.
DATA_CONTRACTS = {"shared-file-map", "k28"}
SHARED_FILE_BYTES = 32 << 20
# Fixtures that are run only when selected by name, because they need kernel work that has not
# landed. A plain run prints a SKIP line for each. Remove an entry when its task is done.
PENDING_CONTRACT_FIXTURES = {}
SIGNAL_NAMES = {
    1: "SIGHUP", 2: "SIGINT", 4: "SIGILL", 5: "SIGTRAP", 6: "SIGABRT", 7: "SIGBUS", 8: "SIGFPE",
    9: "SIGKILL", 10: "SIGUSR1", 11: "SIGSEGV", 12: "SIGUSR2", 14: "SIGALRM", 15: "SIGTERM",
    34: "SIGRTMIN",
}
# One failure record per process-ending fault (data-model.md, Failure record). Hex fields
# use the kernel's 16-digit style; an absent address is "-".
FAILURE_RECORD = re.compile(
    r'HATOS failure: time=(\d+) pid=(\d+) tid=(\d+) command=(\S+) signal=(\d+) (SIG[A-Z]+)'
    r' cause="([^"]+)" address=([0-9a-f]{16}|-) pc=([0-9a-f]{16})$'
)


def write_shared_file(path, size):
    """Write the file that tests/x86-shared-file-map.rs maps: the little-endian word at byte
    offset o is (o ^ SALT) * MULT, wrapping at 64 bits."""
    salt, mult, mask = 0x6a09E667F3BCC908, 0x9E3779B97F4A7C15, (1 << 64) - 1
    words = array.array("Q", (((offset ^ salt) * mult) & mask for offset in range(0, size, 8)))
    with path.open("wb") as handle:
        words.tofile(handle)


def verify_failure_records(contract, serial):
    """Check K1, K9 and K26: each fatal fault or signal death writes one well-formed failure record."""
    text = serial.read_text(errors="replace")
    records = [FAILURE_RECORD.match(line) for line in text.splitlines() if line.startswith("HATOS failure:")]
    if any(record is None for record in records):
        raise RuntimeError(f"Malformed failure record. See {serial}")
    signals = [int(record.group(5)) for record in records]
    expected = CONTRACT_FIXTURES[contract][2]
    if signals != expected:
        raise RuntimeError(f"{contract} failure records {signals}, expected {expected}. See {serial}")
    for record in records:
        if SIGNAL_NAMES.get(int(record.group(5))) != record.group(6):
            raise RuntimeError(f"Failure record names the wrong signal. See {serial}")
        if record.group(7) == "bad address" and record.group(8) == "-":
            raise RuntimeError(f"Failure record lacks the faulting address. See {serial}")
    if contract in KILL_CONTRACTS and any(record.group(7) != "killed" for record in records):
        raise RuntimeError(f"{contract} failure record names a cause other than killed. See {serial}")
    pids = [record.group(2) for record in records]
    if len(set(pids)) != len(pids):
        raise RuntimeError(f"Two failure records name the same process. See {serial}")
    print(f"PASS: {contract} failure records: {', '.join(record.group(6) for record in records) or 'none'}")


GAP_LOG_EXPECTED = {
    # (kind, name, result, process) -> total count, from tests/x86-k8-gap-log.rs.
    ("syscall", "9999", "ENOSYS", "init"): 3,
    ("path", "/hatos-k8-missing", "ENOENT", "init"): 1,
    ("path", "/hatos-k8-%FF%FE", "EINVAL", "init"): 1,
    ("option", "157:0:9999", "ENOSYS", "init"): 1,
    ("option", "54:1:32767", "ENOPROTOOPT", "init"): 1,
    ("option", "16:0:21657", "ENOTTY", "init"): 1,
    ("option", "72:9999:0", "EINVAL", "init"): 1,
    ("option", "158:0:30583", "EINVAL", "init"): 1,
    ("fault", "11", "EFAULT", "init"): 1,
    # Contract K20: a forked child's execve of a missing path, and a clone with no stack.
    ("process", "59:load", "ENOENT", "init"): 1,
    ("process", "56:address", "EFAULT", "init"): 1,
}


def verify_gap_log(serial):
    """Check contract K8 on the serial log: the lines, their counts, and the parser."""
    text = serial.read_text(errors="replace")
    try:
        document = build_gap_list("k8-syscall-log", "rust", text)
    except GapLineError as error:
        raise RuntimeError(f"Malformed gap line: {error}. See {serial}") from None
    counts = {(entry["kind"], entry["name"], entry["result"], entry["process"]): entry["count"]
              for entry in document["entries"]}
    for key, expected in GAP_LOG_EXPECTED.items():
        if counts.get(key) != expected:
            raise RuntimeError(f"Gap {key} counted {counts.get(key)}, expected {expected}. See {serial}")
    # The repeated system call prints its first line once, then one count line at exit.
    repeated = [line for line in text.splitlines() if line.startswith("HATOS gap: kind=syscall name=9999 ")]
    if repeated != [
        "HATOS gap: kind=syscall name=9999 result=ENOSYS pid=1 comm=init",
        "HATOS gap: kind=syscall name=9999 result=ENOSYS pid=1 comm=init count=3",
    ]:
        raise RuntimeError(f"Repeated refusal was not de-duplicated. See {serial}")
    serial.with_name("gap-list.json").write_text(json.dumps(document, indent=2) + "\n")
    print(f"PASS: K8 syscall log: {len(document['entries'])} gap entries parsed by firefox_gaps.py")


def main():
    contract = os.environ.get("HATOS_X86_SMOKE_CONTRACT")
    if contract is not None and contract not in CONTRACT_FIXTURES:
        raise ValueError(f"HATOS_X86_SMOKE_CONTRACT must be one of {', '.join(CONTRACT_FIXTURES)}")
    virtio_gpu = os.environ.get("HATOS_X86_SMOKE_VIRTIO_GPU") == "1"
    virtio_block = os.environ.get("HATOS_X86_SMOKE_VIRTIO_BLOCK") == "1"
    virtio_sound = os.environ.get("HATOS_X86_SMOKE_VIRTIO_SOUND") == "1"
    hda = os.environ.get("HATOS_X86_SMOKE_HDA") == "1"
    # USB Audio Class 1.0 playback: QEMU usb-audio on the xHCI controller (issue #390, T071).
    usb_audio = os.environ.get("HATOS_X86_SMOKE_USB_AUDIO") == "1"
    pcm_userspace = hda or usb_audio or os.environ.get("HATOS_X86_SMOKE_PCM_USERSPACE") == "1"
    virtio_sound = virtio_sound or (pcm_userspace and not hda and not usb_audio)
    cosmic_memory = os.environ.get("HATOS_X86_SMOKE_COSMIC_MEMORY") == "1"
    desktop_memory = cosmic_memory or os.environ.get("HATOS_X86_SMOKE_DESKTOP_MEMORY") == "1"
    if cosmic_memory:
        kernel_feature, memory = "x86-cosmic-memory", "8192"
    elif desktop_memory:
        kernel_feature, memory = "x86-desktop-memory", "4096"
    else:
        kernel_feature, memory = "x86-uefi", "1536"
    nic = os.environ.get("HATOS_X86_SMOKE_NET")
    if nic not in (None, "igb", "virtio"):
        raise ValueError("HATOS_X86_SMOKE_NET must be igb or virtio")
    nvme_env = os.environ.get("HATOS_X86_SMOKE_NVME") == "1"
    nvme_data = nvme_env or contract in DATA_CONTRACTS
    gop = os.environ.get("HATOS_X86_SMOKE_GOP_DISPLAY")
    if hda and (virtio_gpu or virtio_block or virtio_sound or gop or nvme_data):
        raise ValueError("Only the network fixture can follow the HD Audio fixture")
    if gop is not None and (virtio_gpu or not re.fullmatch(r"[1-9]\d{2,3}x[1-9]\d{2,3}", gop)):
        raise ValueError("GOP display needs WIDTHxHEIGHT and no VirtIO GPU")
    syscall_log = os.environ.get("HATOS_X86_SMOKE_SYSCALL_LOG") == "1"
    if usb_audio and (hda or virtio_gpu or virtio_block or virtio_sound or gop or nvme_data or nic
                      or cosmic_memory or desktop_memory or syscall_log or contract):
        raise ValueError("HATOS_X86_SMOKE_USB_AUDIO runs alone: unset the other HATOS_X86_SMOKE_ options")
    memory_profile = (cosmic_memory or desktop_memory) and contract not in MEMORY_CONTRACTS
    if contract is not None and (syscall_log or hda or virtio_gpu or virtio_block or virtio_sound
                                 or pcm_userspace or nic or nvme_env or gop or memory_profile):
        raise ValueError("HATOS_X86_SMOKE_CONTRACT runs alone: unset the other HATOS_X86_SMOKE_ options")
    hardware = hda or usb_audio or os.environ.get("HATOS_X86_SMOKE_HARDWARE") == "1" or nvme_data or nic == "igb" or bool(gop)
    if syscall_log and (hardware or virtio_gpu or virtio_block or virtio_sound or pcm_userspace
                        or nic or cosmic_memory or desktop_memory):
        raise ValueError("HATOS_X86_SMOKE_SYSCALL_LOG runs alone: unset the other HATOS_X86_SMOKE_ options")
    if hardware:
        # Build the mini PC's physical-hardware drivers (xHCI, igc, GOP console)
        # and boot them under QEMU so a change is checked before a netboot.
        kernel_feature += ",x86-hardware"
    machine = "q35,accel=tcg"
    if desktop_memory:
        machine += ",max-ram-below-4g=3328M"
    BUILD.mkdir(parents=True, exist_ok=True)
    results = Path(tempfile.mkdtemp(prefix="run-", dir=BUILD))
    with (ExitStack() as stack, tempfile.TemporaryDirectory(dir=results) as tmp,
          tempfile.TemporaryDirectory(prefix="hatos-x86-qmp-") as qmp_dir):
        work = Path(tmp)
        init = work / "init"
        rust_env = os.environ.copy()
        if nic:
            rust_env["HATOS_NET_PORT"] = network_services(stack)
        run(
            "rustc", "--edition=2024", "--target=x86_64-unknown-linux-musl",
            "-C", "panic=abort", "-C", "opt-level=2", "-D", "warnings", "-o", init,
            *(("--cfg", "hatos_desktop_memory") if desktop_memory else ()),
            *(("--cfg", "hatos_cosmic_memory") if cosmic_memory else ()),
            # A real keyboard needs minutes, not seconds, to deliver the fixture's key.
            *(("--cfg", "hatos_hardware_input") if os.environ.get("HATOS_X86_HARDWARE_INPUT_WAIT") == "1" else ()),
            *(("--cfg", "hatos_net") if nic else ()),
            *(("--cfg", "hatos_hda") if hda else ()),
            CONTRACT_FIXTURES[contract][0] if contract else
            "tests/x86-k8-gap-log.rs" if syscall_log else "tests/x86-uefi-init.rs", env=rust_env,
        )
        manifest = work / "initramfs.list"
        archive = work / "initramfs.cpio"
        manifest.write_text(
            "".join(f"dir /{name} 755 0 0\n" for name in ("proc", "sys", "dev", "run"))
            + f"file /init {init.relative_to(ROOT)} 755 0 0\n"
            + f"file /exec-child {init.relative_to(ROOT)} 755 0 0\n"
            + f"file /exec-sgid {init.relative_to(ROOT)} 2755 0 42\n"
            + "slink /init-link /init 777 0 0\n"
        )
        if virtio_gpu or virtio_sound or hda or usb_audio or virtio_block or nvme_data or gop or syscall_log:
            cmdline = work / "cmdline"
            options = ["hatos.target=console.target"]
            if syscall_log:
                options.append("hatos.syscall-log=1")
            if virtio_gpu or gop:
                options.append("hatos.virtio-gpu-probe=1")
            if gop:
                options.extend(("hatos.firmware-display=1", "hatos.gop-timing=1", f"hatos.display-mode={gop}"))
            if virtio_block:
                options.append("hatos.virtio-block-probe=1")
            if nvme_data:
                options.append("hatos.nvme-data=1")
            if hda:
                options.append("hatos.display-mode=1920x1080")
            if pcm_userspace:
                options.append("hatos.pcm-fixture=1")
            elif virtio_sound:
                options.append("hatos.virtio-sound-probe=1")
            cmdline.write_text(" ".join(options) + "\n")
            with manifest.open("a") as entries:
                entries.write(f"file /etc/hatos/x86-cmdline {cmdline.relative_to(ROOT)} 644 0 0\n")
        if contract == "k24":
            with manifest.open("a") as entries:
                entries.write(k24_manifest_lines(work))
        run("python3", "scripts/pack-initramfs.py", manifest, archive)
        target = work / "target"
        env = os.environ | {
            "CARGO_TARGET_DIR": str(target),
            "HATOS_INITRAMFS_CPIO": str(archive),
        }
        run(
            "cargo", "build", "--manifest-path", str(ROOT / "kernel/Cargo.toml"), "--locked",
            "--release", "--target", "x86_64-unknown-uefi", "-p", "hatos-kernel",
            "--features", kernel_feature, "--bin", "hatos-kernel-x86", env=env,
            # The mini PC's firmware loads images at their preferred base, which
            # kernel/.cargo/config.toml sets; Cargo reads it from the working directory.
            cwd=ROOT / ("kernel" if hardware else "."),
        )
        kernel = target / "x86_64-unknown-uefi/release/hatos-kernel-x86.efi"
        export = os.environ.get("HATOS_X86_SMOKE_EFI_OUT")
        if export:
            # Keep the exact EFI the smoke test booted, e.g. to netboot it.
            shutil.copyfile(kernel, export)
            if nic and os.environ.get("HATOS_X86_NET_BENCH"):
                Path(export).with_name("hatos-net-385.bin").write_bytes(ring_body())
        disk = work / "esp.raw"
        with disk.open("wb") as handle:
            handle.truncate(64 << 20)
        run("mkfs.fat", "-F", "32", disk)
        run("mmd", "-i", disk, "::/EFI", "::/EFI/BOOT")
        run("mcopy", "-i", disk, kernel, "::/EFI/BOOT/BOOTX64.EFI")
        variables = work / "vars.fd"
        shutil.copyfile(OVMF / "OVMF_VARS.fd", variables)
        serial = results / "serial.log"
        qmp = Path(qmp_dir) / "qmp.sock"
        args = [
            "qemu-system-x86_64", "-machine", machine, "-cpu", "max",
            "-smp", "4", "-m", memory, "-display", "none", "-monitor", "none",
            "-nic", "none", "-no-reboot", "-serial", f"file:{serial}",
            "-qmp", f"unix:{qmp},server=on,wait=off",
            "-drive", f"if=pflash,format=raw,readonly=on,file={qemu_path(OVMF / 'OVMF_CODE.fd')}",
            "-drive", f"if=pflash,format=raw,file={qemu_path(variables)}",
            "-drive", f"if=none,id=efi,format=raw,file={qemu_path(disk)}",
            "-device", "ide-hd,drive=efi,bootindex=0",
        ]
        if virtio_gpu:
            args.extend(("-vga", "virtio"))
        if gop:
            width, height = map(int, gop.split("x"))
            args.extend(("-vga", "none", "-device", f"VGA,xres={width},yres={height}"))
        if nic:
            device = "igb" if nic == "igb" else "virtio-net-pci,disable-legacy=on"
            args.extend(("-netdev", "user,id=net0", "-device", f"{device},netdev=net0"))
            args.extend(("-object", f"filter-dump,id=trace,netdev=net0,file={qemu_path(results / 'net.pcap')}"))
        if hardware:
            # The mini PC has USB xHCI controllers and an Intel NIC; QEMU's
            # nearest emulations let the probe code run end to end.
            # OVMF would put the xHCI's 64-bit BAR above 4 GiB, outside the
            # kernel's identity map; keep it in the 32-bit window like the Ryzen.
            args.extend(("-fw_cfg", "name=opt/ovmf/X-PciMmio64Mb,string=0",
                         "-device", "qemu-xhci,id=xhci", "-device", "usb-kbd,bus=xhci.0"))
        recording = results / ("hda.wav" if hda else "usb-audio.wav" if usb_audio else "virtio-sound.wav")
        if virtio_sound or hda or usb_audio:
            args.extend(("-audiodev", f"wav,id=smoke-audio,path={qemu_path(recording)},out.frequency=48000"))
            if hda:
                args.extend(("-device", "intel-hda", "-device", "hda-duplex,audiodev=smoke-audio"))
            elif usb_audio:
                # Full-speed USB Audio Class 1.0 device on the same xHCI bus as the keyboard.
                args.extend(("-device", "usb-audio,bus=xhci.0,audiodev=smoke-audio"))
            else:
                args.extend(("-device", "virtio-sound-pci,audiodev=smoke-audio,streams=1"))
        if nvme_data:
            # A disposable NVMe disk with the installed HATOS GPT layout: one
            # hatos-data partition holding the ext4 data volume.
            sectors = (64 << 20) // 512
            first, last = 2048, sectors - 34
            tree = work / "data-tree"
            (tree / "home").mkdir(parents=True)
            (tree / "var").mkdir()
            if contract == "shared-file-map":
                (tree / "shared").mkdir()
                write_shared_file(tree / "shared" / "large.bin", SHARED_FILE_BYTES)
            ext4 = work / "data.ext4"
            with ext4.open("xb") as handle:
                handle.truncate((last - first + 1) * 512)
            # Format the volume exactly like the HATOS data partition, with the
            # pinned mke2fs profile and feature list.
            features = (ROOT / "config/ext4-features.conf").read_text().strip()
            run("mkfs.ext4", "-q", "-F", "-t", "hatos", "-O", f"none,{features}",
                "-d", str(tree), str(ext4),
                env=os.environ | {"MKE2FS_CONFIG": str(ROOT / "config/mke2fs.conf")})
            data = work / "data.raw"
            with data.open("xb") as handle:
                handle.truncate(sectors * 512)
            write_gpt(data, sectors, first, last, ext4)
            args.extend((
                "-drive", f"if=none,id=data,format=raw,file={qemu_path(data)}",
                "-device", "nvme,serial=hatosdata,drive=data",
            ))
        if virtio_block:
            block = work / "block.raw"
            marker = b"HATOS-VIRTIO-BLOCK-TEST".ljust(512, b"\0")
            with block.open("xb") as handle:
                handle.truncate(8 << 20)
                handle.write(marker)
            args.extend((
                "-drive", f"if=none,id=probe,format=raw,cache=writeback,file={qemu_path(block)}",
                "-device", "virtio-blk-pci,drive=probe,disable-legacy=on",
            ))
        # Fixed QEMU executable, no shell, and comma-escaped drive filenames.
        # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args
        with subprocess.Popen(args, cwd=ROOT) as vm:
            try:
                deadline = time.monotonic() + (150 if desktop_memory else 45)
                key_sent = False
                pointer_sent = False
                while time.monotonic() < deadline and vm.poll() is None:
                    if serial.is_file():
                        log = serial.read_text(errors="replace")
                        if "HATOS x86 probe failed:" in log or "HATOS x86 kernel: exception vector=" in log:
                            raise RuntimeError(f"Kernel stopped. See {serial}")
                        if any(line.startswith("HATOS x86 kernel: /init exit=")
                               and len(line.split("=")[-1]) == 16 and not line.endswith("0000000000000000")
                               for line in log.splitlines()):
                            raise RuntimeError(f"Guest fixture failed. See {serial}")
                        if "HATOS x86 kernel: RAM frames=" in log:
                            rsdp = re.search(r"HATOS x86 kernel: ACPI RSDP=([0-9a-f]{16})\b", log)
                            if not rsdp or not int(rsdp[1], 16):
                                raise RuntimeError(f"Missing OVMF ACPI root after boot services exit. See {serial}")
                        if not key_sent and "HATOS PS/2 fixture waiting" in log:
                            send_test_input(qmp, [
                                {"type": "key", "data": {"down": True, "key": {"type": "qcode", "data": "a"}}},
                                {"type": "key", "data": {"down": False, "key": {"type": "qcode", "data": "a"}}},
                            ])
                            key_sent = True
                        if not pointer_sent and "HATOS PS/2 pointer fixture waiting" in log:
                            send_test_input(qmp, [
                                {"type": "rel", "data": {"axis": "x", "value": 19}},
                            ])
                            pointer_sent = True
                        if "HATOS x86 kernel: /init exit=0000000000000000" in log and "HATOS x86 online CPUs=0000000000000004" not in log:
                            raise RuntimeError(f"Not all four processors came online. See {serial}")
                        if contract and CONTRACT_FIXTURES[contract][1] in log and \
                                "HATOS x86 kernel: /init exit=0000000000000000" in log:
                            verify_failure_records(contract, serial)
                            print(f"PASS: contract {contract}: {CONTRACT_FIXTURES[contract][1]}")
                            break
                        if syscall_log and "HATOS K8 gap log: PASS" in log and "HATOS x86 kernel: /init exit=0000000000000000" in log:
                            verify_gap_log(serial)
                            break
                        if hda and "HATOS x86 kernel: /init exit=0000000000000000" in log:
                            markers = ["HATOS HDA: analog", "HATOS HDA: drained bytes=0000000000060000",
                                       "HATOS PCM userspace: PASS"]
                            if nic:
                                markers.append("userspace HTTP: PASS")
                            if not all(marker in log for marker in markers):
                                raise RuntimeError(f"Missing HDA playback evidence. See {serial}")
                            break
                        if ((not virtio_gpu or "VirtIO GPU test scanout presented" in log)
                                and (not virtio_sound or (
                                    "VirtIO sound config: jacks=0000000000000000 streams=0000000000000001" in log
                                    and "VirtIO sound PCM 0: direction=0000000000000000 channels min=0000000000000001 max=0000000000000002" in log
                                    and "VirtIO sound PCM 0: prepared and released stereo S16 at 48000 Hz" in log
                                ))
                                and (not pcm_userspace or "HATOS PCM userspace: PASS" in log)
                                and (not usb_audio or "HATOS USB audio: playback ready" in log)
                                and (not virtio_block or "VirtIO block read/write/flush: PASS" in log)
                                and (not nvme_data or "HATOS x86 ext4 /data mounted" in log)
                                and (not nic or "userspace HTTP: PASS" in log)
                                and "HATOS x86 parallel pthreads: PASS" in log
                                and "serial tty: PASS" in log
                                and "HATOS x86 musl CRT, PID, mmap, mounts, metadata, PTY, datagram, directory, clock, wait4, stream pairs, unlink, sleep, file writes, pipes, dup2, vfork, exec, brk, writev, poll, signals, fbdev, Unix listen, epoll, random, child ownership, large maps, peer credentials, SCM_RIGHTS, positioned I/O, keyboard and pointer: PASS" in log
                                and "HATOS x86 kernel: /init exit=0000000000000000" in log):
                            if virtio_gpu:
                                verify_scanout(qmp, results / "virtio-scanout.ppm", 640, 480)
                            if gop:
                                times = re.findall(rf"HATOS x86 GOP copy: {gop} (\d+) us", log)
                                if len(times) != 3 or not all(map(int, times)):
                                    raise RuntimeError(f"Expected a modeset and two flips at {gop}. See {serial}")
                                verify_scanout(qmp, results / "gop-scanout.ppm", width, height)
                                print(f"GOP {gop} frame copies (us): {', '.join(times)}")
                            if virtio_block:
                                with block.open("rb") as handle:
                                    handle.seek(512)
                                    if handle.read(512) != marker:
                                        raise RuntimeError("VirtIO block flush did not reach the fixture")
                            break
                    time.sleep(0.1)
                else:
                    details = f"See {serial}" if serial.is_file() else "QEMU did not create a serial log"
                    raise RuntimeError(f"x86 UEFI boot did not verify /init. {details}")
            finally:
                if vm.poll() is None:
                    vm.terminate()
                    try:
                        vm.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        vm.kill()
                        vm.wait()
        if usb_audio:
            # The driver logs one "drained" line per playback close: the bytes it sent and
            # the packets the controller lost. Any lost packet would break the waveform.
            drained = re.findall(r"HATOS USB audio: drained bytes=([0-9a-f]{16}) lost=([0-9a-f]{16})",
                                 serial.read_text(errors="replace"))
            if not drained or any(lost != "0" * 16 for _, lost in drained) or \
                    int(drained[-1][0], 16) < 8 * 4096:
                raise RuntimeError(f"USB audio playback drained short or lost packets: {drained}. See {serial}")
            print(f"USB audio drained (bytes, lost): {drained}")
        if usb_audio:
            verify_usb_sound(recording, 8)
        elif virtio_sound or hda:
            verify_sound(recording, 96 if hda else 8, idle_probe=hda)
        print(f"PASS: x86-64 UEFI kernel returned to musl /init. Log: {serial}")


if __name__ == "__main__":
    plain = not any(name.startswith("HATOS_X86_SMOKE_") for name in os.environ)
    main()
    if plain:
        for name in CONTRACT_FIXTURES:
            if name in PENDING_CONTRACT_FIXTURES:
                print(f"SKIP: contract {name}: {PENDING_CONTRACT_FIXTURES[name]}")
                continue
            subprocess.run([sys.executable, __file__], cwd=ROOT, check=True,
                           env=os.environ | {"HATOS_X86_SMOKE_CONTRACT": name})
