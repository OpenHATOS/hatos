#!/usr/bin/env python3
"""Host/fixture-only tests for POSIX Issue 8 utility inventory and guest manifest wiring."""

from __future__ import annotations

import importlib.util
from pathlib import Path
import re
import sys
import tempfile
import unittest

REPO_ROOT = Path(__file__).resolve().parent.parent

XCU_ISSUE8_UTILITIES = (
    "admin", "alias", "ar", "asa", "at", "awk", "basename", "batch", "bc", "bg",
    "c17", "cal", "cat", "cd", "cflow", "chgrp", "chmod", "chown", "cksum", "cmp",
    "comm", "command", "compress", "cp", "crontab", "csplit", "ctags", "cut", "cxref", "date",
    "dd", "delta", "df", "diff", "dirname", "du", "echo", "ed", "env", "ex",
    "expand", "expr", "false", "fc", "fg", "file", "find", "fold", "fuser", "gencat",
    "get", "getconf", "getopts", "gettext", "grep", "hash", "head", "iconv", "id", "ipcrm",
    "ipcs", "jobs", "join", "kill", "lex", "link", "ln", "locale", "localedef", "logger",
    "logname", "lp", "ls", "m4", "mailx", "make", "man", "mesg", "mkdir", "mkfifo",
    "more", "msgfmt", "mv", "newgrp", "ngettext", "nice", "nl", "nm", "nohup", "od",
    "paste", "patch", "pathchk", "pax", "pr", "printf", "prs", "ps", "pwd", "read",
    "readlink", "realpath", "renice", "rm", "rmdel", "rmdir", "sact", "sccs", "sed", "sh",
    "sleep", "sort", "split", "strings", "strip", "stty", "tabs", "tail", "talk", "tee",
    "test", "time", "timeout", "touch", "tput", "tr", "true", "tsort", "tty", "type",
    "ulimit", "umask", "unalias", "uname", "uncompress", "unexpand", "unget", "uniq", "unlink", "uucp",
    "uudecode", "uuencode", "uustat", "uux", "val", "vi", "wait", "wc", "what", "who",
    "write", "xargs", "xgettext", "yacc", "zcat",
)

VALID_STATUSES = {"packaged", "builtin-only", "not-provided"}
VALID_DECISIONS = {"packaged", "accept as limitation", "defer (blocked)", "write", "vendor"}


def _load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    spec.loader.exec_module(mod)
    return mod


def _parse_guest_tools_array(text: str, var_name: str) -> list[str]:
    match = re.search(rf"{re.escape(var_name)}=\((.*?)\)", text, re.DOTALL)
    assert match is not None, f"Missing {var_name} in scripts/guest-tools.sh"
    return match.group(1).split()


def _parse_xcu_table(doc_text: str) -> dict[str, tuple[str, str, str, str, str]]:
    rows: dict[str, tuple[str, str, str, str, str]] = {}
    in_table = False
    for line in doc_text.splitlines():
        if line.startswith("| Utility | Status |"):
            in_table = True
            continue
        if in_table:
            if line.startswith("| ---"):
                continue
            if not line.startswith("|"):
                break
            cells = [cell.strip() for cell in line.strip("|").split("|")]
            assert len(cells) == 6, f"Unexpected table row format: {line}"
            utility = cells[0].strip("`")
            status = cells[1].strip("`")
            provider = cells[2].strip("`")
            placement = cells[3]
            decision = cells[4].strip("`")
            notes = cells[5]
            assert utility not in rows, f"Duplicate utility row: {utility}"
            rows[utility] = (status, provider, placement, decision, notes)
    return rows


