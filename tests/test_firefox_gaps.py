"""Unit tests for scripts/firefox_gaps.py, the serial log to gap-list converter.

The grammar is the one in specs/001-firefox-on-hatos/contracts/commands.md. The same
cases are shared with the Rust parser through tests/fixtures/firefox_gap_lines.txt.
"""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


REPO = Path(__file__).resolve().parents[1]
SCRIPT = REPO / "scripts" / "firefox_gaps.py"
FIXTURE = REPO / "tests" / "fixtures" / "firefox_gap_lines.txt"

sys.path.insert(0, str(REPO / "scripts"))
import firefox_gaps  # noqa: E402


class ParseLineTests(unittest.TestCase):
    def test_parses_syscall_line_fields(self):
        line = "HATOS gap: kind=syscall name=318 result=ENOSYS pid=12 comm=firefox"
        gap = firefox_gaps.parse_line(line)
        self.assertEqual(gap.kind, "syscall")
        self.assertEqual(gap.name, "318")
        self.assertEqual(gap.result, "ENOSYS")
        self.assertEqual(gap.pid, 12)
        self.assertEqual(gap.comm, "firefox")
        self.assertIsNone(gap.count)

    def test_option_name_must_be_call_level_option_triplet(self):
        gap = firefox_gaps.parse_line("HATOS gap: kind=option name=38:1:15 result=EINVAL pid=77 comm=WebContent")
        self.assertEqual(gap.name, "38:1:15")
        with self.assertRaises(firefox_gaps.GapLineError):
            firefox_gaps.parse_line("HATOS gap: kind=option name=38:1 result=EINVAL pid=77 comm=WebContent")

    def test_final_count_suffix_is_parsed(self):
        gap = firefox_gaps.parse_line("HATOS gap: kind=syscall name=1234 result=ENOSYS pid=5 comm=x count=7")
        self.assertEqual(gap.count, 7)

    def test_pid_range_is_unsigned_32_bit(self):
        gap = firefox_gaps.parse_line("HATOS gap: kind=path name=/a result=ENOENT pid=4294967295 comm=x")
        self.assertEqual(gap.pid, 4294967295)
        with self.assertRaises(firefox_gaps.GapLineError):
            firefox_gaps.parse_line("HATOS gap: kind=path name=/a result=ENOENT pid=4294967296 comm=x")

    def test_comm_is_limited_to_fifteen_characters(self):
        firefox_gaps.parse_line("HATOS gap: kind=syscall name=1 result=ENOSYS pid=1 comm=" + "c" * 15)
        with self.assertRaises(firefox_gaps.GapLineError):
            firefox_gaps.parse_line("HATOS gap: kind=syscall name=1 result=ENOSYS pid=1 comm=" + "c" * 16)

    def test_non_gap_lines_are_ignored(self):
        self.assertIsNone(firefox_gaps.parse_line("kernel: something else"))
        self.assertIsNone(firefox_gaps.parse_line(
            "HATOS fault: pid=1 tid=1 comm=x signal=SIGSEGV cause=bad address address=0x0 pc=0x0"))

    def test_carriage_return_at_end_of_line_is_tolerated(self):
        gap = firefox_gaps.parse_line("HATOS gap: kind=syscall name=1 result=ENOSYS pid=1 comm=x\r")
        self.assertEqual(gap.comm, "x")

    def test_shared_fixture_cases(self):
        """Every case in the fixture shared with the Rust parser has the same verdict here."""
        checked = 0
        for number, raw in enumerate(FIXTURE.read_text(encoding="utf-8").splitlines(), start=1):
            if not raw or raw.startswith("#"):
                continue
            verdict, _, line = raw.partition(" ")
            with self.subTest(line=number, verdict=verdict):
                if verdict == "OK":
                    self.assertIsNotNone(firefox_gaps.parse_line(line))
                elif verdict == "ERR":
                    with self.assertRaises(firefox_gaps.GapLineError):
                        firefox_gaps.parse_line(line)
                elif verdict == "NONE":
                    self.assertIsNone(firefox_gaps.parse_line(line))
                else:
                    self.fail(f"unknown verdict {verdict!r} on fixture line {number}")
            checked += 1
        self.assertGreaterEqual(checked, 20)


