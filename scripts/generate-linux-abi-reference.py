#!/usr/bin/env python3
"""Generate and verify the pinned Linux arm64 ABI reference and support matrix.

The default Linux source input points at the repository's ``linux/`` submodule
and resolves ``config/qemu-pi3.config`` out-of-tree via ``make allnoconfig``.
Override the Linux source via ``--linux-src`` or ``HATOS_LINUX_SRC`` so
worktrees can read an external clean Linux tree read-only without duplicating
``linux/``.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile
from typing import Any

DEFAULT_PROBE_C = (
    Path(__file__).resolve().parent.parent / "tests" / "linux-abi-uapi-probe.c"
)

VALID_STATUSES = frozenset(
    {
        "verified",
        "pending-test",
        "rust-gap",
        "unreviewed",
        "reference-disabled",
        "reference-enosys",
        "out-of-scope",
    }
)

REQUIRED_INTERFACE_GROUPS = (
    "procfs",
    "sysfs",
    "device_ioctls",
    "sockets_netlink",
    "auxv_vdso",
    "optional_and_compat",
)

FORBIDDEN_CONFIG_PREFIXES = (
    "CONFIG_INITRAMFS_SOURCE",
    "CONFIG_LOCALVERSION",
)


def sha256_file(path: Path) -> str:
    """Return lowercase hex SHA-256 of a file."""
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def default_arm64_cc(override: str | None = None) -> str:
    """Select the AArch64 C compiler: explicit override, native on arm64, else cross."""
    if override:
        return override
    env_cc = os.environ.get("HATOS_ARM64_CC", "").strip()
    if env_cc:
        return env_cc
    machine = platform.machine().lower()
    if machine in {"aarch64", "arm64"}:
        for candidate in ("cc", "gcc"):
            if shutil.which(candidate):
                return candidate
        return "cc"
    return "aarch64-linux-gnu-gcc"


def run_cmd(cmd: list[str], cwd: Path | None = None) -> str:
    """Run a subprocess and return stripped stdout, raising RuntimeError on failure."""
    res = subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        text=True,
        capture_output=True,
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(
            f"command failed ({res.returncode}): {' '.join(cmd)}\n{res.stderr.strip()}"
        )
    return res.stdout.strip()


def read_expected_gitlink(repo_root: Path, submodule: str = "linux") -> str:
    """Derive the pinned submodule commit SHA from the repository gitlink."""
    out = run_cmd(["git", "-C", str(repo_root), "ls-tree", "HEAD", submodule])
    # Format: "160000 commit <sha>\tlinux"
    m = re.match(r"^\d+\s+commit\s+([0-9a-f]{40})\s+", out)
    if not m:
        raise RuntimeError(
            f"could not derive gitlink commit for '{submodule}' from git ls-tree: {out!r}"
        )
    return m.group(1)


def parse_linux_makefile_version(makefile_path: Path) -> dict[str, Any]:
    """Parse VERSION, PATCHLEVEL, SUBLEVEL, EXTRAVERSION, NAME from Linux Makefile."""
    fields: dict[str, str] = {}
    for line in makefile_path.read_text(encoding="utf-8", errors="replace").splitlines():
        m = re.match(r"^(VERSION|PATCHLEVEL|SUBLEVEL|EXTRAVERSION|NAME)\s*=\s*(.*)$", line)
        if m:
            fields[m.group(1)] = m.group(2).strip()
        if len(fields) == 5:
            break
    for req in ("VERSION", "PATCHLEVEL", "SUBLEVEL"):
        if req not in fields:
            raise RuntimeError(f"missing {req} in {makefile_path}")
    version_str = f"{fields['VERSION']}.{fields['PATCHLEVEL']}.{fields['SUBLEVEL']}{fields.get('EXTRAVERSION', '')}"
    return {
        "version": version_str,
        "name": fields.get("NAME", ""),
    }


def verify_linux_source(
    linux_src: Path,
    expected_gitlink: str,
    allow_head_mismatch: bool = False,
) -> dict[str, Any]:
    """Verify Linux source HEAD against the pinned gitlink and inspect exact tag."""
    if not linux_src.is_dir():
        raise RuntimeError(f"Linux source directory not found: {linux_src}")
    head_sha = run_cmd(["git", "-C", str(linux_src), "rev-parse", "HEAD"])
    dirty = run_cmd(["git", "-C", str(linux_src), "status", "--porcelain"])
    if dirty:
        raise RuntimeError(
            "Linux source working tree is dirty; refusing to generate pinned ABI reference"
        )
    matches_gitlink = head_sha == expected_gitlink
    if not matches_gitlink and not allow_head_mismatch:
        raise RuntimeError(
            f"Linux HEAD {head_sha} does not match repository gitlink {expected_gitlink} "
            "(pass --allow-head-mismatch for version-bump delta review)"
        )
    tag_res = subprocess.run(
        ["git", "-C", str(linux_src), "describe", "--exact-match", "--tags", "HEAD"],
        text=True,
        capture_output=True,
        check=False,
    )
    if tag_res.returncode == 0:
        exact_tag: str | None = tag_res.stdout.strip()
        tag_status = "verified"
    else:
        exact_tag = None
        tag_status = "unavailable"

    mk = parse_linux_makefile_version(linux_src / "Makefile")
    return {
        "expected_gitlink_commit": expected_gitlink,
        "observed_commit": head_sha,
        "matches_gitlink": matches_gitlink,
        "exact_tag": exact_tag,
        "tag_status": tag_status,
        "makefile_version": mk["version"],
        "makefile_name": mk["name"],
    }


def parse_makefile_syscalls(makefile_path: Path) -> dict[str, list[str]]:
    """Parse arch/arm64/kernel/Makefile.syscalls for syscall_abis_64 and syscall_abis_32."""
    abis_64: list[str] = ["common", "64"]
    abis_32: list[str] = ["common", "32"]
    for raw in makefile_path.read_text(encoding="utf-8").splitlines():
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        m64 = re.match(r"^syscall_abis_64\s*\+=\s*(.*)$", line)
        if m64:
            for tok in m64.group(1).split():
                if tok not in abis_64:
                    abis_64.append(tok)
        m32 = re.match(r"^syscall_abis_32\s*\+=\s*(.*)$", line)
        if m32:
            for tok in m32.group(1).split():
                if tok not in abis_32:
                    abis_32.append(tok)
    return {"abis_64": abis_64, "abis_32": abis_32}


def parse_syscall_table(
    tbl_path: Path, accepted_abis: list[str]
) -> dict[str, Any]:
    """Parse syscall_64.tbl using upstream syscallhdr.sh/syscalltbl.sh filter rules."""
    accepted_set = set(accepted_abis)
    native: list[dict[str, Any]] = []
    skipped_tags: dict[str, int] = {}
    seen_nrs: set[int] = set()

    for lineno, raw in enumerate(
        tbl_path.read_text(encoding="utf-8").splitlines(), start=1
    ):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split()
        if len(parts) < 3:
            raise RuntimeError(f"{tbl_path}:{lineno}: malformed syscall row: {raw!r}")
        try:
            nr = int(parts[0], 0)
        except ValueError as exc:
            raise RuntimeError(
                f"{tbl_path}:{lineno}: non-numeric syscall number {parts[0]!r}"
            ) from exc
        abi = parts[1]
        name = parts[2]
        native_entry = parts[3] if len(parts) >= 4 else "-"
        compat_entry = parts[4] if len(parts) >= 5 else "-"

        if abi not in accepted_set:
            skipped_tags[abi] = skipped_tags.get(abi, 0) + 1
            continue

        if nr in seen_nrs:
            raise RuntimeError(f"{tbl_path}:{lineno}: duplicate accepted nr {nr}")
        seen_nrs.add(nr)
        native.append(
            {
                "nr": nr,
                "abi": abi,
                "name": name,
                "native_entry": native_entry,
                "compat_entry": None if compat_entry == "-" else compat_entry,
                "reference_enosys": native_entry == "sys_ni_syscall",
            }
        )

    native.sort(key=lambda r: r["nr"])
    max_nr = native[-1]["nr"] if native else -1
    gaps: list[dict[str, int]] = []
    gap_start: int | None = None
    for n in range(max_nr + 1):
        if n not in seen_nrs:
            if gap_start is None:
                gap_start = n
        elif gap_start is not None:
            gaps.append({"start": gap_start, "end": n - 1, "count": n - gap_start})
            gap_start = None
    if gap_start is not None:
        gaps.append({"start": gap_start, "end": max_nr, "count": max_nr + 1 - gap_start})

    return {
        "accepted_abis": list(accepted_abis),
        "native": native,
        "native_count": len(native),
        "nr_syscalls": max_nr + 1,
        "skipped_tag_counts": dict(sorted(skipped_tags.items())),
        "unassigned_gaps": gaps,
        "unassigned_count": sum(g["count"] for g in gaps),
    }


def count_compat32_syscalls(tbl_32_path: Path) -> int:
    """Count non-comment entries in arch/arm64/tools/syscall_32.tbl."""
    count = 0
    for raw in tbl_32_path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if line and not line.startswith("#"):
            count += 1
    return count


def parse_kconfig(config_path: Path) -> dict[str, str]:
    """Parse a Linux .config file into {CONFIG_SYMBOL: value}."""
    values: dict[str, str] = {}
    for raw in config_path.read_text(encoding="utf-8", errors="replace").splitlines():
        line = raw.strip()
        if not line:
            continue
        m_unset = re.match(r"^#\s+(CONFIG_[A-Za-z0-9_]+)\s+is not set$", line)
        if m_unset:
            values[m_unset.group(1)] = "n"
            continue
        if line.startswith("#"):
            continue
        m_set = re.match(r"^(CONFIG_[A-Za-z0-9_]+)=(.*)$", line)
        if m_set:
            key, val = m_set.group(1), m_set.group(2).strip()
            if len(val) >= 2 and val.startswith('"') and val.endswith('"'):
                val = val[1:-1]
            values[key] = val
    return values


def extract_config_provenance(
    fragment_path: Path,
    config_path: Path,
    curated_symbols: list[str],
) -> dict[str, Any]:
    """Record fragment SHA-256 and explicitly curated effective CONFIG_* values."""
    if not fragment_path.is_file():
        raise RuntimeError(f"Config fragment not found: {fragment_path}")
    if not config_path.is_file():
        raise RuntimeError(f"Resolved Linux .config not found: {config_path}")

    parsed = parse_kconfig(config_path)
    effective: dict[str, str] = {}
    for sym in sorted(set(curated_symbols)):
        if sym.startswith(FORBIDDEN_CONFIG_PREFIXES):
            raise RuntimeError(f"Refusing to record path/localversion symbol: {sym}")
        effective[sym] = parsed.get(sym, "absent")

    return {
        "fragment_path": "config/qemu-pi3.config",
        "fragment_sha256": sha256_file(fragment_path),
        "effective_config": effective,
    }


def resolve_kconfig(
    linux_src: Path, fragment_path: Path, cc_cmd: str, work_dir: Path
) -> Path:
    """Resolve the canonical HATOS fragment out-of-tree via KCONFIG_ALLCONFIG allnoconfig."""
    if not fragment_path.is_file():
        raise RuntimeError(f"Config fragment not found: {fragment_path}")
    obj_dir = work_dir / "obj"
    obj_dir.mkdir(parents=True, exist_ok=True)
    run_cmd(
        [
            "make",
            "-s",
            "-C",
            str(linux_src),
            "ARCH=arm64",
            f"CC={cc_cmd}",
            f"O={obj_dir}",
            f"KCONFIG_ALLCONFIG={fragment_path}",
            "allnoconfig",
        ]
    )
    return obj_dir / ".config"


def install_uapi_headers(linux_src: Path, work_dir: Path) -> Path:
    """Export arm64 UAPI headers into a private temporary directory."""
    obj_dir = work_dir / "obj"
    hdr_dir = work_dir / "hdr"
    obj_dir.mkdir(parents=True, exist_ok=True)
    hdr_dir.mkdir(parents=True, exist_ok=True)
    run_cmd(
        [
            "make",
            "-s",
            "-C",
            str(linux_src),
            "ARCH=arm64",
            f"O={obj_dir}",
            f"INSTALL_HDR_PATH={hdr_dir}",
            "headers_install",
        ]
    )
    return hdr_dir / "include"


def parse_asm_offsets(asm_text: str) -> dict[str, int]:
    """Parse ->KEY VALUE markers from compiled -S assembly output."""
    out: dict[str, int] = {}
    # Match both raw '->KEY 123' and escaped '\n->KEY 123\n' in .ascii directives.
    for m in re.finditer(r"->\s*([A-Z0-9_]+)\s+(-?\d+)", asm_text):
        key = m.group(1)
        val = int(m.group(2), 10)
        out[key] = val
    return out


def compile_uapi_probe(
    hdr_include_dir: Path,
    cc_cmd: str,
    work_dir: Path,
    probe_c_path: Path = DEFAULT_PROBE_C,
) -> dict[str, dict[str, int]]:
    """Compile the arm64 UAPI probe with -S and extract struct layouts and constants."""
    shim_dir = work_dir / "shim"
    (shim_dir / "sys").mkdir(parents=True, exist_ok=True)
    # Minimal freestanding C shims for bare cross-compilers without target libc headers.
    (shim_dir / "stdint.h").write_text(
        "#pragma once\n"
        "typedef __INT8_TYPE__ int8_t;\n"
        "typedef __INT16_TYPE__ int16_t;\n"
        "typedef __INT32_TYPE__ int32_t;\n"
        "typedef __INT64_TYPE__ int64_t;\n"
        "typedef __UINT8_TYPE__ uint8_t;\n"
        "typedef __UINT16_TYPE__ uint16_t;\n"
        "typedef __UINT32_TYPE__ uint32_t;\n"
        "typedef __UINT64_TYPE__ uint64_t;\n",
        encoding="utf-8",
    )
    (shim_dir / "sys" / "types.h").write_text(
        "#pragma once\n#include <stdint.h>\n", encoding="utf-8"
    )
    (shim_dir / "sys" / "time.h").write_text(
        "#pragma once\n"
        "#include <linux/time.h>\n"
        "struct timeval { long tv_sec; long tv_usec; };\n",
        encoding="utf-8",
    )
    (shim_dir / "sys" / "ioctl.h").write_text(
        "#pragma once\n#include <linux/ioctl.h>\n", encoding="utf-8"
    )

    c_path = work_dir / "uapi_probe.c"
    s_path = work_dir / "uapi_probe.s"
    c_path.write_text(probe_c_path.read_text(encoding="utf-8"), encoding="utf-8")
    run_cmd(
        [
            cc_cmd,
            "-S",
            "-O2",
            "-ffreestanding",
            "-Wall",
            "-Werror",
            "-I",
            str(hdr_include_dir),
            "-isystem",
            str(shim_dir),
            "-o",
            str(s_path),
            str(c_path),
        ]
    )
    raw = parse_asm_offsets(s_path.read_text(encoding="utf-8"))
    if not raw:
        raise RuntimeError(f"No UAPI markers extracted from {s_path}")

    structs: dict[str, int] = {}
    constants: dict[str, int] = {}
    for k, v in sorted(raw.items()):
        if k.startswith("CONST_"):
            constants[k[len("CONST_") :]] = v
        else:
            structs[k] = v
    return {"structs": structs, "constants": constants}


def parse_vdso_lds(vdso_lds_path: Path) -> dict[str, Any]:
    """Extract version node and exported global symbols from arm64 vdso.lds.S."""
    text = vdso_lds_path.read_text(encoding="utf-8")
    m_ver = re.search(
        r"VERSION\s*\{\s*([A-Za-z0-9_.]+)\s*\{\s*global:\s*(.*?)local:\s*\*\s*;",
        text,
        re.DOTALL,
    )
    if not m_ver:
        raise RuntimeError(f"Could not parse VERSION block in {vdso_lds_path}")
    version = m_ver.group(1).strip()
    syms = [
        s.strip()
        for s in m_ver.group(2).split(";")
        if s.strip() and not s.strip().startswith("/*")
    ]
    return {"version": version, "symbols": syms}


def extract_rust_syscall_dispatch(
    abi_rs_path: Path, dispatch_rs_path: Path
) -> dict[str, Any]:
    """Extract deterministic Rust syscall dispatch state from abi.rs and syscall/mod.rs."""
    abi_text = abi_rs_path.read_text(encoding="utf-8")
    nr_match = re.search(
        r"pub\s+mod\s+nr\s*\{(.*?)\n\}", abi_text, re.DOTALL
    )
    if not nr_match:
        raise RuntimeError(f"Could not find pub mod nr in {abi_rs_path}")
    nr_constants: dict[int, str] = {}
    for m in re.finditer(
        r"pub\s+const\s+([A-Z0-9_]+)\s*:\s*u64\s*=\s*(\d+)\s*;",
        nr_match.group(1),
    ):
        nr_constants[int(m.group(2))] = m.group(1)

    disp_text = dispatch_rs_path.read_text(encoding="utf-8")
    arm_states: dict[str, str] = {}

    # Direct pre-match checks in dispatch(): EXECVE, RT_SIGRETURN
    for m in re.finditer(r"syscall_nr\s*==\s*nr::([A-Z0-9_]+)", disp_text):
        arm_states[m.group(1)] = "dispatched"

    m_match = re.search(
        r"let\s+ret\s*=\s*match\s+syscall_nr\s*\{(.*?)^\s*_\s*=>\s*-errno::ENOSYS",
        disp_text,
        re.DOTALL | re.MULTILINE,
    )
    if not m_match:
        raise RuntimeError(f"Could not find match syscall_nr in {dispatch_rs_path}")

    body = m_match.group(1)
    # Parse each match arm; block arms ({ ... }) do not require a trailing comma.
    arm_re = re.compile(
        r"((?:nr::[A-Z0-9_]+(?:\s*\|\s*)?)+)\s*=>\s*(\{.*?\}|[^,]+),?",
        re.DOTALL,
    )
    for m in arm_re.finditer(body):
        pat = m.group(1)
        rhs = re.sub(r"\s+", " ", m.group(2)).strip()
        names = re.findall(r"nr::([A-Z0-9_]+)", pat)
        if rhs in ("-errno::ENOSYS", "{ -errno::ENOSYS }"):
            state = "explicit_enosys"
        elif rhs in ("0", "{ 0 }"):
            state = "stub_zero"
        else:
            state = "dispatched"
        for name in names:
            arm_states[name] = state

    by_nr: dict[int, dict[str, str]] = {}
    for nr, const_name in sorted(nr_constants.items()):
        by_nr[nr] = {
            "abi_const": const_name,
            "dispatch_state": arm_states.get(const_name, "unmapped"),
        }

    return {
        "abi_rs_sha256": sha256_file(abi_rs_path),
        "dispatch_rs_sha256": sha256_file(dispatch_rs_path),
        "by_nr": by_nr,
    }


def _compile_rule_matchers(support_data: dict[str, Any]) -> list[dict[str, Any]]:
    compiled = []
    for rule in support_data.get("syscall_rules", []):
        compiled.append(
            {
                **rule,
                "_regex": re.compile(rule["pattern"]),
            }
        )
    return compiled


def merge_support_matrix(
    parsed_table: dict[str, Any],
    effective_config: dict[str, str],
    rust_dispatch: dict[str, Any],
    support_data: dict[str, Any],
) -> dict[str, Any]:
    """Merge extracted native syscalls with curated support/evidence/tracking."""
    overrides: dict[str, dict[str, Any]] = support_data.get("syscall_overrides", {})
    rules = _compile_rule_matchers(support_data)
    default_rule = support_data["default_syscall_rule"]
    deliberate_absent = set(support_data.get("deliberate_absent_config_gates", []))
    dispatch_by_nr = rust_dispatch["by_nr"]

    merged_syscalls: list[dict[str, Any]] = []
    status_counts: dict[str, int] = {s: 0 for s in sorted(VALID_STATUSES)}

    for entry in parsed_table["native"]:
        nr = entry["nr"]
        name = entry["name"]
        disp = dispatch_by_nr.get(
            nr, {"abi_const": None, "dispatch_state": "unmapped"}
        )
        disp_state = disp["dispatch_state"]

        rec: dict[str, Any] = {
            "nr": nr,
            "abi": entry["abi"],
            "name": name,
            "native_entry": entry["native_entry"],
            "rust_dispatch": disp_state,
        }
        if disp["abi_const"]:
            rec["rust_abi_const"] = disp["abi_const"]

        if entry["reference_enosys"]:
            rec["status"] = "reference-enosys"
            rec["config_availability"] = "unaudited"
            rec["tracking_issues"] = []
            rec["notes"] = "Upstream arm64 table maps slot to sys_ni_syscall."
        else:
            is_override = name in overrides
            matched: dict[str, Any] | None = overrides.get(name)
            if matched is None:
                for rule in rules:
                    if rule["_regex"].fullmatch(name):
                        matched = rule
                        break
            if matched is None:
                matched = default_rule

            gate = matched.get("config_gate")
            gate_source = matched.get("gate_source")
            if gate:
                rec["config_gate"] = gate
                if gate_source:
                    rec["gate_source"] = gate_source
                gate_val = effective_config.get(gate, "absent")
                if gate_val == "y":
                    rec["config_availability"] = "enabled"
                elif gate_val == "n":
                    rec["config_availability"] = "disabled"
                elif gate_val == "absent" and gate in deliberate_absent:
                    rec["config_availability"] = "disabled-absent"
                else:
                    rec["config_availability"] = "unknown"
            else:
                rec["config_availability"] = "unaudited"

            avail = rec["config_availability"]
            if gate and avail in ("disabled", "disabled-absent"):
                rec["status"] = "reference-disabled"
                rec["tracking_issues"] = list(matched.get("tracking_issues", []))
                if matched.get("notes"):
                    rec["notes"] = matched["notes"]
            elif gate and avail == "unknown":
                rec["status"] = "unreviewed"
                rec["tracking_issues"] = list(matched.get("tracking_issues", []))
                rec["notes"] = (
                    f"Config gate {gate} is absent from .config and not listed in deliberate_absent_config_gates."
                )
            else:
                status = matched["status"]
                if status not in VALID_STATUSES:
                    raise RuntimeError(f"Invalid status {status!r} for syscall {name}")
                if gate and avail == "enabled" and status == "reference-disabled":
                    status = "pending-test" if disp_state == "dispatched" else "rust-gap"
                # Align non-override status with observed Rust dispatch evidence.
                if not is_override:
                    if disp_state == "dispatched":
                        status = "pending-test"
                    elif status == "pending-test":
                        status = "rust-gap"
                rec["status"] = status
                rec["tracking_issues"] = list(matched.get("tracking_issues", []))
                if matched.get("evidence"):
                    rec["evidence"] = list(matched["evidence"])
                if matched.get("verified_scope"):
                    rec["verified_scope"] = matched["verified_scope"]
                if matched.get("notes"):
                    rec["notes"] = matched["notes"]

        status_counts[rec["status"]] = status_counts.get(rec["status"], 0) + 1
        merged_syscalls.append(rec)

    return {
        "syscalls": merged_syscalls,
        "status_counts": {k: v for k, v in sorted(status_counts.items()) if v > 0},
    }


def validate_artifact(
    artifact: dict[str, Any], support_data: dict[str, Any]
) -> list[str]:
    """Validate structural invariants, dispatch consistency, and evidence rules."""
    errors: list[str] = []

    syscalls = artifact.get("syscalls", [])
    summary = artifact.get("syscall_summary", {})
    expected_count = summary.get("native_count")
    if len(syscalls) != expected_count:
        errors.append(
            f"Syscall count mismatch: len(syscalls)={len(syscalls)} vs native_count={expected_count}"
        )

    status_counts = summary.get("status_counts", {})
    if sum(status_counts.values()) != len(syscalls):
        errors.append(
            f"status_counts sum {sum(status_counts.values())} != len(syscalls) {len(syscalls)}"
        )

    seen_nrs: set[int] = set()
    computed_counts: dict[str, int] = {}
    for sc in syscalls:
        nr = sc.get("nr")
        if nr in seen_nrs:
            errors.append(f"Duplicate syscall nr in artifact: {nr}")
        seen_nrs.add(nr)
        st = sc.get("status")
        computed_counts[st] = computed_counts.get(st, 0) + 1
        if st not in VALID_STATUSES:
            errors.append(f"Syscall {sc.get('name')} has invalid status {st!r}")
        disp = sc.get("rust_dispatch")
        if sc.get("config_gate") and not sc.get("gate_source"):
            errors.append(
                f"Gated syscall {sc.get('name')} ({sc.get('config_gate')}) missing gate_source"
            )
        if st == "verified":
            if disp != "dispatched":
                errors.append(f"Verified syscall {sc.get('name')} has rust_dispatch={disp!r}")
            if not sc.get("evidence"):
                errors.append(f"Verified syscall {sc.get('name')} missing evidence")
            if not sc.get("verified_scope"):
                errors.append(f"Verified syscall {sc.get('name')} missing verified_scope")
        elif st == "pending-test" and disp != "dispatched":
            errors.append(
                f"pending-test syscall {sc.get('name')} has rust_dispatch={disp!r} (expected 'dispatched')"
            )
        elif (
            st == "unreviewed"
            and disp == "dispatched"
            and sc.get("config_availability") != "unknown"
        ):
            errors.append(
                f"unreviewed syscall {sc.get('name')} is already dispatched in Rust"
            )
        elif st == "reference-disabled":
            if not sc.get("config_gate"):
                errors.append(f"reference-disabled syscall {sc.get('name')} missing config_gate")
            if not sc.get("gate_source"):
                errors.append(f"reference-disabled syscall {sc.get('name')} missing gate_source")
            if sc.get("config_availability") not in ("disabled", "disabled-absent"):
                errors.append(
                    f"reference-disabled syscall {sc.get('name')} has config_availability={sc.get('config_availability')!r}"
                )

    if computed_counts != status_counts:
        errors.append(
            f"status_counts {status_counts} does not match computed {computed_counts}"
        )

    effective_cfg = artifact.get("config_provenance", {}).get("effective_config", {})
    deliberate_absent = set(support_data.get("deliberate_absent_config_gates", []))

    groups = artifact.get("interface_groups", {})
    for req_group in REQUIRED_INTERFACE_GROUPS:
        if req_group not in groups:
            errors.append(f"Missing required interface group {req_group!r}")
    for gname, entries in groups.items():
        if not isinstance(entries, list) or not entries:
            errors.append(f"Interface group {gname!r} must be a non-empty list")
            continue
        seen_names: set[str] = set()
        for item in entries:
            iname = item.get("name")
            if iname in seen_names:
                errors.append(f"Duplicate item name {iname!r} in group {gname!r}")
            seen_names.add(iname)
            st = item.get("status")
            if st not in VALID_STATUSES:
                errors.append(f"{gname}/{iname} invalid status {st!r}")
            if not item.get("upstream_source"):
                errors.append(f"{gname}/{iname} missing upstream_source")
            igate = item.get("config_gate")
            if igate and igate in effective_cfg:
                gval = effective_cfg[igate]
                gate_off = gval == "n" or (gval == "absent" and igate in deliberate_absent)
                if gval == "y" and st == "reference-disabled":
                    errors.append(
                        f"{gname}/{iname} has status 'reference-disabled' while {igate}=y"
                    )
                elif gate_off and st not in ("reference-disabled", "out-of-scope"):
                    errors.append(
                        f"{gname}/{iname} has status {st!r} while {igate}={gval!r}"
                    )
            if st == "verified":
                if not item.get("evidence") or not item.get("verified_scope"):
                    errors.append(
                        f"Verified {gname}/{iname} must have evidence and verified_scope"
                    )

    if not support_data.get("applicability"):
        errors.append("Support data missing applicability section")

    return errors


def build_artifact(
    repo_root: Path,
    linux_src: Path,
    support_path: Path,
    cc_cmd: str,
    allow_head_mismatch: bool = False,
) -> dict[str, Any]:
    """Build the full deterministic ABI reference JSON document."""
    fragment_path = repo_root / "config/qemu-pi3.config"
    support_data = json.loads(support_path.read_text(encoding="utf-8"))
    expected_gitlink = read_expected_gitlink(repo_root, "linux")
    linux_prov = verify_linux_source(
        linux_src, expected_gitlink, allow_head_mismatch=allow_head_mismatch
    )

    mk_syscalls = parse_makefile_syscalls(
        linux_src / "arch/arm64/kernel/Makefile.syscalls"
    )
    parsed_table = parse_syscall_table(
        linux_src / "arch/arm64/tools/syscall_64.tbl",
        mk_syscalls["abis_64"],
    )
    compat32_count = count_compat32_syscalls(
        linux_src / "arch/arm64/tools/syscall_32.tbl"
    )

    curated_symbols = sorted(
        set(support_data.get("curated_config_symbols", []))
        | {
            r["config_gate"]
            for r in support_data.get("syscall_rules", [])
            if r.get("config_gate")
        }
        | {
            v["config_gate"]
            for v in support_data.get("syscall_overrides", {}).values()
            if v.get("config_gate")
        }
        | {
            item["config_gate"]
            for entries in support_data.get("interface_groups", {}).values()
            for item in entries
            if item.get("config_gate")
        }
    )

    with tempfile.TemporaryDirectory(prefix="hatos-abi-") as tmp:
        tmp_path = Path(tmp)
        resolved_cfg = resolve_kconfig(linux_src, fragment_path, cc_cmd, tmp_path)
        config_prov = extract_config_provenance(
            fragment_path, resolved_cfg, curated_symbols
        )
        hdr_include = install_uapi_headers(linux_src, tmp_path)
        uapi_probe = compile_uapi_probe(hdr_include, cc_cmd, tmp_path)

    vdso_info = parse_vdso_lds(linux_src / "arch/arm64/kernel/vdso/vdso.lds.S")
    rust_dispatch = extract_rust_syscall_dispatch(
        repo_root / "kernel/crates/kernel-core/src/abi.rs",
        repo_root / "kernel/crates/hatos-kernel/src/syscall/mod.rs",
    )

    merged = merge_support_matrix(
        parsed_table,
        config_prov["effective_config"],
        rust_dispatch,
        support_data,
    )

    artifact: dict[str, Any] = {
        "schema_version": 1,
        "target_arch": "aarch64",
        "linux_source": linux_prov,
        "config_provenance": config_prov,
        "applicability": support_data["applicability"],
        "status_taxonomy": support_data["status_taxonomy"],
        "rust_dispatch_audit": {
            "abi_rs_sha256": rust_dispatch["abi_rs_sha256"],
            "dispatch_rs_sha256": rust_dispatch["dispatch_rs_sha256"],
        },
        "syscall_summary": {
            "accepted_abis": parsed_table["accepted_abis"],
            "native_count": parsed_table["native_count"],
            "nr_syscalls": parsed_table["nr_syscalls"],
            "skipped_tag_counts": parsed_table["skipped_tag_counts"],
            "unassigned_gaps": parsed_table["unassigned_gaps"],
            "unassigned_count": parsed_table["unassigned_count"],
            "compat32_table_count": compat32_count,
            "status_counts": merged["status_counts"],
        },
        "syscalls": merged["syscalls"],
        "uapi_layouts": uapi_probe["structs"],
        "uapi_constants": uapi_probe["constants"],
        "vdso": vdso_info,
        "interface_groups": support_data["interface_groups"],
    }

    errors = validate_artifact(artifact, support_data)
    if errors:
        raise RuntimeError("Artifact validation failed:\n- " + "\n- ".join(errors))
    return artifact


def diff_artifacts(old: dict[str, Any], new: dict[str, Any]) -> str:
    """Format a human-readable ABI delta report between two generated JSON artifacts."""
    lines: list[str] = []
    old_ver = old.get("linux_source", {})
    new_ver = new.get("linux_source", {})
    lines.append(
        f"Linux version: {old_ver.get('makefile_version')} ({old_ver.get('observed_commit', '')[:12]}) "
        f"-> {new_ver.get('makefile_version')} ({new_ver.get('observed_commit', '')[:12]})"
    )

    old_cfg = old.get("config_provenance", {}).get("effective_config", {})
    new_cfg = new.get("config_provenance", {}).get("effective_config", {})
    cfg_changes = [
        f"  {k}: {old_cfg.get(k, '<absent>')} -> {new_cfg.get(k, '<absent>')}"
        for k in sorted(set(old_cfg) | set(new_cfg))
        if old_cfg.get(k) != new_cfg.get(k)
    ]
    lines.append(f"Config changes ({len(cfg_changes)}):")
    lines.extend(cfg_changes or ["  (none)"])

    old_sc = {s["nr"]: s for s in old.get("syscalls", [])}
    new_sc = {s["nr"]: s for s in new.get("syscalls", [])}
    added = [new_sc[k] for k in sorted(set(new_sc) - set(old_sc))]
    removed = [old_sc[k] for k in sorted(set(old_sc) - set(new_sc))]
    diff_fields = (
        "name",
        "abi",
        "native_entry",
        "compat_entry",
        "status",
        "config_gate",
        "config_availability",
        "rust_dispatch",
    )
    changed: list[tuple[dict[str, Any], dict[str, Any], list[str]]] = []
    for k in sorted(set(old_sc) & set(new_sc)):
        o, n = old_sc[k], new_sc[k]
        diffs = [
            f"{fld}: {o.get(fld)} -> {n.get(fld)}"
            for fld in diff_fields
            if o.get(fld) != n.get(fld)
        ]
        if diffs:
            changed.append((o, n, diffs))
    lines.append(f"Syscalls added ({len(added)}): " + (", ".join(f"{s['nr']}:{s['name']}" for s in added) or "(none)"))
    lines.append(f"Syscalls removed ({len(removed)}): " + (", ".join(f"{s['nr']}:{s['name']}" for s in removed) or "(none)"))
    lines.append(f"Syscalls changed ({len(changed)}):")
    for o, n, diffs in changed:
        lines.append(f"  {o['nr']} {n.get('name')}: " + "; ".join(diffs))

    for section in ("uapi_layouts", "uapi_constants"):
        o_map = old.get(section, {})
        n_map = new.get(section, {})
        diffs = [
            f"  {k}: {o_map.get(k, '<absent>')} -> {n_map.get(k, '<absent>')}"
            for k in sorted(set(o_map) | set(n_map))
            if o_map.get(k) != n_map.get(k)
        ]
        lines.append(f"{section} changes ({len(diffs)}):")
        lines.extend(diffs or ["  (none)"])

    o_vdso_ver = old.get("vdso", {}).get("version")
    n_vdso_ver = new.get("vdso", {}).get("version")
    if o_vdso_ver != n_vdso_ver:
        lines.append(f"vDSO version changed: {o_vdso_ver} -> {n_vdso_ver}")
    else:
        lines.append(f"vDSO version: {n_vdso_ver} (unchanged)")

    o_vdso = old.get("vdso", {}).get("symbols", [])
    n_vdso = new.get("vdso", {}).get("symbols", [])
    if o_vdso != n_vdso:
        lines.append(f"vDSO symbols changed: {o_vdso} -> {n_vdso}")
    else:
        lines.append("vDSO symbols: (unchanged)")

    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    default_root = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(
        description="Generate or verify the pinned Linux arm64 ABI reference artifact."
    )
    parser.add_argument(
        "--linux-src",
        type=Path,
        default=Path(os.environ.get("HATOS_LINUX_SRC") or default_root / "linux"),
    )
    parser.add_argument(
        "--support",
        type=Path,
        default=default_root / "config/linux-abi-support.json",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=default_root / "docs/baselines/linux-7.3.7-arm64-abi.json",
    )
    parser.add_argument("--cc", default=None, help="AArch64 C compiler override")
    parser.add_argument(
        "--allow-head-mismatch",
        action="store_true",
        help="Allow Linux HEAD to differ from the repo gitlink (for version-bump review)",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="Verify that regenerating matches --output byte-for-byte",
    )
    parser.add_argument(
        "--validate-only",
        action="store_true",
        help="Validate existing --support and --output without Linux tree/compiler",
    )
    parser.add_argument(
        "--diff",
        nargs=2,
        metavar=("OLD_JSON", "NEW_JSON"),
        type=Path,
        help="Print ABI delta between two generated JSON artifacts",
    )

    args = parser.parse_args(argv)

    if args.diff:
        old_obj = json.loads(args.diff[0].read_text(encoding="utf-8"))
        new_obj = json.loads(args.diff[1].read_text(encoding="utf-8"))
        print(diff_artifacts(old_obj, new_obj))
        return 0

    if args.validate_only:
        support_data = json.loads(args.support.read_text(encoding="utf-8"))
        artifact = json.loads(args.output.read_text(encoding="utf-8"))
        errors = validate_artifact(artifact, support_data)
        if errors:
            for err in errors:
                print(f"ERROR: {err}", file=sys.stderr)
            return 1
        print(f"Validated {args.output} ({len(artifact.get('syscalls', []))} syscalls)")
        return 0

    cc_cmd = default_arm64_cc(args.cc)
    artifact = build_artifact(
        repo_root=default_root.resolve(),
        linux_src=args.linux_src.resolve(),
        support_path=args.support.resolve(),
        cc_cmd=cc_cmd,
        allow_head_mismatch=args.allow_head_mismatch,
    )
    rendered_bytes = (json.dumps(artifact, indent=2, sort_keys=True) + "\n").encode("utf-8")

    if args.check:
        if not args.output.is_file():
            print(f"ERROR: baseline missing: {args.output}", file=sys.stderr)
            return 1
        existing_bytes = args.output.read_bytes()
        if existing_bytes != rendered_bytes:
            print(
                f"ERROR: {args.output} is out of date; run without --check to regenerate",
                file=sys.stderr,
            )
            return 1
        print(
            f"OK: {args.output} matches generated arm64 ABI reference "
            f"({artifact['syscall_summary']['native_count']} native syscalls)"
        )
        return 0

    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_bytes(rendered_bytes)
    print(
        f"Wrote {args.output} ({artifact['syscall_summary']['native_count']} native syscalls)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
