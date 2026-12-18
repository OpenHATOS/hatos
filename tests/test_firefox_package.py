"""Tests for the Firefox package gate (specs/001-firefox-on-hatos, T045).

`scripts/build-firefox-package.sh` refuses to package a payload whose binaries need a library the
payload does not contain, or whose packages have no licence record. These tests run the real
gate on small fixture trees. The build script reads HATOS_FIREFOX_PAYLOAD_TREE instead of
running podman, and writes only under HATOS_FIREFOX_BUILD_DIR, a temporary directory.

The fixture ELF files are generated here: a 64-bit little-endian x86-64 file with a
PT_INTERP, a PT_DYNAMIC and DT_NEEDED entries. They are never executed.
"""
from pathlib import Path
import os
import struct
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
BUILD_SCRIPT = SCRIPTS / "build-firefox-package.sh"
LOCK = ROOT / "config" / "firefox" / "packages.lock"
LAUNCHER = ROOT / "config" / "firefox" / "launcher.rs"
sys.path.insert(0, str(SCRIPTS))

import firefox_payload_check as check  # noqa: E402


def elf(needed=(), interp=None, soname=None):
    """Return a minimal ELF64 x86-64 file with DT_NEEDED, DT_SONAME and PT_INTERP entries."""
    phnum = 3 if interp else 2
    strings = bytearray(b"\0")

    def add(name):
        offset = len(strings)
        strings.extend(name.encode() + b"\0")
        return offset

    needed_offsets = [add(name) for name in needed]
    soname_offset = add(soname) if soname else None
    interp_bytes = (interp.encode() + b"\0") if interp else b""

    interp_at = 64 + 56 * phnum
    strtab_at = (interp_at + len(interp_bytes) + 7) // 8 * 8
    dynamic_at = (strtab_at + len(strings) + 7) // 8 * 8
    entries = [(1, offset) for offset in needed_offsets]
    if soname_offset is not None:
        entries.append((14, soname_offset))
    entries.append((5, strtab_at))
    entries.append((0, 0))
    total = dynamic_at + 16 * len(entries)

    headers = []
    if interp:
        headers.append(struct.pack("<IIQQQQQQ", 3, 4, interp_at, interp_at, interp_at,
                                   len(interp_bytes), len(interp_bytes), 1))
    headers.append(struct.pack("<IIQQQQQQ", 1, 5, 0, 0, 0, total, total, 0x1000))
    headers.append(struct.pack("<IIQQQQQQ", 2, 6, dynamic_at, dynamic_at, dynamic_at,
                               16 * len(entries), 16 * len(entries), 8))
    header = b"\x7fELF\x02\x01\x01" + bytes(9) + struct.pack(
        "<HHIQQQIHHHHHH", 3, 62, 1, 0, 64, 0, 0, 64, 56, phnum, 64, 0, 0)

    image = bytearray(total)
    image[:64] = header
    image[64:64 + 56 * phnum] = b"".join(headers)
    image[interp_at:interp_at + len(interp_bytes)] = interp_bytes
    image[strtab_at:strtab_at + len(strings)] = strings
    for index, (tag, value) in enumerate(entries):
        struct.pack_into("<qQ", image, dynamic_at + 16 * index, tag, value)
    return bytes(image)


def lock_packages():
    """Return (name, version, licence) for each package record in the real lock."""
    records = []
    for line in LOCK.read_text().splitlines():
        if line.startswith("package "):
            _, name, version, _url, _digest, licence = line.split(None, 5)
            records.append((name, version, licence))
    return records


def complete_licence_records(skip=None):
    """Licence records for every locked package, except the one named by `skip`."""
    lines = []
    for name, version, licence in lock_packages():
        if name != skip:
            lines.append(f"{name} {version} {licence}")
    return "\n".join(lines) + "\n"


