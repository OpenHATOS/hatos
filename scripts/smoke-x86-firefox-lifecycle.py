#!/usr/bin/env python3
"""Install, update, roll back and remove Firefox with Hat Rack in the COSMIC VM, across a base update (specs/001-firefox-on-hatos, T091, T095).

The steps, in two boots of the COSMIC VM on the Rust kernel (KVM and OVMF are needed). Both boots
share one data volume, and the base changes between them:

  boot 1, base generation 1:
    install version A; start Firefox (alive for the alive time); update to version B;
    start; roll back to A; start.
  boot 2, base generation 2 (the base update):
    start (version A still installed); remove Firefox.

Each start checks that Firefox is alive and that the profile written by the first start is still
there (data-model.md Browser profile). Each step checks the installed version that `rack list` reports.
Each base is checked for Firefox files (FR-028) and by the hash of its archive: installing, updating,
rolling back and removing Firefox must not change the base, and the base update must not change the
Rack store (the installed packages and generations on the data volume).

Version B is a repack of the version A payload with `scripts/rack-pack.py`, not a new Alpine build. Its
version string is 153.8.1 and its one changed file is the Firefox default preferences file. It is a
test fixture only: it is never published, and its origin still names the upstream archive of version A.

Outputs, under build/firefox/smoke/:
    <run>/serial-first.log, <run>/serial-second.log   the serial console of each boot
    <run>/server.log       one JSON line per request the test page server received
    <run>/summary.json     every check, its result and the reason; the run's inputs
    vm-<pid>-1/, vm-<pid>-2/   VM artifacts of each boot; the data volume is removed after a passing run

Exit status: 0 every check passed; 1 a check failed or a boot did not finish; 2 bad arguments or missing inputs.

This is a test harness. Its guest probe (config/firefox/smoke/hatos-firefox-smoke.sh, scenario
`lifecycle`) and the data volume contents are not part of any shipped image.
"""
from __future__ import annotations

import argparse
import gzip
import hashlib
import importlib.util
import json
import mmap
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
from collections import namedtuple
from typing import Optional


ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
FIRST_IMAGE = ROOT / "build/x86-cosmic/boot-data-firefox-smoke.efi"
SECOND_IMAGE = ROOT / "build/x86-cosmic/boot-data-firefox-smoke-base2.efi"
BUILD = ROOT / "build/firefox"
CATALOG = BUILD / "catalog/hatos-firefox.tar"
TRUST = BUILD / "catalog/trust.json"
KEY = BUILD / "keys/publisher-ed25519.pem"
PAYLOAD = BUILD / "payload"
RELEASE = BUILD / "release.json"
MANIFEST = BUILD / "manifest.json"
FIXTURE = BUILD / "lifecycle"
OUTPUT = BUILD / "smoke"
DEFAULT_ALIVE = 120  # seconds each start must stay up; the probe's alive time (issue #583)
MAX_ALIVE = 300
PAGE_LOADS_EXPECTED = 4  # the starts: start-a, start-b, start-a-after-rollback, start-after-base

# The two versions of the lifecycle. A is the package of `just build-firefox-package`; B is the test repack.
VERSIONS = {"A": "153.8.0-r0", "B": "153.8.1-r0"}
UPDATE_VERSION = "153.8.1"
PREFERENCES = "firefox-esr/browser/defaults/preferences/hatos.js"
PREFERENCES_NOTE = ("// HATOS lifecycle test fixture (specs/001-firefox-on-hatos T091): version B of the update "
                    "smoke. Not a release; never published.\n")
NEWC_MAGIC = b"070701"
TRAILER = "TRAILER!!!"
HEADER_LENGTH = 110

# The plan (data-model.md Firefox package). `verb` is the Rack command or "start" or "base" (the base
# update, which is a boot); `expect` is the version installed after the step, or "none".
Step = namedtuple("Step", "name verb boot expect")
PLAN = (
    Step("install", "install", 1, "A"),
    Step("start-a", "start", 1, "A"),
    Step("update", "upgrade", 1, "B"),
    Step("start-b", "start", 1, "B"),
    Step("rollback", "rollback", 1, "A"),
    Step("start-a-after-rollback", "start", 1, "A"),
    Step("base-update", "base", 2, "A"),
    Step("start-after-base", "start", 2, "A"),
    Step("remove", "remove", 2, "none"),
)

