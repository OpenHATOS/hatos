import importlib.util
from pathlib import Path
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parent.parent / "scripts"
sys.path.insert(0, str(SCRIPTS))
sys.path.insert(0, str(Path(__file__).resolve().parent))

SPEC = importlib.util.spec_from_file_location("smoke_rust_panic", SCRIPTS / "smoke-rust-panic.py")
assert SPEC is not None and SPEC.loader is not None
SMOKE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SMOKE)

RECORD = (
    b"smp: online_cpus=4\r\n"
    b"HATOS1 kind=panic sev=fatal cpu=0 pid=0 tid=0 t=1 comm=kernel\r\n"
    b"msg=hatos.test=panic\r\n"
    b"loc=crates/hatos-kernel/src/aarch64_main.rs:137\r\n"
    b"build=00112233aabbccdd\r\n"
    b"bt=0xffffff80000ca048\r\n"
)


class PanicRecordTests(unittest.TestCase):
    def test_record_lines_stop_at_unrelated_output(self) -> None:
        record = SMOKE.panic_record(RECORD + b"other line\r\n")
        self.assertEqual(len(record), 5)
        self.assertTrue(record[0].startswith(b"HATOS1 kind=panic sev=fatal"))
        SMOKE.check_record(record)

    def test_duplicate_or_missing_record_fails(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "found 2"):
            SMOKE.panic_record(RECORD + RECORD)
        with self.assertRaisesRegex(RuntimeError, "found 0"):
            SMOKE.panic_record(b"KERNEL PANIC: old format\r\n")

    def test_msg_must_match_exactly(self) -> None:
        build = b"build=00112233aabbccdd"
        for msg in (b"msg=hatos.test=panic!", b"msg=xhatos.test=panic", b"msg=hatos.test=panic extra"):
            with self.subTest(msg=msg):
                with self.assertRaisesRegex(RuntimeError, "lacks msg="):
                    SMOKE.check_record([b"HATOS1 kind=panic sev=fatal", msg, b"loc=a.rs:1", build, b"bt=0x1"])

    def test_missing_fields_fail(self) -> None:
        header = b"HATOS1 kind=panic sev=fatal cpu=0"
        build = b"build=00112233aabbccdd"
        cases = {
            "msg=": [header, b"loc=a.rs:1", build, b"bt=0x1"],
            "loc=": [header, b"msg=hatos.test=panic", build, b"bt=0x1"],
            "bt=": [header, b"msg=hatos.test=panic", b"loc=a.rs:1", build],
            "build=": [header, b"msg=hatos.test=panic", b"loc=a.rs:1", b"build=12", b"bt=0x1"],
        }
        for missing, record in cases.items():
            with self.subTest(missing=missing):
                with self.assertRaisesRegex(RuntimeError, f"lacks {missing}"):
                    SMOKE.check_record(record)


class BuildIdTests(unittest.TestCase):
    def test_build_must_match_and_first_frame_must_be_the_handler(self) -> None:
        from test_symbolize import STT_FUNC, write_fixture_elf

        record = SMOKE.panic_record(RECORD)
        with tempfile.TemporaryDirectory() as directory:
            elf = Path(directory) / "Image.sym"
            id_file = Path(directory) / "Image.build-id"
            id_file.write_text("00112233aabbccdd\n")
            write_fixture_elf(elf, [("hatos_kernel::obs::panic", 0x1000, 0x100, STT_FUNC)])
            fixed = [line.replace(b"0xffffff80000ca048", b"0x1010") for line in record]
            self.assertEqual(SMOKE.check_build(fixed, id_file, elf), "hatos_kernel::obs::panic+0x10")
            with self.assertRaisesRegex(RuntimeError, "panic handler"):
                SMOKE.check_build(record, id_file, elf)
            id_file.write_text("ffffffffffffffff\n")
            with self.assertRaisesRegex(RuntimeError, "expected ffffffffffffffff"):
                SMOKE.check_build(fixed, id_file, elf)


class PanicScreenTests(unittest.TestCase):
    def test_regions_match_1024x768_layout(self) -> None:
        hat, title = SMOKE.regions(1024, 768)
        # 88x56 logo at scale 3, one text row below the top edge.
        self.assertEqual(SMOKE.logo_size(), (88, 56))
        self.assertEqual(hat, (380, 13, 644, 181))
        self.assertEqual(title, (368, 194, 656, 220))

    def test_regions_keep_hat_inside_a_narrow_screen(self) -> None:
        hat, _ = SMOKE.regions(200, 4000)
        self.assertLessEqual(hat[2], 200)
        self.assertGreaterEqual(hat[0], 0)

    def test_logo_size_needs_both_constants(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "logo_data.rs"
            path.write_text("pub const LOGO_W: usize = 88;\n")
            with self.assertRaisesRegex(RuntimeError, "no LOGO_W/LOGO_H"):
                SMOKE.logo_size(path)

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
