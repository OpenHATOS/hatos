"""Unit tests for scripts/firefox_gaps_run.py, the Firefox probe run (specs/001-firefox-on-hatos, T015).

The boot itself needs KVM, OVMF and a built throwaway image, so these tests cover the parts that
decide the result: the probe's end marker, kernel fault detection, the run identifier, the wait
and stop logic (with a fake VM), and argument checks. They never start QEMU.
"""
import contextlib
import io
from pathlib import Path
import sys
import tempfile
import time
import unittest


REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / "scripts"))
import firefox_gaps  # noqa: E402
import firefox_gaps_run as run_module  # noqa: E402


class FakeVm:
    def __init__(self, exit_code=None, exits_after=None):
        self.exit_code = exit_code
        self.exits_after = exits_after
        self.polls = 0
        self.terminated = False
        self.killed = False

    def poll(self):
        self.polls += 1
        if self.exits_after is not None and self.polls > self.exits_after:
            return 0
        return self.exit_code

    def terminate(self):
        self.terminated = True

    def wait(self, timeout=None):
        return 0

    def kill(self):
        self.killed = True


class ProbeStatusTests(unittest.TestCase):
    def test_reads_the_exit_status_of_the_end_marker(self):
        text = "boot\nFIREFOX PROBE START\nFIREFOX PROBE END status=124\n"
        self.assertEqual(run_module.probe_status(text), 124)

    def test_the_last_marker_wins(self):
        text = "FIREFOX PROBE END status=1\nFIREFOX PROBE END status=0\n"
        self.assertEqual(run_module.probe_status(text), 0)

    def test_no_marker_means_the_probe_never_ended(self):
        self.assertIsNone(run_module.probe_status("FIREFOX PROBE START\n"))

    def test_marker_with_trailing_text_is_not_an_end(self):
        self.assertIsNone(run_module.probe_status("FIREFOX PROBE END status=0 extra\n"))


class FaultLineTests(unittest.TestCase):
    def test_kernel_exception_lines_are_reported(self):
        text = ("HATOS x86 kernel: exception vector=000000000000000e code=7 pid=12\n"
                "HATOS gap: kind=syscall name=9999 result=ENOSYS pid=1 comm=init\n")
        self.assertEqual(run_module.fault_lines(text), [
            "HATOS x86 kernel: exception vector=000000000000000e code=7 pid=12",
        ])

    def test_program_output_that_mentions_panic_is_not_a_fault(self):
        text = ("firefox-esr: panic handler text\n"
                "HATOS fault: pid=4 tid=4 comm=firefox-esr signal=SIGSEGV cause=bad_address\n")
        self.assertEqual(run_module.fault_lines(text), [])

    def test_clean_log_has_no_fault_lines(self):
        self.assertEqual(run_module.fault_lines("FIREFOX PROBE END status=0\n"), [])


class FirefoxVersionTests(unittest.TestCase):
    def test_reads_the_firefox_esr_package_version(self):
        lock = ("# header\n"
                "package busybox 1.37.0-r0 https://example.invalid digest GPL-2.0-only\n"
                "package firefox-esr 153.8.0-r0 https://example.invalid digest MPL-2.0\n")
        self.assertEqual(run_module.firefox_version(lock), "153.8.0-r0")

    def test_missing_firefox_record_is_an_error(self):
        with self.assertRaises(ValueError):
            run_module.firefox_version("package busybox 1.37.0-r0 u d L\n")

    def test_the_real_lock_names_a_version(self):
        version = run_module.firefox_version(run_module.LOCK.read_text())
        self.assertRegex(version, r"^[0-9]+\.[0-9.]+-r[0-9]+$")


class RunNameTests(unittest.TestCase):
    def test_name_is_a_valid_run_identifier_with_a_utc_stamp(self):
        name = run_module.run_name("153.8.0-r0", "abc123", 0)
        self.assertEqual(name, "firefox-esr-153.8.0-r0-rust-headless-abc123-19700101T000000Z")
        self.assertIsNotNone(firefox_gaps.RUN_RE.fullmatch(name))

    def test_names_differ_by_time(self):
        self.assertNotEqual(run_module.run_name("v", "r", 0), run_module.run_name("v", "r", 60))


class WaitForProbeTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="firefox-gaps-test-")
        self.serial = Path(self.directory.name) / "serial.log"

    def tearDown(self):
        self.directory.cleanup()

    def test_returns_ended_when_the_marker_is_already_in_the_log(self):
        self.serial.write_text("FIREFOX PROBE END status=0\n")
        self.assertEqual(run_module.wait_for_probe(FakeVm(), self.serial, 1, poll=0), "ended")

    def test_returns_exited_when_the_vm_stops_first(self):
        self.assertEqual(run_module.wait_for_probe(FakeVm(exit_code=1), self.serial, 1, poll=0), "exited")

    def test_returns_timeout_when_nothing_happens(self):
        started = time.monotonic()
        self.assertEqual(run_module.wait_for_probe(FakeVm(), self.serial, 0.05, poll=0.01), "timeout")
        self.assertLess(time.monotonic() - started, 5)

    def test_kernel_exception_stops_the_wait_early(self):
        self.serial.write_text("boot\nHATOS x86 kernel: exception vector=0000000000000006 pid=12\n")
        self.assertEqual(run_module.wait_for_probe(FakeVm(), self.serial, 5, poll=0), "kernel-fault")

    def test_marker_written_later_is_seen(self):
        vm = FakeVm(exits_after=None)
        self.serial.write_text("boot\n")
        calls = {"n": 0}
        original = vm.poll

        def poll_and_write():
            calls["n"] += 1
            if calls["n"] == 3:
                self.serial.write_text("boot\nFIREFOX PROBE END status=2\n")
            return original()

        vm.poll = poll_and_write
        self.assertEqual(run_module.wait_for_probe(vm, self.serial, 5, poll=0), "ended")


class StopTests(unittest.TestCase):
    def test_terminates_a_running_vm(self):
        vm = FakeVm(exit_code=None)
        run_module.stop(vm)
        self.assertTrue(vm.terminated)
        self.assertFalse(vm.killed)

    def test_leaves_an_exited_vm_alone(self):
        vm = FakeVm(exit_code=0)
        run_module.stop(vm)
        self.assertFalse(vm.terminated)


def refuse(argv):
    """Run main() and return its exit status, keeping argparse's usage text out of the output."""
    with contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO()):
        try:
            run_module.main(argv)
        except SystemExit as error:
            return error.code
    return None


class ArgumentTests(unittest.TestCase):
    def test_missing_image_is_refused_before_any_boot(self):
        self.assertEqual(refuse(["--image", str(REPO / "build" / "no-such-image.efi")]), 2)

    def test_invalid_run_identifier_is_refused(self):
        image = Path(tempfile.mkstemp(prefix="firefox-image-", suffix=".efi", dir=REPO / "build")[1])
        try:
            self.assertEqual(refuse(["--image", str(image), "--run", "bad run"]), 2)
        finally:
            image.unlink()

    def test_non_positive_timeout_is_refused(self):
        image = Path(tempfile.mkstemp(prefix="firefox-image-", suffix=".efi", dir=REPO / "build")[1])
        try:
            self.assertEqual(refuse(["--image", str(image), "--timeout", "0"]), 2)
        finally:
            image.unlink()


if __name__ == "__main__":
    unittest.main()