# One base image before or after its boot: the image file's hash, the hash of its base archive, and the
# Firefox files found in the archive (FR-028).
BaseRecord = namedtuple("BaseRecord", "image_before image_after archive_before archive_after firefox_files")

# The smoke harness's helpers (the page server, the COSMIC boot, the data volume and the base checks).
SMOKE_PATH = SCRIPTS / "smoke-x86-firefox.py"
_spec = importlib.util.spec_from_file_location("smoke_x86_firefox", SMOKE_PATH)
smoke = importlib.util.module_from_spec(_spec)
sys.modules["smoke_x86_firefox"] = smoke
_spec.loader.exec_module(smoke)
Check = smoke.Check

MARKER_LINE = re.compile(r"^FIREFOX LIFECYCLE ([A-Z]+)((?: \S+)*)\s*$", re.MULTILINE)
END_LINE = re.compile(r"^FIREFOX LIFECYCLE END status=([0-9]+)\s*$", re.MULTILINE)


# Guest markers.

def parse_markers(text: str) -> list[tuple[str, dict[str, str]]]:
    """Every lifecycle marker in the serial text, in order, as (kind, fields). Other lines are ignored.

    A field is `key=value`. A token without `=` is not a field and is dropped.
    """
    markers = []
    for kind, rest in MARKER_LINE.findall(text):
        fields = {}
        for token in rest.split():
            key, separator, value = token.partition("=")
            if separator:
                fields[key] = value
        markers.append((kind, fields))
    return markers


def last(markers: list[tuple[str, dict[str, str]]], kind: str, **match: str) -> Optional[dict[str, str]]:
    """The fields of the last marker of `kind` whose fields carry every `match` pair, or None."""
    rows = [fields for found, fields in markers
            if found == kind and all(fields.get(key) == value for key, value in match.items())]
    return rows[-1] if rows else None


# Archives: the base cpio (newc) archive embedded in the EFI image.

def _align4(offset: int) -> int:
    return (offset + 3) & ~3


def cpio_entries(data: bytes) -> list[tuple[str, bytes]]:
    """The (name, content) entries of the newc archive in `data`, up to its trailer.

    The walk starts at a candidate header and follows the entries' lengths, so the magic number inside
    a file's content is not read as a header. A candidate that does not reach the trailer is skipped.
    """
    start = data.find(NEWC_MAGIC)
    while start != -1:
        entries = _walk(data, start)
        if entries is not None:
            return entries
        start = data.find(NEWC_MAGIC, start + 1)
    raise ValueError("no newc archive with a trailer; the base cannot be checked")


def _walk(data: bytes, start: int) -> Optional[list[tuple[str, bytes]]]:
    entries: list[tuple[str, bytes]] = []
    offset = start
    while True:
        # scripts/pack-initramfs.py pads with zero words before the header of a file of a page or more.
        while data[offset:offset + 4] == b"\0\0\0\0":
            offset += 4
        header = data[offset:offset + HEADER_LENGTH]
        if len(header) < HEADER_LENGTH or header[:6] != NEWC_MAGIC:
            return None
        try:
            filesize = int(header[54:62], 16)
            namesize = int(header[94:102], 16)
        except ValueError:
            return None
        name_start = offset + HEADER_LENGTH
        raw_name = data[name_start:name_start + namesize]
        if namesize < 1 or len(raw_name) != namesize or raw_name[-1:] != b"\0":
            return None
        try:
            name = raw_name[:-1].decode("ascii")
        except UnicodeDecodeError:
            return None
        data_start = start + _align4(name_start + namesize - start)
        content = data[data_start:data_start + filesize]
        if len(content) != filesize:
            return None
        if name == TRAILER:
            return entries
        entries.append((name, content))
        offset = start + _align4(data_start + filesize - start)


def archive_digest(entries: list[tuple[str, bytes]]) -> str:
    """The SHA-256 of an archive's entries: each name, its length and its content, in order."""
    digest = hashlib.sha256()
    for name, content in entries:
        digest.update(name.encode("ascii") + b"\0" + str(len(content)).encode() + b"\0" + content)
    return digest.hexdigest()


