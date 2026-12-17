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

    def test_runs_cover_both_nics_and_no_target(self) -> None:
        listening = {nic for _, _, listen, nic in SMOKE.RUNS if listen}
        self.assertIn("igb", listening)
        self.assertTrue(any(nic.startswith("virtio-net") for nic in listening))
        self.assertTrue(any(not listen and nic is None for _, _, listen, nic in SMOKE.RUNS))
        igb = [features for _, features, _, nic in SMOKE.RUNS if nic == "igb"]
        self.assertTrue(all("x86-hardware" in features for features in igb))


RECORD = b"HATOS1 kind=panic sev=fatal cpu=0\nmsg=hatos.test=panic\nloc=a.rs:1\nbt=0x10\n"


class DatagramTests(unittest.TestCase):
    def setUp(self) -> None:
        self.record = SMOKE.PANIC.panic_record(b"boot\r\n" + RECORD.replace(b"\n", b"\r\n"))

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

    def test_receive_collects_datagrams(self) -> None:
        with (SMOKE.socket.socket(SMOKE.socket.AF_INET, SMOKE.socket.SOCK_DGRAM) as listener,
              SMOKE.socket.socket(SMOKE.socket.AF_INET, SMOKE.socket.SOCK_DGRAM) as sender):
            listener.bind(("127.0.0.1", 0))
            sender.sendto(RECORD, listener.getsockname())
            self.assertEqual(SMOKE.receive_datagrams(listener, 0.3), [RECORD])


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
