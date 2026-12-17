import importlib.util
from pathlib import Path
import sys
import unittest

SCRIPTS = Path(__file__).resolve().parent.parent / "scripts"
sys.path.insert(0, str(SCRIPTS))

SPEC = importlib.util.spec_from_file_location("smoke_x86_rust_panic", SCRIPTS / "smoke-x86-rust-panic.py")
assert SPEC is not None and SPEC.loader is not None
SMOKE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SMOKE)


def cpu(flags: str, hlt: int) -> str:
    return f"CPU#0\r\nRIP=0000000010050a44 RFL={flags} [---Z-P-] CPL=0 II=0 A20=1 SMM=0 HLT={hlt}\r\n"


class CommandLineTests(unittest.TestCase):
    def test_target_is_optional(self) -> None:
        self.assertEqual(SMOKE.cmdline(None), "hatos.target=console.target hatos.test=panic\n")
        self.assertEqual(
            SMOKE.cmdline("10.0.2.2:6600"),
            "hatos.target=console.target hatos.test=panic hatos.panic=10.0.2.2:6600\n",
        )

    def test_runs_cover_both_nics_dhcp_and_no_target(self) -> None:
        listening = {nic for _, _, source, nic in SMOKE.RUNS if source == "cmdline"}
        self.assertIn("igb", listening)
        self.assertTrue(any(nic.startswith("virtio-net") for nic in listening))
        self.assertTrue(any(source == "dhcp" and nic for _, _, source, nic in SMOKE.RUNS))
        self.assertTrue(any(source is None and nic is None for _, _, source, nic in SMOKE.RUNS))
        igb = [features for _, features, _, nic in SMOKE.RUNS if nic == "igb"]
        self.assertTrue(all("x86-hardware" in features for features in igb))


RECORD = (b"HATOS1 kind=panic sev=fatal cpu=0\nmsg=hatos.test=panic\nloc=a.rs:1\n"
          b"build=00112233aabbccdd\nbt=0x10\n")


class DatagramTests(unittest.TestCase):
    def setUp(self) -> None:
        self.record = SMOKE.hatos_symbolize.panic_record(b"boot\r\n" + RECORD.replace(b"\n", b"\r\n"))

    def test_one_matching_datagram_passes(self) -> None:
        self.assertEqual(SMOKE.check_datagram([RECORD], self.record),
                         f"one {len(RECORD)}-byte datagram matching serial")

    def test_missing_or_repeated_datagram_fails(self) -> None:
        for datagrams in ([], [RECORD, RECORD]):
            with self.subTest(count=len(datagrams)):
                with self.assertRaisesRegex(RuntimeError, "exactly one panic datagram"):
                    SMOKE.check_datagram(datagrams, self.record)

    def test_other_payload_fails(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "does not start with"):
            SMOKE.check_datagram([b"hello"], self.record)
        with self.assertRaisesRegex(RuntimeError, "differs from serial"):
            SMOKE.check_datagram([RECORD.replace(b"bt=0x10", b"bt=0x20")], self.record)

    def test_build_id_must_match_the_stamped_image(self) -> None:
        SMOKE.check_build_id(self.record, "00112233aabbccdd")
        with self.assertRaisesRegex(RuntimeError, "expected ffffffffffffffff"):
            SMOKE.check_build_id(self.record, "ffffffffffffffff")

    def test_receive_collects_datagrams(self) -> None:
        with (SMOKE.socket.socket(SMOKE.socket.AF_INET, SMOKE.socket.SOCK_DGRAM) as listener,
              SMOKE.socket.socket(SMOKE.socket.AF_INET, SMOKE.socket.SOCK_DGRAM) as sender):
            listener.bind(("127.0.0.1", 0))
            sender.sendto(RECORD, listener.getsockname())
            self.assertEqual(SMOKE.receive_datagrams(listener, 0.3), [RECORD])


CLIENT_MAC = bytes.fromhex("525400123456")


def dhcp_request(kind: int) -> bytes:
    """A client DISCOVER (1) or REQUEST (3) frame, as the guest sends it."""
    bootp = bytearray(240)
    bootp[0:4] = bytes([1, 1, 6, 0])
    bootp[4:8] = b"\x12\x34\x56\x78"
    bootp[28:34] = CLIENT_MAC
    bootp[236:240] = SMOKE.BOOTP_COOKIE
    bootp += bytes([53, 1, kind, 55, 4, 1, 3, 6, 224, 255])
    packet = SMOKE.ipv4_udp(b"\0" * 4, b"\xff" * 4, 68, 67, bytes(bootp))
    return b"\xff" * 6 + CLIENT_MAC + b"\x08\x00" + packet