# The update fixture: version B and its catalog.

def changed_files(a: dict, b: dict) -> list[str]:
    """The paths whose hash, size or mode differs between two package manifests, or that only one has."""
    def table(manifest):
        return {entry["path"]: (entry["sha256"], entry["size"], entry["mode"]) for entry in manifest["files"]}
    left, right = table(a), table(b)
    return sorted(path for path in set(left) | set(right) if left.get(path) != right.get(path))


def fixture_problems(a: dict, b: dict) -> list[str]:
    """Why the update package B is not a fixture of package A, or [] when it is one.

    B must be the same package ID and revision, a different version string, and differ from A in
    exactly one file.
    """
    problems = []
    if a.get("id") != b.get("id"):
        problems.append(f"package id differs: {a.get('id')} and {b.get('id')}")
    if a.get("revision") != b.get("revision"):
        problems.append(f"revision differs: {a.get('revision')} and {b.get('revision')}")
    if a.get("version") == b.get("version"):
        problems.append(f"version is the same ({a.get('version')}); the update needs a new version string")
    changed = changed_files(a, b)
    if len(changed) != 1:
        problems.append(f"expected one changed file, found {len(changed)}: {', '.join(changed)}")
    return problems


def rack_pack_args(manifest: dict, *, built: int, payload: Path, output: Path) -> list[str]:
    """The arguments of `scripts/rack-pack.py` for a package with the fields of `manifest`.

    The same arguments as `scripts/build-firefox-package.sh` passes, so the repacked package is built
    the way the shipped one is. `built` is the upstream build date (origin.built).
    """
    args = [
        "--id", manifest["id"], "--version", manifest["version"], "--revision", str(manifest["revision"]),
        "--base-min", str(manifest["base_api"]["min"]), "--base-max", str(manifest["base_api"]["max"]),
        "--licenses", manifest["licenses"], "--source-revision", manifest["source_revision"],
        "--cli", manifest["cli"]["name"], manifest["cli"]["executable"],
        "--wayland", manifest["wayland"]["name"], manifest["wayland"]["executable"],
        "--third-party", manifest["origin"]["name"], manifest["origin"]["version"],
        manifest["origin"]["source"],
        "--third-party-built", str(built),
    ]
    for path in manifest.get("license_files", []):
        args += ["--license-file", path]
    return args + ["--payload", str(payload), "--output", str(output)]


def read_package_manifest(path: Path) -> dict:
    """The manifest.json of a Hat Rack package, read from its first archive entry."""
    with tarfile.open(path, "r|gz") as archive:
        member = archive.next()
        if member is None or member.name != "manifest.json":
            raise ValueError(f"{path}: the first entry is not manifest.json")
        return json.load(archive.extractfile(member))


# Evaluation.

