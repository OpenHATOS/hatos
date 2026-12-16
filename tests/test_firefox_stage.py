"""Unit tests for scripts/firefox_stage.py, which places the Firefox payload in the throwaway image.

The planner reads config/firefox/packages.lock. The real lock is used with an empty stand-in
payload: each record's payload file is created, so the counts match the lock and no Firefox
binary is needed. These tests are part of specs/001-firefox-on-hatos T015 and never ship.
"""
from pathlib import Path
import sys
import tempfile
import unittest


REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / "scripts"))
from firefox_stage import Item, OverlayError, overlay_items, overlay_plan  # noqa: E402

LOCK = REPO / "config" / "firefox" / "packages.lock"


def touch(root: Path, relative: str) -> None:
    path = root / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.touch()


class OverlayItemsTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="firefox-stage-test-")
        self.payload = Path(self.directory.name)

    def tearDown(self):
        self.directory.cleanup()

    def test_usr_paths_keep_their_package_path(self):
        touch(self.payload, "bin/firefox-esr")
        touch(self.payload, "firefox-esr/application.ini")
        lock = ("package firefox-esr 153.8.0-r0 url digest GPL\n"
                "file usr/bin/firefox-esr bin/firefox-esr firefox-esr 755 yes\n"
                "file usr/lib/firefox-esr/application.ini firefox-esr/application.ini firefox-esr 644 yes\n")
        self.assertEqual(overlay_items(lock, self.payload), [
            Item("/usr/bin/firefox-esr", self.payload / "bin/firefox-esr", "usr/bin/firefox-esr"),
            Item("/usr/lib/firefox-esr/application.ini", self.payload / "firefox-esr/application.ini",
                 "usr/lib/firefox-esr/application.ini"),
        ])

    def test_root_paths_keep_their_package_path(self):
        touch(self.payload, "bin/busybox")
        lock = "file bin/busybox bin/busybox busybox 755 yes\n"
        self.assertEqual(overlay_items(lock, self.payload),
                         [Item("/bin/busybox", self.payload / "bin/busybox", "bin/busybox")])

    def test_link_records_name_the_guest_link_and_its_copy(self):
        touch(self.payload, "bin/pkgconf")
        touch(self.payload, "bin/pkg-config")
        lock = "link usr/bin/pkg-config bin/pkg-config pkgconf bin/pkgconf yes\n"
        self.assertEqual(overlay_items(lock, self.payload),
                         [Item("/usr/bin/pkg-config", self.payload / "bin/pkg-config", "usr/bin/pkg-config")])

    def test_comments_blank_lines_and_other_records_are_skipped(self):
        touch(self.payload, "bin/x")
        lock = "# a comment\n\npackage a 1 url digest GPL\nfile usr/bin/x bin/x a 755 yes\n"
        self.assertEqual(len(overlay_items(lock, self.payload)), 1)

    def test_missing_payload_file_is_refused(self):
        lock = "file usr/bin/firefox-esr bin/firefox-esr firefox-esr 755 yes\n"
        with self.assertRaisesRegex(OverlayError, "missing"):
            overlay_items(lock, self.payload)

    def test_malformed_record_is_refused(self):
        lock = "file usr/bin/firefox-esr bin/firefox-esr firefox-esr\n"
        with self.assertRaisesRegex(OverlayError, "6 fields"):
            overlay_items(lock, self.payload)

    def test_destinations_outside_the_payload_are_refused(self):
        for dest in ("/etc/passwd", "../outside", "bin/../../outside"):
            lock = f"file usr/bin/x {dest} a 755 yes\n"
            with self.subTest(dest=dest), self.assertRaises(OverlayError):
                overlay_items(lock, self.payload)

    def test_source_outside_the_package_is_refused(self):
        touch(self.payload, "bin/x")
        lock = "file /usr/bin/x bin/x a 755 yes\n"
        with self.assertRaises(OverlayError):
            overlay_items(lock, self.payload)

    def test_real_lock_has_one_item_per_file_and_link_record(self):
        lock_text = LOCK.read_text()
        records = [line.split() for line in lock_text.splitlines()
                   if line.split() and line.split()[0] in ("file", "link")]
        for fields in records:
            touch(self.payload, fields[2])
        items = overlay_items(lock_text, self.payload)
        self.assertEqual(len(items), len(records))
        self.assertTrue(all(item.guest.startswith("/") for item in items))
        self.assertIn("/usr/lib/firefox-esr/application.ini",
                      [item.guest for item in items])


class OverlayPlanTests(unittest.TestCase):
    def test_base_paths_are_kept_and_reported(self):
        items = [Item("/usr/lib/libz.so", Path("a"), "usr/lib/libz.so"),
                 Item("/usr/bin/firefox-esr", Path("b"), "usr/bin/firefox-esr")]
        plan = overlay_plan(items, {"/usr/lib/libz.so"}, set())
        self.assertEqual(plan.to_add, [("/usr/bin/firefox-esr", Path("b"))])
        self.assertEqual(plan.base_kept, ["/usr/lib/libz.so"])
        self.assertEqual(plan.duplicates, [])

    def test_no_collisions_adds_everything(self):
        items = [Item("/usr/bin/x", Path("x"), "usr/bin/x")]
        plan = overlay_plan(items, set(), set())
        self.assertEqual(plan.to_add, [("/usr/bin/x", Path("x"))])
        self.assertEqual((plan.base_kept, plan.duplicates), ([], []))

    def test_paths_under_a_base_symlink_are_kept(self):
        items = [Item("/usr/share/X11/xkb/compat/basic", Path("a"), "usr/share/X11/xkb/compat/basic")]
        plan = overlay_plan(items, set(), {"/usr/share/X11/xkb"})
        self.assertEqual(plan.to_add, [])
        self.assertEqual(plan.base_kept, ["/usr/share/X11/xkb/compat/basic"])

    def test_one_alpine_file_listed_twice_is_a_duplicate_not_a_conflict(self):
        items = [Item("/usr/bin/x", Path("a"), "usr/bin/x"), Item("/usr/bin/x", Path("b"), "usr/bin/x")]
        plan = overlay_plan(items, set(), set())
        self.assertEqual(plan.to_add, [("/usr/bin/x", Path("a"))])
        self.assertEqual(plan.duplicates, ["/usr/bin/x"])

    def test_two_alpine_files_for_one_guest_path_are_refused(self):
        items = [Item("/usr/bin/x", Path("a"), "usr/bin/x"), Item("/usr/bin/x", Path("b"), "usr/lib/x")]
        with self.assertRaisesRegex(OverlayError, "two Alpine files"):
            overlay_plan(items, set(), set())

    def test_real_lock_duplicates_are_the_xkb_pairs(self):
        lock_text = LOCK.read_text()
        records = [line.split() for line in lock_text.splitlines()
                   if line.split() and line.split()[0] in ("file", "link")]
        with tempfile.TemporaryDirectory(prefix="firefox-stage-lock-") as directory:
            payload = Path(directory)
            for fields in records:
                touch(payload, fields[2])
            items = overlay_items(lock_text, payload)
        plan = overlay_plan(items, set(), {"/usr/share/xkeyboard-config-2-not-in-lock"})
        self.assertEqual(len(plan.duplicates), 295, "one duplicate per xkeyboard-config-2 file")
        self.assertEqual(len(plan.to_add) + len(plan.duplicates) + len(plan.base_kept), len(records))
        self.assertEqual(len({guest for guest, _ in plan.to_add}), len(plan.to_add))


if __name__ == "__main__":
    unittest.main()
