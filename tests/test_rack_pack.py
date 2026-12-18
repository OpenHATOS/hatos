"""Validate Hat Rack producer output through the host CLI."""
import gzip
import hashlib
import io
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

    def write_payload_file(self, relative, size=1):
        path = self.payload / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"x" * size)
        return path

    def read_manifest(self):
        with tarfile.open(self.output, "r:gz") as archive:
            with archive.extractfile("manifest.json") as manifest_file:
                return json.load(manifest_file)

    def test_plus_sign_is_valid_in_payload_names(self):
        self.write_payload_file("lib/libstdc++.so.6")

        result = self.pack()

        self.assertEqual(result.returncode, 0, result.stderr)
        with tarfile.open(self.output, "r:gz") as archive:
            self.assertIn("payload/lib/libstdc++.so.6", archive.getnames())
        paths = {entry["path"] for entry in self.read_manifest()["files"]}
        self.assertIn("lib/libstdc++.so.6", paths)

    def test_accepts_more_than_4095_payload_files(self):
        for index in range(4200):
            self.write_payload_file(f"data/f{index:05d}.txt")

        result = self.pack()

        self.assertEqual(result.returncode, 0, result.stderr)
        with tarfile.open(self.output, "r:gz") as archive:
            self.assertEqual(len(archive.getnames()), 4202)
        self.assertGreater(len(json.dumps(self.read_manifest())), 256 * 1024)

    def test_entry_limit_is_8192_tar_entries_including_the_manifest(self):
        for index in range(8190):
            self.write_payload_file(f"data/f{index:05d}.txt")
        at_limit = self.pack()
        self.assertEqual(at_limit.returncode, 0, at_limit.stderr)

        self.write_payload_file("data/extra.txt")
        over = self.pack()

        self.assertNotEqual(over.returncode, 0)
        self.assertIn(b"payload exceeds format limits", over.stderr)

    def test_refuses_decoded_size_above_768_mib(self):
        with (self.payload / "big.bin").open("wb") as big:
            big.truncate(800 * 1024 * 1024)

        result = self.pack()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"decoded archive exceeds 768 MiB", result.stderr)
        self.assertFalse(self.output.exists())

    def test_first_party_package_has_no_origin_or_licence_fields(self):
        result = self.pack()

        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = self.read_manifest()
        self.assertNotIn("origin", manifest)
        self.assertNotIn("license_files", manifest)

    def test_third_party_package_records_origin_and_licence_file(self):
        self.write_payload_file("share/licenses/packages.spdx")

        result = self.pack(
            "--third-party", "Mozilla Firefox ESR", "153.8.0esr", "alpine firefox-esr 153.8.0-r0",
            "--license-file", "share/licenses/packages.spdx",
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = self.read_manifest()
        self.assertEqual(manifest["origin"], {
            "kind": "third-party", "name": "Mozilla Firefox ESR",
            "version": "153.8.0esr", "source": "alpine firefox-esr 153.8.0-r0",
        })
        self.assertEqual(manifest["license_files"], ["share/licenses/packages.spdx"])

    def test_third_party_package_refuses_missing_licence_file_argument(self):
        result = self.pack("--third-party", "Mozilla Firefox ESR", "153.8.0esr", "alpine")

        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"third-party package needs a licence file", result.stderr)
        self.assertFalse(self.output.exists())

    def test_third_party_package_records_the_upstream_build_date(self):
        self.write_payload_file("share/licenses/packages.spdx")

        result = self.pack(
            "--third-party", "Mozilla Firefox ESR", "153.8.0esr", "alpine firefox-esr 153.8.0-r0",
            "--third-party-built", "1767225600",
            "--license-file", "share/licenses/packages.spdx",
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.read_manifest()["origin"]["built"], 1767225600)

    def test_build_date_needs_a_third_party_origin_and_a_positive_time(self):
        self.write_payload_file("share/licenses/packages.spdx")
        licence = ["--license-file", "share/licenses/packages.spdx"]

        first_party = self.pack("--third-party-built", "1767225600")
        self.assertNotEqual(first_party.returncode, 0)
        self.assertIn(b"build date needs a third-party origin", first_party.stderr)
        for value in ["0", "-1", "253402300800", "2026-01-01"]:
            result = self.pack("--third-party", "Upstream", "1", "archive", "--third-party-built",
                               value, *licence)
            self.assertNotEqual(result.returncode, 0, value)
            self.assertFalse(self.output.exists())

    def test_licence_file_must_be_part_of_the_payload(self):
        result = self.pack(
            "--third-party", "Mozilla Firefox ESR", "153.8.0esr", "alpine",
            "--license-file", "share/licenses/missing.spdx",
        )

        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"licence file is not in the payload", result.stderr)
        self.assertFalse(self.output.exists())

    def test_catalog_refuses_third_party_package_without_licence_record(self):
        manifest = {
            "schema_version": 1, "id": "test-app", "version": "1.0.0", "revision": 0,
            "target": "x86_64-unknown-linux-musl", "base_api": {"min": 1, "max": 1},
            "files": [], "entry_points": {"cli": [{"name": "test-app", "executable": "app"}],
                                          "wayland": None},
            "licenses": "MIT", "source_revision": "fixture",
            "origin": {"kind": "third-party", "name": "Upstream", "version": "1",
                       "source": "fixture"},
        }
        data = (json.dumps(manifest) + "\n").encode()
        package = self.root / "third-party.tar.gz"
        with package.open("wb") as raw:
            with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as compressed:
                with tarfile.open(fileobj=compressed, mode="w", format=tarfile.USTAR_FORMAT) as archive:
                    info = tarfile.TarInfo("manifest.json")
                    info.size = len(data)
                    archive.addfile(info, io.BytesIO(data))
        result = subprocess.run(
            [sys.executable, str(SCRIPTS / "rack-catalog.py"), "--repository", "test",
             "--revision", "1", "--expires-unix", "1893456000", "--key", "missing.pem",
             "--output", str(self.root / "bundle.tar"), str(package)],
            capture_output=True, check=False,
        )

        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"third-party package needs a licence file", result.stderr)


if __name__ == "__main__":
    unittest.main()
