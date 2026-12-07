#!/usr/bin/env python3
"""Hardened Wine differential-testing oracle for HATOS wincompat (#131, #161).

Modes:
  record       Run each case under Wine in a read-only bwrap sandbox and save baselines.
  determinism  Run each case twice under Wine and verify identical exit codes & stdout.
  compare      Compare a candidate runner against a provenance-checked Wine baseline.
"""

from __future__ import annotations

import argparse
import difflib
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

HARNESS_VERSION = "1.0.0"

_CPU_PATTERNS = [
    re.compile(r"(AMD Ryzen [^\r\n]+|Intel\(R\) Core\(TM\) [^\r\n]+|QEMU Virtual CPU[^\r\n]*)"),
]

_PATH_REPLACEMENTS = [
    (re.compile(r"[Zz]:\\tmp\\work\\"), "<WORKDIR>/"),
    (re.compile(r"[Zz]:/tmp/work/"), "<WORKDIR>/"),
    (re.compile(r"/tmp/work/"), "<WORKDIR>/"),
    (re.compile(r"[Zz]:\\tmp\\corpus\\"), "<CORPUS>/"),
    (re.compile(r"[Zz]:/tmp/corpus/"), "<CORPUS>/"),
    (re.compile(r"/tmp/corpus/"), "<CORPUS>/"),
    (re.compile(r"[Zz]:\\tmp\\data\\"), "<DATA>/"),
    (re.compile(r"[Zz]:/tmp/data/"), "<DATA>/"),
    (re.compile(r"/tmp/data/"), "<DATA>/"),
]


def sha256_file(path: Path) -> str:
    """Return the hex SHA-256 digest of a file."""
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def collect_corpus_hashes(corpus_dir: Path, data_dir: Path | None) -> dict[str, str]:
    """Hash every regular file in corpus_dir and optional data_dir."""
    hashes: dict[str, str] = {}
    if corpus_dir.is_dir():
        for p in sorted(corpus_dir.rglob("*")):
            if p.is_file():
                rel = f"corpus/{p.relative_to(corpus_dir).as_posix()}"
                hashes[rel] = sha256_file(p)
    if data_dir is not None and data_dir.is_dir():
        for p in sorted(data_dir.rglob("*")):
            if p.is_file():
                rel = f"data/{p.relative_to(data_dir).as_posix()}"
                hashes[rel] = sha256_file(p)
    return hashes


def detect_wine_version() -> str:
    """Return `wine --version` output or 'unknown' if wine is not present."""
    try:
        res = subprocess.run(
            ["wine", "--version"],
            capture_output=True,
            text=True,
            check=False,
        )
        if res.returncode == 0:
            return res.stdout.strip()
    except OSError:
        pass
    return "unknown"


def build_provenance(
    cases_path: Path,
    corpus_dir: Path,
    data_dir: Path | None,
    wine_version: str | None = None,
) -> dict[str, Any]:
    """Create a provenance stamp for a baseline set."""
    return {
        "harness_version": HARNESS_VERSION,
        "wine_version": wine_version if wine_version is not None else detect_wine_version(),
        "host_arch": platform.machine(),
        "cases_sha256": sha256_file(cases_path),
        "corpus_sha256": collect_corpus_hashes(corpus_dir, data_dir),
    }


def verify_provenance(
    baseline_manifest: dict[str, Any],
    cases_path: Path,
    corpus_dir: Path,
    data_dir: Path | None,
) -> list[str]:
    """Return a list of provenance mismatch errors (empty if valid)."""
    errors: list[str] = []
    if baseline_manifest.get("harness_version") != HARNESS_VERSION:
        errors.append(
            f"harness_version mismatch: baseline={baseline_manifest.get('harness_version')!r}, "
            f"current={HARNESS_VERSION!r}"
        )
    current_cases_hash = sha256_file(cases_path)
    if baseline_manifest.get("cases_sha256") != current_cases_hash:
        errors.append(
            f"cases.json SHA-256 mismatch: baseline={baseline_manifest.get('cases_sha256')!r}, "
            f"current={current_cases_hash!r}"
        )
    current_corpus = collect_corpus_hashes(corpus_dir, data_dir)
    baseline_corpus = baseline_manifest.get("corpus_sha256")
    if baseline_corpus != current_corpus:
        errors.append("corpus/data SHA-256 map does not match baseline")
    return errors


def normalize_output(text: str, extra_paths: list[str] | None = None) -> str:
    """Strip sandbox paths and host CPU identification from captured output."""
    out = text
    for pattern, repl in _PATH_REPLACEMENTS:
        out = pattern.sub(repl, out)
    if extra_paths:
        for p in extra_paths:
            if p:
                out = out.replace(p, "<HOSTPATH>")
    for cpu_re in _CPU_PATTERNS:
        out = cpu_re.sub("<HOST_CPU>", out)
    return out


