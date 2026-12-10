"""Validate Hat Rack producer output through the host CLI."""
import hashlib
import json
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import unittest


SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
PACKER = SCRIPTS / "rack-pack.py"


class RackPackTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.payload = self.root / "payload"
        self.payload.mkdir()
        self.output = self.root / "app.tar.gz"
        self.executable = self.payload / "app"
        ident = b"\x7fELF\x02\x01\x01" + bytes(9)
        header = struct.pack("<16sHHIQQQIHHHHHH", ident, 2, 62, 1,
                             0x400000, 64, 0, 0, 64, 56, 1, 0, 0, 0)
        segment = struct.pack("<IIQQQQQQ", 1, 5, 0, 0x400000, 0,
                              120, 120, 4096)
        self.executable.write_bytes(header + segment)
        self.executable.chmod(0o755)

    def pack(self, *extra):
        return subprocess.run(
            [sys.executable, str(PACKER), "--id", "test-app", "--version", "1.0.0",
             "--base-min", "1", "--base-max", "1", "--licenses", "MIT",
             "--source-revision", "fixture", "--cli", "test-app", "app",
             "--payload", str(self.payload), "--output", str(self.output), *extra],
            capture_output=True, check=False,
        )

    def test_archive_matches_manifest_and_is_reproducible(self):
        result = self.pack("--wayland", "Test App", "app")
        self.assertEqual(result.returncode, 0, result.stderr)
        first = self.output.read_bytes()
        self.executable.touch()
        output_alias = self.root / "output-alias"
        output_alias.symlink_to(self.root, target_is_directory=True)
        result = self.pack("--wayland", "Test App", "app", "--output", str(output_alias / self.output.name))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.output.read_bytes(), first)
        with tarfile.open(self.output, "r:gz") as archive:
            self.assertEqual(archive.getnames(), ["manifest.json", "payload/app"])
            with archive.extractfile("manifest.json") as manifest_file:
                manifest = json.load(manifest_file)
            with archive.extractfile("payload/app") as app_file:
                self.assertEqual(hashlib.file_digest(app_file, "sha256").hexdigest(),
                                 manifest["files"][0]["sha256"])
        self.assertEqual(manifest["entry_points"]["wayland"]["executable"], "app")
        self.assertEqual(manifest["target"], "x86_64-unknown-linux-musl")

    def test_duplicate_launch_name_preserves_existing_archive(self):
        result = self.pack()
        self.assertEqual(result.returncode, 0, result.stderr)
        original = self.output.read_bytes()
        rejected = self.pack("--cli", "test-app", "app")
        self.assertNotEqual(rejected.returncode, 0)
        self.assertIn(b"invalid CLI entries", rejected.stderr)
        self.assertEqual(self.output.read_bytes(), original)

    def test_publication_replaces_output_symlink_without_writing_its_target(self):
        existing = self.root / "existing"
        existing.write_bytes(b"keep this file")
        self.output.symlink_to(existing)

        result = self.pack()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(existing.read_bytes(), b"keep this file")
        self.assertFalse(self.output.is_symlink())
        with tarfile.open(self.output, "r:gz") as archive:
            self.assertEqual(archive.getnames(), ["manifest.json", "payload/app"])

    def test_refuses_wrong_elf_target(self):
        with self.executable.open("r+b") as executable:
            executable.seek(18)
            executable.write(struct.pack("<H", 183))
        result = self.pack()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"expected an x86-64 ELF", result.stderr)
        self.assertFalse(self.output.exists())

    def test_refuses_symlink_in_the_payload(self):
        (self.payload / "alias").symlink_to(self.executable)
        result = self.pack()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"symbolic links are unsupported", result.stderr)
        self.assertFalse(self.output.exists())

    @unittest.skipUnless(shutil.which("openssl"), "OpenSSL is needed to sign the fixture")
    def test_catalog_binds_package_bytes_and_is_reproducible(self):
        result = self.pack()
        self.assertEqual(result.returncode, 0, result.stderr)
        key = self.root / "-publisher-key.pem"
        public = self.root / "public.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "Ed25519", "-out", key], check=True)
        subprocess.run(["openssl", "pkey", "-in", key, "-pubout", "-out", public], check=True)
        output = self.root / "bundle.tar"
        command = [
            sys.executable, str(SCRIPTS / "rack-catalog.py"), "--repository", "test",
            "--revision", "1", "--expires-unix", "1893456000",
            f"--key={key.name}", "--output", str(output), str(self.output),
        ]
        subprocess.run(command, cwd=self.root, check=True)
        first = output.read_bytes()
        subprocess.run(command, cwd=self.root, check=True)
        self.assertEqual(output.read_bytes(), first)

        digest = hashlib.sha256(self.output.read_bytes()).hexdigest()
        with tarfile.open(output, "r:") as bundle:
            name = f"packages/{digest}.tar.gz"
            self.assertEqual(bundle.getnames(), ["catalog.json", "catalog.sig", name])
            with bundle.extractfile(name) as package:
                self.assertEqual(package.read(), self.output.read_bytes())
            with bundle.extractfile("catalog.json") as entry:
                catalog = entry.read()
            with bundle.extractfile("catalog.sig") as entry:
                signature = entry.read()
        self.assertEqual(json.loads(catalog)["releases"][0]["sha256"], digest)
        message_file = self.root / "message"
        message_file.write_bytes(b"HATOS-RACK-CATALOG\0" + catalog)
        signature_file = self.root / "signature"
        signature_file.write_bytes(signature)
        subprocess.run(
            ["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-inkey", public,
             "-in", message_file, "-sigfile", signature_file],
            check=True, capture_output=True,
        )
        rejected = subprocess.run(command + [str(self.output)], cwd=self.root, capture_output=True, check=False)
        self.assertNotEqual(rejected.returncode, 0)
        self.assertIn(b"duplicate release identity", rejected.stderr)
        self.assertEqual(output.read_bytes(), first)


if __name__ == "__main__":
    unittest.main()
