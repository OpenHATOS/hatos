#!/usr/bin/env python3
"""Turn the `bt=` lines of a HATOS1 kernel panic record into function names.

Usage:
    hatos_symbolize.py RECORD_FILE SYMBOLS_ELF

RECORD_FILE is a serial log, a panic datagram, or the `body` column of a
`hatos_events` row (`-` reads standard input). When it holds a `HATOS1` header
the first record is used; otherwise every `msg=`, `loc=`, `build=` and `bt=`
line is. SYMBOLS_ELF is the ELF64 symbol file the kernel build wrote, for
example `build/rust-kernel/Image.sym` for the AArch64 Rust kernel.

Each record line is printed; each `bt=0x<addr>` line gets the function and
offset, `bt=0x... name+0xoff`, or `?? (unknown)` when no function in the
symbol table covers the address. Names are demangled with `c++filt` when it
is installed. If the record's `build=` differs from the build ID in the
symbol file, a warning goes to standard error: the names are then likely wrong.

Only ELF symbol files are read. The x86-64 UEFI kernel is a PE image with a
separate PDB, which this script does not parse (see docs/observability.md).
"""
from __future__ import annotations

import bisect
from dataclasses import dataclass
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import kernel_build_id  # noqa: E402

HEADER = b"HATOS1 "
PANIC_HEADER = b"HATOS1 kind=panic sev=fatal"
BODY_KEYS = ("msg=", "loc=", "build=", "bt=", "...truncated")
UNKNOWN = "?? (unknown)"
CRATE_HASH = re.compile(r"\[[0-9a-f]{16}\]")

SHT_SYMTAB = 2
SHF_EXECINSTR = 0x4
STT_NOTYPE, STT_FUNC = 0, 2
SHN_LORESERVE = 0xFF00


@dataclass(frozen=True)
class Symbol:
    """One code symbol: start address, size (0 for a label), name, section end."""

    value: int
    size: int
    name: str
    section_end: int


class Symbols:
    """Code symbols of one ELF file, sorted by address."""

    def __init__(self, symbols: list[Symbol]) -> None:
        # At one address prefer a sized symbol (a function) over a label.
        symbols.sort(key=lambda s: (s.value, s.size == 0))
        unique: list[Symbol] = []
        for sym in symbols:
            if not unique or unique[-1].value != sym.value:
                unique.append(sym)
        self.symbols = unique
        self.values = [s.value for s in unique]

    def find(self, address: int) -> tuple[str, int] | None:
        """The (name, offset) of the function covering `address`, or None."""
        index = bisect.bisect_right(self.values, address) - 1
        if index < 0:
            return None
        sym = self.symbols[index]
        end = sym.value + sym.size if sym.size else sym.section_end
        if address >= end:
            return None
        return sym.name, address - sym.value


def load_symbols(path: Path) -> Symbols:
    """Read the function and label symbols in executable sections of an ELF64 file.

    Raises ValueError for a file that is not ELF64 little-endian or whose
    section or symbol tables point outside it.
    """
    data = path.read_bytes()
    if len(data) < 64 or data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        raise ValueError(f"{path}: not an ELF64 little-endian file")
    try:
        return _parse_symbols(path, data)
    except (struct.error, IndexError, OverflowError) as error:
        raise ValueError(f"{path}: malformed ELF ({error})") from error


def _parse_symbols(path: Path, data: bytes) -> Symbols:
    shoff, = struct.unpack_from("<Q", data, 0x28)
    shentsize, shnum = struct.unpack_from("<HH", data, 0x3A)
    if shentsize < 64 or shoff + shnum * shentsize > len(data):
        raise ValueError(f"{path}: malformed ELF (section headers outside the file)")
    sections = [struct.unpack_from("<IIQQQQIIQQ", data, shoff + i * shentsize) for i in range(shnum)]
    symbols: list[Symbol] = []
    for _, kind, _, _, offset, size, link, _, _, entsize in sections:
        if kind != SHT_SYMTAB or not entsize:
            continue
        str_off, str_size = sections[link][4], sections[link][5]
        if offset + size > len(data) or str_off + str_size > len(data) or entsize < 24:
            raise ValueError(f"{path}: malformed ELF (symbol table outside the file)")
        strtab = data[str_off:str_off + str_size]
        for at in range(offset, offset + size - 23, entsize):
            name_off, info, _, shndx, value, sym_size = struct.unpack_from("<IBBHQQ", data, at)
            if info & 0xF not in (STT_NOTYPE, STT_FUNC) or shndx == 0 or shndx >= SHN_LORESERVE:
                continue
            _, _, flags, addr, _, sec_size, _, _, _, _ = sections[shndx]
            if not flags & SHF_EXECINSTR:
                continue
            name = strtab[name_off:strtab.index(b"\0", name_off)].decode(errors="replace")
            if not name or name.startswith("$"):
                continue  # AArch64/ARM mapping symbols ($x, $d) mark code and data, not functions
            symbols.append(Symbol(value, sym_size, name, addr + sec_size))
    if not symbols:
        raise ValueError(f"{path}: no function symbols (stripped?)")
    return Symbols(symbols)


