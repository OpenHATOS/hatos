"""Check release evidence and the differential oracle without booting QEMU."""
import json
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import x86_abi as abi


class X86AbiTests(unittest.TestCase):
    def setUp(self):
        self.cases = {"one": {"rust": "ok", "scope": "first"},
                      "two": {"rust": "gap", "scope": "second"}}
        self.matrix = {"cases": self.cases, "logged_unimplemented": {"334": "rseq"}}
        self.linux = {"one": "ok", "two": "ok"}
        self.rust = {"one": "ok", "two": "gap"}

    def test_complete_serial_only(self):
        log = "firmware\r\nABI BEGIN\r\nABI two gap\r\nnoise\r\nABI one ok\r\nABI END\r\n"
        self.assertEqual(abi.parse(log, self.cases), self.rust)
        for altered in (log[:-5], log + log, log.replace("ABI one", "ABI two"),
                        log.replace("ABI one", "one"), log.replace("one", "other"),
                        log.replace("two gap", "two skip"), log.replace("ABI BEGIN", "")):
            with self.subTest(log=altered), self.assertRaises(ValueError):
                abi.parse(altered, self.cases)

    def test_expected_gap_is_visible(self):
        rows = abi.compare(self.cases, self.linux, self.rust)
        self.assertTrue(abi.gate_matches(self.matrix, rows, {"334": "rseq"}))
        self.assertEqual(rows["two"]["rust"], "gap")
        self.assertFalse(abi.gate_matches(self.matrix, rows, {}))
        self.assertFalse(abi.gate_matches(self.matrix, rows, {"334": "rseq", "273": "set_robust_list"}))
        self.assertFalse(abi.gate_matches(self.matrix, {}, {"334": "rseq"}))

    def test_reference_failure_regression_and_improvement_need_review(self):
        for linux, rust in ((self.rust, self.rust), (self.linux, self.linux),
                            (self.linux, {"one": "gap", "two": "gap"})):
            rows = abi.compare(self.cases, linux, rust)
            self.assertFalse(abi.gate_matches(self.matrix, rows, {"334": "rseq"}))

    def test_native_table_excludes_x32_and_reports_unknown_numbers(self):
        table = abi.native_table("# table\n0 common read\n15 64 rt_sigreturn\n512 x32 rt_sigaction\n")
        self.assertEqual(table, {0: "read", 15: "rt_sigreturn"})
        with self.assertRaises(ValueError):
            abi.native_table("1 common write\n1 64 other")
        log = "syscall unimplemented=000f\nsyscall unimplemented=000f\nsyscall unimplemented=ffff\n"
        self.assertEqual(abi.logged_gaps(log, table), {"15": "rt_sigreturn", "65535": "unknown"})

    def test_library_snapshot_survives_host_replacement(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "libc"
            source.write_bytes(b"guest version")
            captured = abi.snapshot(source, Path(tmp) / "copy")
            expected = abi.digest(source)
            source.write_bytes(b"other version")
            self.assertEqual(abi.digest(captured), expected)

    def test_release_directories_are_complete_and_independent(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "linux").mkdir()
            for name in ("linux.log", "rust.log", "results.json", "linux/.config"):
                (root / name).write_text("first")
            first = abi.preserve_evidence(root)
            (root / "linux.log").write_text("second")
            second = abi.preserve_evidence(root)
            self.assertEqual((first / "linux.log").read_text(), "first")
            self.assertEqual((second / "linux.log").read_text(), "second")
            self.assertEqual((first / "linux.config").read_text(), "first")
            (root / "results.json").unlink()
            with self.assertRaises(FileNotFoundError):
                abi.preserve_evidence(root)
            self.assertEqual(set(root.glob("evidence-*")), {first, second})
            self.assertFalse(list(root.glob(".pending-*")))

    def test_published_snapshot_matches_reviewed_cases(self):
        matrix = json.loads(abi.MATRIX.read_text())
        snapshot = json.loads((ROOT / "docs/baselines/linux-7.3.7-x86-64-abi.json").read_text())
        self.assertEqual(abi.digest(abi.CONFIG), matrix["config_sha256"])
        self.assertEqual(snapshot["config_sha256"], matrix["config_sha256"])
        self.assertEqual(snapshot["linux"], matrix["linux"])
        self.assertFalse(snapshot["kernel_modified"])
        rows = snapshot["cases"]
        self.assertEqual(set(rows), set(matrix["cases"]))
        self.assertEqual(rows, abi.compare(matrix["cases"], {k: v["linux"] for k, v in rows.items()},
                                           {k: v["rust"] for k, v in rows.items()}))
        self.assertTrue(abi.gate_matches(matrix, rows, snapshot["logged_unimplemented"]))
        for name in ("coreutils", "diffutils", "true", "init", "lib64/libc.so.6", "lib64/ld-linux-x86-64.so.2"):
            self.assertRegex(snapshot["binary_sha256"][name], "^[0-9a-f]{64}$")
