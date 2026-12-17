"""Host tests for scripts/gen-panic-logo.py (no ImageMagick needed)."""
import importlib.util
from pathlib import Path
import re
import unittest

SCRIPTS = Path(__file__).resolve().parent.parent / "scripts"
SPEC = importlib.util.spec_from_file_location("gen_panic_logo", SCRIPTS / "gen-panic-logo.py")
assert SPEC is not None and SPEC.loader is not None
GEN = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GEN)


class PanicLogoTests(unittest.TestCase):
    def test_checked_in_rows_match_their_hash(self) -> None:
        text = GEN.OUT.read_text()
        rows = GEN.file_rows(text)
        self.assertTrue(rows)
        self.assertTrue(all(len(row) == len(rows[0]) <= GEN.MAX_SIZE for row in rows))
        self.assertIn(f"// rows-sha256: {GEN.rows_hash(rows)}", text)

    def test_a_hand_edited_row_changes_the_hash(self) -> None:
        rows = GEN.file_rows(GEN.OUT.read_text())
        edited = [("5" if rows[0][0] == "." else ".") + rows[0][1:]] + rows[1:]
        self.assertNotEqual(GEN.rows_hash(rows), GEN.rows_hash(edited))

    def test_palette_matches_rustfmt_layout(self) -> None:
        short = GEN.palette_rs([0x101828, 0xFFFFFF])
        self.assertEqual(short, "pub const PALETTE: [u32; 2] = [0x10_1828, 0xFF_FFFF];")
        long = GEN.palette_rs(list(range(0x100000, 0x100000 + 9)))
        lines = long.split("\n")
        self.assertEqual(lines[0], "pub const PALETTE: [u32; 9] = [")
        self.assertEqual(lines[-1], "];")
        self.assertTrue(all(len(line) <= 100 for line in lines))

    @staticmethod
    def _palette() -> list[int]:
        text = GEN.OUT.read_text()
        block = text.split("pub const PALETTE", 1)[1].split("];", 1)[0]
        return [int(v.replace("_", ""), 16) for v in re.findall(r"0x[0-9A-F_]+", block)]

    def test_checked_in_palette_is_what_the_generator_writes(self) -> None:
        self.assertIn(GEN.palette_rs(self._palette()), GEN.OUT.read_text())


if __name__ == "__main__":
    unittest.main()
