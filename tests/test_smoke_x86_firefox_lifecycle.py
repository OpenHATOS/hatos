"""Unit tests for scripts/smoke-x86-firefox-lifecycle.py (specs/001-firefox-on-hatos, T091).

The lifecycle smoke boots the COSMIC VM twice with QEMU, which needs KVM, OVMF and built images.
These tests cover the parts that decide the result without starting QEMU: the plan (the state
transitions of data-model.md Firefox package), the guest markers, the evaluation of a two-boot
run, the base archive walk (FR-028 and the base-unchanged check), and the check of the repacked
update package (one changed file and a new version string).
"""
import contextlib
import hashlib
import importlib.util
import io
import sys
from pathlib import Path
import unittest


REPO = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "smoke_x86_firefox_lifecycle", REPO / "scripts/smoke-x86-firefox-lifecycle.py")
life = importlib.util.module_from_spec(SPEC)
sys.modules["smoke_x86_firefox_lifecycle"] = life
SPEC.loader.exec_module(life)

A = life.VERSIONS["A"]
B = life.VERSIONS["B"]
STORE = "d" * 64


def first_boot(*, alive=30, update_version=B, rollback_version=A, extra=()):
    """The guest markers of a healthy first boot (base generation 1)."""
    return "\n".join([
        "HATOS x86 kernel: UEFI entry",
        "FIREFOX LIFECYCLE BASE generation=1 firefox-files=0 result=pass",
        "FIREFOX LIFECYCLE IMPORT catalog=1 status=0",
        "FIREFOX LIFECYCLE ACTION step=install verb=install status=0",
        f"FIREFOX LIFECYCLE VERSION step=install installed={A}",
        "FIREFOX LIFECYCLE START step=start-a pid=101",
        f"FIREFOX LIFECYCLE ALIVE step=start-a after={alive}s pid=101",
        "FIREFOX LIFECYCLE PROFILE step=start-a result=pass",
        "FIREFOX LIFECYCLE STOP step=start-a status=143",
        "FIREFOX LIFECYCLE IMPORT catalog=2 status=0",
        "FIREFOX LIFECYCLE ACTION step=update verb=upgrade status=0",
        f"FIREFOX LIFECYCLE VERSION step=update installed={update_version}",
        "FIREFOX LIFECYCLE START step=start-b pid=102",
        f"FIREFOX LIFECYCLE ALIVE step=start-b after={alive}s pid=102",
        "FIREFOX LIFECYCLE PROFILE step=start-b result=pass",
        "FIREFOX LIFECYCLE STOP step=start-b status=143",
        "FIREFOX LIFECYCLE ACTION step=rollback verb=rollback status=0",
        f"FIREFOX LIFECYCLE VERSION step=rollback installed={rollback_version}",
        "FIREFOX LIFECYCLE START step=start-a-after-rollback pid=103",
        f"FIREFOX LIFECYCLE ALIVE step=start-a-after-rollback after={alive}s pid=103",
        "FIREFOX LIFECYCLE PROFILE step=start-a-after-rollback result=pass",
        "FIREFOX LIFECYCLE STOP step=start-a-after-rollback status=143",
        f"FIREFOX LIFECYCLE STORE step=end-of-first-boot digest={STORE} verify=0",
        *extra,
        "FIREFOX LIFECYCLE END status=0",
    ])


def second_boot(*, alive=30, base_generation=2, installed=A, store=STORE, remove_status=0,
                profile_after_remove="pass", extra=()):
    """The guest markers of a healthy second boot (base generation 2, same data volume)."""
    return "\n".join([
        "HATOS x86 kernel: UEFI entry",
        f"FIREFOX LIFECYCLE BASE generation={base_generation} firefox-files=0 result=pass",
        f"FIREFOX LIFECYCLE STORE step=start-of-second-boot digest={store} verify=0",
        f"FIREFOX LIFECYCLE VERSION step=base-update installed={installed}",
        "FIREFOX LIFECYCLE START step=start-after-base pid=201",
        f"FIREFOX LIFECYCLE ALIVE step=start-after-base after={alive}s pid=201",
        "FIREFOX LIFECYCLE PROFILE step=start-after-base result=pass",
        "FIREFOX LIFECYCLE STOP step=start-after-base status=143",
        f"FIREFOX LIFECYCLE ACTION step=remove verb=remove status={remove_status}",
        "FIREFOX LIFECYCLE VERSION step=remove installed=none",
        f"FIREFOX LIFECYCLE PROFILE step=remove result={profile_after_remove}",
        *extra,
        "FIREFOX LIFECYCLE END status=0",
    ])


