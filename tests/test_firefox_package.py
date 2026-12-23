"""Tests for the Firefox package gate (specs/001-firefox-on-hatos, T045).

`scripts/build-firefox-package.sh` refuses to package a payload whose binaries need a library the
payload does not contain, or whose packages have no licence record. These tests run the real
gate on small fixture trees. The build script reads HATOS_FIREFOX_PAYLOAD_TREE instead of
running podman, and writes only under HATOS_FIREFOX_BUILD_DIR, a temporary directory.

The fixture ELF files are generated here: a 64-bit little-endian x86-64 file with a
PT_INTERP, a PT_DYNAMIC and DT_NEEDED entries. They are never executed.
"""
from pathlib import Path
import hashlib
import os
import shutil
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


def add_licence_files(root, skip=None):
    """Write a licence file for every locked package, except the one whose name is `skip`."""
    for name, version, _licence in lock_packages():
        if name != skip:
            path = root / "share" / "licenses" / "firefox-packages" / f"{name}-{version}.txt"
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(f"licence file for {name} {version}\n")


# The HATOS fontconfig file (T079): the three generic families map to DejaVu, and the only
# directory is the package's own share/fonts, reached from etc/fonts.
GOOD_FONTCONFIG = """<?xml version="1.0"?>
<fontconfig>
  <dir>@PAYLOAD@/share/fonts</dir>
  <cachedir prefix="xdg">fontconfig</cachedir>
  <alias binding="same"><family>sans-serif</family><prefer><family>DejaVu Sans</family></prefer></alias>
  <alias binding="same"><family>serif</family><prefer><family>DejaVu Serif</family></prefer></alias>
  <alias binding="same"><family>monospace</family><prefer><family>DejaVu Sans Mono</family></prefer></alias>
</fontconfig>
"""


def make_payload(
    root,
    *,
    provide_missing_library,
    provide_glxtest_library=True,
    skip_licence_file=None,
    fontconfig=GOOD_FONTCONFIG,
):
    """A fixture payload: Firefox and glxtest binaries, libraries, and licence files."""
    files = {
        "firefox-esr/firefox-esr": elf(
            needed=["libc.musl-x86_64.so.1", "libmissing.so.1"],
            interp="/lib/ld-musl-x86_64.so.1"),
        "firefox-esr/glxtest": elf(
            needed=["libc.musl-x86_64.so.1", "libglxhelper.so.1"],
            interp="/lib/ld-musl-x86_64.so.1"),
        "firefox-esr/libxul.so": elf(needed=["libc.musl-x86_64.so.1"], soname="libxul.so"),
        "firefox-esr/ld-musl-x86_64.so.1": elf(soname="ld-musl-x86_64.so.1"),
        "lib/libc.musl-x86_64.so.1": elf(soname="libc.musl-x86_64.so.1"),
        "lib/ld-musl-x86_64.so.1": elf(soname="ld-musl-x86_64.so.1"),
        "etc/fonts/hatos-fonts.conf": fontconfig.encode(),
        "share/icu/78.3/icudt78l.dat": b"icu data\n",
        "share/fonts/dejavu/DejaVuSans.ttf": b"font\n",
        "share/fonts/dejavu/DejaVuSerif.ttf": b"font\n",
        "share/fonts/dejavu/DejaVuSansMono.ttf": b"font\n",
    }
    if provide_missing_library:
        files["lib/libmissing.so.1"] = elf(soname="libmissing.so.1")
    if provide_glxtest_library:
        files["lib/libglxhelper.so.1"] = elf(soname="libglxhelper.so.1")
    for relative, contents in files.items():
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(contents)
        path.chmod(0o755 if relative.endswith((".so.1", "firefox-esr", "glxtest")) else 0o644)
    add_licence_files(root, skip=skip_licence_file)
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
        self.assertIn("etc/fonts/hatos-fonts.conf", required)
        self.assertIn("share/icu/78.3/icudt78l.dat", required)
        self.assertIn("share/fonts/dejavu/DejaVuSans.ttf", required)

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

    def test_refuses_a_locked_package_whose_licence_file_is_missing_from_the_payload(self):
        skipped = lock_packages()[0][0]
        payload = make_payload(self.root / "payload", provide_missing_library=True,
                               skip_licence_file=skipped)

        with self.assertRaises(check.PayloadError) as raised:
            check.check_payload(payload, LOCK, self.licences)

        self.assertIn(f"no licence file for {skipped}", str(raised.exception))

    def test_refuses_a_payload_with_no_firefox_binary(self):
        payload = make_payload(self.root / "payload", provide_missing_library=True)
        (payload / "firefox-esr" / "firefox-esr").unlink()

        with self.assertRaises(check.PayloadError) as raised:
            check.check_payload(payload, LOCK, self.licences)

        self.assertIn("firefox-esr/firefox-esr", str(raised.exception))

    def test_includes_glxtest_and_its_libraries_in_required_runtime_files(self):
        payload = make_payload(self.root / "payload", provide_missing_library=True)

        required = check.check_payload(payload, LOCK, self.licences)

        self.assertIn("firefox-esr/glxtest", required)
        self.assertIn("lib/libglxhelper.so.1", required)

    def test_refuses_a_payload_missing_a_glxtest_library(self):
        payload = make_payload(
            self.root / "payload",
            provide_missing_library=True,
            provide_glxtest_library=False,
        )

        with self.assertRaises(check.PayloadError) as raised:
            check.check_payload(payload, LOCK, self.licences)

        message = str(raised.exception)
        self.assertIn("firefox-esr/glxtest", message)
        self.assertIn("libglxhelper.so.1", message)

    def test_refuses_a_payload_with_no_glxtest_helper(self):
        payload = make_payload(self.root / "payload", provide_missing_library=True)
        (payload / "firefox-esr" / "glxtest").unlink()

        with self.assertRaises(check.PayloadError) as raised:
            check.check_payload(payload, LOCK, self.licences)

        self.assertIn("firefox-esr/glxtest", str(raised.exception))