def build_bwrap_command(
    runner: list[str],
    exe_in_sandbox: str,
    args: list[str],
    corpus_dir: Path,
    cases_path: Path,
    data_dir: Path | None = None,
    baseline_dir: Path | None = None,
    runner_bind: tuple[Path, str] | None = None,
    env_overrides: dict[str, str] | None = None,
) -> list[str]:
    """Construct a hardened bubblewrap command with read-only corpus/baseline mounts."""
    cmd: list[str] = [
        "bwrap",
        "--ro-bind", "/", "/",
        "--dev", "/dev",
        "--proc", "/proc",
        "--tmpfs", "/tmp",
        "--tmpfs", "/home",
        "--dir", "/home/wine",
        "--dir", "/tmp/work",
        "--ro-bind", str(corpus_dir.resolve()), "/tmp/corpus",
        "--ro-bind", str(cases_path.resolve()), "/tmp/cases.json",
    ]
    if data_dir is not None and data_dir.is_dir():
        cmd.extend(["--ro-bind", str(data_dir.resolve()), "/tmp/data"])
    if baseline_dir is not None and baseline_dir.is_dir():
        cmd.extend(["--ro-bind", str(baseline_dir.resolve()), "/tmp/baseline"])
    effective_runner = list(runner)
    if runner_bind is not None:
        host_dir, bin_name = runner_bind
        cmd.extend(["--ro-bind", str(host_dir.resolve()), "/tmp/runner"])
        effective_runner[0] = f"/tmp/runner/{bin_name}"
    cmd.extend([
        "--chdir", "/tmp/work",
        "--unshare-net",
        "--die-with-parent",
        "--setenv", "HOME", "/home/wine",
    ])
    if env_overrides:
        for k, v in sorted(env_overrides.items()):
            cmd.extend(["--setenv", k, v])
    cmd.extend(effective_runner)
    cmd.append(exe_in_sandbox)
    cmd.extend(args)
    return cmd


def run_case(
    case: dict[str, Any],
    runner: list[str],
    corpus_dir: Path,
    cases_path: Path,
    data_dir: Path | None,
    baseline_dir: Path | None = None,
    trace_wine: bool = False,
    timeout_secs: int = 60,
) -> dict[str, Any]:
    """Execute one case inside the bwrap sandbox and return normalized results."""
    exe_rel = case["exe"]
    args = [str(a) for a in case.get("args", [])]
    exe_in_sandbox = f"/tmp/corpus/{exe_rel}"
    env_overrides: dict[str, str] = {}
    if runner and Path(runner[0]).name == "wine":
        env_overrides["WINEDEBUG"] = "+relay" if trace_wine else "-all"
        env_overrides["WINEPREFIX"] = "/home/wine/.wine"
    for k, v in case.get("env", {}).items():
        env_overrides[str(k)] = str(v)

    runner_bind: tuple[Path, str] | None = None
    if runner and (os.sep in runner[0] or Path(runner[0]).exists()):
        rp = Path(runner[0]).resolve()
        runner_bind = (rp.parent, rp.name)

    cmd = build_bwrap_command(
        runner=runner,
        exe_in_sandbox=exe_in_sandbox,
        args=args,
        corpus_dir=corpus_dir,
        cases_path=cases_path,
        data_dir=data_dir,
        baseline_dir=baseline_dir,
        runner_bind=runner_bind,
        env_overrides=env_overrides,
    )
    res = subprocess.run(
        cmd,
        capture_output=True,
        text=True,
        errors="replace",
        timeout=timeout_secs,
        check=False,
    )
    extra = [str(corpus_dir.resolve()), str(cases_path.resolve())]
    if data_dir is not None:
        extra.append(str(data_dir.resolve()))
    stdout_norm = normalize_output(res.stdout, extra_paths=extra)
    stderr_norm = normalize_output(res.stderr, extra_paths=extra)

    relay_calls = 0
    if trace_wine:
        for line in res.stderr.splitlines():
            if "Call " in line and ":relay:" in line:
                relay_calls += 1

    return {
        "name": case["name"],
        "exit_code": res.returncode,
        "stdout": stdout_norm,
        "stderr": stderr_norm,
        "relay_calls": relay_calls if trace_wine else None,
    }


def load_cases(cases_path: Path) -> list[dict[str, Any]]:
    """Load cases.json and validate its top-level structure."""
    data = json.loads(cases_path.read_text(encoding="utf-8"))
    if not isinstance(data, list):
        raise ValueError("cases.json must contain a JSON array of case objects")
    return data