def base(*, archive_before="1" * 64, archive_after=None, image_after=None, firefox=()):
    return life.BaseRecord(
        image_before="2" * 64,
        image_after=image_after or "2" * 64,
        archive_before=archive_before,
        archive_after=archive_after or archive_before,
        firefox_files=list(firefox),
    )


def healthy_bases():
    return (base(archive_before="1" * 64), base(archive_before="3" * 64))


def failed(checks):
    return sorted(check.name for check in checks if not check.passed)


def run_checks(first=None, second=None, bases=None, alive=30):
    serials = (first if first is not None else first_boot(alive=alive),
               second if second is not None else second_boot(alive=alive))
    return life.evaluate(serials, bases if bases is not None else healthy_bases(), expected_alive=alive)


def cpio_entry(name, content, mode=0o100644):
    """One newc entry: the 110-byte header, the name with its NUL, and the content, each padded to 4."""
    name_bytes = name.encode() + b"\0"
    header = ("070701" + "%08x" * 13 % (
        0, mode, 0, 0, 1, 0, len(content), 0, 0, 0, 0, len(name_bytes), 0)).encode()
    out = header + name_bytes
    out += b"\0" * (-len(out) % 4)
    out += content
    out += b"\0" * (-len(out) % 4)
    return out


def cpio_archive(entries):
    return b"".join(cpio_entry(name, content) for name, content in entries) + cpio_entry(
        "TRAILER!!!", b"")


class PlanTests(unittest.TestCase):
    def test_plan_follows_the_data_model_transitions(self):
        # data-model.md Firefox package: not installed -> installed -> updated -> rolled back ->
        # (base update changes no state) -> removed. Each step names the version it leaves.
        self.assertEqual(
            [(step.name, step.verb, step.boot, step.expect) for step in life.PLAN],
            [
                ("install", "install", 1, "A"),
                ("start-a", "start", 1, "A"),
                ("update", "upgrade", 1, "B"),
                ("start-b", "start", 1, "B"),
                ("rollback", "rollback", 1, "A"),
                ("start-a-after-rollback", "start", 1, "A"),
                ("base-update", "base", 2, "A"),
                ("start-after-base", "start", 2, "A"),
                ("remove", "remove", 2, "none"),
            ])

    def test_versions_are_distinct_strings_of_the_rack_form(self):
        self.assertNotEqual(A, B)
        self.assertRegex(A, r"^\d+\.\d+\.\d+-r\d+$")
        self.assertRegex(B, r"^\d+\.\d+\.\d+-r\d+$")


class MarkerTests(unittest.TestCase):
    def test_parse_markers_reads_only_lifecycle_lines(self):
        text = "\n".join([
            "FIREFOX SMOKE BASE PASS",
            "FIREFOX LIFECYCLE ACTION step=install verb=install status=0",
            "HATOS x86 kernel: something",
            "FIREFOX LIFECYCLE VERSION step=install installed=153.8.0-r0",
            "FIREFOX LIFECYCLE END status=0",
        ])
        markers = life.parse_markers(text)
        self.assertEqual(markers[0], ("ACTION", {"step": "install", "verb": "install", "status": "0"}))
        self.assertEqual(markers[1], ("VERSION", {"step": "install", "installed": "153.8.0-r0"}))
        self.assertEqual([kind for kind, _ in markers], ["ACTION", "VERSION", "END"])

    def test_parse_markers_ignores_a_line_with_a_field_without_equals(self):
        markers = life.parse_markers("FIREFOX LIFECYCLE ALIVE step=start-a broken after=30s")
        self.assertEqual(markers, [("ALIVE", {"step": "start-a", "after": "30s"})])

    def test_healthy_runs_pass_every_check(self):
        checks = run_checks()
        self.assertEqual(failed(checks), [])
        self.assertIn("update", [check.name for check in checks])
        self.assertIn("store-unchanged-by-base", [check.name for check in checks])