class FontconfigCheckTests(unittest.TestCase):
    """The HATOS fontconfig template reads only the package's fonts, and maps each generic family (T079)."""

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.licences = self.root / "licences.spdx"
        self.licences.write_text(complete_licence_records())

    def payload_with(self, fontconfig):
        return make_payload(self.root / "payload", provide_missing_library=True, fontconfig=fontconfig)

    def assertRefused(self, fontconfig, fragment):
        payload = self.payload_with(fontconfig)
        with self.assertRaises(check.PayloadError) as raised:
            check.check_payload(payload, LOCK, self.licences)
        self.assertIn(fragment, str(raised.exception))

    def test_accepts_the_template_with_the_package_directory_and_the_user_cache(self):
        payload = self.payload_with(GOOD_FONTCONFIG)
        self.assertIn("etc/fonts/hatos-fonts.conf", check.check_payload(payload, LOCK, self.licences))

    def test_refuses_a_base_font_directory_the_package_does_not_name_with_the_placeholder(self):
        self.assertRefused(GOOD_FONTCONFIG.replace("<dir>@PAYLOAD@/share/fonts</dir>", "<dir>/usr/share/fonts</dir>"),
                           "<dir>/usr/share/fonts</dir> reads outside the package")

    def test_refuses_a_package_directory_the_package_does_not_hold(self):
        self.assertRefused(GOOD_FONTCONFIG.replace("@PAYLOAD@/share/fonts", "@PAYLOAD@/share/nothere"),
                           "is not a directory in the package")

    def test_refuses_a_directory_relative_to_the_default_directories(self):
        self.assertRefused(GOOD_FONTCONFIG.replace("<dir>@PAYLOAD@/share/fonts</dir>",
                                                   '<dir prefix="default">fonts</dir>'),
                           "reads outside the package")

    def test_refuses_a_relative_directory_because_it_depends_on_the_working_directory(self):
        self.assertRefused(GOOD_FONTCONFIG.replace("<dir>@PAYLOAD@/share/fonts</dir>", "<dir>../share/fonts</dir>"),
                           "depends on the working directory")

    def test_refuses_a_placeholder_path_that_climbs_out_of_the_package(self):
        self.assertRefused(GOOD_FONTCONFIG.replace("<dir>@PAYLOAD@/share/fonts</dir>",
                                                   "<dir>@PAYLOAD@/../../../../usr/share/fonts</dir>"),
                           "leaves the package")

    def test_refuses_a_cache_outside_the_user_cache(self):
        self.assertRefused(GOOD_FONTCONFIG.replace('<cachedir prefix="xdg">fontconfig</cachedir>',
                                                   '<cachedir prefix="xdg">/var/cache/fc</cachedir>'),
                           "is not a directory under the user's cache")

    def test_refuses_a_generic_family_mapped_to_the_wrong_face(self):
        self.assertRefused(GOOD_FONTCONFIG.replace("<family>DejaVu Serif</family>",
                                                   "<family>DejaVu Sans Mono</family>"),
                           "does not map serif to DejaVu Serif")

    def test_refuses_a_missing_face(self):
        payload = self.payload_with(GOOD_FONTCONFIG)
        (payload / "share" / "fonts" / "dejavu" / "DejaVuSansMono.ttf").unlink()
        with self.assertRaises(check.PayloadError) as raised:
            check.check_payload(payload, LOCK, self.licences)
        self.assertIn("share/fonts/dejavu/DejaVuSansMono.ttf is missing", str(raised.exception))

    def test_refuses_a_fontconfig_file_that_is_not_xml(self):
        self.assertRefused("<fontconfig>", "not a fontconfig file")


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

    def test_a_removed_glxtest_library_refuses_the_start(self):
        result = self.start_after_removing("lib/libglxhelper.so.1")

        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("lib/libglxhelper.so.1", result.stderr)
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


