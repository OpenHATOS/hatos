#!/usr/bin/env python3
"""Gate Snyk results: fail on unaccepted HIGH or CRITICAL findings.

Inputs are the files written by scripts/snyk-scan.sh:

* ``--sbom``: JSON from ``snyk sbom test --json-file-output`` (open-source
  vulnerabilities in the Cargo dependency graph).
* ``--code``: SARIF from ``snyk code test --sarif-file-output`` (static analysis).

Snyk Code reports ``error`` for high severity, ``warning`` for medium and
``note`` for low, so only ``error`` results are gated here. Everything else
stays in the uploaded reports.

Exceptions live in ``config/snyk/accepted-risks.json`` because ``snyk sbom
test`` does not apply ``.snyk`` policy files. Each exception needs a reason
and an expiry date. The gate also fails when an exception has expired or
matches nothing, so stale exceptions get removed rather than piling up.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import sys
from pathlib import Path

GATED_OPEN_SOURCE_SEVERITIES = frozenset({"high", "critical"})
GATED_CODE_LEVELS = frozenset({"error"})


def load_accepted(data: dict) -> list[dict]:
    if data.get("version") != 1:
        raise ValueError("accepted-risks.json must declare \"version\": 1")
    entries = data.get("accepted", [])
    for entry in entries:
        for key in ("scanner", "reason", "expires"):
            if not entry.get(key):
                raise ValueError(f"accepted risk is missing {key!r}: {entry}")
        if entry["scanner"] == "open-source" and not entry.get("id"):
            raise ValueError(f"open-source accepted risk needs an 'id': {entry}")
        if entry["scanner"] == "code" and not (entry.get("rule") and entry.get("path")):
            raise ValueError(f"code accepted risk needs 'rule' and 'path': {entry}")
        if entry["scanner"] not in {"open-source", "code"}:
            raise ValueError(f"unknown scanner {entry['scanner']!r}: {entry}")
        _expiry(entry)  # Raises ValueError unless expires is an ISO date (YYYY-MM-DD).
    return entries


def _expiry(entry: dict) -> dt.date:
    return dt.date.fromisoformat(entry["expires"])


def open_source_findings(sbom: dict) -> list[dict]:
    """Return one finding per vulnerability: id, severity, package and version."""
    findings = []
    for vuln in sbom.get("vulnerabilities", []):
        findings.append(
            {
                "scanner": "open-source",
                "id": vuln.get("id", ""),
                "severity": str(vuln.get("severity", "")).lower(),
                "where": f"{vuln.get('packageName', '?')}@{vuln.get('version', '?')}",
            }
        )
    return findings


def code_findings(sarif: dict) -> list[dict]:
    findings = []
    for run in sarif.get("runs", []):
        for result in run.get("results", []):
            location = result.get("locations", [{}])[0].get("physicalLocation", {})
            uri = location.get("artifactLocation", {}).get("uri", "")
            line = location.get("region", {}).get("startLine")
            findings.append(
                {
                    "scanner": "code",
                    "rule": result.get("ruleId", ""),
                    "level": result.get("level", ""),
                    "path": uri,
                    "where": f"{uri}:{line}" if line else uri,
                }
            )
    return findings


def matches(entry: dict, finding: dict) -> bool:
    if entry["scanner"] != finding["scanner"]:
        return False
    if finding["scanner"] == "open-source":
        return entry.get("id") == finding["id"]
    return entry["rule"] == finding["rule"] and entry["path"] == finding["path"]


def is_gated(finding: dict) -> bool:
    if finding["scanner"] == "open-source":
        return finding["severity"] in GATED_OPEN_SOURCE_SEVERITIES
    return finding["level"] in GATED_CODE_LEVELS


def evaluate(findings: list[dict], accepted: list[dict], today: dt.date) -> tuple[list[str], list[str]]:
    """Return (failures, notes). An empty failures list means the gate passes."""
    failures: list[str] = []
    notes: list[str] = []

    for entry in accepted:
        if _expiry(entry) < today:
            failures.append(f"accepted risk expired on {entry['expires']}: {_describe_entry(entry)}")
        if not any(matches(entry, finding) for finding in findings):
            failures.append(f"accepted risk matches no current finding; remove it: {_describe_entry(entry)}")

    for finding in findings:
        if not is_gated(finding):
            continue
        if any(matches(entry, finding) and _expiry(entry) >= today for entry in accepted):
            notes.append(f"accepted: {_describe_finding(finding)}")
            continue
        failures.append(f"blocking finding: {_describe_finding(finding)}")

    gated_total = sum(1 for finding in findings if is_gated(finding))
    notes.append(f"{len(findings)} findings reported, {gated_total} at or above the gate threshold")
    return failures, notes


def _describe_finding(finding: dict) -> str:
    if finding["scanner"] == "open-source":
        return f"{finding['id']} ({finding['severity']}) in {finding['where']}"
    return f"{finding['rule']} ({finding['level']}) at {finding['where']}"


def _describe_entry(entry: dict) -> str:
    if entry["scanner"] == "open-source":
        return f"{entry['id']} ({entry.get('package', 'unknown package')})"
    return f"{entry['rule']} in {entry['path']}"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--sbom", required=True, type=Path, help="snyk sbom test JSON output")
    parser.add_argument("--code", required=True, type=Path, help="snyk code test SARIF output")
    parser.add_argument("--accepted", required=True, type=Path, help="config/snyk/accepted-risks.json")
    parser.add_argument("--today", type=dt.date.fromisoformat, default=dt.date.today(), help=argparse.SUPPRESS)
    args = parser.parse_args()

    try:
        accepted = load_accepted(json.loads(args.accepted.read_text(encoding="utf-8")))
        findings = open_source_findings(json.loads(args.sbom.read_text(encoding="utf-8")))
        findings += code_findings(json.loads(args.code.read_text(encoding="utf-8")))
    except (OSError, ValueError, KeyError) as error:
        print(f"snyk-gate: cannot read inputs: {error}", file=sys.stderr)
        return 2

    failures, notes = evaluate(findings, accepted, args.today)
    for note in notes:
        print(f"snyk-gate: {note}")
    if failures:
        for failure in failures:
            print(f"snyk-gate: FAIL {failure}", file=sys.stderr)
        return 1
    print("snyk-gate: pass")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
