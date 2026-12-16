#!/usr/bin/env python3
"""Turn a HATOS serial log into a Firefox gap list (specs/001-firefox-on-hatos, FR-014).

Input: the serial log of a run with the kernel diagnostic option `hatos.syscall-log=1`
(contract K8). Output: a gap list JSON file, normally build/firefox/gaps/<run>.json.

The tool does not judge the content. Every entry starts with `disposition` set to null
and is triaged by a person (implement, tolerated or limitation). Line grammar:
specs/001-firefox-on-hatos/contracts/commands.md. The Rust parser for the same grammar is
crates/hatos-gap-line; both read tests/fixtures/firefox_gap_lines.txt.

Counting. The kernel rate-limits lines per (pid, kind, name). A line that carries
`count=N` is the final count for its (pid, kind, name) and replaces the tally of the
plain lines for that key. Without such a line, each plain line counts once. Entries add
the counts of every process that made the same request.

Exit status: 0 written; 1 a gap line is malformed (nothing is written); 2 bad arguments.
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
from pathlib import Path
import re
import sys
from typing import Iterable, Optional


PREFIX = "HATOS gap: "
KINDS = frozenset({"syscall", "option", "path", "fault", "process"})
KERNELS = ("linux", "rust")
RUN_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}")
RESULT_RE = re.compile(r"E[A-Z0-9]+")
OPTION_RE = re.compile(r"[0-9]+:[0-9]+:[0-9]+")
DECIMAL_RE = re.compile(r"[0-9]+")
FIELDS = ("kind", "name", "result", "pid", "comm")
COMM_MAX = 15
NAME_MAX = 4096
PID_MAX = 2**32 - 1
COUNT_MAX = 2**64 - 1


class GapLineError(ValueError):
    """A line starts with the gap prefix but does not match the grammar."""


@dataclass(frozen=True)
class GapLine:
    kind: str
    name: str
    result: str
    pid: int
    comm: str
    count: Optional[int]


def _is_graphic_word(value: str, max_length: int) -> bool:
    """ASCII printable, no spaces, 1 to max_length characters."""
    return 1 <= len(value) <= max_length and all(0x21 <= ord(c) <= 0x7E for c in value)


def _check_field(key: str, value: str) -> None:
    if key == "kind":
        if value not in KINDS:
            raise GapLineError(f"kind {value!r} is not one of {sorted(KINDS)}")
    elif key == "name":
        if not _is_graphic_word(value, NAME_MAX):
            raise GapLineError(f"name must be 1 to {NAME_MAX} printable characters without spaces")
    elif key == "result":
        if not RESULT_RE.fullmatch(value):
            raise GapLineError(f"result {value!r} is not an errno name such as ENOSYS")
    elif key == "pid":
        if not DECIMAL_RE.fullmatch(value) or int(value) > PID_MAX:
            raise GapLineError(f"pid {value!r} is not an unsigned 32-bit decimal")
    elif key == "comm":
        if not _is_graphic_word(value, COMM_MAX):
            raise GapLineError(f"comm must be 1 to {COMM_MAX} printable characters without spaces")
    elif key == "count":
        if not DECIMAL_RE.fullmatch(value) or not 1 <= int(value) <= COUNT_MAX:
            raise GapLineError(f"count {value!r} is not a decimal from 1 to 2**64-1")


def parse_line(line: str) -> Optional[GapLine]:
    """Parse one serial-log line. Returns None for lines that are not gap lines."""
    text = line.rstrip("\r\n")
    if not text.startswith(PREFIX):
        return None
    tokens = text[len(PREFIX):].split(" ")
    if len(tokens) not in (len(FIELDS), len(FIELDS) + 1):
        raise GapLineError(f"expected {len(FIELDS)} fields and an optional count, found {len(tokens)}")
    keys = FIELDS + (("count",) if len(tokens) > len(FIELDS) else ())
    values: dict[str, str] = {}
    for token, key in zip(tokens, keys):
        name, separator, value = token.partition("=")
        if separator != "=" or name != key:
            raise GapLineError(f"expected field {key!r}, found {token!r}")
        _check_field(key, value)
        values[key] = value
    if values["kind"] == "option" and not OPTION_RE.fullmatch(values["name"]):
        raise GapLineError("option name must be <call>:<level>:<option> in decimal")
    return GapLine(
        kind=values["kind"],
        name=values["name"],
        result=values["result"],
        pid=int(values["pid"]),
        comm=values["comm"],
        count=int(values["count"]) if "count" in values else None,
    )


def aggregate(gaps: Iterable[GapLine]) -> list[dict]:
    """Collapse parsed lines into gap-list entries, sorted by kind, name, result, process."""
    groups: dict[tuple, dict] = {}
    for gap in gaps:
        key = (gap.pid, gap.kind, gap.name, gap.result, gap.comm)
        group = groups.setdefault(key, {"lines": 0, "final": None})
        group["lines"] += 1
        if gap.count is not None:
            group["final"] = max(gap.count, group["final"] or 0)
    totals: dict[tuple, int] = {}
    for (_pid, kind, name, result, comm), group in groups.items():
        occurrences = group["final"] if group["final"] is not None else group["lines"]
        key = (kind, name, result, comm)
        totals[key] = totals.get(key, 0) + occurrences
    return [
        {"kind": kind, "name": name, "result": result, "count": count,
         "process": process, "disposition": None}
        for (kind, name, result, process), count in sorted(totals.items())
    ]


def build_gap_list(run: str, kernel: str, text: str) -> dict:
    """Return the gap-list document for one serial log.

    Raises ValueError for a bad run identifier or kernel, and GapLineError, naming the
    line number, for a malformed gap line.
    """
    if not RUN_RE.fullmatch(run):
        raise ValueError(f"invalid run identifier {run!r}")
    if kernel not in KERNELS:
        raise ValueError(f"kernel must be one of {', '.join(KERNELS)}, not {kernel!r}")
    gaps = []
    for number, line in enumerate(text.split("\n"), start=1):
        try:
            gap = parse_line(line)
        except GapLineError as error:
            raise GapLineError(f"line {number}: {error}") from None
        if gap is not None:
            gaps.append(gap)
    return {"run": run, "kernel": kernel, "entries": aggregate(gaps)}


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Convert a HATOS serial log into a Firefox gap list.")
    parser.add_argument("--run", required=True, help="run identifier: package, kernel revision and scenario")
    parser.add_argument("--kernel", required=True, choices=KERNELS, help="kernel that produced the log")
    parser.add_argument("--log", default="-", help="serial log file, or - to read standard input")
    parser.add_argument("--output", required=True, type=Path, help="gap list JSON file to write")
    args = parser.parse_args(argv)

    if args.log == "-":
        text = sys.stdin.buffer.read().decode("utf-8", errors="replace")
    else:
        text = Path(args.log).read_bytes().decode("utf-8", errors="replace")
    try:
        document = build_gap_list(args.run, args.kernel, text)
    except GapLineError as error:
        print(f"firefox_gaps: {error}", file=sys.stderr)
        return 1
    except ValueError as error:
        print(f"firefox_gaps: {error}", file=sys.stderr)
        return 2

    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(document, indent=2) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
