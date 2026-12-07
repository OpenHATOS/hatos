import contextlib
import datetime as dt
import importlib.util
import io
from pathlib import Path
import unittest


GATE = Path(__file__).resolve().parents[1] / "scripts/snyk-gate.py"
spec = importlib.util.spec_from_file_location("snyk_gate", GATE)
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)

TODAY = dt.date(2026, 12, 6)


def sbom_vuln(vuln_id="SNYK-RUST-X-1", severity="high", package="pkg", version="1.0.0"):
    return {"id": vuln_id, "severity": severity, "packageName": package, "version": version}


def sarif_result(rule="python/XSS", level="error", uri="scripts/a.py", line=3):
    return {
        "ruleId": rule,
        "level": level,
        "locations": [
            {"physicalLocation": {"artifactLocation": {"uri": uri}, "region": {"startLine": line}}}
        ],
    }


def sarif(*results):
    return {"runs": [{"results": list(results)}]}


def open_source_entry(vuln_id="SNYK-RUST-X-1", expires="2027-03-06"):
    return {"scanner": "open-source", "id": vuln_id, "package": "pkg 1.0.0", "reason": "r", "expires": expires}


def code_entry(rule="python/XSS", path="scripts/a.py", expires="2027-03-06"):
    return {"scanner": "code", "rule": rule, "path": path, "reason": "r", "expires": expires}


class LoadAcceptedTests(unittest.TestCase):
    def test_accepts_well_formed_file(self):
        entries = gate.load_accepted({"version": 1, "accepted": [open_source_entry(), code_entry()]})
        self.assertEqual(len(entries), 2)

    def test_rejects_unknown_version(self):
        with self.assertRaises(ValueError):
            gate.load_accepted({"version": 2, "accepted": []})

    def test_rejects_entry_without_reason(self):
        entry = open_source_entry()
        del entry["reason"]
        with self.assertRaises(ValueError):
            gate.load_accepted({"version": 1, "accepted": [entry]})

    def test_rejects_open_source_entry_without_id(self):
        entry = open_source_entry()
        del entry["id"]
        with self.assertRaises(ValueError):
            gate.load_accepted({"version": 1, "accepted": [entry]})

    def test_rejects_code_entry_without_path(self):
        entry = code_entry()
        del entry["path"]
        with self.assertRaises(ValueError):
            gate.load_accepted({"version": 1, "accepted": [entry]})

    def test_rejects_unknown_scanner(self):
        entry = code_entry()
        entry["scanner"] = "other"
        with self.assertRaises(ValueError):
            gate.load_accepted({"version": 1, "accepted": [entry]})

    def test_rejects_malformed_expiry(self):
        with self.assertRaises(ValueError):
            gate.load_accepted({"version": 1, "accepted": [code_entry(expires="2027-3-6x")]})


class FindingExtractionTests(unittest.TestCase):
    def test_open_source_findings_use_lowercase_severity(self):
        findings = gate.open_source_findings({"vulnerabilities": [sbom_vuln(severity="HIGH")]})
        self.assertEqual(findings[0]["severity"], "high")
        self.assertEqual(findings[0]["where"], "pkg@1.0.0")

    def test_code_findings_read_sarif_location(self):
        findings = gate.code_findings(sarif(sarif_result(uri="scripts/a.py", line=7)))
        self.assertEqual(findings[0]["path"], "scripts/a.py")
        self.assertEqual(findings[0]["where"], "scripts/a.py:7")

    def test_empty_inputs_yield_no_findings(self):
        self.assertEqual(gate.open_source_findings({}), [])
        self.assertEqual(gate.code_findings({}), [])


