#!/usr/bin/env python3
"""Fixture-only unit tests for the Linux arm64 ABI reference generator."""

from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT_PATH = REPO_ROOT / "scripts" / "generate-linux-abi-reference.py"

_SPEC = importlib.util.spec_from_file_location("gen_abi_ref", SCRIPT_PATH)
assert _SPEC is not None and _SPEC.loader is not None
gen = importlib.util.module_from_spec(_SPEC)
sys.modules["gen_abi_ref"] = gen
_SPEC.loader.exec_module(gen)


class TestLinuxAbiReference(unittest.TestCase):
    def test_makefile_syscalls_and_table_filtering(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            mk = tmp_path / "Makefile.syscalls"
            mk.write_text(
                "syscall_abis_32 +=\nsyscall_abis_64 += renameat rlimit memfd_secret\n",
                encoding="utf-8",
            )
            abis = gen.parse_makefile_syscalls(mk)
            self.assertEqual(
                abis["abis_64"], ["common", "64", "renameat", "rlimit", "memfd_secret"]
            )

            tbl = tmp_path / "syscall_64.tbl"
            tbl.write_text(
                "\n".join(
                    [
                        "# comment",
                        "0 common io_setup sys_io_setup compat_sys_io_setup",
                        "4 time32 io_getevents sys_io_getevents_time32",
                        "4 64 io_getevents sys_io_getevents",
                        "18 common lookup_dcookie sys_ni_syscall",
                        "25 32 fcntl64 sys_fcntl64",
                        "25 64 fcntl sys_fcntl",
                        "38 renameat renameat sys_renameat",
                        "163 rlimit getrlimit sys_getrlimit",
                        "244 arc cacheflush sys_cacheflush",
                        "445 memfd_secret memfd_secret sys_memfd_secret",
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            parsed = gen.parse_syscall_table(tbl, abis["abis_64"])
            names = [row["name"] for row in parsed["native"]]
            self.assertEqual(
                names,
                ["io_setup", "io_getevents", "lookup_dcookie", "fcntl", "renameat", "getrlimit", "memfd_secret"],
            )
            self.assertEqual(parsed["skipped_tag_counts"], {"32": 1, "arc": 1, "time32": 1})
            self.assertTrue(parsed["native"][2]["reference_enosys"])
            self.assertEqual(parsed["nr_syscalls"], 446)
            self.assertGreater(parsed["unassigned_count"], 0)

    def test_config_provenance_excludes_host_paths(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            frag = tmp_path / "frag.config"
            frag.write_text("CONFIG_64BIT=y\n", encoding="utf-8")
            cfg = tmp_path / ".config"
            cfg.write_text(
                'CONFIG_64BIT=y\n'
                'CONFIG_INITRAMFS_SOURCE="/home/user/secret/initramfs.list"\n'
                '# CONFIG_COMPAT is not set\n',
                encoding="utf-8",
            )
            prov = gen.extract_config_provenance(
                frag, cfg, ["CONFIG_64BIT", "CONFIG_COMPAT", "CONFIG_IO_URING"]
            )
            self.assertEqual(
                prov["effective_config"],
                {"CONFIG_64BIT": "y", "CONFIG_COMPAT": "n", "CONFIG_IO_URING": "absent"},
            )
            self.assertNotIn("CONFIG_INITRAMFS_SOURCE", json.dumps(prov))
            with self.assertRaises(RuntimeError):
                gen.extract_config_provenance(frag, cfg, ["CONFIG_INITRAMFS_SOURCE"])

    def test_syscall_table_malformed_and_duplicate_errors(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            bad_cols = tmp_path / "bad_cols.tbl"
            bad_cols.write_text("0 common\n", encoding="utf-8")
            with self.assertRaises(RuntimeError):
                gen.parse_syscall_table(bad_cols, ["common"])

            bad_nr = tmp_path / "bad_nr.tbl"
            bad_nr.write_text("xyz common foo sys_foo\n", encoding="utf-8")
            with self.assertRaises(RuntimeError):
                gen.parse_syscall_table(bad_nr, ["common"])

            dup_nr = tmp_path / "dup_nr.tbl"
            dup_nr.write_text("0 common a sys_a\n0 64 b sys_b\n", encoding="utf-8")
            with self.assertRaises(RuntimeError):
                gen.parse_syscall_table(dup_nr, ["common", "64"])

    def test_absent_gate_deliberate_vs_unknown(self) -> None:
        parsed_table = {
            "native": [
                {"nr": 10, "abi": "common", "name": "kexec_load", "native_entry": "sys_kexec_load", "compat_entry": None, "reference_enosys": False},
                {"nr": 11, "abi": "common", "name": "mystery", "native_entry": "sys_mystery", "compat_entry": None, "reference_enosys": False},
            ]
        }
        support = {
            "deliberate_absent_config_gates": ["CONFIG_KEXEC"],
            "syscall_overrides": {},
            "syscall_rules": [
                {"pattern": "kexec_load", "config_gate": "CONFIG_KEXEC", "gate_source": "kernel/Makefile:85", "status": "reference-disabled", "tracking_issues": [105]},
                {"pattern": "mystery", "config_gate": "CONFIG_TYPO_GATE", "gate_source": "x", "status": "reference-disabled", "tracking_issues": [105]},
            ],
            "default_syscall_rule": {"status": "unreviewed", "tracking_issues": []},
        }
        merged = gen.merge_support_matrix(
            parsed_table,
            {"CONFIG_KEXEC": "absent", "CONFIG_TYPO_GATE": "absent"},
            {"by_nr": {}},
            support,
        )
        by_name = {s["name"]: s for s in merged["syscalls"]}
        self.assertEqual(by_name["kexec_load"]["config_availability"], "disabled-absent")
        self.assertEqual(by_name["kexec_load"]["status"], "reference-disabled")
        self.assertEqual(by_name["mystery"]["config_availability"], "unknown")
        self.assertEqual(by_name["mystery"]["status"], "unreviewed")

    def test_asm_offsets_and_default_cc_selection(self) -> None:
        asm = '.ascii "\n-> SIZEOF_STRUCT_STAT 128\n"\n.ascii "\n-> CONST_AT_PAGESZ 6\n"\n'
        parsed = gen.parse_asm_offsets(asm)
        self.assertEqual(parsed, {"SIZEOF_STRUCT_STAT": 128, "CONST_AT_PAGESZ": 6})

        with mock.patch.dict("os.environ", {}, clear=True):
            with mock.patch("platform.machine", return_value="x86_64"):
                self.assertEqual(gen.default_arm64_cc(), "aarch64-linux-gnu-gcc")
            with mock.patch("platform.machine", return_value="aarch64"):
                with mock.patch("shutil.which", side_effect=lambda x: "/usr/bin/cc" if x == "cc" else None):
                    self.assertEqual(gen.default_arm64_cc(), "cc")
            self.assertEqual(gen.default_arm64_cc("custom-arm64-cc"), "custom-arm64-cc")

    def test_verify_linux_source_gitlink_and_missing_tag(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "linux"
            repo.mkdir()
            subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
            subprocess.run(["git", "config", "user.email", "t@example.com"], cwd=repo, check=True)
            subprocess.run(["git", "config", "user.name", "T"], cwd=repo, check=True)
            (repo / "Makefile").write_text(
                "VERSION = 7\nPATCHLEVEL = 3\nSUBLEVEL = 7\nEXTRAVERSION =\nNAME = Test\n",
                encoding="utf-8",
            )
            subprocess.run(["git", "add", "Makefile"], cwd=repo, check=True)
            subprocess.run(
                ["git", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "init"],
                cwd=repo,
                check=True,
            )
            head = subprocess.check_output(["git", "-C", str(repo), "rev-parse", "HEAD"], text=True).strip()

            info = gen.verify_linux_source(repo, head)
            self.assertTrue(info["matches_gitlink"])
            self.assertIsNone(info["exact_tag"])
            self.assertEqual(info["tag_status"], "unavailable")

            with self.assertRaises(RuntimeError):
                gen.verify_linux_source(repo, "0" * 40, allow_head_mismatch=False)
            bumped = gen.verify_linux_source(repo, "0" * 40, allow_head_mismatch=True)
            self.assertFalse(bumped["matches_gitlink"])

            (repo / "Makefile").write_text(
                "VERSION = 7\nPATCHLEVEL = 3\nSUBLEVEL = 7\nEXTRAVERSION = -dirty\nNAME = Test\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(RuntimeError, "dirty"):
                gen.verify_linux_source(repo, head)

    def test_rust_dispatch_parser_formatting(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            abi_rs = tmp_path / "abi.rs"
            abi_rs.write_text(
                "pub mod nr {\n"
                "    pub const OPENAT: u64 = 56;\n"
                "    pub const SPLICE: u64 = 76;\n"
                "    pub const SIGALTSTACK: u64 = 132;\n"
                "    pub const PRCTL: u64 = 167;\n"
                "    pub const EXECVE: u64 = 221;\n"
                "    pub const STATX: u64 = 291;\n"
                "    pub const UNMAPPED_NR: u64 = 999;\n"
                "}\n",
                encoding="utf-8",
            )
            mod_rs = tmp_path / "mod.rs"
            mod_rs.write_text(
                "pub fn dispatch(frame: &mut TrapFrame) {\n"
                "    if syscall_nr == nr::EXECVE {\n"
                "        return;\n"
                "    }\n"
                "    let ret = match syscall_nr {\n"
                "        nr::OPENAT => fs::sys_openat(args[0]),\n"
                "        nr::STATX | nr::SPLICE => {\n"
                "            -errno::ENOSYS\n"
                "        }\n"
                "        nr::PRCTL | nr::SIGALTSTACK => 0,\n"
                "        _ => -errno::ENOSYS,\n"
                "    };\n"
                "}\n",
                encoding="utf-8",
            )
            by_nr = gen.extract_rust_syscall_dispatch(abi_rs, mod_rs)["by_nr"]
            self.assertEqual(by_nr[56]["dispatch_state"], "dispatched")
            self.assertEqual(by_nr[221]["dispatch_state"], "dispatched")
            self.assertEqual(by_nr[76]["dispatch_state"], "explicit_enosys")
            self.assertEqual(by_nr[291]["dispatch_state"], "explicit_enosys")
            self.assertEqual(by_nr[132]["dispatch_state"], "stub_zero")
            self.assertEqual(by_nr[167]["dispatch_state"], "stub_zero")
            self.assertEqual(by_nr[999]["dispatch_state"], "unmapped")

    def test_diff_artifacts_reports_delta(self) -> None:
        old = {
            "linux_source": {"makefile_version": "7.3.7", "observed_commit": "aaaa" * 10},
            "config_provenance": {"effective_config": {"CONFIG_IO_URING": "n"}},
            "syscalls": [
                {"nr": 56, "abi": "common", "name": "openat", "native_entry": "sys_openat", "compat_entry": None, "status": "verified", "config_gate": None, "config_availability": "unaudited", "rust_dispatch": "dispatched"},
                {"nr": 40, "abi": "common", "name": "mount", "native_entry": "sys_mount", "compat_entry": None, "status": "verified", "config_gate": None, "config_availability": "unaudited", "rust_dispatch": "dispatched"},
            ],
            "uapi_layouts": {"SIZEOF_STRUCT_STAT": 128},
            "uapi_constants": {"AT_PAGESZ": 6},
            "vdso": {"version": "LINUX_2.6.39", "symbols": ["__kernel_clock_gettime"]},
        }
        new = {
            "linux_source": {"makefile_version": "7.4.0", "observed_commit": "bbbb" * 10},
            "config_provenance": {"effective_config": {"CONFIG_IO_URING": "y"}},
            "syscalls": [
                {"nr": 56, "abi": "common", "name": "openat", "native_entry": "sys_openat2_alias", "compat_entry": None, "status": "verified", "config_gate": None, "config_availability": "unaudited", "rust_dispatch": "dispatched"},
                {"nr": 40, "abi": "64", "name": "mount", "native_entry": "sys_mount", "compat_entry": None, "status": "pending-test", "config_gate": "CONFIG_MOUNT", "config_availability": "enabled", "rust_dispatch": "dispatched"},
                {"nr": 470, "abi": "64", "name": "new_call", "native_entry": "sys_new_call", "compat_entry": None, "status": "unreviewed", "config_gate": None, "config_availability": "unaudited", "rust_dispatch": "unmapped"},
            ],
            "uapi_layouts": {"SIZEOF_STRUCT_STAT": 128},
            "uapi_constants": {"AT_PAGESZ": 6},
            "vdso": {"version": "LINUX_6.1", "symbols": ["__kernel_clock_gettime"]},
        }
        report = gen.diff_artifacts(old, new)
        self.assertIn("7.3.7", report)
        self.assertIn("7.4.0", report)
        self.assertIn("CONFIG_IO_URING: n -> y", report)
        self.assertIn("470:new_call", report)
        self.assertIn("native_entry: sys_openat -> sys_openat2_alias", report)
        self.assertIn("abi: common -> 64", report)
        self.assertIn("config_gate: None -> CONFIG_MOUNT", report)
        self.assertIn("config_availability: unaudited -> enabled", report)
        self.assertIn("vDSO version changed: LINUX_2.6.39 -> LINUX_6.1", report)

    def test_enabled_gated_and_unknown_dispatched_handling(self) -> None:
        parsed_table = {
            "native": [
                {"nr": 425, "abi": "common", "name": "io_uring_setup", "native_entry": "sys_io_uring_setup", "compat_entry": None, "reference_enosys": False},
                {"nr": 99, "abi": "common", "name": "mystery_disp", "native_entry": "sys_mystery_disp", "compat_entry": None, "reference_enosys": False},
            ]
        }
        support = {
            "applicability": {"target_architecture": "aarch64"},
            "deliberate_absent_config_gates": [],
            "syscall_overrides": {},
            "syscall_rules": [
                {"pattern": "io_uring_setup", "config_gate": "CONFIG_IO_URING", "gate_source": "io_uring/Makefile:9", "status": "reference-disabled", "tracking_issues": [105]},
                {"pattern": "mystery_disp", "config_gate": "CONFIG_UNKNOWN_GATE", "gate_source": "x", "status": "rust-gap", "tracking_issues": [105]},
            ],
            "default_syscall_rule": {"status": "unreviewed", "tracking_issues": []},
        }
        merged = gen.merge_support_matrix(
            parsed_table,
            {"CONFIG_IO_URING": "y", "CONFIG_UNKNOWN_GATE": "absent"},
            {"by_nr": {99: {"abi_const": "MYSTERY", "dispatch_state": "dispatched"}}},
            support,
        )
        by_name = {s["name"]: s for s in merged["syscalls"]}
        self.assertEqual(by_name["io_uring_setup"]["config_availability"], "enabled")
        self.assertEqual(by_name["io_uring_setup"]["status"], "rust-gap")
        self.assertEqual(by_name["mystery_disp"]["config_availability"], "unknown")
        self.assertEqual(by_name["mystery_disp"]["status"], "unreviewed")

        artifact = {
            "syscall_summary": {"native_count": 2, "status_counts": merged["status_counts"]},
            "syscalls": merged["syscalls"],
            "config_provenance": {"effective_config": {"CONFIG_IO_URING": "y", "CONFIG_UNKNOWN_GATE": "absent"}},
            "interface_groups": {
                g: [{"name": g, "upstream_source": "u", "status": "pending-test"}]
                for g in gen.REQUIRED_INTERFACE_GROUPS
            },
        }
        self.assertEqual(gen.validate_artifact(artifact, support), [])

    def test_validate_artifact_catches_invariants(self) -> None:
        base_support = {"applicability": {"target_architecture": "aarch64"}}
        bad = {
            "syscall_summary": {"native_count": 2, "status_counts": {"verified": 1}},
            "syscalls": [
                {"nr": 1, "name": "a", "status": "verified", "rust_dispatch": "dispatched"},
                {"nr": 1, "name": "b", "status": "pending-test", "rust_dispatch": "unmapped"},
            ],
            "config_provenance": {"effective_config": {"CONFIG_IPV6": "y"}},
            "interface_groups": {
                "procfs": [],
                "sockets_netlink": [
                    {"name": "AF_INET6", "upstream_source": "net/ipv6/", "config_gate": "CONFIG_IPV6", "status": "reference-disabled"}
                ],
            },
        }
        errs = "\n".join(gen.validate_artifact(bad, base_support))
        self.assertIn("status_counts sum", errs)
        self.assertIn("Duplicate syscall nr", errs)
        self.assertIn("missing evidence", errs)
        self.assertIn("expected 'dispatched'", errs)
        self.assertIn("Missing required interface group 'sysfs'", errs)
        self.assertIn("while CONFIG_IPV6=y", errs)

    def test_committed_support_and_baseline_valid(self) -> None:
        self.assertEqual(gen.DEFAULT_PROBE_C, REPO_ROOT / "tests" / "linux-abi-uapi-probe.c")
        self.assertTrue(gen.DEFAULT_PROBE_C.is_file())
        self.assertFalse((REPO_ROOT / "scripts" / "linux-abi-uapi-probe.c").exists())

        support = json.loads(
            (REPO_ROOT / "config/linux-abi-support.json").read_text(encoding="utf-8")
        )
        baseline = json.loads(
            (REPO_ROOT / "docs/baselines/linux-7.3.7-arm64-abi.json").read_text(
                encoding="utf-8"
            )
        )
        errors = gen.validate_artifact(baseline, support)
        self.assertEqual(errors, [])
        self.assertEqual(baseline["syscall_summary"]["native_count"], 328)
        serialized = json.dumps(baseline, sort_keys=True)
        for forbidden in ("/home/", "/tmp/", "CONFIG_INITRAMFS_SOURCE", "generated_at"):
            self.assertNotIn(forbidden, serialized)

        # Fixture-only CI consistency check: re-derive from artifact's recorded
        # rust_dispatch/rust_abi_const snapshot + support data (independent of live kernel/).
        rust_dispatch = {
            "by_nr": {
                s["nr"]: {
                    "abi_const": s.get("rust_abi_const"),
                    "dispatch_state": s["rust_dispatch"],
                }
                for s in baseline["syscalls"]
                if s.get("rust_abi_const") or s["rust_dispatch"] != "unmapped"
            }
        }
        parsed_table = {
            "native": [
                {
                    "nr": s["nr"],
                    "abi": s["abi"],
                    "name": s["name"],
                    "native_entry": s["native_entry"],
                    "compat_entry": None,
                    "reference_enosys": s["native_entry"] == "sys_ni_syscall",
                }
                for s in baseline["syscalls"]
            ]
        }
        rederived = gen.merge_support_matrix(
            parsed_table,
            baseline["config_provenance"]["effective_config"],
            rust_dispatch,
            support,
        )
        self.assertEqual(rederived["syscalls"], baseline["syscalls"])
        self.assertEqual(rederived["status_counts"], baseline["syscall_summary"]["status_counts"])
        self.assertEqual(baseline["interface_groups"], support["interface_groups"])
        self.assertEqual(baseline["applicability"], support["applicability"])
        self.assertEqual(baseline["status_taxonomy"], support["status_taxonomy"])

        by_name = {s["name"]: s for s in baseline["syscalls"]}
        self.assertEqual(by_name["membarrier"]["status"], "reference-disabled")
        self.assertEqual(by_name["membarrier"]["config_gate"], "CONFIG_MEMBARRIER")
        self.assertEqual(by_name["membarrier"]["gate_source"], "kernel/sched/build_utility.c:96 (#ifdef CONFIG_MEMBARRIER)")
        self.assertEqual(by_name["rseq_slice_yield"]["status"], "reference-disabled")
        self.assertEqual(by_name["rseq_slice_yield"]["config_gate"], "CONFIG_RSEQ_SLICE_EXTENSION")
        self.assertEqual(by_name["rseq_slice_yield"]["config_availability"], "disabled-absent")
        self.assertEqual(by_name["kexec_load"]["config_gate"], "CONFIG_KEXEC")
        self.assertEqual(by_name["kexec_load"]["config_availability"], "disabled-absent")
        self.assertEqual(by_name["kexec_file_load"]["config_gate"], "CONFIG_KEXEC_FILE")
        self.assertEqual(by_name["setns"]["status"], "rust-gap")
        self.assertEqual(by_name["unshare"]["status"], "rust-gap")
        self.assertEqual(by_name["openat"]["config_availability"], "unaudited")
        for dispatched_name in ("uname", "sysinfo", "getrandom", "reboot", "swapoff", "sched_yield", "sched_getaffinity"):
            self.assertEqual(by_name[dispatched_name]["status"], "pending-test", dispatched_name)
        for gap_name in ("capget", "capset", "mlock", "munlock"):
            self.assertEqual(by_name[gap_name]["status"], "rust-gap", gap_name)


if __name__ == "__main__":
    unittest.main()