class LanTests(unittest.TestCase):
    def test_checksum_of_a_valid_header_is_zero(self) -> None:
        packet = SMOKE.ipv4_udp(b"\x0a\0\x03\x01", b"\xff" * 4, 67, 68, b"abc")
        self.assertEqual(SMOKE.checksum(packet[:20]), 0)
        self.assertEqual(SMOKE.checksum(b"\x01"), 0xFEFF)

    def test_offer_and_ack_carry_option_224(self) -> None:
        for kind, reply_kind in ((1, 2), (3, 5)):
            with self.subTest(kind=kind):
                frame = SMOKE.dhcp_reply(SMOKE.udp_to(dhcp_request(kind), b"\xff" * 4, 67), 6600)
                self.assertEqual(frame[:6], b"\xff" * 6)
                bootp = SMOKE.udp_to(frame, b"\xff" * 4, 68)
                self.assertEqual(bootp[4:8], b"\x12\x34\x56\x78")
                self.assertEqual(bootp[16:20], SMOKE.LAN_CLIENT_IP)
                self.assertEqual(bootp[28:34], CLIENT_MAC)
                options = SMOKE.dhcp_options(bootp)
                self.assertEqual(options[53], bytes([reply_kind]))
                self.assertEqual(options[3], SMOKE.LAN_SERVER_IP)
                self.assertEqual(options[224], SMOKE.LAN_SERVER_IP + b"\x19\xc8")

    def test_other_messages_get_no_reply(self) -> None:
        self.assertIsNone(SMOKE.dhcp_reply(b"short", 6600))
        release = SMOKE.udp_to(dhcp_request(7), b"\xff" * 4, 67)
        self.assertIsNone(SMOKE.dhcp_reply(release, 6600))

    def test_options_skip_padding_and_stop_at_truncation(self) -> None:
        head = bytes(240)
        self.assertEqual(SMOKE.dhcp_options(head + bytes([0, 53, 1, 2, 255])), {53: b"\x02"})
        self.assertEqual(SMOKE.dhcp_options(head + bytes([53])), {})

    def test_arp_for_the_server_is_answered(self) -> None:
        request = (b"\xff" * 6 + CLIENT_MAC + b"\x08\x06" + b"\x00\x01\x08\x00\x06\x04\x00\x01"
                   + CLIENT_MAC + SMOKE.LAN_CLIENT_IP + b"\0" * 6 + SMOKE.LAN_SERVER_IP)
        reply = SMOKE.arp_reply(request)
        self.assertEqual(reply[:6], CLIENT_MAC)
        self.assertEqual(reply[22:28], SMOKE.LAN_SERVER_MAC)
        self.assertIsNone(SMOKE.arp_reply(request[:-4] + b"\x0a\0\x03\x09"))

    def test_lan_keeps_only_panic_datagrams(self) -> None:
        def frame_to(ip: bytes, port: int, payload: bytes) -> bytes:
            packet = SMOKE.ipv4_udp(SMOKE.LAN_CLIENT_IP, ip, 6600, port, payload)
            return SMOKE.LAN_SERVER_MAC + CLIENT_MAC + b"\x08\x00" + packet

        with SMOKE.Lan() as lan:
            self.assertIn(f"local.port={lan.qemu_port}", lan.netdev())
            self.assertIsNone(lan.handle(frame_to(SMOKE.LAN_SERVER_IP, 9, b"other")))
            self.assertIsNone(lan.handle(frame_to(SMOKE.LAN_SERVER_IP, SMOKE.LAN_TARGET_PORT, RECORD)))
            self.assertIsNotNone(lan.handle(dhcp_request(1)))
            self.assertIsNone(lan.handle(b"\0" * 12 + b"\x86\xdd" + b"\0" * 40))
            self.assertEqual(lan.datagrams, [RECORD])

    def test_lan_answers_over_its_socket(self) -> None:
        with SMOKE.Lan() as lan, SMOKE.socket.socket(SMOKE.socket.AF_INET, SMOKE.socket.SOCK_DGRAM) as guest:
            guest.bind(("127.0.0.1", 0))
            guest.settimeout(5)
            guest.sendto(dhcp_request(1), lan.socket.getsockname())
            reply = guest.recv(2048)
        self.assertEqual(SMOKE.dhcp_options(SMOKE.udp_to(reply, b"\xff" * 4, 68))[53], b"\x02")

    def test_serial_must_name_the_dhcp_target(self) -> None:
        SMOKE.check_dhcp_target(b"x\npanic target 10.0.3.1:6600 source=dhcp\r\n")
        with self.assertRaisesRegex(RuntimeError, "source=dhcp"):
            SMOKE.check_dhcp_target(b"panic target 10.0.2.2:6600 source=cmdline\r\n")


class HaltTests(unittest.TestCase):
    def test_all_cpus_halted_with_interrupts_masked(self) -> None:
        text = cpu("00000046", 1) * 4
        self.assertEqual(SMOKE.stopped_summary(text, 4), "4 CPUs halted with IF=0")

    def test_idle_or_running_cpu_fails(self) -> None:
        idle = cpu("00000246", 1)  # sti; hlt: parked, not stopped
        running = cpu("00000046", 0)
        for bad in (idle, running):
            with self.subTest(bad=bad):
                with self.assertRaisesRegex(RuntimeError, r"CPUs \[2\]"):
                    SMOKE.stopped_summary(cpu("00000046", 1) * 2 + bad + cpu("00000046", 1), 4)

    def test_wrong_cpu_count_fails(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "expected 4 CPUs"):
            SMOKE.stopped_summary(cpu("00000046", 1) * 3, 4)

    def test_kernel_must_reach_panic_point_and_stop_there(self) -> None:
        reached = b"HATOS x86 kernel: kernel CR3=0000000010000000\r\n"
        SMOKE.check_halted(reached + b"HATOS1 kind=panic sev=fatal\n")
        with self.assertRaisesRegex(RuntimeError, "did not reach"):
            SMOKE.check_halted(b"HATOS1 kind=panic sev=fatal\n")
        for marker in SMOKE.STOPPED:
            with self.subTest(marker=marker):
                with self.assertRaisesRegex(RuntimeError, "unexpected"):
                    SMOKE.check_halted(reached + marker + b" x\n")


if __name__ == "__main__":
    unittest.main()
