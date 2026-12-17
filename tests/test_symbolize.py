"""Tests for scripts/hatos_symbolize.py and scripts/kernel_build_id.py.

The symbol file is a tiny ELF64 written by `write_fixture_elf`: a `.text`
section at 0x1000 with two functions and a mapping symbol, plus `.symtab`,
`.strtab` and `.shstrtab`.
"""
import contextlib
import io
from pathlib import Path
import struct
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parent.parent / "scripts"
sys.path.insert(0, str(SCRIPTS))

import hatos_symbolize  # noqa: E402
import kernel_build_id  # noqa: E402

TEXT_ADDR = 0x1000
TEXT_SIZE = 0x100
STT_NOTYPE, STT_OBJECT, STT_FUNC = 0, 1, 2


def write_fixture_elf(path: Path, symbols: list[tuple[str, int, int, int]], extra: bytes = b"") -> None:
    """Write a little-endian ELF64 with `.text` and `symbols` (name, value, size, type).

    `extra` is appended inside `.text`, for build-ID slot tests.
    """
    text = bytes(TEXT_SIZE - len(extra)) + extra
    strtab = b"\0"
    syms = [bytes(24)]
    for name, value, size, kind in symbols:
        offset = len(strtab)
        strtab += name.encode() + b"\0"
        # st_name, st_info (GLOBAL << 4 | type), st_other, st_shndx=1 (.text), st_value, st_size
        syms.append(struct.pack("<IBBHQQ", offset, (1 << 4) | kind, 0, 1, value, size))
    symtab = b"".join(syms)
    shstrtab = b"\0.text\0.symtab\0.strtab\0.shstrtab\0"
    text_off = 64
    symtab_off = text_off + len(text)
    strtab_off = symtab_off + len(symtab)
    shstr_off = strtab_off + len(strtab)
    sh_off = (shstr_off + len(shstrtab) + 7) & ~7
    header = struct.pack(
        "<4sBBBBB7xHHIQQQIHHHHHH",
        b"\x7fELF", 2, 1, 1, 0, 0,  # ELFCLASS64, little endian, version 1
        2, 0xB7, 1, TEXT_ADDR, 0, sh_off,  # ET_EXEC, EM_AARCH64, version, entry, phoff, shoff
        0, 64, 0, 0, 64, 5, 4,  # flags, ehsize, phentsize, phnum, shentsize, shnum, shstrndx
    )

    def section(name: int, kind: int, flags: int, addr: int, off: int, size: int,
                link: int = 0, info: int = 0, entsize: int = 0) -> bytes:
        return struct.pack("<IIQQQQIIQQ", name, kind, flags, addr, off, size, link, info, 1, entsize)

    sections = [
        bytes(64),
        section(1, 1, 0x6, TEXT_ADDR, text_off, len(text)),  # .text: PROGBITS, ALLOC|EXECINSTR
        section(7, 2, 0, 0, symtab_off, len(symtab), link=3, info=1, entsize=24),  # .symtab
        section(15, 3, 0, 0, strtab_off, len(strtab)),  # .strtab
        section(23, 3, 0, 0, shstr_off, len(shstrtab)),  # .shstrtab
    ]
    data = header + text + symtab + strtab + shstrtab
    data += bytes(sh_off - len(data)) + b"".join(sections)
    path.write_bytes(data)


FIXTURE_SYMBOLS = [
    ("alpha", 0x1000, 0x20, STT_FUNC),
    ("beta", 0x1040, 0x40, STT_FUNC),
    ("$x", 0x1000, 0, STT_NOTYPE),  # AArch64 mapping symbol: never a name
    ("table", 0x10C0, 0x10, STT_OBJECT),
]

RECORD = (
    "boot noise\r\n"
    "HATOS1 kind=panic sev=fatal cpu=0 pid=0 tid=0 t=1 comm=kernel\r\n"
    "msg=boom\r\n"
    "loc=src/a.rs:3\r\n"
    "build=00112233aabbccdd\r\n"
    "bt=0x1010\r\n"
    "bt=0x1047\r\n"
    "bt=0x1030\r\n"
    "bt=0xffff0000\r\n"
    "unrelated line\r\n"
)


class SymbolizeTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.elf = self.dir / "kernel.sym"
        write_fixture_elf(self.elf, FIXTURE_SYMBOLS)
        self.symbols = hatos_symbolize.load_symbols(self.elf)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def test_symbolize_resolves_known_address_in_fixture(self) -> None:
        self.assertEqual(hatos_symbolize.lookup(self.symbols, 0x1010), "alpha+0x10")
        self.assertEqual(hatos_symbolize.lookup(self.symbols, 0x1040), "beta+0x0")
        self.assertEqual(hatos_symbolize.lookup(self.symbols, 0x107F), "beta+0x3f")
        lines = hatos_symbolize.symbolize(RECORD, self.symbols)
        self.assertIn("bt=0x1010 alpha+0x10", lines)
        self.assertIn("bt=0x1047 beta+0x7", lines)

    def test_symbolize_marks_unknown_address(self) -> None:
        # In the gap between alpha (ends 0x1020) and beta, outside the image,
        # and inside a data object: none of these is a function.
        for address in (0x1030, 0xFFFF0000, 0x10C4, 0x0FFF):
            with self.subTest(address=hex(address)):
                self.assertIsNone(hatos_symbolize.lookup(self.symbols, address))
        lines = hatos_symbolize.symbolize(RECORD, self.symbols)
        self.assertIn("bt=0x1030 ?? (unknown)", lines)
        self.assertIn("bt=0xffff0000 ?? (unknown)", lines)

    def test_record_lines_are_kept_and_noise_dropped(self) -> None:
        lines = hatos_symbolize.symbolize(RECORD, self.symbols)
        self.assertEqual(lines[0], "HATOS1 kind=panic sev=fatal cpu=0 pid=0 tid=0 t=1 comm=kernel")
        self.assertIn("msg=boom", lines)
        self.assertIn("build=00112233aabbccdd", lines)
        self.assertNotIn("boot noise", lines)
        self.assertNotIn("unrelated line", lines)

    def test_body_without_header_is_accepted(self) -> None:
        # The `body` column of a hatos_events row has no header line.
        lines = hatos_symbolize.symbolize("msg=x\nbt=0x1001\n", self.symbols)
        self.assertEqual(lines, ["msg=x", "bt=0x1001 alpha+0x1"])

    @unittest.skipUnless(hatos_symbolize.shutil.which("c++filt"), "c++filt not installed")
    def test_rust_v0_names_are_demangled_without_crate_hashes(self) -> None:
        mangled = "_RNvCs9pK72OAR4pf_11kernel_core5hello"
        self.assertEqual(hatos_symbolize.demangle([mangled]), {mangled: "kernel_core::hello"})

    def test_demangle_without_tool_keeps_names(self) -> None:
        original = hatos_symbolize.shutil.which
        hatos_symbolize.shutil.which = lambda _name: None
        try:
            self.assertEqual(hatos_symbolize.demangle(["_RNvx"]), {"_RNvx": "_RNvx"})
        finally:
            hatos_symbolize.shutil.which = original

    def test_main_prints_frames_and_warns_on_build_mismatch(self) -> None:
        record = self.dir / "record.txt"
        record.write_text(RECORD)
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = hatos_symbolize.main([str(record), str(self.elf)])
        self.assertEqual(code, 0)
        self.assertIn("bt=0x1010 alpha+0x10\n", out.getvalue())
        # The fixture has no build-ID slot, so the record's build= cannot be checked.
        self.assertIn("no build ID", err.getvalue())

    def test_main_rejects_file_that_is_not_elf(self) -> None:
        record = self.dir / "record.txt"
        record.write_text(RECORD)
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            code = hatos_symbolize.main([str(record), str(record)])
        self.assertEqual(code, 2)
        self.assertIn("not an ELF64", err.getvalue())

    def test_malformed_elf_is_a_value_error_not_a_crash(self) -> None:
        good = self.elf.read_bytes()
        sh_off = struct.unpack_from("<Q", good, 0x28)[0]
        symtab_header = sh_off + 2 * 64

        def patched(offset: int, fmt: str, value: int) -> bytes:
            data = bytearray(good)
            struct.pack_into(fmt, data, offset, value)
            return bytes(data)

        cases = {
            "huge shoff": patched(0x28, "<Q", 2**64 - 1),
            "shoff past end": patched(0x28, "<Q", len(good)),
            "small shentsize": patched(0x3A, "<H", 8),
            "symtab past end": patched(symtab_header + 24, "<Q", 2**63),
            "symtab size past end": patched(symtab_header + 32, "<Q", len(good)),
            "bad link": patched(symtab_header + 40, "<I", 99),
            "truncated": good[: sh_off + 100],
        }
        bad = self.dir / "bad.sym"
        for name, data in cases.items():
            with self.subTest(name=name):
                bad.write_bytes(data)
                with self.assertRaises(ValueError):
                    hatos_symbolize.load_symbols(bad)
        # And the command line reports it with exit status 2.
        bad.write_bytes(cases["huge shoff"])
        record = self.dir / "record.txt"
        record.write_text(RECORD)
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            code = hatos_symbolize.main([str(record), str(bad)])
        self.assertEqual(code, 2)
        self.assertIn("malformed ELF", err.getvalue())

    def test_panic_record_requires_exactly_one_header(self) -> None:
        log = RECORD.encode()
        record = hatos_symbolize.panic_record(log)
        self.assertEqual(record[0][:6], b"HATOS1")
        self.assertEqual(record[-1], b"bt=0xffff0000")
        with self.assertRaisesRegex(RuntimeError, "found 2"):
            hatos_symbolize.panic_record(log + log)
        with self.assertRaisesRegex(RuntimeError, "found 0"):
            hatos_symbolize.panic_record(b"nothing here\n")


class BuildIdTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def slot_elf(self, name: str = "kernel.sym") -> Path:
        path = self.dir / name
        write_fixture_elf(path, FIXTURE_SYMBOLS, extra=kernel_build_id.MAGIC + bytes(8))
        return path

    def test_stamp_writes_hash_into_slot_and_is_idempotent(self) -> None:
        path = self.slot_elf()
        self.assertEqual(kernel_build_id.read(path.read_bytes()), "0" * 16)
        first = kernel_build_id.stamp(path)
        self.assertRegex(first, r"^[0-9a-f]{16}$")
        self.assertNotEqual(first, "0" * 16)
        self.assertEqual(kernel_build_id.read(path.read_bytes()), first)
        self.assertEqual(kernel_build_id.stamp(path), first)

    def test_stamp_depends_on_image_content(self) -> None:
        one = self.slot_elf("one")
        two = self.slot_elf("two")
        two.write_bytes(two.read_bytes() + b"\0")
        self.assertNotEqual(kernel_build_id.stamp(one), kernel_build_id.stamp(two))

    def test_stamp_requires_exactly_one_slot(self) -> None:
        path = self.dir / "none"
        path.write_bytes(b"no slot")
        with self.assertRaisesRegex(ValueError, "found 0"):
            kernel_build_id.stamp(path)
        path.write_bytes((kernel_build_id.MAGIC + bytes(8)) * 2)
        with self.assertRaisesRegex(ValueError, "found 2"):
            kernel_build_id.stamp(path)

    def test_cli_writes_id_file(self) -> None:
        path = self.slot_elf()
        id_file = self.dir / "Image.build-id"
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(kernel_build_id.main(["stamp", str(path), "--id-file", str(id_file)]), 0)
        self.assertEqual(id_file.read_text(), out.getvalue())
        self.assertEqual(id_file.read_text().strip(), kernel_build_id.read(path.read_bytes()))

    def test_symbolize_checks_build_id(self) -> None:
        path = self.slot_elf()
        build = kernel_build_id.stamp(path)
        record = self.dir / "record.txt"
        for value, expected in ((build, ""), ("00112233aabbccdd", "does not match")):
            with self.subTest(value=value):
                record.write_text(f"msg=x\nbuild={value}\nbt=0x1010\n")
                err = io.StringIO()
                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err):
                    self.assertEqual(hatos_symbolize.main([str(record), str(path)]), 0)
                if expected:
                    self.assertIn(expected, err.getvalue())
                else:
                    self.assertEqual(err.getvalue(), "")


if __name__ == "__main__":
    unittest.main()
