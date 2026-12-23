#!/usr/bin/env python3
"""Verify AArch64 Linux pselect6 (validation, fd sets, timeout writeback, atomic sigmask/EINTR) in QEMU."""
from __future__ import annotations

from rust_smoke_common import run_slim_fixture_smoke


def main() -> None:
    run_slim_fixture_smoke(
        name="pselect6",
        fixture_source="tests/rust-pselect6.rs",
        pass_marker=b"PSELECT6 TEST PASS",
        fail_marker=None,
        log_filename="rust-pselect6-smoke.log",
        success_message=(
            "PASS: Rust kernel pselect6 validation, fd sets, timeout writeback, and atomic sigmask/EINTR verified"
        ),
    )


if __name__ == "__main__":
    main()