class TestPosixUtilities(unittest.TestCase):
    def test_xcu_checklist_is_complete_and_valid(self) -> None:
        self.assertEqual(len(XCU_ISSUE8_UTILITIES), 155)
        doc_text = (REPO_ROOT / "docs/posix-utilities.md").read_text(encoding="utf-8")
        rows = _parse_xcu_table(doc_text)
        self.assertEqual(set(rows.keys()), set(XCU_ISSUE8_UTILITIES))

        guest_tools = (REPO_ROOT / "scripts/guest-tools.sh").read_text(encoding="utf-8")
        coreutils_applets = set(_parse_guest_tools_array(guest_tools, "coreutils_applets"))
        diffutils_applets = set(_parse_guest_tools_array(guest_tools, "diffutils_applets"))

        for utility, (status, provider, _placement, decision, _notes) in rows.items():
            self.assertIn(status, VALID_STATUSES, f"{utility}: invalid status {status}")
            self.assertIn(decision, VALID_DECISIONS, f"{utility}: invalid decision {decision}")
            if status == "packaged":
                self.assertEqual(decision, "packaged", f"{utility}: packaged row must have packaged decision")
                if "coreutils" in provider:
                    self.assertIn(utility, coreutils_applets, f"{utility} missing from coreutils_applets")
                elif "diffutils" in provider:
                    self.assertIn(utility, diffutils_applets, f"{utility} missing from diffutils_applets")
            else:
                self.assertNotEqual(decision, "packaged", f"{utility}: non-packaged row cannot have packaged decision")

        self.assertEqual(rows["sh"][0], "not-provided")
        self.assertIn("#89", rows["sh"][4])
        self.assertEqual(rows["grep"][0], "not-provided")
        self.assertEqual(rows["diff"][0], "packaged")
        self.assertEqual(rows["cmp"][0], "packaged")

    def test_diffutils_packaging_and_manifests(self) -> None:
        self.assertTrue((REPO_ROOT / "config/licenses/diffutils.txt").is_file())
        rust_build = (REPO_ROOT / "scripts/build-rust-kernel.sh").read_text(encoding="utf-8")
        linux_build = (REPO_ROOT / "scripts/linux-guest-manifest.sh").read_text(encoding="utf-8")
        self.assertIn('$guest_tools/bin/diffutils', rust_build)
        for script_text in (rust_build, linux_build):
            self.assertIn(
                "file /etc/hatos/licenses/diffutils.txt $root/config/licenses/diffutils.txt 644 0 0",
                script_text,
            )
            self.assertIn(
                "file /bin/diffutils $guest_tools/bin/diffutils 755 0 0",
                script_text,
            )
            self.assertIn(
                'for applet in "${diffutils_applets[@]}"; do\n'
                '    printf \'slink /bin/%s diffutils 777 0 0\\n\' "$applet"',
                script_text,
            )

        sd_root = _load_module("sd_root_manifest", REPO_ROOT / "scripts/sd-root-manifest.py")
        sd_boot = _load_module("sd_boot_manifest", REPO_ROOT / "scripts/sd-boot-manifest.py")
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            config_dir = tmp_path / "config"
            units_dir = config_dir / "units-initramfs"
            units_dir.mkdir(parents=True)
            (config_dir / "fstab").write_text("", encoding="utf-8")
            (config_dir / "data-layout").write_text("", encoding="utf-8")
            for unit in sd_boot.RECOVERY_UNITS:
                (units_dir / unit).write_text("[Unit]\n", encoding="utf-8")

            full_manifest = tmp_path / "initramfs.list"
            full_manifest.write_text(
                "\n".join([
                    "dir /etc 755 0 0",
                    "dir /etc/hatos 755 0 0",
                    "dir /etc/hatos/licenses 755 0 0",
                    "file /etc/hatos/licenses/brush.txt /tmp/brush.txt 644 0 0",
                    "file /etc/hatos/licenses/coreutils.txt /tmp/coreutils.txt 644 0 0",
                    "file /etc/hatos/licenses/diffutils.txt /tmp/diffutils.txt 644 0 0",
                    "dir /etc/hatos/units 755 0 0",
                    "dir /bin 755 0 0",
                    "file /bin/brush /tmp/brush 755 0 0",
                    "file /bin/coreutils /tmp/coreutils 755 0 0",
                    "file /bin/diffutils /tmp/diffutils 755 0 0",
                    "slink /bin/cat coreutils 777 0 0",
                    "slink /bin/cmp diffutils 777 0 0",
                    "slink /bin/diff diffutils 777 0 0",
                    "file /bin/hatos-console /tmp/hatos-console 755 0 0",
                    "file /bin/hatos-mount /tmp/hatos-mount 755 0 0",
                    "file /bin/hatos-shell /tmp/hatos-shell 755 0 0",
                    "file /bin/hatosctl /tmp/hatosctl 755 0 0",
                    "dir /dev 755 0 0",
                    "nod /dev/console 600 0 0 c 5 1",
                    "dir /proc 755 0 0",
                    "dir /run 755 0 0",
                    "dir /sys 755 0 0",
                    "dir /sysroot 755 0 0",
                    "dir /tmp 1777 0 0",
                    "file /init /tmp/init 755 0 0",
                ]) + "\n",
                encoding="utf-8",
            )

            root_text = sd_root.root_manifest(full_manifest, config_dir)
            self.assertIn("file /usr/bin/diffutils /tmp/diffutils 755 0 0", root_text)
            self.assertIn("slink /usr/bin/cmp diffutils 777 0 0", root_text)
            self.assertIn("slink /usr/bin/diff diffutils 777 0 0", root_text)
            self.assertIn("file /etc/hatos/licenses/diffutils.txt /tmp/diffutils.txt 644 0 0", root_text)

            boot_text = sd_boot.boot_manifest(full_manifest, units_dir)
            self.assertNotIn("diffutils", boot_text)
            self.assertNotIn("/bin/diff", boot_text)
            self.assertNotIn("/bin/cmp", boot_text)
            self.assertIn("slink /bin/cat coreutils 777 0 0", boot_text)


if __name__ == "__main__":
    unittest.main()
