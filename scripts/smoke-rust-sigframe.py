#!/usr/bin/env python3
"""Verify the AArch64 Linux signal frame, FP/NEON restore and rt_sigreturn checks (#140)."""
from __future__ import annotations

from rust_smoke_common import ROOT, run_slim_fixture_smoke


def main() -> None:
    run_slim_fixture_smoke(
        name="sigframe",
        fixture_source="tests/rust-sigframe.rs",
        pass_marker=b"SIGFRAME TEST PASS",
        fail_marker=b"SIGFRAME TEST FAIL",
        log_filename="rust-sigframe-smoke.log",
        success_message="sigframe fixture reported PASS",
    )
    # A forged frame must be refused by `rt_sigreturn`. Had it been accepted, the child could
    # still die with SIGSEGV by faulting at the forged pc or sp, which the kernel reports.
    log = (ROOT / "build/rust-sigframe-smoke.log").read_bytes()
    if b"EL0 FAULT" in log:
        raise SystemExit("FAIL: a forged signal frame was accepted and faulted in user mode")
    if log.count(b"bad signal stack") != 2:
        raise SystemExit("FAIL: expected one kernel line for each unusable signal stack")
    print("PASS: Rust kernel Linux signal frame, FP/NEON restore and sigreturn checks")


if __name__ == "__main__":
    main()
