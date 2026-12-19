#!/usr/bin/env python3
"""Write config/firefox/packages.lock for the Firefox ESR payload (research R14, tasks T013).

Run inside the pinned Alpine base image, so that apk resolves against the signed index:

  podman run --rm -v "$PWD/scripts:/gen:ro,Z" docker.io/library/alpine@sha256:9a02d613f3a6d99870f9a9dd74a8cd2fe7cd1e61ff8d0b44381464e26b8b8d0d \
    sh -c 'apk add --no-cache python3 binutils >/dev/null && python3 -I /gen/firefox_lock.py' \
    > config/firefox/packages.lock

The ",Z" on the mount is needed on SELinux hosts (Fedora): without it the container gets
"Permission denied" reading /gen (issue #513). The run takes about a minute and needs network
access, because apk downloads every package to compute its SHA-256.

What it does:
1. Installs firefox-esr and font-dejavu (T079) with --no-scripts into an empty root, so apk
   verifies every package against the signed index and resolves the full dependency closure.
2. For every package, records the exact version, the repository URL it came from, the SHA-256
   of the .apk file (downloaded from that URL) and the licence reported by apk.
3. Records every regular file and symbolic link with its payload path, mode and owning
   package. Directories are created from the file paths.
4. Relocates paths into the payload layout of contracts/commands.md. A symbolic link is
   recorded with the payload file it resolves to, because Hat Rack v1 packages cannot carry
   links (docs/hat-rack-format.md); the build copies that file.
5. Marks runtime=yes for each entry that the Firefox executable does not reach by following
   DT_NEEDED entries from itself and the musl loader. Those are files loaded with dlopen,
   read as data, or unused by it. Each one needs its own explicit entry (data-model.md,
   Supporting file set.loaded_at_run_time).

The statistics go to standard error. The lock goes to standard output.
"""
from __future__ import annotations

from collections import defaultdict
import hashlib
import os
import posixpath
import re
import stat
import subprocess
import sys


ROOT = "/empty"
APK_DIR = "/apks"
# The root packages: Firefox, and the text fonts it renders with (T079). The fonts are data, not
# libraries, so the closure marks them runtime=yes. font-dejavu is the Alpine package the COSMIC
# base also installs; the package carries its own copy so that it never reads the base's fonts.
ROOT_PACKAGES = ("firefox-esr", "font-dejavu")
ARCH = "x86_64"
EXECUTABLE = "usr/lib/firefox-esr/firefox-esr"
# The launcher has no DT_NEEDED entry for the browser engine: it imports dlopen and names
# libxul.so, so the engine is a runtime root (checked with `readelf --dyn-syms` and `strings`).
LIBXUL = "usr/lib/firefox-esr/libxul.so"
INTERPRETER = "lib/ld-musl-x86_64.so.1"
ELF_MAGIC = b"\x7fELF"
MAX_LINK_HOPS = 40
# Hat Rack v1 accepts path components of letters, digits, dots, underscores and hyphens.
PAYLOAD_COMPONENT = re.compile(r"[A-Za-z0-9._-]+")
# Source prefix to payload directory; the first match wins. Firefox's directory stays whole,
# as Alpine ships it. The system library and binary trees fold into lib/ and bin/.
RELOCATIONS = (
    ("usr/lib/firefox-esr/", "firefox-esr/"),
    ("usr/lib/", "lib/"),
    ("lib/", "lib/"),
    ("usr/bin/", "bin/"),
    ("usr/sbin/", "bin/"),
    ("bin/", "bin/"),
    ("sbin/", "bin/"),
    ("usr/libexec/", "libexec/"),
    ("usr/share/", "share/"),
    ("etc/", "etc/"),
)

_NEEDED = re.compile(r"\(NEEDED\)\s+Shared library: \[(?P<name>[^\]]+)\]")
_SONAME = re.compile(r"\(SONAME\)\s+Library soname: \[(?P<name>[^\]]+)\]")
_INFO_VERSION = re.compile(r"^(?P<name>.+)-(?P<version>\d[^-]*-r\d+)$")