class EvaluationTests(unittest.TestCase):
    def test_missing_update_fails_the_update_check(self):
        first = first_boot().replace("ACTION step=update verb=upgrade status=0",
                                     "ACTION step=update verb=upgrade status=1")
        self.assertIn("update", failed(run_checks(first=first)))

    def test_rollback_must_return_to_version_a(self):
        first = first_boot(rollback_version=B)
        self.assertIn("rollback", failed(run_checks(first=first)))

    def test_update_must_install_version_b(self):
        first = first_boot(update_version=A)
        self.assertIn("update", failed(run_checks(first=first)))

    def test_profile_loss_fails_the_step_that_found_it(self):
        first = first_boot().replace("PROFILE step=start-b result=pass",
                                     "PROFILE step=start-b result=fail")
        self.assertIn("start-b", failed(run_checks(first=first)))

    def test_profile_must_survive_removal(self):
        self.assertIn("remove", failed(run_checks(second=second_boot(profile_after_remove="fail"))))

    def test_firefox_must_be_alive_for_the_expected_time(self):
        self.assertIn("start-a", failed(run_checks(first=first_boot(alive=5))))

    def test_a_dead_firefox_fails_the_start(self):
        first = first_boot().replace("ALIVE step=start-a after=30s pid=101",
                                     "DEAD step=start-a status=1")
        self.assertIn("start-a", failed(run_checks(first=first)))

    def test_base_update_needs_the_second_generation(self):
        self.assertIn("base-update", failed(run_checks(second=second_boot(base_generation=1))))

    def test_base_update_must_keep_firefox_at_version_a(self):
        second = second_boot().replace(f"installed={A}", "installed=none")
        self.assertIn("base-update", failed(run_checks(second=second)))

    def test_store_changed_by_the_base_update_fails(self):
        self.assertIn("store-unchanged-by-base",
                      failed(run_checks(second=second_boot(store="e" * 64))))

    def test_a_firefox_step_that_changes_the_base_archive_fails(self):
        bases = (base(archive_before="1" * 64, archive_after="4" * 64), base(archive_before="3" * 64))
        self.assertIn("base-first-unchanged", failed(run_checks(bases=bases)))

    def test_a_firefox_file_in_either_base_fails(self):
        bases = (base(firefox=["usr/lib/firefox-esr/firefox-esr"]), base(archive_before="3" * 64))
        self.assertIn("base-firefox-files", failed(run_checks(bases=bases)))

    def test_the_second_base_must_differ_from_the_first(self):
        bases = (base(archive_before="1" * 64), base(archive_before="1" * 64))
        self.assertIn("base-generation-swapped", failed(run_checks(bases=bases)))

    def test_a_kernel_exception_fails_its_boot(self):
        first = first_boot(extra=["HATOS x86 kernel: exception vector=14 rip=0"])
        self.assertIn("kernel-first-boot", failed(run_checks(first=first)))

    def test_a_missing_end_marker_fails_the_boot(self):
        first = first_boot().replace("FIREFOX LIFECYCLE END status=0", "")
        self.assertIn("end-first-boot", failed(run_checks(first=first)))

    def test_a_probe_end_with_a_failure_status_fails_the_boot(self):
        second = second_boot().replace("FIREFOX LIFECYCLE END status=0", "FIREFOX LIFECYCLE END status=1")
        self.assertIn("end-second-boot", failed(run_checks(second=second)))

    def test_each_start_loads_the_test_page(self):
        # Four starts (start-a, start-b, start-a-after-rollback, start-after-base) each load the page.
        few = life.evaluate((first_boot(), second_boot()), healthy_bases(), expected_alive=30,
                            page_requests=3)
        enough = life.evaluate((first_boot(), second_boot()), healthy_bases(), expected_alive=30,
                               page_requests=4)
        self.assertIn("page-requests", failed(few))
        self.assertNotIn("page-requests", failed(enough))

    def test_every_check_has_a_name_and_a_detail(self):
        for check in run_checks():
            self.assertTrue(check.name)
            self.assertIsInstance(check.detail, str)