def make_payload(root, *, provide_missing_library):
    """A fixture payload: a Firefox-like binary that needs libmissing.so.1."""
    files = {
        "firefox-esr/firefox-esr": elf(
            needed=["libc.musl-x86_64.so.1", "libmissing.so.1"],
            interp="/lib/ld-musl-x86_64.so.1"),
        "firefox-esr/libxul.so": elf(needed=["libc.musl-x86_64.so.1"], soname="libxul.so"),
        "firefox-esr/ld-musl-x86_64.so.1": elf(soname="ld-musl-x86_64.so.1"),
        "lib/libc.musl-x86_64.so.1": elf(soname="libc.musl-x86_64.so.1"),
        "lib/ld-musl-x86_64.so.1": elf(soname="ld-musl-x86_64.so.1"),
        "etc/fonts/fonts.conf": b"<fontconfig/>\n",
        "share/icu/78.3/icudt78l.dat": b"icu data\n",
    }
    if provide_missing_library:
        files["lib/libmissing.so.1"] = elf(soname="libmissing.so.1")
    for relative, contents in files.items():
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(contents)
        path.chmod(0o755 if relative.endswith((".so.1", "firefox-esr")) else 0o644)
    return root


class PayloadCheckTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.licences = self.root / "licences.spdx"
        self.licences.write_text(complete_licence_records())

    def test_accepts_a_payload_whose_binaries_find_every_library(self):
        payload = make_payload(self.root / "payload", provide_missing_library=True)

        required = check.check_payload(payload, LOCK, self.licences)

        self.assertIn("firefox-esr/firefox-esr", required)
        self.assertIn("lib/libmissing.so.1", required)
        self.assertIn("etc/fonts/fonts.conf", required)
        self.assertIn("share/icu/78.3/icudt78l.dat", required)

    def test_names_the_binary_and_the_library_that_is_missing(self):
        payload = make_payload(self.root / "payload", provide_missing_library=False)

        with self.assertRaises(check.PayloadError) as raised:
            check.check_payload(payload, LOCK, self.licences)

        message = str(raised.exception)
        self.assertIn("firefox-esr/firefox-esr", message)
        self.assertIn("libmissing.so.1", message)

    def test_refuses_a_package_without_a_licence_record(self):
        payload = make_payload(self.root / "payload", provide_missing_library=True)
        skipped = lock_packages()[0][0]
        self.licences.write_text(complete_licence_records(skip=skipped))

        with self.assertRaises(check.PayloadError) as raised:
            check.check_payload(payload, LOCK, self.licences)

        self.assertIn(f"no licence record for {skipped}", str(raised.exception))

    def test_refuses_a_licence_record_that_differs_from_the_lock(self):
        payload = make_payload(self.root / "payload", provide_missing_library=True)
        name, version, licence = lock_packages()[0]
        text = complete_licence_records().replace(
            f"{name} {version} {licence}", f"{name} {version} GPL-9.9-only")
        self.licences.write_text(text)

        with self.assertRaises(check.PayloadError) as raised:
            check.check_payload(payload, LOCK, self.licences)

        self.assertIn(name, str(raised.exception))

    def test_refuses_a_payload_with_no_firefox_binary(self):
        payload = make_payload(self.root / "payload", provide_missing_library=True)
        (payload / "firefox-esr" / "firefox-esr").unlink()

        with self.assertRaises(check.PayloadError) as raised:
            check.check_payload(payload, LOCK, self.licences)

        self.assertIn("firefox-esr/firefox-esr", str(raised.exception))