class LockError(RuntimeError):
    """The pinned set cannot be turned into one consistent payload."""


def parse_info_versions(text):
    """Parse `apk info -v` lines such as `alsa-lib-1.2.16.1-r0` into sorted (name, version)."""
    packages = []
    for line in text.splitlines():
        line = line.strip()
        if not line:
            continue
        match = _INFO_VERSION.match(line)
        if match is None:
            raise LockError(f"cannot split name and version from {line!r}")
        packages.append((match.group("name"), match.group("version")))
    return sorted(packages)


def parse_policy_url(text, version):
    """Return the HTTP(S) repository URL that `apk policy` lists under the given version.

    The installed database can also be listed (a local path, not a URL); it is skipped.
    """
    lines = [line.strip() for line in text.splitlines()]
    for index, line in enumerate(lines):
        if line != f"{version}:":
            continue
        for source in lines[index + 1:]:
            if source.endswith(":"):
                break
            if source.startswith(("https://", "http://")):
                return source.rstrip("/")
    raise LockError(f"no HTTP repository listed for version {version}")


def parse_licence(text):
    """Return the licence that follows the `license:` heading in `apk info -a` output."""
    lines = [line.strip() for line in text.splitlines()]
    for index, line in enumerate(lines):
        if line.endswith(" license:") and index + 1 < len(lines) and lines[index + 1]:
            return lines[index + 1]
    raise LockError("apk reports no licence for this package")


def parse_file_list(text):
    """Return the paths listed by `apk info -L`, without the heading line."""
    paths = []
    for line in text.splitlines():
        line = line.strip()
        if not line or line.endswith(" contains:"):
            continue
        if line.startswith("/"):
            raise LockError(f"absolute path in a package file list: {line!r}")
        paths.append(line)
    return paths


def parse_readelf_dynamic(text):
    """Return (soname, needed names) from the output of `readelf -d -W`."""
    soname = None
    needed = []
    for line in text.splitlines():
        match = _NEEDED.search(line)
        if match:
            needed.append(match.group("name"))
        match = _SONAME.search(line)
        if match:
            soname = match.group("name")
    return soname, needed


def relocate(source):
    """Return the payload path for a path in the Alpine root."""
    for prefix, destination in RELOCATIONS:
        if source.startswith(prefix):
            return destination + source[len(prefix):]
    raise LockError(f"no payload location for {source!r}")


def link_target(path, target):
    """Return the Alpine-root path a symbolic link at `path` with `target` points to."""
    if os.path.isabs(target):
        return target.lstrip("/")
    return posixpath.normpath(posixpath.join(posixpath.dirname(path), target))


def final_target(path, links):
    """Follow symbolic links from `path` to the entry that is not a link."""
    for _ in range(MAX_LINK_HOPS):
        if path not in links:
            return path
        path = links[path]
    raise LockError(f"symbolic link chain from {path!r} is longer than {MAX_LINK_HOPS}")


def candidates_for(name, soname_index, name_index):
    """Return the entries that can satisfy a DT_NEEDED name, the soname matches first."""
    ordered = list(soname_index.get(name, []))
    for path in name_index.get(name, []):
        if path not in ordered:
            ordered.append(path)
    return ordered


def link_closure(roots, needed_of, final, entries_for):
    """Return every entry reached from the roots by following DT_NEEDED names.

    needed_of maps a regular ELF file to its DT_NEEDED names. final maps an entry to the
    regular file it resolves to. entries_for maps a name to every entry the loader can
    find under it: the soname-named file and any symbolic link with that file name. All of
    them are reached, and so is the regular file each one resolves to.
    """
    reached = set()
    pending = list(roots)
    while pending:
        path = pending.pop()
        if path in reached:
            continue
        reached.add(path)
        resolved = final(path)
        reached.add(resolved)
        for name in needed_of.get(resolved, ()):
            pending.extend(entries_for(name))
    return reached


def fetch(url, destination):
    subprocess.run(["wget", "-q", "-O", destination, url], check=True)


