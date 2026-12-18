"""Unit tests for scripts/firefox_lock.py, which writes config/firefox/packages.lock.

The generator's apk, wget and readelf calls run only inside the pinned container. These
tests cover its parsing, path relocation, symbolic-link resolution and closure rules.
"""
from pathlib import Path
import sys
import unittest


sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import firefox_lock  # noqa: E402
from firefox_lock import LockError  # noqa: E402


class ParseTests(unittest.TestCase):
    def test_info_versions_split_names_that_contain_dashes_and_digits(self):
        text = "gtk+3.0-3.24.52-r0\navahi-libs-0.9_rc5-r1\nffmpeg7-libavcodec-7.1.5-r3\n"
        self.assertEqual(firefox_lock.parse_info_versions(text), [
            ("avahi-libs", "0.9_rc5-r1"),
            ("ffmpeg7-libavcodec", "7.1.5-r3"),
            ("gtk+3.0", "3.24.52-r0"),
        ])

    def test_info_version_without_release_suffix_is_rejected(self):
        with self.assertRaises(LockError):
            firefox_lock.parse_info_versions("alsa-lib-1.2.16.1\n")

    def test_policy_url_is_the_one_listed_under_the_version(self):
        text = ("firefox-esr policy:\n"
                "  153.8.0-r0:\n"
                "    https://cdn.alpinelinux.org/v3.25/community\n")
        self.assertEqual(firefox_lock.parse_policy_url(text, "153.8.0-r0"),
                         "https://cdn.alpinelinux.org/v3.25/community")
        with self.assertRaises(LockError):
            firefox_lock.parse_policy_url(text, "1.0-r0")

    def test_installed_database_is_not_taken_as_a_repository(self):
        text = ("busybox policy:\n"
                "  1.38.0-r13:\n"
                "    lib/apk/db/installed\n"
                "    https://cdn.alpinelinux.org/v3.25/main\n")
        self.assertEqual(firefox_lock.parse_policy_url(text, "1.38.0-r13"),
                         "https://cdn.alpinelinux.org/v3.25/main")

    def test_licence_follows_the_heading(self):
        text = "alsa-lib-1.2.16.1-r0 description:\nAdvanced\n\nalsa-lib-1.2.16.1-r0 license:\nLGPL-2.1-or-later\n"
        self.assertEqual(firefox_lock.parse_licence(text), "LGPL-2.1-or-later")
        with self.assertRaises(LockError):
            firefox_lock.parse_licence("alsa-lib-1.2.16.1-r0 webpage:\nhttps://example.invalid\n")

    def test_file_list_skips_the_heading(self):
        text = "alsa-lib-1.2.16.1-r0 contains:\nusr/bin/aserver\nusr/lib/libasound.so.2\n"
        self.assertEqual(firefox_lock.parse_file_list(text), ["usr/bin/aserver", "usr/lib/libasound.so.2"])
        with self.assertRaises(LockError):
            firefox_lock.parse_file_list("x contains:\n/usr/lib/absolute\n")

    def test_readelf_dynamic_section(self):
        text = (" 0x0000000000000001 (NEEDED)             Shared library: [libc.musl-x86_64.so.1]\n"
                " 0x000000000000000e (SONAME)             Library soname: [libxul.so]\n"
                " 0x000000000000001d (RUNPATH)            Library runpath: [/usr/lib/firefox-esr]\n")
        self.assertEqual(firefox_lock.parse_readelf_dynamic(text),
                         ("libxul.so", ["libc.musl-x86_64.so.1"]))


class RelocationTests(unittest.TestCase):
    def test_firefox_directory_stays_whole(self):
        self.assertEqual(firefox_lock.relocate("usr/lib/firefox-esr/libxul.so"), "firefox-esr/libxul.so")

    def test_system_libraries_and_the_loader_go_to_lib(self):
        self.assertEqual(firefox_lock.relocate("usr/lib/libX11.so.6"), "lib/libX11.so.6")
        self.assertEqual(firefox_lock.relocate("lib/ld-musl-x86_64.so.1"), "lib/ld-musl-x86_64.so.1")

    def test_binaries_share_and_config(self):
        self.assertEqual(firefox_lock.relocate("usr/bin/firefox-esr"), "bin/firefox-esr")
        self.assertEqual(firefox_lock.relocate("usr/share/fonts/x.ttf"), "share/fonts/x.ttf")
        self.assertEqual(firefox_lock.relocate("etc/fonts/fonts.conf"), "etc/fonts/fonts.conf")

    def test_unknown_location_is_an_error(self):
        with self.assertRaises(LockError):
            firefox_lock.relocate("var/lib/something")


