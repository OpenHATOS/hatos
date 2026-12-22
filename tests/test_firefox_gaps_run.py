"""Unit tests for scripts/firefox_gaps_run.py, the Firefox probe run (specs/001-firefox-on-hatos, T015).

The boot itself needs KVM, OVMF and a built throwaway image, so these tests cover the parts that
decide the result: the probe's end marker, kernel fault detection, the run identifier, the wait
and stop logic (with a fake VM), and argument checks. They never start QEMU.
"""
import contextlib
import io
import json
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

    def test_sigsegv_failure_records_are_reported_in_fault_lines(self):
        failure = (
            'HATOS failure: time=122954945 pid=4 tid=4 command=firefox-esr '
            'signal=11 SIGSEGV cause="bad address" address=0000000000000000 pc=00000001000013f4'
        )
        text = f"boot\n{failure}\nFIREFOX PROBE END status=139\n"
        self.assertEqual(run_module.fault_lines(text), [failure])
        self.assertEqual(run_module.kernel_fault_lines(text), [])

    def test_clean_log_has_no_fault_lines(self):
        self.assertEqual(run_module.fault_lines("FIREFOX PROBE END status=0\n"), [])


class TruncatedLineTests(unittest.TestCase):
    def test_drops_final_line_without_newline_when_probe_ended(self):
        text = (
            "HATOS gap: kind=syscall name=318 result=ENOSYS pid=12 comm=firefox\n"
            "FIREFOX PROBE END status=0\n"
            "HATOS gap: kind=path na"
        )
        cleaned, dropped = run_module.strip_truncated_last_line(text, ended=True)
        self.assertEqual(dropped, "HATOS gap: kind=path na")
        self.assertTrue(cleaned.endswith("FIREFOX PROBE END status=0\n"))

    def test_keeps_final_line_when_probe_did_not_end(self):
        text = "HATOS gap: kind=path na"
        cleaned, dropped = run_module.strip_truncated_last_line(text, ended=False)
        self.assertEqual(cleaned, text)
        self.assertIsNone(dropped)

    def test_keeps_complete_lines_and_unterminated_end_marker(self):
        complete = "FIREFOX PROBE END status=0\nHATOS gap: kind=path na\n"
        self.assertEqual(run_module.strip_truncated_last_line(complete, ended=True), (complete, None))
        end_only = "boot\nFIREFOX PROBE END status=0"
        self.assertEqual(run_module.strip_truncated_last_line(end_only, ended=True), (end_only, None))


class WriteOutputsTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="firefox-gaps-out-")
        self.root = Path(self.directory.name)
        self.image = self.root / "boot.efi"
        self.image.write_bytes(b"fake-efi")
        self.gaps_dir = self.root / "gaps"

    def tearDown(self):
        self.directory.cleanup()

    def test_truncated_last_line_after_probe_end_still_writes_gap_list_and_reports_it(self):
        text = (
            "HATOS gap: kind=syscall name=318 result=ENOSYS pid=12 comm=firefox\n"
            "FIREFOX PROBE END status=0\n"
            "HATOS gap: kind=path na"
        )
        stdout = io.StringIO()
        stderr = io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            rc = run_module.write_outputs(
                "run-trunc", self.image, "ended", 12.3, text,
                gaps_dir=self.gaps_dir, root=self.root,
            )
        self.assertEqual(rc, 0, stderr.getvalue())
        self.assertIn("ignored truncated final line", stdout.getvalue())
        self.assertIn("HATOS gap: kind=path na", stdout.getvalue())
        gap_doc = json.loads((self.gaps_dir / "run-trunc.json").read_text(encoding="utf-8"))
        self.assertEqual(len(gap_doc["entries"]), 1)
        self.assertEqual(gap_doc["entries"][0]["name"], "318")
        summary = json.loads((self.gaps_dir / "run-trunc.summary.json").read_text(encoding="utf-8"))
        self.assertEqual(summary["truncated_last_line"], "HATOS gap: kind=path na")
        self.assertEqual(summary["fault_lines"], [])

    def test_sigsegv_failure_line_is_recorded_in_summary_and_marks_run_unclean(self):
        failure = (
            'HATOS failure: time=122954945 pid=4 tid=4 command=firefox-esr '
            'signal=11 SIGSEGV cause="bad address" address=0000000000000000 pc=00000001000013f4'
        )
        text = (
            "HATOS gap: kind=syscall name=318 result=ENOSYS pid=4 comm=firefox-esr\n"
            f"{failure}\n"
            "FIREFOX PROBE END status=139\n"
            "HATOS gap: kind=path na"
        )
        stdout = io.StringIO()
        stderr = io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            rc = run_module.write_outputs(
                "run-segv", self.image, "ended", 15.0, text,
                gaps_dir=self.gaps_dir, root=self.root,
            )
        self.assertEqual(rc, 1)
        self.assertIn("fault lines 1", stdout.getvalue())
        self.assertTrue((self.gaps_dir / "run-segv.json").is_file())
        summary = json.loads((self.gaps_dir / "run-segv.summary.json").read_text(encoding="utf-8"))
        self.assertEqual(summary["fault_lines"], [failure])
        self.assertEqual(summary["truncated_last_line"], "HATOS gap: kind=path na")

    def test_malformed_terminated_gap_line_still_fails_with_exit_2(self):
        text = (
            "FIREFOX PROBE END status=0\n"
            "HATOS gap: kind=path na\n"
        )
        stdout = io.StringIO()
        stderr = io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            rc = run_module.write_outputs(
                "run-bad", self.image, "ended", 2.0, text,
                gaps_dir=self.gaps_dir, root=self.root,
            )
        self.assertEqual(rc, 2)
        self.assertFalse((self.gaps_dir / "run-bad.json").exists())
        self.assertIn("line 2", stderr.getvalue())

    def test_timeout_writes_partial_gap_list_and_keeps_truncated_line_strict(self):
        clean_partial = "HATOS gap: kind=syscall name=318 result=ENOSYS pid=12 comm=firefox\n"
        stdout = io.StringIO()
        with contextlib.redirect_stdout(stdout):
            rc = run_module.write_outputs(
                "run-timeout", self.image, "timeout", 60.0, clean_partial,
                gaps_dir=self.gaps_dir, root=self.root,
            )
        self.assertEqual(rc, 1)
        self.assertTrue((self.gaps_dir / "run-timeout.partial.json").is_file())
        self.assertFalse((self.gaps_dir / "run-timeout.json").exists())

        truncated_partial = "HATOS gap: kind=path na"
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            rc_bad = run_module.write_outputs(
                "run-timeout-trunc", self.image, "timeout", 60.0, truncated_partial,
                gaps_dir=self.gaps_dir, root=self.root,
            )
        self.assertEqual(rc_bad, 2)
        self.assertFalse((self.gaps_dir / "run-timeout-trunc.partial.json").exists())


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

    def test_user_failure_line_does_not_stop_wait_before_probe_end(self):
        vm = FakeVm(exits_after=None)
        failure = 'HATOS failure: time=1 pid=4 tid=4 command=firefox-esr signal=11 SIGSEGV cause="bad address"'
        self.serial.write_text(f"boot\n{failure}\n")
        calls = {"n": 0}
        original = vm.poll

        def poll_and_finish():
            calls["n"] += 1
            if calls["n"] == 3:
                self.serial.write_text(f"boot\n{failure}\nFIREFOX PROBE END status=139\n")
            return original()

        vm.poll = poll_and_finish
        self.assertEqual(run_module.wait_for_probe(vm, self.serial, 5, poll=0), "ended")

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
