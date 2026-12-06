import concurrent.futures
import importlib.util
from pathlib import Path
import socket
import struct
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch
import zlib

SCRIPTS = Path(__file__).resolve().parent.parent / "scripts"
SPEC = importlib.util.spec_from_file_location("pi3_sdroot", SCRIPTS / "pi3-sdroot-check.py")
CHECK = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECK)
DEPLOY = CHECK.deploy
GENERATION = "0123456789abcdef" * 2


def simulate_chainloader(connection, expected, *, synced=False):
    connection.settimeout(4)
    with connection.makefile("rb") as stream:
        if not synced:
            connection.sendall(b"HATOS-UARTBOOT BOOT>\r\n")
            if stream.read(4) != b"HBT1":
                raise AssertionError("upload started before the handshake")
            connection.sendall(b"RDY\n")
        if stream.read(1) != b"L":
            raise AssertionError("expected a load command")
        address, size, checksum = struct.unpack("<QII", stream.read(16))
        if address != DEPLOY.KERNEL_LOAD_ADDR or size != len(expected):
            raise AssertionError("unexpected kernel load address or length")
        connection.sendall(b"OK\n")
        payload = bytearray()
        while len(payload) < size:
            payload.extend(stream.read(min(DEPLOY.CHUNK_SIZE, size - len(payload))))
            connection.sendall(b"K")
        if payload != expected or zlib.crc32(payload) != checksum:
            raise AssertionError("wrong UART payload or CRC")
        connection.sendall(b"OK\n" + struct.pack("<I", checksum))
        if stream.read(1) != b"G" or struct.unpack("<Q", stream.read(8))[0] != address:
            raise AssertionError("unexpected jump command")
        connection.sendall(
            f"GO\nHATOS generation {GENERATION}\r\n"
            "HATOS PID 1 running from switched root\r\nhatos> ".encode()
        )


class PiSdRootTests(unittest.TestCase):
    def test_uartboot_uses_one_snapshot_for_both_boots(self):
        with tempfile.TemporaryDirectory() as directory:
            image = Path(directory) / "Image-sdroot"
            original = b"kernel" * 1000 + f" hatos.generation={GENERATION}\x00".encode()
            image.write_bytes(original)
            payload = CHECK.snapshot(image, GENERATION)
            for number in (1, 2):
                host, firmware = socket.socketpair()
                with host, firmware, concurrent.futures.ThreadPoolExecutor(1) as worker:
                    received = worker.submit(simulate_chainloader, firmware, original)
                    io = DEPLOY.Transport(host.fileno(), host.fileno(), is_tty=False)
                    CHECK.wait_boot(io, number, time.monotonic() + 4, GENERATION, payload, 115200)
                    received.result(timeout=5)
                image.write_bytes(b"replacement")

    def test_generation_mismatch_refused_before_opening_uart(self):
        with tempfile.TemporaryDirectory() as directory:
            image = Path(directory) / "Image-sdroot"
            image.write_bytes(b"hatos.generation=" + b"1" * 32)
            with self.assertRaisesRegex(ValueError, "does not match card generation"):
                CHECK.snapshot(image, GENERATION)

    def test_second_boot_missing_uart_prompt_reports_boot_number(self):
        transport = Mock()
        transport.read_until.side_effect = TimeoutError("no data from firmware")
        with self.assertRaisesRegex(RuntimeError, "uartboot boot 2: no BOOT>"):
            CHECK.wait_boot(transport, 2, time.monotonic(), GENERATION, b"test", 115200)
        transport.write_all.assert_not_called()

    def test_card_self_boot_reads_no_chainloader_commands(self):
        transport = Mock()
        transport.read_until.return_value = b""
        CHECK.wait_boot(transport, 1, time.monotonic() + 3, GENERATION, None, 115200)
        transport.write_all.assert_not_called()
        self.assertEqual(transport.read_until.call_count, 2)

    def test_mount_checks_require_the_expected_root_data_and_swap(self):
        mounts = ["1 0 179:2 / / ro - ext4 /dev/mmcblk0p2 ro"]
        for path in ("/data", "/home", "/var", "/usr/local", "/etc/local"):
            mounts.append(f"2 1 179:4 / {path} rw - ext4 /dev/mmcblk0p4 rw")
        mountinfo = "\n".join(mounts)
        swaps = "Filename Type Size Used Priority\n/dev/mmcblk0p3 partition 1024 0 -2"
        CHECK.check_mounts(mountinfo, swaps)
        with self.assertRaisesRegex(RuntimeError, "/etc/local"):
            CHECK.check_mounts("\n".join(mounts[:-1]), swaps)
        with self.assertRaisesRegex(RuntimeError, "has not activated swap"):
            CHECK.check_mounts(mountinfo, "")

    def test_bench_fsyncs_the_marker_before_reboot(self):
        args = SimpleNamespace(host="192.0.2.1", hdmi=False, baud=115200)
        transport = Mock()
        guest = Mock(side_effect=[
            SimpleNamespace(stdout=""),
            SimpleNamespace(stdout=""),
            SimpleNamespace(stdout="durable-marker"),
            SimpleNamespace(stdout=""),
        ])
        with (patch.object(CHECK, "ssh", guest),
              patch.object(CHECK.subprocess, "run"),
              patch.object(CHECK, "wait_boot"),
              patch.object(CHECK, "wait_ssh"),
              patch.object(CHECK, "check_guest"),
              patch.object(CHECK, "request_shutdown") as shutdown,
              patch.object(CHECK.secrets, "token_hex", return_value="durable-marker")):
            CHECK.run(transport, args, GENERATION, None)
        commands = [call.args[1] for call in guest.call_args_list]
        self.assertIn("printf %s durable-marker >", commands[0])
        self.assertIn("of=/root/.hatos-sdroot-check-durable-marker conv=fsync", commands[1])
        self.assertTrue(commands[1].startswith("/bin/dd if="))
        self.assertEqual(shutdown.call_args_list[0].args, (args.host, "reboot"))
        self.assertEqual(shutdown.call_args_list[1].args, (args.host, "poweroff"))

    def test_ssh_readiness_allows_the_observed_hardware_command_time(self):
        def respond(host, command, *, check, timeout):
            self.assertEqual(host, "192.0.2.1")
            self.assertEqual(command, "/bin/true")
            self.assertFalse(check)
            self.assertGreater(timeout, 13)
            return SimpleNamespace(returncode=0)

        with patch.object(CHECK, "ssh", side_effect=respond):
            CHECK.wait_ssh("192.0.2.1")

    def test_existing_uart_deploy_accepts_an_already_synced_chainloader(self):
        with tempfile.TemporaryDirectory() as directory:
            kernel = Path(directory) / "Image"
            kernel.write_bytes(b"new kernel")
            host, firmware = socket.socketpair()
            with host, firmware, concurrent.futures.ThreadPoolExecutor(1) as worker:
                received = worker.submit(simulate_chainloader, firmware, kernel.read_bytes(), synced=True)
                io = DEPLOY.Transport(host.fileno(), host.fileno(), is_tty=False)
                DEPLOY.run_protocol(io, kernel, None, 115200, False, already_synced=True)
                received.result(timeout=5)


if __name__ == "__main__":
    unittest.main()