class AggregateTests(unittest.TestCase):
    def lines(self, *texts):
        return [firefox_gaps.parse_line(t) for t in texts]

    def test_lines_without_count_count_once_each(self):
        entries = firefox_gaps.aggregate(self.lines(
            "HATOS gap: kind=syscall name=318 result=ENOSYS pid=5 comm=firefox",
            "HATOS gap: kind=syscall name=318 result=ENOSYS pid=5 comm=firefox",
        ))
        self.assertEqual(len(entries), 1)
        self.assertEqual(entries[0]["count"], 2)

    def test_final_count_replaces_the_rate_limited_tally(self):
        # Three emitted lines, then the exit summary says nine occurred in total.
        entries = firefox_gaps.aggregate(self.lines(
            "HATOS gap: kind=syscall name=318 result=ENOSYS pid=5 comm=firefox",
            "HATOS gap: kind=syscall name=318 result=ENOSYS pid=5 comm=firefox",
            "HATOS gap: kind=syscall name=318 result=ENOSYS pid=5 comm=firefox",
            "HATOS gap: kind=syscall name=318 result=ENOSYS pid=5 comm=firefox count=9",
        ))
        self.assertEqual(entries[0]["count"], 9)

    def test_same_request_from_two_processes_is_one_entry(self):
        entries = firefox_gaps.aggregate(self.lines(
            "HATOS gap: kind=path name=/proc/self/x result=ENOENT pid=5 comm=WebContent count=4",
            "HATOS gap: kind=path name=/proc/self/x result=ENOENT pid=6 comm=WebContent count=3",
        ))
        self.assertEqual(len(entries), 1)
        self.assertEqual(entries[0]["count"], 7)
        self.assertEqual(entries[0]["process"], "WebContent")

    def test_entries_are_sorted_and_untriaged(self):
        entries = firefox_gaps.aggregate(self.lines(
            "HATOS gap: kind=syscall name=9 result=ENOSYS pid=1 comm=b",
            "HATOS gap: kind=path name=/a result=ENOENT pid=1 comm=a",
            "HATOS gap: kind=syscall name=2 result=ENOSYS pid=1 comm=a",
        ))
        self.assertEqual([(e["kind"], e["name"]) for e in entries],
                         [("path", "/a"), ("syscall", "2"), ("syscall", "9")])
        self.assertTrue(all(e["disposition"] is None for e in entries))


class BuildGapListTests(unittest.TestCase):
    def test_output_has_the_data_model_fields(self):
        text = "HATOS gap: kind=syscall name=318 result=ENOSYS pid=12 comm=firefox\n"
        gap_list = firefox_gaps.build_gap_list("rust-2026-12-15-ff", "rust", text)
        self.assertEqual(set(gap_list), {"run", "kernel", "entries"})
        self.assertEqual(gap_list["run"], "rust-2026-12-15-ff")
        self.assertEqual(gap_list["kernel"], "rust")
        self.assertEqual(set(gap_list["entries"][0]),
                         {"kind", "name", "result", "count", "process", "disposition"})

    def test_empty_log_gives_an_empty_list_not_an_error(self):
        gap_list = firefox_gaps.build_gap_list("r1", "linux", "boot ok\n")
        self.assertEqual(gap_list["entries"], [])

    def test_unknown_kernel_is_rejected(self):
        with self.assertRaises(ValueError):
            firefox_gaps.build_gap_list("r1", "freebsd", "")

    def test_run_identifier_is_restricted(self):
        with self.assertRaises(ValueError):
            firefox_gaps.build_gap_list("a b", "rust", "")
        with self.assertRaises(ValueError):
            firefox_gaps.build_gap_list("../escape", "rust", "")

    def test_malformed_gap_line_error_names_its_line_number(self):
        text = (
            "boot ok\n"
            "HATOS gap: kind=syscall name=1 result=ENOSYS pid=1 comm=x\n"
            "HATOS gap: kind=syscall name=1 result=enosys pid=1 comm=x\n"
        )
        with self.assertRaisesRegex(firefox_gaps.GapLineError, "line 3"):
            firefox_gaps.build_gap_list("r1", "rust", text)


class CommandLineTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def run_script(self, *args):
        return subprocess.run([sys.executable, str(SCRIPT), *args],
                              capture_output=True, text=True, check=False)

    def test_writes_gap_list_json(self):
        log = self.root / "serial.log"
        log.write_text(
            "HATOS gap: kind=syscall name=318 result=ENOSYS pid=12 comm=firefox\n"
            "HATOS gap: kind=syscall name=318 result=ENOSYS pid=13 comm=firefox count=2\n",
            encoding="utf-8")
        output = self.root / "gaps" / "run1.json"
        result = self.run_script("--run", "run1", "--kernel", "rust",
                                 "--log", str(log), "--output", str(output))
        self.assertEqual(result.returncode, 0, result.stderr)
        document = json.loads(output.read_text(encoding="utf-8"))
        self.assertEqual(document["run"], "run1")
        self.assertEqual(document["entries"][0]["count"], 3)
        self.assertTrue(output.read_text(encoding="utf-8").endswith("\n"))

    def test_reads_stdin_when_log_is_dash(self):
        output = self.root / "run2.json"
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "--run", "run2", "--kernel", "linux",
             "--log", "-", "--output", str(output)],
            input="HATOS gap: kind=fault name=11 result=EFAULT pid=9 comm=firefox-bin\n",
            capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(output.read_text(encoding="utf-8"))["entries"][0]["kind"], "fault")

    def test_missing_run_is_a_usage_error(self):
        result = self.run_script("--kernel", "rust", "--log", "-", "--output", str(self.root / "x.json"))
        self.assertEqual(result.returncode, 2)

    def test_malformed_line_fails_and_writes_nothing(self):
        log = self.root / "bad.log"
        log.write_text("HATOS gap: kind=nope name=1 result=ENOSYS pid=1 comm=x\n", encoding="utf-8")
        output = self.root / "bad.json"
        result = self.run_script("--run", "bad", "--kernel", "rust",
                                 "--log", str(log), "--output", str(output))
        self.assertEqual(result.returncode, 1)
        self.assertIn("line 1", result.stderr)
        self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
