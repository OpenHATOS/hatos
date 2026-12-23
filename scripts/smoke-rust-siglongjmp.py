#!/usr/bin/env python3
"""Verify AArch64 stateless rt_sigreturn across >64 distinct siglongjmp frames and bad frames (#46)."""
from __future__ import annotations

from rust_smoke_common import run_slim_fixture_smoke


def main() -> None:
    run_slim_fixture_smoke(
        name="siglongjmp",
        fixture_source="tests/rust-siglongjmp.rs",
        pass_marker=b"SIGLONGJMP TEST PASS",
        fail_marker=b"SIGLONGJMP TEST FAIL",
        log_filename="rust-siglongjmp-smoke.log",
        success_message=(
            "PASS: Rust kernel siglongjmp (>64 distinct frames) and rt_sigreturn validation verified"
        ),
    )


if __name__ == "__main__":
    main()