class ArchiveTests(unittest.TestCase):
    def test_cpio_entries_lists_names_and_contents_up_to_the_trailer(self):
        data = b"\x7fELF-prefix" + cpio_archive([("bin/init", b"init"), ("etc/hatos/x", b"x")])
        self.assertEqual(life.cpio_entries(data), [("bin/init", b"init"), ("etc/hatos/x", b"x")])

    def test_cpio_entries_ignores_the_magic_inside_file_content(self):
        content = b"070701 not a header " + b"070701" + b"\0" * 8
        data = cpio_archive([("data/blob", content)])
        self.assertEqual(life.cpio_entries(data), [("data/blob", content)])

    def test_cpio_entries_skips_the_zero_padding_before_a_page_aligned_file(self):
        # scripts/pack-initramfs.py pads with zero words before the header of a file of a page or more.
        big = b"x" * 4096
        data = (cpio_entry("bin/init", b"init") + b"\0" * 64 + cpio_entry("data/big", big)
                + b"\0" * 8 + cpio_entry("TRAILER!!!", b""))
        self.assertEqual(life.cpio_entries(data), [("bin/init", b"init"), ("data/big", big)])

    def test_cpio_entries_refuses_an_archive_without_a_trailer(self):
        with self.assertRaises(ValueError):
            life.cpio_entries(cpio_entry("bin/init", b"init"))

    def test_archive_digest_changes_when_content_or_name_changes(self):
        one = life.archive_digest(life.cpio_entries(cpio_archive([("a", b"1")])))
        same = life.archive_digest(life.cpio_entries(cpio_archive([("a", b"1")])))
        other_content = life.archive_digest(life.cpio_entries(cpio_archive([("a", b"2")])))
        other_name = life.archive_digest(life.cpio_entries(cpio_archive([("b", b"1")])))
        self.assertEqual(one, same)
        self.assertNotEqual(one, other_content)
        self.assertNotEqual(one, other_name)
        self.assertRegex(one, r"^[0-9a-f]{64}$")

    def test_firefox_files_in_an_archive_are_found_by_path_component(self):
        names = [name for name, _ in life.cpio_entries(cpio_archive([
            ("usr/bin/init", b""), ("usr/lib/firefox-esr/libxul.so", b""), ("etc/hatos/y", b""),
        ]))]
        self.assertEqual(life.smoke.firefox_files(names), ["usr/lib/firefox-esr/libxul.so"])


def manifest(version=A, files=None, revision=0):
    files = files if files is not None else [
        {"path": "bin/firefox", "sha256": "a" * 64, "size": 10, "mode": "0755"},
        {"path": "firefox-esr/browser/defaults/preferences/hatos.js", "sha256": "b" * 64,
         "size": 20, "mode": "0644"},
    ]
    return {"id": "firefox", "version": version, "revision": revision, "files": files}