def cmd_record(args: argparse.Namespace) -> int:
    """Run all cases under Wine and write provenance-stamped baselines."""
    cases_path = Path(args.cases)
    corpus_dir = Path(args.corpus)
    out_dir = Path(args.out)
    data_dir = Path(args.data) if args.data else None

    if out_dir.exists() and args.clean:
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    cases = load_cases(cases_path)
    provenance = build_provenance(cases_path, corpus_dir, data_dir)
    (out_dir / "manifest.json").write_text(
        json.dumps(provenance, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )

    for case in cases:
        result = run_case(
            case=case,
            runner=["wine"],
            corpus_dir=corpus_dir,
            cases_path=cases_path,
            data_dir=data_dir,
            trace_wine=args.trace,
        )
        result["provenance"] = provenance
        out_file = out_dir / f"{case['name']}.json"
        out_file.write_text(
            json.dumps(result, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
        )
        print(f"RECORD {case['name']}: exit={result['exit_code']} stdout_bytes={len(result['stdout'])}")
    return 0


def cmd_determinism(args: argparse.Namespace) -> int:
    """Run all cases twice under Wine and verify identical outputs."""
    cases_path = Path(args.cases)
    corpus_dir = Path(args.corpus)
    data_dir = Path(args.data) if args.data else None
    cases = load_cases(cases_path)

    all_ok = True
    for case in cases:
        r1 = run_case(case, ["wine"], corpus_dir, cases_path, data_dir)
        r2 = run_case(case, ["wine"], corpus_dir, cases_path, data_dir)
        same = r1["exit_code"] == r2["exit_code"] and r1["stdout"] == r2["stdout"]
        status = "STABLE" if same else "NON_DETERMINISTIC"
        print(f"{status} {case['name']}: exit=({r1['exit_code']}, {r2['exit_code']})")
        if not same:
            all_ok = False
    return 0 if all_ok else 1


def cmd_compare(args: argparse.Namespace) -> int:
    """Compare a candidate runner against a provenance-checked Wine baseline."""
    cases_path = Path(args.cases)
    corpus_dir = Path(args.corpus)
    baseline_dir = Path(args.baseline)
    data_dir = Path(args.data) if args.data else None
    runner = list(args.runner)
    if runner and runner[0] == "--":
        runner = runner[1:]
    if not runner:
        print("ERROR: --runner requires a command", file=sys.stderr)
        return 2

    manifest_path = baseline_dir / "manifest.json"
    if not manifest_path.is_file():
        print(f"ERROR: missing baseline provenance manifest at {manifest_path}", file=sys.stderr)
        return 2

    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    errors = verify_provenance(manifest, cases_path, corpus_dir, data_dir)
    if errors:
        print("ERROR: baseline provenance check failed:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 2

    # Resolve local runner path so it works inside bwrap regardless of cwd.
    resolved_runner = list(runner)
    if os.sep in resolved_runner[0] or Path(resolved_runner[0]).exists():
        resolved_runner[0] = str(Path(resolved_runner[0]).resolve())

    cases = load_cases(cases_path)
    same_count = 0
    for case in cases:
        base_file = baseline_dir / f"{case['name']}.json"
        if not base_file.is_file():
            print(f"DIFF {case['name']}: missing baseline file {base_file}")
            continue
        baseline = json.loads(base_file.read_text(encoding="utf-8"))
        cand = run_case(
            case=case,
            runner=resolved_runner,
            corpus_dir=corpus_dir,
            cases_path=cases_path,
            data_dir=data_dir,
            baseline_dir=baseline_dir,
        )
        exit_ok = cand["exit_code"] == baseline["exit_code"]
        stdout_ok = cand["stdout"] == baseline["stdout"]
        if exit_ok and stdout_ok:
            same_count += 1
            print(f"SAME {case['name']} (exit={cand['exit_code']})")
        else:
            print(
                f"DIFF {case['name']}: exit baseline={baseline['exit_code']} "
                f"candidate={cand['exit_code']}"
            )
            if not stdout_ok:
                diff = "".join(
                    difflib.unified_diff(
                        baseline["stdout"].splitlines(keepends=True),
                        cand["stdout"].splitlines(keepends=True),
                        fromfile="wine-baseline",
                        tofile="candidate",
                    )
                )
                print(diff)
    total = len(cases)
    print(f"SUMMARY: {same_count}/{total} SAME")
    return 0 if same_count == total else 1


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    """Parse CLI arguments."""
    parser = argparse.ArgumentParser(description="HATOS wincompat Wine differential oracle")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_rec = sub.add_parser("record", help="Record Wine baselines")
    p_rec.add_argument("--cases", required=True)
    p_rec.add_argument("--corpus", required=True)
    p_rec.add_argument("--out", required=True)
    p_rec.add_argument("--data", default=None)
    p_rec.add_argument("--trace", action="store_true")
    p_rec.add_argument("--clean", action="store_true")

    p_det = sub.add_parser("determinism", help="Verify Wine determinism")
    p_det.add_argument("--cases", required=True)
    p_det.add_argument("--corpus", required=True)
    p_det.add_argument("--data", default=None)

    p_cmp = sub.add_parser("compare", help="Compare candidate against Wine baselines")
    p_cmp.add_argument("--cases", required=True)
    p_cmp.add_argument("--corpus", required=True)
    p_cmp.add_argument("--baseline", required=True)
    p_cmp.add_argument("--data", default=None)
    p_cmp.add_argument("runner", nargs=argparse.REMAINDER, help="Candidate runner command")

    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.cmd == "record":
        return cmd_record(args)
    if args.cmd == "determinism":
        return cmd_determinism(args)
    if args.cmd == "compare":
        return cmd_compare(args)
    return 2


if __name__ == "__main__":
    sys.exit(main())
