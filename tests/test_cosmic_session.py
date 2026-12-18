"""The COSMIC session reads Hat Rack's published desktop entries (specs/001-firefox-on-hatos, T093).

Hat Rack writes each installed package's desktop entry under `<store>/share/applications`
(crates/hatos-rack/src/store.rs). `config/cosmic-vm/session.sh` must put `<store>/share` in
`XDG_DATA_DIRS` before the session starts, so that the launcher reads the entries. The store
path is the one `crates/hatos-rack/src/main.rs` uses; these tests fail if the two drift apart.
"""
from pathlib import Path
import re
import subprocess
import unittest


ROOT = Path(__file__).resolve().parents[1]
SESSION = ROOT / "config" / "cosmic-vm" / "session.sh"
RACK_MAIN = ROOT / "crates" / "hatos-rack" / "src" / "main.rs"


class CosmicSessionDesktopEntryTests(unittest.TestCase):
    def setUp(self):
        self.lines = SESSION.read_text().splitlines()

    def store(self):
        match = re.search(r'^const STORE: &str = "([^"]+)";', RACK_MAIN.read_text(), re.M)
        self.assertIsNotNone(match, "the Rack store constant is missing")
        return match.group(1)

    def test_xdg_data_dirs_lists_the_rack_share_directory_before_the_system_directories(self):
        exports = [line for line in self.lines if line.startswith("export XDG_DATA_DIRS=")]

        self.assertEqual(len(exports), 1, exports)
        self.assertEqual(exports[0], f"export XDG_DATA_DIRS={self.store()}/share:"
                                     "/usr/local/share:/usr/share")

    def test_the_export_comes_before_the_session_is_started(self):
        export = next(i for i, line in enumerate(self.lines)
                      if line.startswith("export XDG_DATA_DIRS="))
        start = next(i for i, line in enumerate(self.lines) if line.startswith("exec "))

        self.assertLess(export, start)

    def test_the_script_parses(self):
        subprocess.run(["sh", "-n", str(SESSION)], check=True)


if __name__ == "__main__":
    unittest.main()
