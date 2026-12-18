"""Tests for scripts/apk_build_date.py: the Alpine build date of a pinned APK (specs/001-firefox-on-hatos, T099).

The Firefox package records the date of the Alpine package it was built from (`origin.built`).
An APK is three concatenated gzip segments: a signature, a control segment that holds
`.PKGINFO`, and the data. The fixtures have that shape, and the data segment is a real tar.
Nothing is downloaded.
"""
import gzip
import io
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "apk_build_date.py"


def tar_bytes(members):
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w", format=tarfile.USTAR_FORMAT) as archive:
        for name, data in members.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            archive.addfile(info, io.BytesIO(data))
    return buffer.getvalue()


def apk(pkginfo):
    signature = gzip.compress(tar_bytes({".SIGN.RSA.fixture.pub": b"signature"}))
    control = gzip.compress(tar_bytes({".PKGINFO": pkginfo}))
    data = gzip.compress(tar_bytes({"usr/lib/firefox-esr/firefox-esr": b"binary" * 50000}))
    return signature + control + data


class ApkBuildDateTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name) / "firefox-esr.apk"

    def read(self, data):
        self.path.write_bytes(data)
        return subprocess.run([sys.executable, str(SCRIPT), str(self.path)],
                              capture_output=True, text=True, check=False)

    def test_reads_the_build_date_from_the_control_segment(self):
        result = self.read(apk(b"pkgname = firefox-esr\npkgver = 153.8.0-r0\n"
                               b"builddate = 1767225600\n"))

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "1767225600\n")

    def test_refuses_a_package_without_a_build_date(self):
        result = self.read(apk(b"pkgname = firefox-esr\n"))

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no builddate", result.stderr)

    def test_refuses_a_build_date_that_is_not_a_positive_integer_or_is_repeated(self):
        for pkginfo in (b"builddate = yesterday\n",
                        b"builddate = 1767225600\nbuilddate = 1767225601\n",
                        b"builddate = 0\n"):
            result = self.read(apk(pkginfo))
            self.assertNotEqual(result.returncode, 0, pkginfo)

    def test_refuses_a_file_that_is_not_an_apk(self):
        result = self.read(b"not a package")

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("not an APK", result.stderr)

    def test_refuses_an_apk_cut_off_before_its_control_segment(self):
        result = self.read(gzip.compress(tar_bytes({".SIGN.RSA.fixture.pub": b"signature"})))

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no control segment", result.stderr)


if __name__ == "__main__":
    unittest.main()