class EvaluateTests(unittest.TestCase):
    def run_gate(self, findings, accepted, today=TODAY):
        return gate.evaluate(findings, accepted, today)

    def test_passes_with_no_findings(self):
        failures, _ = self.run_gate([], [])
        self.assertEqual(failures, [])

    def test_blocks_unaccepted_high_open_source_finding(self):
        findings = gate.open_source_findings({"vulnerabilities": [sbom_vuln()]})
        failures, _ = self.run_gate(findings, [])
        self.assertEqual(len(failures), 1)
        self.assertIn("SNYK-RUST-X-1", failures[0])

    def test_blocks_critical_open_source_finding(self):
        findings = gate.open_source_findings({"vulnerabilities": [sbom_vuln(severity="critical")]})
        failures, _ = self.run_gate(findings, [open_source_entry()])
        self.assertEqual(failures, [])
        failures, _ = self.run_gate(findings, [])
        self.assertTrue(failures)

    def test_ignores_medium_open_source_finding(self):
        findings = gate.open_source_findings({"vulnerabilities": [sbom_vuln(severity="medium")]})
        failures, _ = self.run_gate(findings, [])
        self.assertEqual(failures, [])

    def test_blocks_error_level_code_finding(self):
        findings = gate.code_findings(sarif(sarif_result(level="error")))
        failures, _ = self.run_gate(findings, [])
        self.assertTrue(failures)

    def test_ignores_warning_and_note_code_findings(self):
        findings = gate.code_findings(sarif(sarif_result(level="warning"), sarif_result(level="note")))
        failures, _ = self.run_gate(findings, [])
        self.assertEqual(failures, [])

    def test_accepted_code_finding_passes_and_is_noted(self):
        findings = gate.code_findings(sarif(sarif_result(uri="scripts/a.py", line=9)))
        failures, notes = self.run_gate(findings, [code_entry(path="scripts/a.py")])
        self.assertEqual(failures, [])
        self.assertTrue(any(note.startswith("accepted:") for note in notes))

    def test_code_exception_does_not_cover_other_rules_or_paths(self):
        findings = gate.code_findings(sarif(sarif_result(rule="python/XSS", uri="scripts/b.py")))
        failures, _ = self.run_gate(findings, [code_entry(path="scripts/a.py")])
        self.assertTrue(any("matches no current finding" in failure for failure in failures))
        self.assertTrue(any("blocking finding" in failure for failure in failures))

    def test_expired_exception_fails_even_when_it_matches(self):
        findings = gate.open_source_findings({"vulnerabilities": [sbom_vuln()]})
        failures, _ = self.run_gate(findings, [open_source_entry(expires="2026-12-05")])
        self.assertTrue(any("expired" in failure for failure in failures))
        self.assertTrue(any("blocking finding" in failure for failure in failures))

    def test_exception_expiring_today_still_applies(self):
        findings = gate.open_source_findings({"vulnerabilities": [sbom_vuln()]})
        failures, _ = self.run_gate(findings, [open_source_entry(expires="2026-12-06")])
        self.assertEqual(failures, [])

    def test_stale_exception_with_no_matching_finding_fails(self):
        failures, _ = self.run_gate([], [open_source_entry()])
        self.assertTrue(any("remove it" in failure for failure in failures))


class MainTests(unittest.TestCase):
    def write(self, directory, name, payload):
        path = Path(directory) / name
        path.write_text(payload, encoding="utf-8")
        return path

    def test_main_returns_zero_for_clean_inputs(self):
        import json
        import sys
        import tempfile

        with tempfile.TemporaryDirectory() as tmp:
            sbom = self.write(tmp, "sbom.json", json.dumps({"vulnerabilities": []}))
            code = self.write(tmp, "code.sarif", json.dumps(sarif()))
            accepted = self.write(tmp, "accepted.json", json.dumps({"version": 1, "accepted": []}))
            original = sys.argv
            sys.argv = ["snyk-gate", "--sbom", str(sbom), "--code", str(code), "--accepted", str(accepted)]
            try:
                with contextlib.redirect_stdout(io.StringIO()):
                    self.assertEqual(gate.main(), 0)
            finally:
                sys.argv = original

    def test_main_returns_two_for_unreadable_input(self):
        import sys
        import tempfile

        with tempfile.TemporaryDirectory() as tmp:
            missing = Path(tmp) / "missing.json"
            original = sys.argv
            sys.argv = ["snyk-gate", "--sbom", str(missing), "--code", str(missing), "--accepted", str(missing)]
            try:
                with contextlib.redirect_stderr(io.StringIO()):
                    self.assertEqual(gate.main(), 2)
            finally:
                sys.argv = original


if __name__ == "__main__":
    unittest.main()
