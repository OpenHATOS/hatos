"""Hat Rack v1 limits and provenance rules shared by the host publishers.

The values mirror crates/hatos-rack/src/package.rs and docs/hat-rack-format.md. They were
raised for the measured Firefox package (specs/001-firefox-on-hatos, research R14, measured
2026-12-18): 204.8 MiB gzipped, 538.2 MiB decoded and 1,746 entries. Change them in both places.
"""
import unicodedata


MIB = 1024 * 1024
PACKAGE_GZIP_LIMIT = 256 * MIB
DECODED_LIMIT = 768 * MIB
MANIFEST_LIMIT = MIB
TAR_ENTRY_LIMIT = 8192
# Payload files: every tar entry counts, so the manifest takes one entry of the limit.
MAX_PAYLOAD_ENTRIES = TAR_ENTRY_LIMIT - 1
MAX_LICENCE_FILES = 64
ORIGIN_FIELD_LIMITS = {"name": 128, "version": 64, "source": 512}


def valid_text(value, limit):
    return (isinstance(value, str) and value.strip() != "" and len(value.encode()) <= limit
            and not any(unicodedata.category(char) == "Cc" for char in value))


def check_provenance(manifest, payload_paths):
    """Raise ValueError unless origin and licence fields are complete and consistent.

    A first-party package may omit both fields. A third-party package must name its upstream
    and list at least one licence file, and each listed file must be in the payload. A
    third-party origin may record the upstream build date (`built`, Unix seconds).
    """
    origin = manifest.get("origin")
    licence_files = manifest.get("license_files", [])
    if origin is not None:
        kind = origin.get("kind") if isinstance(origin, dict) else None
        if kind == "first-party":
            if any(field in origin for field in (*ORIGIN_FIELD_LIMITS, "built")):
                raise ValueError("first-party origin must not name an upstream")
        elif kind == "third-party":
            if not all(valid_text(origin.get(field), limit)
                       for field, limit in ORIGIN_FIELD_LIMITS.items()):
                raise ValueError("third-party origin needs a name, version and source")
            built = origin.get("built")
            if "built" in origin and not (type(built) is int and 0 < built <= 253_402_300_799):
                raise ValueError("origin build date is out of range")
            if not licence_files:
                raise ValueError("third-party package needs a licence file")
        else:
            raise ValueError("unknown package origin")
    if len(licence_files) > MAX_LICENCE_FILES:
        raise ValueError("too many licence files")
    for path in licence_files:
        if path not in payload_paths:
            raise ValueError(f"licence file is not in the payload: {path}")