class LinkTests(unittest.TestCase):
    def test_relative_and_absolute_targets_resolve_inside_the_root(self):
        self.assertEqual(firefox_lock.link_target("usr/lib/libz.so", "libz.so.1"), "usr/lib/libz.so.1")
        self.assertEqual(firefox_lock.link_target("lib/libc.so", "/usr/lib/x.so"), "usr/lib/x.so")

    def test_chains_are_followed_to_the_regular_file(self):
        links = {"usr/lib/a.so": "usr/lib/b.so", "usr/lib/b.so": "usr/lib/c.so.1"}
        self.assertEqual(firefox_lock.final_target("usr/lib/a.so", links), "usr/lib/c.so.1")
        self.assertEqual(firefox_lock.final_target("usr/lib/c.so.1", links), "usr/lib/c.so.1")

    def test_loops_are_rejected(self):
        with self.assertRaises(LockError):
            firefox_lock.final_target("a", {"a": "b", "b": "a"})

    def test_soname_matches_come_before_file_name_matches(self):
        soname_index = {"libz.so.1": ["usr/lib/libz.so.1.3.1"]}
        name_index = {"libz.so.1": ["usr/lib/libz.so.1", "usr/lib/libz.so.1.3.1"]}
        self.assertEqual(firefox_lock.candidates_for("libz.so.1", soname_index, name_index),
                         ["usr/lib/libz.so.1.3.1", "usr/lib/libz.so.1"])


class ClosureTests(unittest.TestCase):
    def test_reaches_needed_libraries_and_not_dlopen_only_ones(self):
        needed_of = {
            "usr/lib/firefox-esr/libxul.so": ["libnss3.so"],
            "usr/lib/libnss3.so": [],
            "usr/lib/libsoftokn3.so": [],
        }
        soname_index = {"libnss3.so": ["usr/lib/libnss3.so"]}

        def entries_for(name):
            return firefox_lock.candidates_for(name, soname_index, {})

        reached = firefox_lock.link_closure(["usr/lib/firefox-esr/libxul.so"], needed_of,
                                            lambda path: path, entries_for)
        self.assertIn("usr/lib/libnss3.so", reached)
        self.assertNotIn("usr/lib/libsoftokn3.so", reached)

    def test_symbolic_link_with_the_needed_name_is_reached_with_its_target(self):
        needed_of = {"exe": ["libz.so.1"], "usr/lib/libz.so.1.3.1": []}
        links = {"usr/lib/libz.so.1": "usr/lib/libz.so.1.3.1"}
        name_index = {"libz.so.1": ["usr/lib/libz.so.1"]}
        soname_index = {"libz.so.1": ["usr/lib/libz.so.1.3.1"]}

        def final(path):
            return firefox_lock.final_target(path, links)

        def entries_for(name):
            return firefox_lock.candidates_for(name, soname_index, name_index)

        reached = firefox_lock.link_closure(["exe"], needed_of, final, entries_for)
        self.assertIn("usr/lib/libz.so.1", reached)
        self.assertIn("usr/lib/libz.so.1.3.1", reached)

    def test_unlinked_development_name_is_not_reached(self):
        needed_of = {"exe": ["libz.so.1"]}
        soname_index = {"libz.so.1": ["usr/lib/libz.so.1.3.1"]}
        name_index = {"libz.so.1.3.1": ["usr/lib/libz.so.1.3.1"], "libz.so": ["usr/lib/libz.so"]}

        def entries_for(name):
            return firefox_lock.candidates_for(name, soname_index, name_index)

        reached = firefox_lock.link_closure(["exe"], needed_of, lambda path: path, entries_for)
        self.assertNotIn("usr/lib/libz.so", reached)

    def test_missing_dependency_is_an_error(self):
        def entries_for(name):
            raise LockError(f"DT_NEEDED {name!r} is provided by no package in the set")

        with self.assertRaises(LockError):
            firefox_lock.link_closure(["exe"], {"exe": ["libgone.so"]}, lambda p: p, entries_for)


if __name__ == "__main__":
    unittest.main()