def evaluate(serials: tuple[str, str], bases: tuple[BaseRecord, BaseRecord], *, expected_alive: int,
             page_requests: Optional[int] = None) -> list[Check]:
    """The checks of the two-boot lifecycle, from the serial text of each boot and the base records.

    Each check is named for the step it covers, so a failure points at the step. `page_requests` is
    the number of requests for the test page the server received, when it is known.
    """
    first_text, second_text = serials
    first, second = parse_markers(first_text), parse_markers(second_text)
    checks: list[Check] = []

    def add(name: str, passed: bool, detail: str) -> None:
        checks.append(Check(name, bool(passed), detail))

    # The bases.
    add("base-firefox-files", not any(base.firefox_files for base in bases),
        "no Firefox file in either base archive" if not any(base.firefox_files for base in bases)
        else "Firefox files in a base: " + "; ".join(", ".join(base.firefox_files) for base in bases))
    add("base-first-unchanged", bases[0].image_before == bases[0].image_after
        and bases[0].archive_before == bases[0].archive_after,
        "the first base image and its archive are unchanged by the first boot")
    add("base-second-unchanged", bases[1].image_before == bases[1].image_after
        and bases[1].archive_before == bases[1].archive_after,
        "the second base image and its archive are unchanged by the second boot")
    add("base-generation-swapped", bases[0].archive_before != bases[1].archive_before,
        "the second base archive differs from the first" if bases[0].archive_before != bases[1].archive_before
        else "the second base archive is the same as the first: the base was not updated")

    base_first = last(first, "BASE")
    add("base-generation-first", base_first is not None and base_first.get("generation") == "1"
        and base_first.get("result") == "pass" and base_first.get("firefox-files") == "0",
        f"first boot base: {base_first}" if base_first else "no base marker in the first boot")
    base_second = last(second, "BASE")
    add("base-generation-second", base_second is not None and base_second.get("generation") == "2"
        and base_second.get("result") == "pass" and base_second.get("firefox-files") == "0",
        f"second boot base: {base_second}" if base_second else "no base marker in the second boot")

    # The Rack steps, in the plan's order.
    def action(step: Step) -> tuple[bool, str]:
        row = last(first if step.boot == 1 else second, "ACTION", step=step.name, verb=step.verb)
        return (row is not None and row.get("status") == "0",
                f"{step.verb} {step.name}: status {row.get('status')}" if row else f"{step.verb} did not run")

    def installed(step: Step) -> tuple[bool, str]:
        markers = first if step.boot == 1 else second
        row = last(markers, "VERSION", step=step.name)
        expected = "none" if step.expect == "none" else VERSIONS[step.expect]
        found = row.get("installed") if row else None
        return found == expected, f"installed after {step.name}: {found} (expected {expected})"

    def started(step: Step) -> tuple[bool, str]:
        markers = first if step.boot == 1 else second
        alive = last(markers, "ALIVE", step=step.name)
        profile = last(markers, "PROFILE", step=step.name)
        ok = (alive is not None and alive.get("after") == f"{expected_alive}s"
              and profile is not None and profile.get("result") == "pass")
        detail = (f"alive after {alive.get('after')}, profile {profile.get('result')}"
                  if alive and profile else "not alive, or the profile was not checked")
        return ok, detail

    # The Rack commands and the starts, in the plan's order. Each check is named for its PLAN step.
    for step in PLAN:
        if step.verb == "start":
            ok, detail = started(step)
            add(step.name, ok, detail)
        elif step.verb == "base":
            row = last(second, "VERSION", step="base-update")
            found = row.get("installed") if row else None
            add(step.name, base_second is not None and base_second.get("generation") == "2"
                and found == VERSIONS[step.expect],
                f"second boot base generation {base_second.get('generation') if base_second else None}; "
                f"installed after the base update: {found} (expected {VERSIONS[step.expect]})")
        else:
            ok, detail = action(step)
            ok_version, detail_version = installed(step)
            extra = ""
            if step.verb == "remove":
                profile = last(second, "PROFILE", step="remove")
                profile_ok = profile is not None and profile.get("result") == "pass"
                ok_version = ok_version and profile_ok
                extra = f"; profile after removal: {profile.get('result') if profile else 'not checked'}"
            add(step.name, ok and ok_version, f"{detail}; {detail_version}{extra}")
    import_a = last(first, "IMPORT", catalog="1")
    add("import-a", import_a is not None and import_a.get("status") == "0",
        "catalog 1 imported" if import_a and import_a.get("status") == "0" else "catalog 1 was not imported")
    import_b = last(first, "IMPORT", catalog="2")
    add("import-b", import_b is not None and import_b.get("status") == "0",
        "catalog 2 imported" if import_b and import_b.get("status") == "0" else "catalog 2 was not imported")

    # The Rack store: the base update must not change it (the packages and generations on the data volume).
    end_first = last(first, "STORE", step="end-of-first-boot")
    start_second = last(second, "STORE", step="start-of-second-boot")
    store_ok = (end_first is not None and start_second is not None
                and end_first.get("digest") not in (None, "", "none")
                and end_first.get("digest") == start_second.get("digest")
                and end_first.get("verify") == "0" and start_second.get("verify") == "0")
    add("store-unchanged-by-base", store_ok,
        f"store digest {end_first.get('digest') if end_first else None} before the base update, "
        f"{start_second.get('digest') if start_second else None} after it; verify "
        f"{end_first.get('verify') if end_first else None} and "
        f"{start_second.get('verify') if start_second else None}")

    if page_requests is not None:
        add("page-requests", page_requests >= PAGE_LOADS_EXPECTED,
            f"requests for the test page: {page_requests}; expected at least {PAGE_LOADS_EXPECTED}")

    for label, text, markers in (("first", first_text, first), ("second", second_text, second)):
        end = last(markers, "END")
        add(f"end-{label}-boot", end is not None and end.get("status") == "0",
            f"probe end status {end.get('status') if end else None}")
        faults = smoke.kernel_faults(text)
        add(f"kernel-{label}-boot", not faults,
            "no kernel exception line" if not faults else f"kernel exception lines: {len(faults)}")
    return checks


