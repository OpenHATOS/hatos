import sys
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "scripts"))
import rust_smoke_common  # noqa: E402


class SmokeCommonErrorPathTests(unittest.TestCase):
    def test_spawn_qemu_console_raises_when_pipes_missing(self):
        fake_proc = SimpleNamespace(stdin=None, stdout=None)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            kernel_dir = root / "build/rust-kernel"
            kernel_dir.mkdir(parents=True)
            (kernel_dir / "Image").write_bytes(b"")
            (kernel_dir / "qemu-raspi3b.dtb").write_bytes(b"")
            with (
                patch.object(rust_smoke_common, "ROOT", root),
                patch.object(rust_smoke_common.subprocess, "Popen", return_value=fake_proc),
            ):
                with self.assertRaisesRegex(RuntimeError, "pipes unavailable"):
                    rust_smoke_common.spawn_qemu_console()

    def test_read_until_raises_when_stdout_missing(self):
        fake_proc = SimpleNamespace(stdout=None)
        with self.assertRaisesRegex(RuntimeError, "stdout pipe unavailable"):
            rust_smoke_common.read_until(fake_proc, bytearray(), b"hatos> ")

    def test_read_until_returns_immediately_when_marker_present(self):
        fake_proc = SimpleNamespace(stdout=object())
        buf = bytearray(b"boot\nhatos> ")
        rust_smoke_common.read_until(fake_proc, buf, b"hatos> ", timeout=0.1)


if __name__ == "__main__":
    unittest.main()
