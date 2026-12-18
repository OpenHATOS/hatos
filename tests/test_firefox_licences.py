"""Tests for the per-package licence files of the Firefox package (specs/001-firefox-on-hatos, T097, FR-026).

`scripts/firefox_licences.py` writes config/licenses/firefox/NAME-VERSION.txt for each package in
config/firefox/packages.lock. The build copies them into the package, and the payload gate refuses
a payload that lacks one. These tests check that the committed files cover the lock and match the
generator, and that the generator marks a licence with no SPDX text as missing.
"""
from pathlib import Path
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
LOCK = ROOT / "config" / "firefox" / "packages.lock"
LICENCES = ROOT / "config" / "licenses" / "firefox"
SPDX = ROOT / "config" / "licenses" / "spdx"
sys.path.insert(0, str(SCRIPTS))

import firefox_licences as generator  # noqa: E402


class LockCoverageTests(unittest.TestCase):
    def test_every_locked_package_has_a_licence_file(self):
        packages = generator.lock_packages(LOCK)

        self.assertGreater(len(packages), 100, "the lock should name the whole payload")
        for name, version, _url, _digest, _expression in packages:
            path = LICENCES / f"{name}-{version}.txt"
            self.assertTrue(path.is_file(), f"no licence file for {name} {version}: {path}")

    def test_no_licence_file_is_left_without_a_locked_package(self):
        wanted = {f"{name}-{version}.txt" for name, version, *_ in generator.lock_packages(LOCK)}
        present = {path.name for path in LICENCES.glob("*.txt")}

        self.assertEqual(present - wanted, set())

    def test_committed_files_match_the_generator(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            generator.build(LOCK, SPDX, output)
            for generated in sorted(output.glob("*.txt")):
                committed = LICENCES / generated.name
                self.assertTrue(committed.is_file(), f"not committed: {generated.name}")
                self.assertEqual(committed.read_bytes(), generated.read_bytes(),
                                 f"{generated.name} is stale: run python3 scripts/firefox_licences.py")


class RecordsTests(unittest.TestCase):
    def test_committed_licence_records_match_the_lock(self):
        with tempfile.TemporaryDirectory() as directory:
            records = Path(directory) / "firefox-packages.spdx"
            generator.write_records(LOCK, records)

            self.assertEqual((ROOT / "config" / "licenses" / "firefox-packages.spdx").read_bytes(),
                             records.read_bytes(), "the licence records are stale: run just firefox-licences")


class GeneratorTests(unittest.TestCase):
    def test_identifiers_skip_operators_and_parentheses(self):
        self.assertEqual(generator.identifiers("LGPL-2.1-or-later OR MPL-1.1"),
                         ["LGPL-2.1-or-later", "MPL-1.1"])
        self.assertEqual(generator.identifiers("(MIT AND BSD-3-Clause) OR MIT"),
                         ["MIT", "BSD-3-Clause"])

    def test_a_licence_with_no_spdx_text_is_marked_as_missing(self):
        text = generator.render("aom-libs", "3.15.3-r0", "https://example.invalid/main",
                                "0" * 64, "BSD-2-Clause AND custom", SPDX)

        self.assertIn("Licence: custom", text)
        self.assertIn("No standard SPDX text exists for 'custom'", text)
        self.assertIn("BSD-2-Clause", text)

    def test_the_header_says_the_apk_carries_no_licence_file(self):
        text = generator.render("busybox", "1.38.0-r13", "https://example.invalid/main",
                                "a" * 64, "GPL-2.0-only", SPDX)

        self.assertIn("ships no licence file and no upstream copyright notice", text)
        self.assertIn("SHA-256 " + "a" * 64, text)


if __name__ == "__main__":
    unittest.main()