def overall(checks: list[Check]) -> bool:
    return all(check.passed for check in checks)


# The host run: the bases, the update fixture, the data volume and the two boots.

def digest(path: Path) -> str:
    return smoke.digest(path)


def base_state(image: Path) -> tuple[str, str, list[str]]:
    """The image's file hash, its base archive hash and the Firefox files in the archive.

    The image is memory-mapped, so a 700 MB EFI file is not read into memory.
    """
    with image.open("rb") as handle:
        image_digest = hashlib.file_digest(handle, "sha256").hexdigest()
        with mmap.mmap(handle.fileno(), 0, access=mmap.ACCESS_READ) as data:
            entries = cpio_entries(data)
    names = [name for name, _ in entries]
    return image_digest, archive_digest(entries), smoke.firefox_files(names)


def build_update_fixture() -> tuple[Path, Path]:
    """Build version B from the payload of version A, and the update catalog (revision 2) that holds A and B.

    The payload is copied, its one file is changed, and rack-pack.py packs it with the arguments of
    the shipped package. `rack upgrade` selects B from the update catalog; A is the release already
    installed. Returns (the update catalog, the package B). Nothing is built with Alpine.
    """
    release = json.loads(RELEASE.read_text())
    manifest_a = json.loads(MANIFEST.read_text())
    package_a = BUILD / release["package"]["file"]
    package_b = FIXTURE / "package" / f"{manifest_a['id']}-{UPDATE_VERSION}-r{manifest_a['revision']}.tar.gz"
    catalog_b = FIXTURE / "catalog/hatos-firefox-update.tar"
    # Rebuilt on every run, never reused. A cached update catalog keeps the digest of the version A it
    # was packed from; after version A is rebuilt, Rack refuses it with "a release identity maps to
    # changed bytes" (the 2026-12-19 run: the fixture of 2026-12-18 held A at e50326..., the installed
    # A was e7b9bef...). Packing takes about a minute.
    package_b.unlink(missing_ok=True)
    catalog_b.unlink(missing_ok=True)
    payload = FIXTURE / "payload"
    shutil.rmtree(payload, ignore_errors=True)
    shutil.copytree(PAYLOAD, payload)
    target = payload / PREFERENCES
    target.write_text(PREFERENCES_NOTE + target.read_text())
    manifest_b = dict(manifest_a, version=UPDATE_VERSION)
    package_b.parent.mkdir(parents=True, exist_ok=True)
    args = rack_pack_args(manifest_b, built=release["built"], payload=payload, output=package_b)
    subprocess.run([sys.executable, str(SCRIPTS / "rack-pack.py"), *args], cwd=ROOT, check=True)
    shutil.rmtree(payload)
    problems = fixture_problems(read_package_manifest(package_a), read_package_manifest(package_b))
    if problems:
        raise RuntimeError("the update package is not a fixture of version A: " + "; ".join(problems))
    catalog_b.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run([sys.executable, str(SCRIPTS / "rack-catalog.py"), "--repository", "hatos",
                    "--revision", "2", "--expires-unix", str(release["catalog"]["expires_unix"]),
                    "--key", str(KEY), "--output", str(catalog_b), str(package_a), str(package_b)],
                   cwd=ROOT, check=True)
    return catalog_b, package_b


def guest_inputs(scratch: Path, url: str, alive: int, token: str, phase: str,
                 catalog_b: Path) -> dict[str, Path]:
    """The data volume's files: guest path to host file. The text files are written into `scratch`."""
    texts = {
        "smoke-url.txt": url,
        "smoke-alive.txt": str(alive),
        "smoke-scenario.txt": "lifecycle",
        "smoke-lifecycle-token.txt": token,
    }
    files = {}
    for name, text in texts.items():
        path = scratch / name
        path.write_text(text + "\n")
        files["/" + name] = path
    files["/hatos-firefox.tar"] = CATALOG
    files["/hatos-firefox-update.tar"] = catalog_b
    files["/trust.json"] = TRUST
    files["/smoke-lifecycle-phase.txt"] = write_phase(scratch / "phase.txt", phase)
    return files


