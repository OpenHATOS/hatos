#!/usr/bin/env python3
"""NIST P-256 Hat Rack catalog signatures from a YubiKey PIV slot.

The catalog is signed over `SIGNATURE_PREFIX || catalog.json` with ECDSA and SHA-256, the same
message Ed25519 signs. The signature is the raw 64-byte `r || s` that Hat Rack verifies with the
RustCrypto `p256` crate (`crates/hatos-rack/src/catalog.rs`). The private key never leaves the
token: the slot signs after the PIN is verified, and touch is required if the slot was generated
with `--touch-policy always`.

Commands:
    rack_piv.py public-key --certificate FILE
        print the slot's public key as hex (65 bytes, 04 prefix) for trust.json's
        `p256_public_key`. FILE is a PEM certificate or public key; no device is needed.

scripts/rack-catalog.py calls `sign_catalog` with `--piv-slot`. The signing tool is
`yubico-piv-tool`; the PIN is typed at its prompt and never passed on the command line.
"""
import argparse
from pathlib import Path
import shutil
import subprocess
import sys


SIGNING_SLOTS = ("9a", "9c", "9d", "9e")
TOOL = "yubico-piv-tool"
COMPONENT_BYTES = 32
POINT_BYTES = 65
# SubjectPublicKeyInfo for id-ecPublicKey with prime256v1, followed by the 65-byte point.
P256_SPKI_HEADER = bytes.fromhex("3059301306072a8648ce3d020106082a8648ce3d030107034200")


def piv_sign_command(slot, message, output):
    """The yubico-piv-tool argument list that signs `message` with `slot`, hashing with SHA-256.

    The PIN is not an argument: `verify-pin` prompts for it on the terminal.
    """
    if slot not in SIGNING_SLOTS:
        raise ValueError(f"unsupported PIV slot {slot!r}: use one of {', '.join(SIGNING_SLOTS)}")
    return [TOOL, "-a", "verify-pin", "-a", "sign-data", "-s", slot,
            "-A", "ECCP256", "-H", "SHA256", "-i", str(message), "-o", str(output)]


def _read_length(data, offset):
    first = data[offset]
    if first < 0x80:
        return first, offset + 1
    count = first & 0x7F
    if count not in (1, 2):
        raise ValueError("unsupported DER length")
    body = data[offset + 1:offset + 1 + count]
    if len(body) != count:
        raise ValueError("truncated DER length")
    length = int.from_bytes(body, "big")
    if length < 0x80 or body[0] == 0:
        raise ValueError("non-minimal DER length")
    return length, offset + 1 + count


def _read_integer(data, offset):
    if data[offset] != 0x02:
        raise ValueError("expected a DER INTEGER")
    length, offset = _read_length(data, offset + 1)
    body = data[offset:offset + length]
    if length == 0 or len(body) != length:
        raise ValueError("truncated DER INTEGER")
    if body[0] & 0x80:
        raise ValueError("negative DER INTEGER in a signature")
    if length > 1 and body[0] == 0 and not body[1] & 0x80:
        raise ValueError("non-minimal DER INTEGER")
    value = body.lstrip(b"\x00")
    if not value:
        raise ValueError("zero signature component")
    if len(value) > COMPONENT_BYTES:
        raise ValueError("signature component is longer than 32 bytes")
    return value.rjust(COMPONENT_BYTES, b"\x00"), offset + length


def der_to_raw(der):
    """Convert a DER `SEQUENCE { r INTEGER, s INTEGER }` ECDSA signature to 64 bytes of r || s."""
    try:
        if der[:1] != b"\x30":
            raise ValueError("expected a DER SEQUENCE")
        length, offset = _read_length(der, 1)
        if offset + length != len(der):
            raise ValueError("DER signature has missing or trailing bytes")
        r, offset = _read_integer(der, offset)
        s, offset = _read_integer(der, offset)
        if offset != len(der):
            raise ValueError("DER signature has trailing bytes")
    except IndexError as error:
        raise ValueError("truncated DER signature") from error
    return r + s


def _openssl(args, data=None):
    try:
        return subprocess.run(["openssl", *args], input=data, capture_output=True,
                              check=True).stdout
    except (OSError, subprocess.CalledProcessError) as error:
        raise ValueError(f"openssl {args[0]} failed") from error


def public_key_der(path):
    """The SubjectPublicKeyInfo DER of a PEM certificate or PEM public key."""
    source = Path(path).read_bytes()
    if b"-----BEGIN CERTIFICATE-----" in source:
        source = _openssl(["x509", "-noout", "-pubkey", "-in", str(path)])
    return _openssl(["pkey", "-pubin", "-outform", "DER"], source)


def public_key_hex(path):
    """The slot's public key as 130 hex characters: the 65-byte SEC1 uncompressed point."""
    spki = public_key_der(path)
    if not spki.startswith(P256_SPKI_HEADER) or len(spki) != len(P256_SPKI_HEADER) + POINT_BYTES:
        raise ValueError(f"{path} is not a NIST P-256 public key")
    point = spki[len(P256_SPKI_HEADER):]
    if point[0] != 0x04:
        raise ValueError(f"{path} is not an uncompressed NIST P-256 point")
    return point.hex()


def sign_catalog(slot, certificate, message, directory):
    """Sign `message` (the prefixed catalog bytes) with `slot`; return the raw 64-byte r || s.

    The signature is checked with OpenSSL against `certificate` before it is returned, so a wrong
    slot, a wrong certificate or a hashing mode the token does not use is refused here.
    """
    if shutil.which(TOOL) is None:
        raise ValueError(f"{TOOL} is required to sign with a PIV slot")
    public_key_hex(certificate)
    directory = Path(directory)
    message_path = directory / "message"
    signature_path = directory / "signature.der"
    spki_path = directory / "public-key.der"
    message_path.write_bytes(message)
    signature_path.unlink(missing_ok=True)
    spki_path.write_bytes(public_key_der(certificate))
    try:
        subprocess.run(piv_sign_command(slot, message_path, signature_path), check=True)
    except (OSError, subprocess.CalledProcessError) as error:
        raise ValueError(f"{TOOL} did not sign with slot {slot}") from error
    der = signature_path.read_bytes()
    check = subprocess.run(
        ["openssl", "dgst", "-sha256", "-verify", str(spki_path), "-keyform", "DER",
         "-signature", str(signature_path), str(message_path)],
        capture_output=True, text=True, check=False,
    )
    if check.returncode != 0:
        raise ValueError(
            "the slot's signature does not verify under the certificate: check the slot, "
            "the certificate and that the key is ECCP256")
    return der_to_raw(der)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    public = commands.add_parser("public-key", help="print the slot's public key as hex")
    public.add_argument("--certificate", type=Path, required=True,
                        help="PEM certificate or public key of the slot")
    args = parser.parse_args(argv)
    try:
        print(public_key_hex(args.certificate))
    except (OSError, ValueError) as error:
        parser.exit(1, f"rack_piv: {error}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
