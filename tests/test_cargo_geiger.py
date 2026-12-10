"""Unit tests for scripts/cargo-geiger.py."""

from __future__ import annotations

import importlib.util
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPT_PATH = Path(__file__).resolve().parent.parent / "scripts" / "cargo-geiger.py"
SPEC = importlib.util.spec_from_file_location("cargo_geiger_script", SCRIPT_PATH)
assert SPEC is not None and SPEC.loader is not None
cargo_geiger = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(cargo_geiger)

SAMPLE_ASCII = """
Metric output format: x/y
    x = unsafe code used by the build
    y = total unsafe code found in the crate

Symbols:
    :) = No `unsafe` usage found, declares #![forbid(unsafe_code)]
    ?  = No `unsafe` usage found, missing #![forbid(unsafe_code)]
    !  = `unsafe` usage found

Functions  Expressions  Impls  Traits  Methods  Dependency

0/0        702/702      6/6    0/0     3/3      !  hatos-kernel 0.1.0
0/0        0/0          0/0    0/0     0/0      ?  |-- kernel-core 0.1.0
0/0        0/0          0/0    0/0     0/0      :) `-- dep 0.1.0
"""


class CargoGeigerScriptTests(unittest.TestCase):
    def test_parse_root_row_extracts_top_crate(self) -> None:
        row = cargo_geiger.parse_root_row(SAMPLE_ASCII)
        self.assertEqual(
            row,
            {
                "functions": "0/0",
                "expressions": "702/702",
                "impls": "6/6",
                "traits": "0/0",
                "methods": "3/3",
                "status": "!",
                "crate": "hatos-kernel",
            },
        )

    def test_parse_root_row_returns_none_when_missing(self) -> None:
        self.assertIsNone(cargo_geiger.parse_root_row("no rows here\n"))

    def test_scan_manifest_sets_target_and_parses_output(self) -> None:
        fake_proc = subprocess.CompletedProcess(
            args=["cargo", "geiger"], returncode=0, stdout=SAMPLE_ASCII, stderr=""
        )
        with mock.patch.object(subprocess, "run", return_value=fake_proc) as run_mock:
            row = cargo_geiger.scan_manifest(
                Path("kernel/crates/hatos-kernel/Cargo.toml"),
                target="aarch64-unknown-none-softfloat",
                features=["x86-uefi"],
            )
        self.assertEqual(row["crate"], "hatos-kernel")
        cmd = run_mock.call_args.args[0]
        self.assertIn("--color", cmd)
        self.assertIn("never", cmd)
        self.assertIn("--features", cmd)
        self.assertIn("x86-uefi", cmd)
        env = run_mock.call_args.kwargs["env"]
        self.assertEqual(env["CARGO_BUILD_TARGET"], "aarch64-unknown-none-softfloat")

    def test_collect_reports_scans_both_kernel_targets_explicitly(self) -> None:
        with tempfile.TemporaryDirectory() as tmpdir:
            root = Path(tmpdir)
            for crate in ("hatos-init",):
                manifest = root / "crates" / crate / "Cargo.toml"
                manifest.parent.mkdir(parents=True)
                manifest.write_text(f"[package]\nname = '{crate}'\n", encoding="utf-8")
            for kcrate in ("hatos-boot", "hatos-boot-uefi", "hatos-kernel"):
                manifest = root / "kernel" / "crates" / kcrate / "Cargo.toml"
                manifest.parent.mkdir(parents=True)
                manifest.write_text(f"[package]\nname = '{kcrate}'\n", encoding="utf-8")

            calls: list[tuple[str, str | None, list[str] | None]] = []

            def fake_scan(
                manifest_path: Path,
                target: str | None = None,
                features: list[str] | None = None,
            ) -> dict[str, str]:
                calls.append((manifest_path.parent.name, target, features))
                return {
                    "crate": manifest_path.parent.name,
                    "status": "!",
                    "functions": "0/0",
                    "expressions": "1/1",
                    "impls": "0/0",
                    "traits": "0/0",
                    "methods": "0/0",
                }

            with mock.patch.object(cargo_geiger, "scan_manifest", side_effect=fake_scan):
                reports = cargo_geiger.collect_reports(root)

        self.assertEqual(
            calls,
            [
                ("hatos-init", None, None),
                ("hatos-boot-uefi", "x86_64-unknown-uefi", ["x86-uefi"]),
                ("hatos-boot", "aarch64-unknown-none-softfloat", None),
                ("hatos-kernel", "aarch64-unknown-none-softfloat", ["x86-uefi"]),
                ("hatos-kernel", "x86_64-unknown-uefi", ["x86-uefi"]),
            ],
        )
        self.assertEqual(
            [(scope, row["crate"]) for scope, row in reports],
            [
                ("userspace", "hatos-init"),
                ("kernel (x86_64-uefi)", "hatos-boot-uefi"),
                ("kernel", "hatos-boot"),
                ("kernel (aarch64)", "hatos-kernel"),
                ("kernel (x86_64-uefi)", "hatos-kernel-x86"),
            ],
        )

    def test_scan_manifest_raises_on_missing_output(self) -> None:
        fake_proc = subprocess.CompletedProcess(
            args=["cargo", "geiger"], returncode=1, stdout="", stderr="boom"
        )
        with mock.patch.object(subprocess, "run", return_value=fake_proc):
            with self.assertRaises(RuntimeError):
                cargo_geiger.scan_manifest(Path("crates/hatos-apps/Cargo.toml"))

    def test_scan_manifest_allows_nonzero_exit_when_row_present(self) -> None:
        fake_proc = subprocess.CompletedProcess(
            args=["cargo", "geiger"],
            returncode=1,
            stdout=SAMPLE_ASCII,
            stderr="WARNING: Dependency file was never scanned\nerror: Found 1 warnings\n",
        )
        with mock.patch.object(subprocess, "run", return_value=fake_proc):
            row = cargo_geiger.scan_manifest(Path("crates/hatos-apps/Cargo.toml"))
        self.assertEqual(row["crate"], "hatos-kernel")

    def test_format_markdown_and_main_summary_file(self) -> None:
        reports = [
            (
                "userspace",
                {
                    "crate": "hatos-pe",
                    "status": ":)",
                    "functions": "0/0",
                    "expressions": "0/0",
                    "impls": "0/0",
                    "traits": "0/0",
                    "methods": "0/0",
                },
            )
        ]
        md = cargo_geiger.format_markdown(reports)
        self.assertIn("| userspace | `hatos-pe` | `:)` | 0/0 | 0/0 | 0/0 | 0/0 | 0/0 |", md)

        with tempfile.TemporaryDirectory() as tmpdir:
            summary = Path(tmpdir) / "summary.md"
            with mock.patch.object(cargo_geiger, "collect_reports", return_value=reports):
                rc = cargo_geiger.main(["--summary-file", str(summary)])
            self.assertEqual(rc, 0)
            self.assertEqual(summary.read_text(encoding="utf-8"), md)


    def test_changed_userspace_manifests_falls_back_to_hatos_init(self) -> None:
        with tempfile.TemporaryDirectory() as tmpdir:
            root = Path(tmpdir)
            init_manifest = root / "crates" / "hatos-init" / "Cargo.toml"
            init_manifest.parent.mkdir(parents=True)
            init_manifest.write_text("[package]\nname = 'hatos-init'\n", encoding="utf-8")
            fake_proc = subprocess.CompletedProcess(
                args=["git"], returncode=0, stdout="docs/testing.md\n", stderr=""
            )
            with mock.patch.object(subprocess, "run", return_value=fake_proc):
                manifests = cargo_geiger.changed_userspace_manifests(root, "origin/main")
        self.assertEqual(manifests, [init_manifest])

    def test_changed_userspace_manifests_picks_changed_crates(self) -> None:
        with tempfile.TemporaryDirectory() as tmpdir:
            root = Path(tmpdir)
            apps_manifest = root / "crates" / "hatos-apps" / "Cargo.toml"
            apps_manifest.parent.mkdir(parents=True)
            apps_manifest.write_text("[package]\nname = 'hatos-apps'\n", encoding="utf-8")
            fake_proc = subprocess.CompletedProcess(
                args=["git"],
                returncode=0,
                stdout="crates/hatos-apps/src/lib.rs\ncrates/hatos-apps/Cargo.toml\n",
                stderr="",
            )
            with mock.patch.object(subprocess, "run", return_value=fake_proc):
                manifests = cargo_geiger.changed_userspace_manifests(root, "origin/main")
        self.assertEqual(manifests, [apps_manifest])

    def test_changed_userspace_manifests_rejects_option_injection(self) -> None:
        with self.assertRaises(ValueError):
            cargo_geiger.changed_userspace_manifests(Path("."), "--output=/tmp/x")
        with self.assertRaises(ValueError):
            cargo_geiger.changed_userspace_manifests(Path("."), "main..HEAD")


if __name__ == "__main__":
    unittest.main()