def write_phase(path: Path, phase: str) -> Path:
    path.write_text(phase + "\n")
    return path


def debugfs_writes(files: dict[str, Path]) -> list[str]:
    for path in files.values():
        if any(char.isspace() for char in str(path)):
            raise ValueError(f"path with a space cannot be given to debugfs: {path}")
    return [f"write {path} {guest}" for guest, path in files.items()]


def make_data_volume(disk: Path, files: dict[str, Path], scratch: Path) -> None:
    subprocess.run(smoke.build_volume_command(disk), cwd=ROOT, check=True)
    script = scratch / "debugfs.txt"
    script.write_text("\n".join(debugfs_writes(files)) + "\n")
    subprocess.run(["debugfs", "-w", "-f", str(script), str(disk)], check=True, stdout=subprocess.DEVNULL)


def set_phase(disk: Path, phase_file: Path, scratch: Path) -> None:
    """Replace the phase file on the data volume between the two boots."""
    script = scratch / "debugfs-phase.txt"
    script.write_text(f"rm /smoke-lifecycle-phase.txt\nwrite {phase_file} /smoke-lifecycle-phase.txt\n")
    subprocess.run(["debugfs", "-w", "-f", str(script), str(disk)], check=True, stdout=subprocess.DEVNULL)


def wait_for_end(vm, serial: Path, timeout: float, poll: float = 0.5) -> str:
    """Wait for the lifecycle end marker. Returns 'ended', 'kernel-fault', 'exited' or 'timeout'."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if serial.is_file():
            text = serial.read_text(errors="replace")
            if END_LINE.search(text):
                return "ended"
            if smoke.kernel_faults(text):
                return "kernel-fault"
        if vm.poll() is not None:
            return "exited"
        time.sleep(poll)
    return "timeout"


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--alive", type=int, default=DEFAULT_ALIVE,
                        help=f"seconds each start must stay up (1 to {MAX_ALIVE})")
    # 7200 s per boot: boot 1 imports and installs catalog 1 and then imports and upgrades to catalog 2.
    # On 2026-12-18 the probe's import, install and verify alone took 1500 to 2300 guest seconds at host
    # load 20 to 40 (issue #567). A 600 s or 900 s budget ended boots during the first install (#564).
    parser.add_argument("--timeout", type=float, default=7200.0, help="seconds to wait for each boot to end")
    args = parser.parse_args(argv)
    if not 1 <= args.alive <= MAX_ALIVE:
        parser.error(f"--alive must be between 1 and {MAX_ALIVE} seconds")
    if args.timeout <= 0:
        parser.error("--timeout must be positive")
    return args


def run_name(when: float) -> str:
    return smoke.run_name(when, "lifecycle")


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    required = {
        "image": (FIRST_IMAGE, "just build-firefox-smoke-image"),
        "second base image": (SECOND_IMAGE, "just build-firefox-smoke-base-image"),
        "catalog": (CATALOG, "just build-firefox-package"),
        "trust file": (TRUST, "just build-firefox-package"),
        "release record": (RELEASE, "just build-firefox-package"),
    }
    for label, (path, recipe) in required.items():
        if not path.is_file():
            print(f"smoke-x86-firefox-lifecycle: the {label} {path} is missing: run {recipe}", file=sys.stderr)
            return 2
    os.chdir(ROOT)  # QEMU's QMP socket path must stay short and relative.
    started = time.time()
    run = run_name(started)
    run_dir = OUTPUT / run
    run_dir.mkdir(parents=True, exist_ok=False)
    directory_first = Path("build/firefox/smoke") / f"vm-{os.getpid()}-1"
    directory_second = Path("build/firefox/smoke") / f"vm-{os.getpid()}-2"
    # Each boot has its own scratch directory: boot() creates the ESP and the QMP socket there exclusively.
    scratch_first = directory_first / "scratch"
    scratch_second = directory_second / "scratch"
    scratch_first.mkdir(parents=True)
    scratch_second.mkdir(parents=True)
    disk = directory_first / "data.ext4"
    catalog_b, package_b = build_update_fixture()
    package_a = BUILD / json.loads(RELEASE.read_text())["package"]["file"]
    base_before = (base_state(FIRST_IMAGE), base_state(SECOND_IMAGE))
    token = os.urandom(16).hex()
    outcomes = ["not-run", "not-run"]
    serials = ["", ""]
    with smoke.PageServer() as server, tempfile.TemporaryDirectory(dir=scratch_first) as inputs:
        files = guest_inputs(Path(inputs), server.guest_url, args.alive, token, "first", catalog_b)
        make_data_volume(disk, files, Path(inputs))
        boot = smoke.load_desktop_boot()
        for index, (image, directory, scratch) in enumerate(((FIRST_IMAGE, directory_first, scratch_first),
                                                              (SECOND_IMAGE, directory_second, scratch_second))):
            if index == 1:
                # The second boot is the base update: same data volume, phase `second`.
                set_phase(disk, write_phase(Path(inputs) / "phase-second.txt", "second"), Path(inputs))
            vm = boot(directory, scratch, graphical=False, kernel=image, cosmic=True,
                      data_disk=disk, network=True)
            try:
                outcomes[index] = wait_for_end(vm, directory / "serial.log", args.timeout)
                time.sleep(1)  # Let the last request reach the server log.
            finally:
                smoke.stop(vm)
            serials[index] = (directory / "serial.log").read_text(errors="replace") \
                if (directory / "serial.log").is_file() else ""
            if outcomes[index] != "ended":
                break
        requests = server.paths()
        log = server.entries()
    base_after = (base_state(FIRST_IMAGE), base_state(SECOND_IMAGE))
    bases = tuple(
        BaseRecord(image_before=before[0], image_after=after[0], archive_before=before[1],
                   archive_after=after[1], firefox_files=before[2])
        for before, after in zip(base_before, base_after))
    page_requests = sum(1 for path in requests if smoke.urlsplit(path).path in ("", "/"))
    checks = evaluate((serials[0], serials[1]), bases, expected_alive=args.alive, page_requests=page_requests)
    passed = overall(checks) and outcomes == ["ended", "ended"]
    (run_dir / "serial-first.log").write_text(serials[0], encoding="utf-8")
    (run_dir / "serial-second.log").write_text(serials[1], encoding="utf-8")
    (run_dir / "server.log").write_text("".join(json.dumps(entry) + "\n" for entry in log), encoding="utf-8")
    summary = {
        "run": run,
        "scenario": "lifecycle",
        "alive_seconds": args.alive,
        "boot_outcomes": outcomes,
        "wall_seconds": round(time.time() - started, 1),
        "images": {"first": smoke.relative(FIRST_IMAGE), "second": smoke.relative(SECOND_IMAGE),
                   "first_sha256": digest(FIRST_IMAGE), "second_sha256": digest(SECOND_IMAGE)},
        "catalog_a_sha256": digest(CATALOG),
        "catalog_update_sha256": digest(catalog_b),
        "package_a": smoke.relative(package_a),
        "package_a_sha256": digest(package_a),
        "package_b": smoke.relative(package_b),
        "package_b_sha256": digest(package_b),
        "package_b_changed_files": changed_files(read_package_manifest(package_a),
                                                 read_package_manifest(package_b)),
        "bases": [record._asdict() for record in bases],
        "page_requests": page_requests,
        "checks": [check._asdict() for check in checks],
        "passed": passed,
    }
    (run_dir / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    for check in checks:
        print(f"{'PASS' if check.passed else 'FAIL'}: {check.name}: {check.detail}")
    print(f"boot outcomes {outcomes}; page requests {page_requests}; summary {smoke.relative(run_dir / 'summary.json')}")
    if passed:
        print("PASS: Firefox installed, updated, rolled back, survived a base update and was removed in the COSMIC VM; "
              "the profile was intact after each step and the base was unchanged by Firefox")
        disk.unlink(missing_ok=True)
        return 0
    print("FAIL: the Firefox lifecycle smoke did not pass; the data volume is kept for inspection:",
          smoke.relative(disk), file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