def sha256_of(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def apk(*args):
    result = subprocess.run(["apk", *args], check=True, capture_output=True, text=True)
    return result.stdout


def install_closure():
    """Install firefox-esr and its dependencies into ROOT, without running package scripts."""
    apk("update")
    apk("--root", ROOT, "--initdb", "--keys-dir", "/etc/apk/keys",
        "--repositories-file", "/etc/apk/repositories",
        "add", "--no-scripts", "--no-cache", *ROOT_PACKAGES)
    return parse_info_versions(apk("--root", ROOT, "info", "-v"))


def readelf_dynamic(path):
    result = subprocess.run(["readelf", "-d", "-W", path], check=False, capture_output=True, text=True)
    if result.returncode != 0:
        raise LockError(f"readelf failed on {path}: {result.stderr.strip()}")
    return parse_readelf_dynamic(result.stdout)


def is_elf(path):
    with open(path, "rb") as handle:
        return handle.read(4) == ELF_MAGIC


def collect_entries(packages):
    """Return (records, entries): package records and {source path: (kind, package)}."""
    records = []
    entries = {}
    os.makedirs(APK_DIR, exist_ok=True)
    for name, version in packages:
        url = parse_policy_url(apk("policy", name), version)
        archive = f"{name}-{version}.apk"
        local = os.path.join(APK_DIR, archive)
        fetch(f"{url}/{ARCH}/{archive}", local)
        licence = parse_licence(apk("--root", ROOT, "info", "-a", name))
        records.append((name, version, url, sha256_of(local), licence))
        for path in parse_file_list(apk("--root", ROOT, "info", "-L", name)):
            full = os.path.join(ROOT, path)
            if os.path.islink(full):
                kind = "link"
            elif os.path.isfile(full):
                kind = "file"
            elif os.path.isdir(full):
                continue
            else:
                raise LockError(f"{path} from {name} is neither a file, a link nor a directory")
            if path in entries:
                raise LockError(f"{path} is owned by two packages")
            entries[path] = (kind, name)
    return records, entries


def main():
    packages = install_closure()
    records, entries = collect_entries(packages)
    regular = {path for path, (kind, _) in entries.items() if kind == "file"}

    links = {}
    for path, (kind, _) in entries.items():
        if kind == "link":
            links[path] = link_target(path, os.readlink(os.path.join(ROOT, path)))
    final_of = {}
    dir_links = {}
    for path in links:
        final = final_target(path, links)
        if final in regular:
            final_of[path] = final
        elif os.path.isdir(os.path.join(ROOT, final)):
            # A link to a directory becomes copies of the files under that directory.
            dir_links[path] = final
        else:
            raise LockError(f"symbolic link {path} reaches neither a packaged file nor a directory ({final})")

    needed_of = {}
    soname_index = defaultdict(list)
    name_index = defaultdict(list)
    for path in sorted(regular):
        full = os.path.join(ROOT, path)
        if not is_elf(full):
            continue
        soname, needed = readelf_dynamic(full)
        needed_of[path] = needed
        if soname:
            soname_index[soname].append(path)
        name_index[posixpath.basename(path)].append(path)
    for path in sorted(links):
        name_index[posixpath.basename(path)].append(path)

    def entries_for(name):
        candidates = candidates_for(name, soname_index, name_index)
        if not candidates:
            raise LockError(f"DT_NEEDED {name!r} is provided by no package in the set")
        return candidates

    roots = [EXECUTABLE, LIBXUL, INTERPRETER]
    for root in roots:
        if root not in regular:
            raise LockError(f"runtime root {root} is not in the package set")
    reached = link_closure(roots, needed_of, lambda path: final_of.get(path, path), entries_for)

    lines = []
    owners = {}

    def emit(payload, source, record):
        if payload in owners:
            raise LockError(f"payload path {payload} comes from {owners[payload]} and from {source}")
        owners[payload] = source
        lines.append((payload, record))

    for path, (kind, package) in sorted(entries.items()):
        if path in dir_links:
            continue
        payload = relocate(path)
        runtime = "no" if path in reached else "yes"
        if kind == "file":
            mode = stat.S_IMODE(os.stat(os.path.join(ROOT, path)).st_mode)
            emit(payload, path, f"file {path} {payload} {package} {mode:o} {runtime}")
        else:
            target = relocate(final_of[path])
            emit(payload, path, f"link {path} {payload} {package} {target} {runtime}")

    for link, directory in sorted(dir_links.items()):
        prefix = directory + "/"
        for path, (kind, package) in sorted(entries.items()):
            if not path.startswith(prefix):
                continue
            real = path if kind == "file" else final_of.get(path)
            if real is None:
                raise LockError(f"{path}, under the linked directory {link}, is a link to a directory")
            payload = relocate(link + path[len(directory):])
            mode = stat.S_IMODE(os.stat(os.path.join(ROOT, real)).st_mode)
            runtime = "no" if path in reached or real in reached else "yes"
            owner = entries[real][1]
            emit(payload, path, f"file {real} {payload} {owner} {mode:o} {runtime}")

    write_lock(records, lines)
    report(records, regular, links, dir_links, reached, lines)
    return 0


def write_lock(records, lines):
    out = sys.stdout
    out.write("# packages.lock: Firefox ESR payload for HATOS (research R14, tasks T013).\n")
    out.write("# Generated by scripts/firefox_lock.py inside docker.io/library/alpine@sha256:"
              "9a02d613f3a6d99870f9a9dd74a8cd2fe7cd1e61ff8d0b44381464e26b8b8d0d.\n")
    out.write("# Do not edit by hand; see the header of that script for the command.\n")
    out.write("# Records:\n")
    out.write("#   package NAME VERSION REPOSITORY_URL SHA256_OF_APK LICENCE\n")
    out.write("#   file SOURCE PAYLOAD PACKAGE MODE RUNTIME\n")
    out.write("#   link SOURCE PAYLOAD PACKAGE TARGET RUNTIME"
              "   (TARGET is a regular payload file; the build copies it)\n")
    out.write("# SOURCE is the path in the Alpine root. PAYLOAD is the path under the payload root.\n")
    out.write("# RUNTIME=yes: not reached by following DT_NEEDED from the Firefox launcher,"
              " from libxul.so (which the launcher dlopens) and from the musl loader.\n")
    out.write("# Such an entry is needed only if something loads it at run time (dlopen, data or"
              " an unused package file); it is kept so that the package is complete.\n")
    for name, version, url, digest, licence in records:
        out.write(f"package {name} {version} {url} {digest} {licence}\n")
    for _, line in sorted(lines):
        out.write(line + "\n")


def report(records, regular, links, dir_links, reached, lines):
    def size(path):
        return os.stat(os.path.join(ROOT, path)).st_size

    file_bytes = sum(size(path) for path in regular)
    linked = [path for path in regular if path in reached]
    linked_bytes = sum(size(path) for path in linked)
    bad = [payload for payload, _ in lines
           if not all(PAYLOAD_COMPONENT.fullmatch(part) for part in payload.split("/"))]
    err = sys.stderr.write
    err(f"packages: {len(records)}\n")
    err(f"regular files: {len(regular)}, {file_bytes} bytes\n")
    err(f"symbolic links copied as files: {len(links) - len(dir_links)}\n")
    err(f"links to directories expanded into copies: {len(dir_links)}\n")
    err(f"reached from {EXECUTABLE}, {LIBXUL} and the loader by DT_NEEDED: "
        f"{len(linked)} files, {linked_bytes} bytes\n")
    err(f"runtime=yes regular files: {len(regular) - len(linked)}, {file_bytes - linked_bytes} bytes\n")
    err(f"payload entries (files and links): {len(lines)}\n")
    err(f"payload paths outside the Hat Rack v1 character set: {len(bad)}\n")
    for payload in bad[:20]:
        err(f"  {payload}\n")


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (LockError, subprocess.CalledProcessError) as error:
        sys.stderr.write(f"firefox_lock: {error}\n")
        sys.exit(1)
