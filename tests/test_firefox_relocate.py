"""Unit tests for scripts/firefox_relocate_linux.py (specs/001-firefox-on-hatos, T016).

The guest run needs KVM and a built Linux fallback image, so these tests cover the pure parts:
the store layout, the hard-linked store, the environment settings and the variant commands.
They never start a guest.
"""
from pathlib import Path
import sys
import tempfile
import unittest


REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / "scripts"))
import firefox_relocate_linux as relocate  # noqa: E402


class StorePathTests(unittest.TestCase):
    def test_application_directory_moves_under_lib(self):
        self.assertEqual(relocate.store_path("firefox-esr/application.ini"),
                         "lib/firefox-esr/application.ini")

    def test_other_directories_keep_their_place(self):
        for relative in ("bin/firefox-esr", "lib/libxul.so", "share/fonts/x", "etc/fonts/fonts.conf"):
            with self.subTest(relative=relative):
                self.assertEqual(relocate.store_path(relative), relative)


class StoreTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="firefox-relocate-test-")
        self.root = Path(self.directory.name)

    def tearDown(self):
        self.directory.cleanup()

    def write(self, relative: str, text: str = "x") -> None:
        path = self.root / "payload" / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def test_layout_lists_every_file_once_with_its_store_path(self):
        self.write("bin/firefox-esr")
        self.write("firefox-esr/application.ini")
        self.write("lib/ld-musl-x86_64.so.1")
        layout = relocate.store_layout(self.root / "payload")
        self.assertEqual([path for _, path in layout], [
            "bin/firefox-esr", "lib/firefox-esr/application.ini", "lib/ld-musl-x86_64.so.1",
        ])

    def test_symbolic_links_are_refused(self):
        self.write("bin/real")
        (self.root / "payload" / "bin" / "link").symlink_to("real")
        with self.assertRaisesRegex(ValueError, "symbolic link"):
            relocate.store_layout(self.root / "payload")

    def test_build_store_hard_links_the_files(self):
        self.write("bin/firefox-esr", "binary")
        self.write("firefox-esr/application.ini", "ini")
        store = self.root / "store"
        store.mkdir()
        self.assertEqual(relocate.build_store(self.root / "payload", store), 2)
        self.assertEqual((store / "lib/firefox-esr/application.ini").read_text(), "ini")
        self.assertEqual((store / "bin/firefox-esr").stat().st_ino,
                         (self.root / "payload/bin/firefox-esr").stat().st_ino)


class EnvironmentTests(unittest.TestCase):
    def test_settings_point_into_the_store(self):
        env = relocate.environment_settings("/data/s")
        self.assertEqual(env["FONTCONFIG_FILE"], "/data/s/etc/fonts/fonts.conf")
        self.assertEqual(env["GSETTINGS_SCHEMA_DIR"], "/data/s/share/glib-2.0/schemas")
        self.assertTrue(env["XDG_DATA_DIRS"].startswith("/data/s/share"))