class LauncherStartFailureTests(unittest.TestCase):
    """The launcher refuses to start, with one clear line, when the payload lost a file (T064).

    The gate lists the files at run time while the payload is whole. The test then removes one
    file and runs the compiled launcher from `bin/firefox`. The fixture binary is never executed:
    the launcher stops at its own check.
    """

    @classmethod
    def setUpClass(cls):
        cls.build = tempfile.TemporaryDirectory()
        cls.launcher = Path(cls.build.name) / "firefox"
        compiled = subprocess.run(
            ["rustc", "--edition", "2024", str(LAUNCHER), "-o", str(cls.launcher)],
            capture_output=True, text=True, check=False)
        if compiled.returncode != 0:
            cls.build.cleanup()
            raise RuntimeError(f"cannot compile the launcher: {compiled.stderr}")

    @classmethod
    def tearDownClass(cls):
        cls.build.cleanup()

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.licences = self.root / "licences.spdx"
        self.licences.write_text(complete_licence_records())

    def start_after_removing(self, relative):
        """Gate a whole payload, remove `relative`, then run the launcher as bin/firefox."""
        payload = make_payload(self.root / "payload", provide_missing_library=True)
        required = check.check_payload(payload, LOCK, self.licences)
        (payload / "share" / "hatos").mkdir(parents=True, exist_ok=True)
        (payload / "share" / "hatos" / "required-files.txt").write_text("\n".join(required) + "\n")
        (payload / relative).unlink()
        (payload / "bin").mkdir(exist_ok=True)
        installed = payload / "bin" / "firefox"
        installed.write_bytes(self.launcher.read_bytes())
        installed.chmod(0o755)
        return subprocess.run([str(installed), "--headless"], capture_output=True, text=True,
                              check=False, timeout=60)

    def test_a_removed_library_refuses_the_start_with_one_line_and_a_failure_status(self):
        result = self.start_after_removing("lib/libmissing.so.1")

        self.assertNotEqual(result.returncode, 0, result.stdout)
        lines = result.stderr.strip().splitlines()
        self.assertEqual(len(lines), 1, result.stderr)
        self.assertIn("Firefox cannot start", lines[0])
        self.assertIn("1 file(s)", lines[0])
        self.assertIn("lib/libmissing.so.1", lines[0])
        self.assertIn("profile is kept", lines[0])

    def test_a_removed_binary_is_named_and_refuses_the_start(self):
        result = self.start_after_removing("firefox-esr/firefox-esr")

        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("firefox-esr/firefox-esr", result.stderr)
        self.assertIn("Firefox cannot start", result.stderr)


class PackageBuildGateTests(unittest.TestCase):
    """The build script must stop before it writes a package."""

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.build_dir = self.root / "build"
        self.build_dir.mkdir()

    def run_build(self, payload, licences):
        environment = dict(os.environ)
        environment.update({
            "HATOS_FIREFOX_PAYLOAD_TREE": str(payload),
            "HATOS_FIREFOX_BUILD_DIR": str(self.build_dir),
            "HATOS_FIREFOX_LOCK": str(LOCK),
            "HATOS_FIREFOX_LICENCES": str(licences),
        })
        return subprocess.run(["bash", str(BUILD_SCRIPT)], cwd=ROOT, env=environment,
                              capture_output=True, text=True, check=False)

    def assert_nothing_packaged(self):
        self.assertEqual(list(self.build_dir.rglob("*.tar.gz")), [])
        self.assertEqual(list(self.build_dir.rglob("*.tar")), [])

    def test_build_fails_when_a_payload_binary_needs_a_missing_library(self):
        payload = make_payload(self.root / "payload", provide_missing_library=False)
        licences = self.root / "licences.spdx"
        licences.write_text(complete_licence_records())

        result = self.run_build(payload, licences)

        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("libmissing.so.1", result.stderr)
        self.assert_nothing_packaged()

    def test_build_fails_when_a_package_has_no_licence_record(self):
        payload = make_payload(self.root / "payload", provide_missing_library=True)
        skipped = lock_packages()[0][0]
        licences = self.root / "licences.spdx"
        licences.write_text(complete_licence_records(skip=skipped))

        result = self.run_build(payload, licences)

        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(f"no licence record for {skipped}", result.stderr)
        self.assert_nothing_packaged()


if __name__ == "__main__":
    unittest.main()
