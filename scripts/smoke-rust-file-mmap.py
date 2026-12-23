#!/usr/bin/env python3
"""Verify AArch64 Rust kernel file-backed MAP_PRIVATE mmap semantics (#47)."""
from __future__ import annotations

from rust_smoke_common import run_slim_fixture_smoke


def main() -> None:
    run_slim_fixture_smoke(
        name="file-mmap",
        fixture_source="tests/rust-file-mmap.rs",
        pass_marker=b"FILE_MMAP TEST PASS",
        fail_marker=b"FILE_MMAP TEST FAIL",
        log_filename="rust-file-mmap-smoke.log",
        success_message=(
            "PASS: Rust kernel file-backed MAP_PRIVATE mmap, SIGBUS past EOF, PROT_EXEC, and validation verified"
        ),
    )


if __name__ == "__main__":
    main()
