import importlib.util
from pathlib import Path
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parent.parent / "scripts"
sys.path.insert(0, str(SCRIPTS))

SPEC = importlib.util.spec_from_file_location("smoke_rust_panic", SCRIPTS / "smoke-rust-panic.py")
assert SPEC is not None and SPEC.loader is not None
SMOKE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SMOKE)

RECORD = (
    b"smp: online_cpus=4\r\n"
    b"HATOS1 kind=panic sev=fatal cpu=0 pid=0 tid=0 t=1 comm=kernel\r\n"
    b"msg=hatos.test=panic\r\n"
    b"loc=crates/hatos-kernel/src/aarch64_main.rs:137\r\n"
    b"bt=0xffffff80000ca048\r\n"
)


class PanicRecordTests(unittest.TestCase):
    def test_record_lines_stop_at_unrelated_output(self) -> None:
        record = SMOKE.panic_record(RECORD + b"other line\r\n")
        self.assertEqual(len(record), 4)
        self.assertTrue(record[0].startswith(b"HATOS1 kind=panic sev=fatal"))
        SMOKE.check_record(record)

    def test_duplicate_or_missing_record_fails(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "found 2"):
            SMOKE.panic_record(RECORD + RECORD)
        with self.assertRaisesRegex(RuntimeError, "found 0"):
            SMOKE.panic_record(b"KERNEL PANIC: old format\r\n")

    def test_missing_fields_fail(self) -> None:
        header = b"HATOS1 kind=panic sev=fatal cpu=0"
        cases = {
            "msg=": [header, b"loc=a.rs:1", b"bt=0x1"],
            "loc=": [header, b"msg=hatos.test=panic", b"bt=0x1"],
            "bt=": [header, b"msg=hatos.test=panic", b"loc=a.rs:1"],
        }
        for missing, record in cases.items():
            with self.subTest(missing=missing):
                with self.assertRaisesRegex(RuntimeError, f"lacks {missing}"):
                    SMOKE.check_record(record)


class PanicScreenTests(unittest.TestCase):
    def test_regions_match_1024x768_layout(self) -> None:
        hat, title = SMOKE.regions(1024, 768)
        self.assertEqual(hat, (448, 0, 576, 128))
        self.assertEqual(title, (368, 141, 656, 167))

    def test_ppm_parse_and_foreground_count(self) -> None:
        width, height = 4, 2
        bg = bytes(SMOKE.BACKGROUND)
        pixels = bg * 7 + bytes((255, 255, 255))
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "frame.ppm"
            path.write_bytes(b"P6\n# comment\n4 2\n255\n" + pixels)
            img = SMOKE.read_ppm(path)
            self.assertEqual(img[:2], (width, height))
            self.assertEqual(SMOKE.foreground(img, (0, 0, 4, 2)), 1)
            self.assertEqual(SMOKE.foreground(img, (0, 0, 3, 2)), 0)
            path.write_bytes(b"P5\n4 2\n255\n" + pixels)
            with self.assertRaisesRegex(RuntimeError, "unexpected PPM header"):
                SMOKE.read_ppm(path)


if __name__ == "__main__":
    unittest.main()
