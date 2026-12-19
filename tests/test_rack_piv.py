"""Hat Rack catalogs signed by a YubiKey PIV slot, tested without hardware.

The yubico-piv-tool here is a stand-in written for the test: it signs with an OpenSSL key, so
the DER to raw conversion, the argument list and the bundle are exercised end to end.
"""
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest import mock


SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
sys.path.insert(0, str(SCRIPTS))

import rack_piv  # noqa: E402

SIGNATURE_PREFIX = b"HATOS-RACK-CATALOG\0"

# The stand-in tool: it logs its arguments and signs the input file with $PIV_TEST_KEY using
# SHA-256, as the PIV slot does with -H SHA256. It never reads a PIN.
FAKE_TOOL = """#!/bin/sh
printf '%s\\n' "$*" >> "$PIV_TEST_LOG"
input=""
output=""
while [ $# -gt 0 ]; do
    case "$1" in
        -i) input=$2; shift ;;
        -o) output=$2; shift ;;
    esac
    shift
done
[ -n "$input" ] && [ -n "$output" ] || exit 2
exec openssl dgst -sha256 -sign "$PIV_TEST_KEY" -out "$output" "$input"
"""


def der_length(length):
    if length < 0x80:
        return bytes([length])
    body = length.to_bytes((length.bit_length() + 7) // 8, "big")
    return bytes([0x80 | len(body)]) + body


def der_integer(value):
    body = value.to_bytes(max(1, (value.bit_length() + 8) // 8), "big")
    return b"\x02" + der_length(len(body)) + body


def der_signature(r, s):
    body = der_integer(r) + der_integer(s)
    return b"\x30" + der_length(len(body)) + body


def raw_to_der(raw):
    """Re-encode a 64-byte r || s signature as DER, for OpenSSL to check."""
    r = int.from_bytes(raw[:32], "big")
    s = int.from_bytes(raw[32:], "big")
    return der_signature(r, s)


def integer_bytes(body):
    return b"\x02" + der_length(len(body)) + body


def sequence(*parts):
    body = b"".join(parts)
    return b"\x30" + der_length(len(body)) + body


class DerToRawTests(unittest.TestCase):
    def test_pads_each_component_to_32_bytes(self):
        r = 0x80 << 248 | 0x11  # high bit set: DER needs a leading 0x00
        s = 0x05  # short: DER is one byte, raw must be 32
        raw = rack_piv.der_to_raw(der_signature(r, s))
        self.assertEqual(len(raw), 64)
        self.assertEqual(raw[:32], r.to_bytes(32, "big"))
        self.assertEqual(raw[32:], s.to_bytes(32, "big"))

    def test_round_trips_the_largest_components(self):
        r = (1 << 256) - 2
        s = (1 << 255) + 1
        self.assertEqual(
            rack_piv.der_to_raw(raw_to_der(r.to_bytes(32, "big") + s.to_bytes(32, "big"))),
            r.to_bytes(32, "big") + s.to_bytes(32, "big"),
        )

    def test_refuses_malformed_signatures(self):
        valid = der_signature(0x11, 0x22)
        cases = {
            "not a SEQUENCE": b"\x31" + valid[1:],
            "truncated": valid[:-1],
            "trailing bytes": valid + b"\x00",
            "negative component": sequence(integer_bytes(b"\x80\x11"), integer_bytes(b"\x22")),
            "non-minimal component": sequence(integer_bytes(b"\x00\x11"), integer_bytes(b"\x22")),
            "zero component": sequence(integer_bytes(b"\x00"), integer_bytes(b"\x22")),
            "component above 32 bytes": sequence(integer_bytes(b"\x01" + bytes(32)),
                                                 integer_bytes(b"\x22")),
            "non-minimal length": b"\x30\x81" + valid[1:],
            "not an INTEGER": sequence(b"\x04\x01\x11", integer_bytes(b"\x22")),
            "empty": b"",
        }
        for name, der in cases.items():
            with self.subTest(name), self.assertRaises(ValueError):
                rack_piv.der_to_raw(der)


class PublicKeyTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def openssl(self, *args):
        subprocess.run(["openssl", *args], check=True, capture_output=True)

    def test_the_public_key_is_the_65_byte_uncompressed_point(self):
        key = self.root / "key.pem"
        pub = self.root / "pub.pem"
        self.openssl("ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", str(key))
        self.openssl("pkey", "-in", str(key), "-pubout", "-out", str(pub))
        hex_key = rack_piv.public_key_hex(pub)
        self.assertEqual(len(hex_key), 130)
        self.assertTrue(hex_key.startswith("04"))
        self.assertNotEqual(bytes.fromhex(hex_key)[1:33], bytes(32))

    def test_a_certificate_gives_the_same_key_as_its_public_key(self):
        key = self.root / "key.pem"
        pub = self.root / "pub.pem"
        cert = self.root / "cert.pem"
        self.openssl("ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", str(key))
        self.openssl("pkey", "-in", str(key), "-pubout", "-out", str(pub))
        self.openssl("req", "-x509", "-new", "-key", str(key), "-subj", "/CN=test",
                     "-days", "1", "-out", str(cert))
        self.assertEqual(rack_piv.public_key_hex(cert), rack_piv.public_key_hex(pub))

    def test_refuses_a_key_that_is_not_p256(self):
        key = self.root / "ed25519.pem"
        pub = self.root / "ed25519-pub.pem"
        self.openssl("genpkey", "-algorithm", "Ed25519", "-out", str(key))
        self.openssl("pkey", "-in", str(key), "-pubout", "-out", str(pub))
        with self.assertRaises(ValueError) as raised:
            rack_piv.public_key_hex(pub)
        self.assertIn("P-256", str(raised.exception))


    def test_the_public_key_command_prints_the_hex_for_trust_json(self):
        key = self.root / "key.pem"
        pub = self.root / "pub.pem"
        self.openssl("ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", str(key))
        self.openssl("pkey", "-in", str(key), "-pubout", "-out", str(pub))
        result = subprocess.run(
            [sys.executable, str(SCRIPTS / "rack_piv.py"), "public-key", "--certificate", str(pub)],
            capture_output=True, text=True, check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, rack_piv.public_key_hex(pub) + "\n")


class CommandTests(unittest.TestCase):
    def test_the_sign_command_verifies_the_pin_and_signs_with_sha256(self):
        self.assertEqual(
            rack_piv.piv_sign_command("9c", Path("/w/message"), Path("/w/signature.der")),
            ["yubico-piv-tool", "-a", "verify-pin", "-a", "sign-data", "-s", "9c",
             "-A", "ECCP256", "-H", "SHA256", "-i", "/w/message", "-o", "/w/signature.der"],
        )

    def test_the_command_never_carries_a_pin_or_management_key(self):
        command = rack_piv.piv_sign_command("9c", Path("m"), Path("o"))
        self.assertFalse({"-P", "--pin", "-m", "--key"} & set(command))

    def test_refuses_any_slot_other_than_the_signing_slots(self):
        for slot in ("9b", "82", "9x", "", "9C", "9c;rm"):
            with self.subTest(slot=slot), self.assertRaises(ValueError):
                rack_piv.piv_sign_command(slot, Path("m"), Path("o"))


class SigningTests(unittest.TestCase):
    """Sign through the stand-in tool on PATH, so no hardware is needed."""

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        tool = self.bin / "yubico-piv-tool"
        tool.write_text(FAKE_TOOL)
        tool.chmod(0o755)
        self.log = self.root / "arguments.log"
        self.key = self.root / "key.pem"
        self.pub = self.root / "pub.pem"
        self.openssl("ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", str(self.key))
        self.openssl("pkey", "-in", str(self.key), "-pubout", "-out", str(self.pub))
        self.environment = mock.patch.dict(os.environ, {
            "PATH": f"{self.bin}{os.pathsep}{os.environ['PATH']}",
            "PIV_TEST_KEY": str(self.key),
            "PIV_TEST_LOG": str(self.log),
        })
        self.environment.start()
        self.addCleanup(self.environment.stop)

    def openssl(self, *args):
        subprocess.run(["openssl", *args], check=True, capture_output=True)

    def verifies(self, raw, message, public):
        signature = self.root / "check.der"
        signature.write_bytes(raw_to_der(raw))
        message_file = self.root / "check.bin"
        message_file.write_bytes(message)
        result = subprocess.run(
            ["openssl", "dgst", "-sha256", "-verify", str(public), "-signature", str(signature),
             str(message_file)],
            capture_output=True, text=True, check=False,
        )
        return result.returncode == 0

    def test_signs_the_prefixed_catalog_and_returns_raw_r_and_s(self):
        catalog = b'{"schema_version":1}\n'
        raw = rack_piv.sign_catalog("9c", self.pub, SIGNATURE_PREFIX + catalog, self.root)
        self.assertEqual(len(raw), 64)
        self.assertTrue(self.verifies(raw, SIGNATURE_PREFIX + catalog, self.pub))
        self.assertFalse(self.verifies(raw, catalog, self.pub))

    def test_the_tool_is_called_with_the_slot_and_hashing_arguments_only(self):
        rack_piv.sign_catalog("9c", self.pub, SIGNATURE_PREFIX + b"{}", self.root)
        self.assertEqual(
            self.log.read_text().strip(),
            "-a verify-pin -a sign-data -s 9c -A ECCP256 -H SHA256 -i "
            f"{self.root / 'message'} -o {self.root / 'signature.der'}",
        )

    def test_refuses_a_signature_that_does_not_verify_under_the_certificate(self):
        other = self.root / "other.pem"
        self.openssl("ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out",
                     str(self.root / "other-key.pem"))
        self.openssl("pkey", "-in", str(self.root / "other-key.pem"), "-pubout", "-out", str(other))
        with self.assertRaises(ValueError) as raised:
            rack_piv.sign_catalog("9c", other, SIGNATURE_PREFIX + b"{}", self.root)
        self.assertIn("does not verify", str(raised.exception))

    def test_refuses_to_run_without_the_tool(self):
        with mock.patch.dict(os.environ, {"PATH": str(self.root / "empty")}):
            with self.assertRaises(ValueError) as raised:
                rack_piv.sign_catalog("9c", self.pub, SIGNATURE_PREFIX + b"{}", self.root)
        self.assertIn("yubico-piv-tool", str(raised.exception))


class CatalogIntegrationTests(unittest.TestCase):
    """rack-catalog.py builds a bundle signed by the slot; the signature checks under OpenSSL."""

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        tool = self.bin / "yubico-piv-tool"
        tool.write_text(FAKE_TOOL)
        tool.chmod(0o755)
        self.key = self.root / "key.pem"
        self.pub = self.root / "pub.pem"
        subprocess.run(["openssl", "ecparam", "-name", "prime256v1", "-genkey", "-noout",
                        "-out", str(self.key)], check=True, capture_output=True)
        subprocess.run(["openssl", "pkey", "-in", str(self.key), "-pubout", "-out", str(self.pub)],
                       check=True, capture_output=True)
        self.environment = mock.patch.dict(os.environ, {
            "PATH": f"{self.bin}{os.pathsep}{os.environ['PATH']}",
            "PIV_TEST_KEY": str(self.key),
            "PIV_TEST_LOG": str(self.root / "arguments.log"),
        })
        self.environment.start()
        self.addCleanup(self.environment.stop)
        self.package = self.make_package()

    def make_package(self):
        payload = self.root / "payload"
        payload.mkdir()
        ident = b"\x7fELF\x02\x01\x01" + bytes(9)
        header = struct.pack("<16sHHIQQQIHHHHHH", ident, 2, 62, 1,
                             0x400000, 64, 0, 0, 64, 56, 1, 0, 0, 0)
        segment = struct.pack("<IIQQQQQQ", 1, 5, 0, 0x400000, 0, 120, 120, 4096)
        app = payload / "app"
        app.write_bytes(header + segment)
        app.chmod(0o755)
        output = self.root / "app.tar.gz"
        result = subprocess.run(
            [sys.executable, str(SCRIPTS / "rack-pack.py"), "--id", "test-app", "--version", "1.0.0",
             "--base-min", "1", "--base-max", "1", "--licenses", "MIT",
             "--source-revision", "fixture", "--cli", "test-app", "app",
             "--payload", str(payload), "--output", str(output)],
            capture_output=True, text=True, check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        return output

    def catalog(self, *arguments):
        output = self.root / "bundle.tar"
        if output.exists():
            output.unlink()
        return subprocess.run(
            [sys.executable, str(SCRIPTS / "rack-catalog.py"), "--repository", "test",
             "--revision", "1", "--expires-unix", "4102444800", "--output", str(output),
             *arguments, str(self.package)],
            capture_output=True, text=True, check=False,
        ), output

    def members(self, bundle):
        with tarfile.open(bundle) as archive:
            return {name: archive.extractfile(name).read() for name in ("catalog.json", "catalog.sig")}

    def test_a_slot_signed_bundle_verifies_under_openssl(self):
        result, bundle = self.catalog("--piv-slot", "9c", "--piv-certificate", str(self.pub))
        self.assertEqual(result.returncode, 0, result.stderr)
        members = self.members(bundle)
        self.assertEqual(len(members["catalog.sig"]), 64)
        json.loads(members["catalog.json"])
        message = self.root / "message.bin"
        message.write_bytes(SIGNATURE_PREFIX + members["catalog.json"])
        signature = self.root / "catalog.der"
        signature.write_bytes(raw_to_der(members["catalog.sig"]))
        check = subprocess.run(
            ["openssl", "dgst", "-sha256", "-verify", str(self.pub), "-signature",
             str(signature), str(message)],
            capture_output=True, text=True, check=False,
        )
        self.assertEqual(check.returncode, 0, check.stdout + check.stderr)

    def test_a_slot_needs_its_certificate(self):
        result, _ = self.catalog("--piv-slot", "9c")
        self.assertEqual(result.returncode, 1)
        self.assertIn("--piv-certificate", result.stderr)

    def test_the_key_and_a_slot_are_alternatives(self):
        result, _ = self.catalog("--key", str(self.key), "--piv-slot", "9c",
                                 "--piv-certificate", str(self.pub))
        self.assertEqual(result.returncode, 2)

    def test_the_ed25519_key_path_still_needs_a_key(self):
        result, _ = self.catalog()
        self.assertEqual(result.returncode, 2)


if __name__ == "__main__":
    unittest.main()
