#!/usr/bin/env python3
"""Verify the AArch64 Linux signal frame, FP/NEON restore and rt_sigreturn checks (#140)."""
from __future__ import annotations

from rust_smoke_common import run_slim_fixture_smoke


def main() -> None:
    run_slim_fixture_smoke(
        name="sigframe",
        fixture_source="tests/rust-sigframe.rs",
        pass_marker=b"SIGFRAME TEST PASS",
        fail_marker=b"SIGFRAME TEST FAIL",
        log_filename="rust-sigframe-smoke.log",
        success_message="PASS: Rust kernel Linux signal frame, FP/NEON restore and sigreturn checks",
    )


if __name__ == "__main__":
    main()