class VariantTests(unittest.TestCase):
    def setUp(self):
        self.variants = dict(relocate.guest_variants("/data/s"))

    def test_variants_in_order(self):
        self.assertEqual(list(self.variants), [
            "shell-features", "launcher-as-shipped", "direct-exec", "version-loader-in-lib",
            "version-loader-in-app-dir", "headless-baseline", "headless-environment"])

    def test_direct_and_loader_variants_run_the_elf_in_the_store(self):
        self.assertIn("/data/s/lib/firefox-esr/firefox-esr --version", self.variants["direct-exec"])
        self.assertIn("/data/s/lib/ld-musl-x86_64.so.1 --library-path /data/s/lib:/data/s/lib/firefox-esr",
                      self.variants["version-loader-in-lib"])

    def test_app_dir_loader_is_copied_before_it_runs(self):
        command = self.variants["version-loader-in-app-dir"]
        self.assertTrue(command.startswith(
            "cp /data/s/lib/ld-musl-x86_64.so.1 /data/s/lib/firefox-esr/ld-musl-x86_64.so.1;"))
        self.assertIn("/data/s/lib/firefox-esr/ld-musl-x86_64.so.1 --library-path", command)

    def test_headless_variants_use_the_app_dir_loader(self):
        for name in ("headless-baseline", "headless-environment"):
            with self.subTest(variant=name):
                self.assertIn("/data/s/lib/firefox-esr/ld-musl-x86_64.so.1 --library-path", self.variants[name])
                self.assertIn("/data/s/lib/firefox-esr/firefox-esr --headless", self.variants[name])

    def test_launcher_variant_runs_the_shipped_wrapper(self):
        self.assertEqual(self.variants["launcher-as-shipped"],
                         "/data/s/bin/firefox-esr --version; echo status=$?")

    def test_background_run_is_one_process_and_stops_it_with_a_plain_pid(self):
        command = self.variants["headless-baseline"]
        self.assertIn(f"sleep {relocate.RUN_TIMEOUT}; kill -s TERM $pid; wait $pid", command)
        self.assertIn(f"> {relocate.GUEST_PROFILE}.log 2>&1 & pid=$!", command)
        self.assertNotIn("&&", command.split("& pid=$!")[0].split(";")[-1])

    def test_headless_variants_set_the_quiet_settings_and_the_profile(self):
        for name in ("headless-baseline", "headless-environment"):
            with self.subTest(variant=name):
                self.assertIn("MOZ_HEADLESS=1 MOZ_CRASHREPORTER_DISABLE=1", self.variants[name])
                self.assertIn(f"mkdir -p {relocate.GUEST_PROFILE}", self.variants[name])

    def test_environment_variant_sets_the_named_settings_and_baseline_does_not(self):
        command = self.variants["headless-environment"]
        for name in relocate.environment_settings("/data/s"):
            self.assertIn(f"{name}=", command)
        self.assertNotIn("FONTCONFIG_FILE=", self.variants["headless-baseline"])

    def test_no_guest_command_needs_a_tool_the_guest_lacks(self):
        for name, command in self.variants.items():
            with self.subTest(variant=name):
                self.assertNotIn("busybox", command)
                self.assertNotIn("timeout ", command)
                self.assertNotIn("tar ", command)


class DebugfsScriptTests(unittest.TestCase):
    def test_parents_are_created_before_children_and_modes_are_set(self):
        with tempfile.TemporaryDirectory(prefix="firefox-debugfs-test-") as directory:
            root = Path(directory)
            (root / "bin").mkdir()
            (root / "bin" / "firefox-esr").write_text("x")
            (root / "bin" / "firefox-esr").chmod(0o755)
            (root / "lib").mkdir()
            (root / "lib" / "a.txt").write_text("y")
            script = relocate.debugfs_script([
                (root / "bin" / "firefox-esr", "bin/firefox-esr"),
                (root / "lib" / "a.txt", "lib/firefox-esr/browser/a.txt"),
            ])
        lines = script.splitlines()
        self.assertEqual(lines[:4], [
            "mkdir /hatos-firefox-store",
            "mkdir /hatos-firefox-store/bin",
            "mkdir /hatos-firefox-store/lib",
            "mkdir /hatos-firefox-store/lib/firefox-esr",
        ])
        self.assertIn("mkdir /hatos-firefox-store/lib/firefox-esr/browser", lines)
        self.assertLess(lines.index("mkdir /hatos-firefox-store/lib/firefox-esr"),
                        lines.index("mkdir /hatos-firefox-store/lib/firefox-esr/browser"))
        self.assertIn("sif /hatos-firefox-store/bin/firefox-esr mode 0100755", lines)
        self.assertIn("sif /hatos-firefox-store/lib/firefox-esr/browser/a.txt mode 0100644", lines)
        self.assertIn(f"write {root / 'bin' / 'firefox-esr'} /hatos-firefox-store/bin/firefox-esr", lines)


class ImageSizeTests(unittest.TestCase):
    def test_reads_the_size_after_user_group_and_project(self):
        sample = ("Inode: 18   Type: regular    Mode:  0755   Flags: 0x80000\n"
                  "User:     0   Group:     0   Project:     0   Size: 1234567\n")
        self.assertEqual(relocate.image_size(sample), 1234567)

    def test_missing_size_is_none(self):
        self.assertIsNone(relocate.image_size("debugfs: stat: File not found\n"))


class TailTests(unittest.TestCase):
    def test_keeps_only_the_last_lines(self):
        text = "\n".join(str(n) for n in range(100))
        self.assertEqual(relocate.tail(text, 3), "97\n98\n99")

    def test_short_text_is_unchanged(self):
        self.assertEqual(relocate.tail("a\nb", 40), "a\nb")


if __name__ == "__main__":
    unittest.main()
