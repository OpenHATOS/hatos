"""Unit tests for the hardened Wine differential oracle (#161)."""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ORACLE_DIR = Path(__file__).resolve().parent.parent / "tools" / "wincompat-oracle"
sys.path.insert(0, str(ORACLE_DIR))

import oracle  # noqa: E402


class WincompatOracleTest(unittest.TestCase):
    def test_provenance_roundtrip_and_mismatch_detection(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            corpus = root / "corpus"
            data = root / "data"
            corpus.mkdir()
            data.mkdir()
            (corpus / "app.exe").write_bytes(b"MZ_FAKE_PE")
            (data / "input.txt").write_text("hello\n", encoding="utf-8")
            cases = root / "cases.json"
            cases.write_text('[{"name": "t1", "exe": "app.exe"}]', encoding="utf-8")

            manifest = oracle.build_provenance(cases, corpus, data, wine_version="wine-11.22")
            self.assertEqual(manifest["harness_version"], oracle.HARNESS_VERSION)
            self.assertEqual(manifest["wine_version"], "wine-11.22")
            self.assertIn("corpus/app.exe", manifest["corpus_sha256"])
            self.assertIn("data/input.txt", manifest["corpus_sha256"])
            self.assertEqual(oracle.verify_provenance(manifest, cases, corpus, data), [])

            # Mutating corpus invalidates provenance
            (corpus / "app.exe").write_bytes(b"MZ_MODIFIED")
            errs = oracle.verify_provenance(manifest, cases, corpus, data)
            self.assertEqual(len(errs), 1)
            self.assertIn("corpus/data SHA-256", errs[0])

            # Mutating cases.json invalidates provenance
            (corpus / "app.exe").write_bytes(b"MZ_FAKE_PE")
            cases.write_text('[{"name": "t2", "exe": "app.exe"}]', encoding="utf-8")
            errs = oracle.verify_provenance(manifest, cases, corpus, data)
            self.assertEqual(len(errs), 1)
            self.assertIn("cases.json SHA-256", errs[0])

            # Harness version mismatch invalidates provenance
            cases.write_text('[{"name": "t1", "exe": "app.exe"}]', encoding="utf-8")
            bad_manifest = dict(manifest)
            bad_manifest["harness_version"] = "0.0.1"
            errs = oracle.verify_provenance(bad_manifest, cases, corpus, data)
            self.assertEqual(len(errs), 1)
            self.assertIn("harness_version", errs[0])

    def test_compare_refuses_stale_baseline(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            corpus = root / "corpus"
            baseline = root / "out"
            corpus.mkdir()
            baseline.mkdir()
            (corpus / "hello.exe").write_bytes(b"MZ")
            cases = root / "cases.json"
            cases.write_text('[{"name": "hello", "exe": "hello.exe"}]', encoding="utf-8")

            manifest = oracle.build_provenance(cases, corpus, None, wine_version="wine-11.22")
            (baseline / "manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
            (baseline / "hello.json").write_text(
                json.dumps({"name": "hello", "exit_code": 0, "stdout": "hi\n"}),
                encoding="utf-8",
            )

            # Change corpus binary without re-recording
            (corpus / "hello.exe").write_bytes(b"MZ_NEW")
            rc = oracle.main([
                "compare",
                "--cases", str(cases),
                "--corpus", str(corpus),
                "--baseline", str(baseline),
                "--", "echo",
            ])
            self.assertEqual(rc, 2)

    def test_normalize_output_strips_sandbox_paths_and_cpu(self) -> None:
        raw = (
            "Z:\\tmp\\work\\out.txt\n"
            "/tmp/corpus/app.exe\n"
            "Z:/tmp/data/sample.txt\n"
            "CPU: AMD Ryzen 9 7950X 16-Core Processor\n"
        )
        norm = oracle.normalize_output(raw)
        self.assertIn("<WORKDIR>/out.txt", norm)
        self.assertIn("<CORPUS>/app.exe", norm)
        self.assertIn("<DATA>/sample.txt", norm)
        self.assertIn("<HOST_CPU>", norm)
        self.assertNotIn("Ryzen", norm)

    def test_bwrap_command_uses_read_only_mounts(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            corpus = root / "corpus"
            data = root / "data"
            baseline = root / "out"
            corpus.mkdir()
            data.mkdir()
            baseline.mkdir()
            cases = root / "cases.json"
            cases.write_text("[]", encoding="utf-8")

            cmd = oracle.build_bwrap_command(
                runner=["wine"],
                exe_in_sandbox="/corpus/app.exe",
                args=[],
                corpus_dir=corpus,
                cases_path=cases,
                data_dir=data,
                baseline_dir=baseline,
            )
            # Verify --ro-bind is used for corpus, cases.json, data, baseline
            joined = " ".join(cmd)
            self.assertIn(f"--ro-bind {corpus.resolve()} /tmp/corpus", joined)
            self.assertIn(f"--ro-bind {cases.resolve()} /tmp/cases.json", joined)
            self.assertIn(f"--ro-bind {data.resolve()} /tmp/data", joined)
            self.assertIn(f"--ro-bind {baseline.resolve()} /tmp/baseline", joined)
            self.assertIn("--dir /tmp/work", joined)
            self.assertIn("--unshare-net", joined)

    def test_bwrap_read_only_enforcement_when_supported(self) -> None:
        # Probe if bwrap namespaces are permitted in the current environment
        probe = subprocess.run(
            ["bwrap", "--ro-bind", "/", "/", "--tmpfs", "/tmp", "--unshare-net", "/bin/true"],
            capture_output=True,
            text=True,
            check=False,
        )
        if probe.returncode != 0:
            self.skipTest(f"bwrap namespace unavailable in current container: {probe.stderr.strip()}")

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            corpus = root / "corpus"
            corpus.mkdir()
            target = corpus / "test.exe"
            target.write_bytes(b"original")
            cases = root / "cases.json"
            cases.write_text("[]", encoding="utf-8")

            cmd = oracle.build_bwrap_command(
                runner=["/bin/sh", "-c", "echo mutated > /tmp/corpus/test.exe"],
                exe_in_sandbox="/tmp/corpus/test.exe",
                args=[],
                corpus_dir=corpus,
                cases_path=cases,
            )
            res = subprocess.run(cmd, capture_output=True, text=True, check=False)
            self.assertNotEqual(res.returncode, 0)
            self.assertIn("Read-only file system", res.stderr)
            self.assertEqual(target.read_bytes(), b"original")


if __name__ == "__main__":
    unittest.main()
