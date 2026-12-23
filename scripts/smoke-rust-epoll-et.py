#!/usr/bin/env python3
"""Verify AArch64 edge-triggered epoll wakeups for eventfd and async child exits in QEMU."""
from __future__ import annotations

from rust_smoke_common import run_slim_fixture_smoke


def main() -> None:
    run_slim_fixture_smoke(
        name="epoll-et",
        fixture_source="tests/rust-epoll-et.rs",
        pass_marker=b"EPOLL ET TEST PASS",
        fail_marker=b"EPOLL ET TEST FAIL",
        log_filename="rust-epoll-et-smoke.log",
        success_message=(
            "PASS: Rust kernel edge-triggered epoll eventfd and async child-exit wakeups verified"
        ),
    )


if __name__ == "__main__":
    main()
