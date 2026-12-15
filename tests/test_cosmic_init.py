"""Run the unit tests inside the standalone COSMIC guest init."""
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]


@unittest.skipUnless(shutil.which("rustc"), "rustc is required")
class CosmicInitTests(unittest.TestCase):
    def test_rust_unit_tests_pass(self):
        with tempfile.TemporaryDirectory() as work:
            binary = Path(work) / "cosmic-init-tests"
            subprocess.run(
                ["rustc", "--edition", "2024", "--test", ROOT / "config/cosmic-vm/init.rs", "-o", binary],
                check=True, capture_output=True,
            )
            result = subprocess.run([binary], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("rust_kernel_fallback_tags_keyboard_and_pointer ... ok", result.stdout)


if __name__ == "__main__":
    unittest.main()