class PackageBytesIgnoreFileTimesTests(unittest.TestCase):
    """rack-pack writes the same bytes whatever the file times and creation order (FR-024c, T094).

    Owner and group are fixed by the archive writer; they cannot be changed without root, so only
    the times and the order are varied here.
    """

    def build_package(self, root, files, times, source_revision="fixture"):
        payload = root / "payload"
        for relative in files:
            path = payload / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(elf(soname=None) if relative == "bin/firefox" else b"data " + relative.encode())
            path.chmod(0o755 if relative == "bin/firefox" else 0o644)
            os.utime(path, (times, times))
        output = root / "package.tar.gz"
        subprocess.run(
            [sys.executable, str(SCRIPTS / "rack-pack.py"), "--id", "firefox", "--version", "1.0.0",
             "--base-min", "1", "--base-max", "1", "--licenses", "MIT",
             "--source-revision", source_revision, "--cli", "firefox", "bin/firefox",
             "--payload", str(payload), "--output", str(output)],
            check=True, capture_output=True, text=True)
        return output.read_bytes()

    def test_file_times_and_creation_order_do_not_change_the_package(self):
        names = ["bin/firefox", "share/a.txt", "share/b.txt", "etc/z.conf"]
        with tempfile.TemporaryDirectory() as first, tempfile.TemporaryDirectory() as second:
            one = self.build_package(Path(first), names, 1_700_000_000)
            two = self.build_package(Path(second), list(reversed(names)), 1_900_000_000)

        self.assertEqual(one, two)

    def test_different_source_revision_changes_package_digest(self):
        """A new git HEAD changes manifest.json's source_revision even with identical payload (#584)."""
        names = ["bin/firefox", "share/a.txt", "etc/z.conf"]
        with tempfile.TemporaryDirectory() as first, tempfile.TemporaryDirectory() as second:
            one = self.build_package(
                Path(first), names, 1_700_000_000,
                source_revision="3baa15e000000000000000000000000000000000",
            )
            two = self.build_package(
                Path(second), names, 1_700_000_000,
                source_revision="8a993fa000000000000000000000000000000000",
            )

        self.assertNotEqual(hashlib.sha256(one).hexdigest(), hashlib.sha256(two).hexdigest())


def missing_build_prerequisites():
    """Return the names of the tools or the musl target that the real package build needs."""
    missing = [tool for tool in ("bash", "podman", "wget", "jq", "openssl", "cargo", "rustc", "git")
               if shutil.which(tool) is None]
    if not missing:
        sysroot = subprocess.run(["rustc", "--print", "sysroot"], capture_output=True, text=True,
                                 check=False).stdout.strip()
        if not (Path(sysroot) / "lib" / "rustlib" / "x86_64-unknown-linux-musl").is_dir():
            missing.append("the x86_64-unknown-linux-musl Rust target")
    return missing


class PackageDeterminismTests(unittest.TestCase):
    """Two package builds from one revision give identical bytes (FR-024c, SC-008, T090).

    The test runs the real build twice, each time in a new build directory. Both runs use one
    Ed25519 key that the test creates, because the catalog is signed and a new key would change
    its bytes. The build fetches the pinned Firefox archive or reads it from the cache, builds
    the payload with podman and verifies the package in the pinned Alpine image, so the test
    needs all of them. Without them it is skipped and names what is missing.
    """

    @classmethod
    def setUpClass(cls):
        missing = missing_build_prerequisites()
        if missing:
            raise unittest.SkipTest("the Firefox package build needs " + ", ".join(missing))

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.key = self.root / "publisher-ed25519.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "Ed25519", "-out", str(self.key)],
                       check=True, capture_output=True)

    def build_once(self, name):
        build_dir = self.root / name
        environment = dict(os.environ)
        environment.update({
            "HATOS_FIREFOX_BUILD_DIR": str(build_dir),
            "HATOS_FIREFOX_SIGNING_KEY": str(self.key),
        })
        result = subprocess.run(["bash", str(BUILD_SCRIPT)], cwd=ROOT, env=environment,
                                capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr[-4000:])
        package = sorted((build_dir / "package").glob("*.tar.gz"))
        self.assertEqual(len(package), 1, f"expected one package in {build_dir}/package")
        catalog = build_dir / "catalog" / "hatos-firefox.tar"
        return {"package": package[0].read_bytes(), "catalog": catalog.read_bytes()}

    def test_two_builds_from_one_revision_are_byte_identical(self):
        first = self.build_once("first")
        second = self.build_once("second")

        self.assertEqual(len(first["package"]), len(second["package"]))
        self.assertTrue(first["package"] == second["package"], "the package bytes differ")
        self.assertTrue(first["catalog"] == second["catalog"], "the catalog bytes differ")


if __name__ == "__main__":
    unittest.main()