def lookup(symbols: Symbols, address: int) -> str | None:
    """`name+0xoffset` for `address`, or None when no function covers it."""
    found = symbols.find(address)
    if found is None:
        return None
    name, offset = found
    return f"{name}+{offset:#x}"


def demangle(names: list[str]) -> dict[str, str]:
    """Demangled form of each name via `c++filt`; names map to themselves without it."""
    tool = shutil.which("c++filt")
    if not tool or not names:
        return {name: name for name in names}
    result = subprocess.run([tool], input="\n".join(names) + "\n", capture_output=True,
                            text=True, check=False)
    out = result.stdout.splitlines()
    if result.returncode != 0 or len(out) != len(names):
        return {name: name for name in names}
    # Rust v0 names carry crate disambiguators such as `core[6daa37db9f27d087]`.
    return {name: CRATE_HASH.sub("", text) for name, text in zip(names, out)}


def record_lines(text: str) -> list[str]:
    """The lines of the first record in `text`, or its body lines when it has no header."""
    lines = [line.rstrip("\r") for line in text.split("\n")]
    header = next((i for i, line in enumerate(lines) if line.startswith(HEADER.decode())), None)
    if header is None:
        return [line for line in lines if line.startswith(BODY_KEYS)]
    record = [lines[header]]
    for line in lines[header + 1:]:
        if not line.startswith(BODY_KEYS):
            break
        record.append(line)
    return record


def panic_record(log: bytes) -> list[bytes]:
    """The lines (header first) of the single panic record in a serial log.

    Raises RuntimeError unless `log` holds exactly one panic header. Used by the
    panic smoke tests.
    """
    count = log.count(PANIC_HEADER)
    if count != 1:
        raise RuntimeError(f"expected exactly one panic record on serial, found {count}")
    text = log[log.index(PANIC_HEADER):].decode("utf-8", errors="surrogateescape")
    return [line.encode("utf-8", errors="surrogateescape") for line in record_lines(text)]


def frame_address(line: str) -> int | None:
    """The address of a `bt=0x<hex>` line, or None."""
    if not line.startswith("bt=0x"):
        return None
    try:
        return int(line[5:].split()[0], 16)
    except (ValueError, IndexError):
        return None


def symbolize(text: str, symbols: Symbols) -> list[str]:
    """Record lines of `text` with every `bt=` line resolved."""
    lines = record_lines(text)
    found = {line: symbols.find(addr) for line in lines if (addr := frame_address(line)) is not None}
    names = demangle(sorted({hit[0] for hit in found.values() if hit}))
    out = []
    for line in lines:
        if line in found:
            hit = found[line]
            line = f"{line} {names[hit[0]]}+{hit[1]:#x}" if hit else f"{line} {UNKNOWN}"
        out.append(line)
    return out


def build_warning(lines: list[str], symbol_data: bytes) -> str | None:
    """A warning when the record's `build=` cannot be matched to the symbol file."""
    recorded = next((line[6:].strip() for line in lines if line.startswith("build=")), None)
    expected = kernel_build_id.read(symbol_data)
    if recorded is None:
        return "record has no build= line; cannot check it against the symbol file"
    if expected is None:
        return "symbol file has no build ID slot; cannot check build="
    if recorded == "0" * 16:
        return "record has build=0000000000000000 (unstamped kernel); names may be wrong"
    if recorded != expected:
        return f"build={recorded} does not match the symbol file's build ID {expected}; names are likely wrong"
    return None


def main(argv: list[str] | None = None) -> int:
    args = sys.argv[1:] if argv is None else argv
    if len(args) != 2:
        print("usage: hatos_symbolize.py RECORD_FILE SYMBOLS_ELF", file=sys.stderr)
        return 2
    record_path, elf_path = args
    try:
        text = sys.stdin.read() if record_path == "-" else Path(record_path).read_text(errors="replace")
        symbol_data = Path(elf_path).read_bytes()
        symbols = load_symbols(Path(elf_path))
    except (OSError, ValueError) as error:
        print(f"hatos_symbolize: {error}", file=sys.stderr)
        return 2
    lines = symbolize(text, symbols)
    warning = build_warning(lines, symbol_data)
    if warning:
        print(f"hatos_symbolize: warning: {warning}", file=sys.stderr)
    for line in lines:
        print(line)
    return 0


if __name__ == "__main__":
    sys.exit(main())
