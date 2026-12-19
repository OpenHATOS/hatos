"""Checks which contracts the UEFI smoke runs under the COSMIC or desktop memory profile.

The Firefox smoke boots the COSMIC memory profile (issue #567). The heavy-stack fixture for K5
(`k5-heavy`) must run under that profile, while every other contract still refuses it.
"""

import importlib.util
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent.parent / "scripts"
sys.path.insert(0, str(SCRIPTS))

SPEC = importlib.util.spec_from_file_location("smoke_rust_uefi", SCRIPTS / "smoke-x86-rust-uefi.py")
assert SPEC is not None and SPEC.loader is not None
SMOKE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SMOKE)


class ReachedBuild(Exception):
    """Raised by the patched `run` to show that validation passed and the build would start."""


class MemoryContractTests(unittest.TestCase):
    def test_heavy_fixture_is_registered_and_marked_for_memory_profile(self) -> None:
        fixture, verdict, _ = SMOKE.CONTRACT_FIXTURES["k5-heavy"]
        self.assertEqual(fixture, "tests/x86-k5-stack-heavy.rs")
        self.assertEqual(verdict, "HATOS K5 stack heavy: PASS")
        self.assertIn("k5-heavy", SMOKE.MEMORY_CONTRACTS)
        self.assertTrue((SMOKE.ROOT / fixture).is_file())
        self.assertLessEqual(SMOKE.MEMORY_CONTRACTS, set(SMOKE.CONTRACT_FIXTURES))

    def _start_main(self, contract: str, env: dict[str, str]) -> None:
        with tempfile.TemporaryDirectory() as build, \
                patch.object(SMOKE, "BUILD", Path(build)), \
                patch.object(SMOKE, "run", side_effect=ReachedBuild), \
                patch.dict(os.environ, env | {"HATOS_X86_SMOKE_CONTRACT": contract}, clear=True):
            SMOKE.main()

    def test_heavy_fixture_runs_under_cosmic_memory_profile(self) -> None:
        with self.assertRaises(ReachedBuild):
            self._start_main("k5-heavy", {"HATOS_X86_SMOKE_COSMIC_MEMORY": "1"})

    def test_heavy_fixture_runs_under_desktop_memory_profile(self) -> None:
        with self.assertRaises(ReachedBuild):
            self._start_main("k5-heavy", {"HATOS_X86_SMOKE_DESKTOP_MEMORY": "1"})

    def test_other_contracts_still_refuse_the_memory_profile(self) -> None:
        with self.assertRaisesRegex(ValueError, "runs alone"):
            self._start_main("k5", {"HATOS_X86_SMOKE_COSMIC_MEMORY": "1"})


if __name__ == "__main__":
    unittest.main()
