"""The Firefox package's desktop entry (specs/001-firefox-on-hatos, T093, FR-009).

`config/firefox/hatos-firefox.desktop` is the entry the package ships. Hat Rack refuses an
entry with an `Exec` key, so the entry names no command: Rack writes `rack launch firefox`
itself. The build replaces Alpine's entry, which runs `firefox-esr`, with this one.
"""
from pathlib import Path
import unittest


ROOT = Path(__file__).resolve().parents[1]
ENTRY = ROOT / "config" / "firefox" / "hatos-firefox.desktop"
LOCK = ROOT / "config" / "firefox" / "packages.lock"
BUILD = ROOT / "scripts" / "build-firefox-package.sh"
UPSTREAM_ENTRY = "org.mozilla.firefox-esr.desktop"


def entry_keys(text):
    keys = {}
    in_entry = False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_entry = stripped == "[Desktop Entry]"
            continue
        if in_entry and "=" in stripped and not stripped.startswith("#"):
            key, value = stripped.split("=", 1)
            keys[key] = value
    return keys


class FirefoxDesktopEntryTests(unittest.TestCase):
    def setUp(self):
        self.keys = entry_keys(ENTRY.read_text())

    def test_the_entry_is_an_application_with_a_name(self):
        self.assertEqual(self.keys.get("Type"), "Application")
        self.assertTrue(self.keys.get("Name"))

    def test_the_entry_names_no_command_or_directory(self):
        for key in ("Exec", "TryExec", "Path"):
            self.assertNotIn(key, self.keys)

    def test_the_icon_is_a_file_that_the_lock_puts_in_the_payload(self):
        icon = self.keys["Icon"]
        destinations = {line.split()[2] for line in LOCK.read_text().splitlines()
                        if line.split() and line.split()[0] in ("file", "link")}

        self.assertTrue(icon.startswith("share/icons/"), icon)
        self.assertIn(icon, destinations)

    def test_the_build_installs_this_entry_and_drops_the_upstream_one(self):
        build = BUILD.read_text()

        self.assertIn("config/firefox/hatos-firefox.desktop", build)
        self.assertIn(f"share/applications/{UPSTREAM_ENTRY}", build)


if __name__ == "__main__":
    unittest.main()
