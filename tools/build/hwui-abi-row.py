#!/usr/bin/env python3
"""Print the function part of a `hwui_abi` row for one libhwui.so.

usage: hwui-abi-row.py <libhwui.so>            print the row
       hwui-abi-row.py --check <libhwui.so>    compare it with window_replay.c

The addresses come from the symbols in `.gnu_debugdata`. The field offsets in
the row are not symbols: read them from the disassembly (docs/IMAGE_ABI_NOTEBOOK.md,
"libhwui window replay").
"""
import lzma
import re
import struct
import sys
from pathlib import Path

SOURCE = Path(__file__).resolve().parents[2] / "crates/raydo-art/shim/window_replay.c"
NAMES = re.compile(r'X\((\w+), "(_Z\w+)"\)')


def sections(elf):
    shoff = struct.unpack_from("<Q", elf, 0x28)[0]
    size, count, names = struct.unpack_from("<HHH", elf, 0x3A)
    rows = [struct.unpack_from("<IIQQQQIIQQ", elf, shoff + i * size) for i in range(count)]
    strings = rows[names][4]
    result = {}
    for row in rows:
        end = elf.index(b"\0", strings + row[0])
        result[elf[strings + row[0] : end].decode()] = row
    return result


def symbols(elf):
    table = sections(elf)
    offset, size = table[".symtab"][4:6]
    strings = table[".strtab"][4]
    result = {}
    for at in range(offset, offset + size, 24):
        name, _, _, _, value, _ = struct.unpack_from("<IBBHQQ", elf, at)
        end = elf.index(b"\0", strings + name)
        result[elf[strings + name : end].decode()] = value
    return result


def file_offset(elf, address):
    phoff = struct.unpack_from("<Q", elf, 0x20)[0]
    size, count = struct.unpack_from("<HH", elf, 0x36)
    for i in range(count):
        kind, _, offset, vaddr, _, filesz, _, _ = struct.unpack_from("<IIQQQQQQ", elf, phoff + i * size)
        if kind == 1 and vaddr <= address < vaddr + filesz:
            return offset + address - vaddr
    raise SystemExit(f"address {address:#x} is in no segment")


def row(library):
    elf = Path(library).read_bytes()
    table = sections(elf)
    offset, size = table[".gnu_debugdata"][4:6]
    known = symbols(lzma.decompress(elf[offset : offset + size]))
    note = table[".note.gnu.build-id"]
    build_id = elf[note[4] + 16 : note[4] + note[5]].hex()
    lines = [f'.build_id = "{build_id}",']
    for name, symbol in NAMES.findall(SOURCE.read_text()):
        if symbol not in known:
            raise SystemExit(f"{library}: no symbol {symbol}")
        at = file_offset(elf, known[symbol])
        head = struct.unpack_from("<Q", elf, at)[0]
        lines.append(f".{name} = {{{known[symbol]:#x}, {head:#018x}}},")
    return lines


def main():
    args = sys.argv[1:]
    check = args[:1] == ["--check"]
    if len(args) != 1 + check:
        raise SystemExit(__doc__)
    lines = row(args[-1])
    if not check:
        print("\n".join(lines))
        return
    source = SOURCE.read_text()
    wrong = [line for line in lines if line not in source]
    if wrong:
        raise SystemExit("not in window_replay.c:\n" + "\n".join(wrong))
    print("ok")


if __name__ == "__main__":
    main()
