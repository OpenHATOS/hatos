import importlib.util
import os
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent.parent / "scripts"
sys.path.insert(0, str(SCRIPTS))
import rust_smoke_common  # noqa: E402

SPEC = importlib.util.spec_from_file_location("smoke_rust_enosys", SCRIPTS / "smoke-rust-enosys.py")
assert SPEC is not None and SPEC.loader is not None
SMOKE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SMOKE)


class SmokeRustEnosysTests(unittest.TestCase):
    def test_musl_linker_defaults_and_honors_env_override(self) -> None:
        with patch.dict(os.environ, {}, clear=True):
            self.assertEqual(rust_smoke_common.musl_linker(), "aarch64-linux-gnu-gcc")
        with patch.dict(
            os.environ,
            {"CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER": "gcc"},
            clear=True,
        ):
            self.assertEqual(rust_smoke_common.musl_linker(), "gcc")

    def test_clean_burst_passes_even_with_concurrent_kernel_output(self) -> None:
        log = (
            b"HATOS-kernel 0.1.0\r\n"
            b"sched: starting PID 1 (/init)\r\n"
            b"ENOSYS BURST BEGIN\r\n"
            b"console.service: heartbeat\r\n"
            b"ENOSYS BURST PASS count=1000 nr=9999\r\n"
        )
        SMOKE.verify_no_unimplemented_syscall_spam(log)

    def test_burst_with_per_call_uart_lines_fails(self) -> None:
        spam = b"".join(
            b"syscall: unimplemented pid=1 nr=9999 args=[0x0, 0x0, 0x0, 0x0]\r\n"
            for _ in range(1000)
        )
        log = (
            b"ENOSYS BURST BEGIN\r\n"
            + spam
            + b"ENOSYS BURST PASS count=1000 nr=9999\r\n"
        )
        with self.assertRaisesRegex(RuntimeError, "got 1000"):
            SMOKE.verify_no_unimplemented_syscall_spam(log)

    def test_unimplemented_log_outside_burst_fails(self) -> None:
        log = (
            b"syscall: unimplemented pid=1 nr=293 args=[0x0, 0x0, 0x0, 0x0]\r\n"
            b"ENOSYS BURST BEGIN\r\n"
            b"ENOSYS BURST PASS count=1000 nr=9999\r\n"
        )
        with self.assertRaisesRegex(RuntimeError, "Found 1 'syscall: unimplemented'"):
            SMOKE.verify_no_unimplemented_syscall_spam(log)

    def test_missing_or_wrong_count_markers_fail(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "Missing b'ENOSYS BURST BEGIN'"):
            SMOKE.verify_no_unimplemented_syscall_spam(b"ENOSYS BURST PASS count=1000 nr=9999\r\n")
        with self.assertRaisesRegex(RuntimeError, "Missing b'ENOSYS BURST PASS count=1000 nr=9999'"):
            SMOKE.verify_no_unimplemented_syscall_spam(b"ENOSYS BURST BEGIN\r\n")
        with self.assertRaisesRegex(RuntimeError, "Missing b'ENOSYS BURST PASS count=1000 nr=9999'"):
            SMOKE.verify_no_unimplemented_syscall_spam(
                b"ENOSYS BURST BEGIN\r\nENOSYS BURST PASS count=999 nr=9999\r\n"
            )


if __name__ == "__main__":
    unittest.main()