class FixtureTests(unittest.TestCase):
    def test_changed_files_names_the_file_whose_bytes_differ(self):
        a = manifest()
        b = manifest(version=B, files=[
            {"path": "bin/firefox", "sha256": "a" * 64, "size": 10, "mode": "0755"},
            {"path": "firefox-esr/browser/defaults/preferences/hatos.js", "sha256": "c" * 64,
             "size": 21, "mode": "0644"},
        ])
        self.assertEqual(life.changed_files(a, b), ["firefox-esr/browser/defaults/preferences/hatos.js"])

    def test_changed_files_reports_added_and_removed_files(self):
        a = manifest()
        b = manifest(files=[{"path": "bin/firefox", "sha256": "a" * 64, "size": 10, "mode": "0755"}])
        self.assertEqual(life.changed_files(a, b), ["firefox-esr/browser/defaults/preferences/hatos.js"])

    def test_fixture_passes_with_a_new_version_and_one_changed_file(self):
        a = manifest()
        b = manifest(version=B.split("-r")[0], files=[
            {"path": "bin/firefox", "sha256": "a" * 64, "size": 10, "mode": "0755"},
            {"path": "firefox-esr/browser/defaults/preferences/hatos.js", "sha256": "c" * 64,
             "size": 21, "mode": "0644"},
        ])
        self.assertEqual(life.fixture_problems(a, b), [])

    def test_fixture_refuses_the_same_version(self):
        problems = life.fixture_problems(manifest(), manifest(files=manifest()["files"][:1] + [
            {"path": "firefox-esr/browser/defaults/preferences/hatos.js", "sha256": "c" * 64,
             "size": 21, "mode": "0644"}]))
        self.assertTrue(any("version" in problem for problem in problems))

    def test_fixture_refuses_more_than_one_changed_file(self):
        b = manifest(version="153.8.1", files=[
            {"path": "bin/firefox", "sha256": "f" * 64, "size": 10, "mode": "0755"},
            {"path": "firefox-esr/browser/defaults/preferences/hatos.js", "sha256": "c" * 64,
             "size": 21, "mode": "0644"},
        ])
        problems = life.fixture_problems(manifest(), b)
        self.assertTrue(any("changed" in problem for problem in problems))

    def test_fixture_refuses_another_package_id(self):
        b = dict(manifest(version="153.8.1"), id="other")
        self.assertTrue(any("id" in problem for problem in life.fixture_problems(manifest(), b)))

    def test_rack_pack_arguments_follow_the_release_record(self):
        package_manifest = {
            "id": "firefox", "version": "153.8.1", "revision": 0,
            "base_api": {"min": 1, "max": 1}, "licenses": "MPL-2.0",
            "source_revision": "abc", "cli": {"name": "firefox", "executable": "bin/firefox"},
            "wayland": {"name": "Firefox", "executable": "bin/firefox"},
            "origin": {"name": "Mozilla Firefox ESR", "version": "153.8.0esr", "source": "src"},
            "license_files": ["share/licenses/packages.spdx"],
        }
        args = life.rack_pack_args(package_manifest, built=1700000000,
                                   payload=Path("/p"), output=Path("/o.tar.gz"))

        def value(flag):
            return args[args.index(flag) + 1]

        self.assertEqual(value("--id"), "firefox")
        self.assertEqual(value("--version"), "153.8.1")
        self.assertEqual(value("--third-party-built"), "1700000000")
        self.assertEqual(value("--license-file"), "share/licenses/packages.spdx")
        self.assertEqual(value("--payload"), "/p")
        self.assertEqual(value("--output"), "/o.tar.gz")
        self.assertEqual(args[args.index("--cli") + 1:args.index("--cli") + 3], ["firefox", "bin/firefox"])


class ArgumentTests(unittest.TestCase):
    def test_defaults_keep_firefox_alive_for_the_probe_window(self):
        # The probe's alive default (120 s, issue #583); each lifecycle start checks the same window.
        args = life.parse_args([])
        self.assertEqual(args.alive, 120)

    def test_defaults_wait_two_hours_per_boot(self):
        # Boot 1 installs and upgrades two catalogs at up to 2300 guest seconds each (issue #567).
        args = life.parse_args([])
        self.assertEqual(args.timeout, 7200.0)

    def test_alive_time_is_bounded(self):
        for value in ("0", str(life.MAX_ALIVE + 1)):
            with self.subTest(value=value), contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit):
                    life.parse_args(["--alive", value])


if __name__ == "__main__":
    unittest.main()
