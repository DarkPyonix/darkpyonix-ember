#!/usr/bin/env python3
"""Checks that a Windows program file carries every picture of an icon.

    pe-icon.py <file.exe> <icon.ico>

Explorer, the installer's shortcuts and the taskbar take the icon from the program file (#1448). The
build script links it in; this reads it back from the built program instead of trusting the link
argument.
"""

import struct
import sys

RT_ICON, RT_GROUP_ICON = 3, 14


def pictures_of_ico(data: bytes) -> list[bytes]:
    reserved, kind, count = struct.unpack_from("<HHH", data, 0)
    if (reserved, kind) != (0, 1):
        raise ValueError("not an icon file")
    lines = [struct.unpack_from("<II", data, 6 + 16 * i + 8) for i in range(count)]
    return [data[offset:offset + size] for size, offset in lines]


def pictures_of_exe(data: bytes) -> list[bytes]:
    """The pictures of the program's first icon, in the icon's order; empty without one."""
    if data[:2] != b"MZ":
        raise ValueError("not an MZ executable")
    (pe,) = struct.unpack_from("<I", data, 0x3C)
    if data[pe:pe + 4] != b"PE\0\0":
        raise ValueError("no PE signature")
    (sections,) = struct.unpack_from("<H", data, pe + 6)
    (optional_size,) = struct.unpack_from("<H", data, pe + 20)
    optional = pe + 24
    (magic,) = struct.unpack_from("<H", data, optional)
    if magic not in (0x10B, 0x20B):
        raise ValueError(f"unknown optional header magic 0x{magic:x}")
    directories = optional + (112 if magic == 0x20B else 96)
    (resources,) = struct.unpack_from("<I", data, directories + 2 * 8)
    if resources == 0:
        return []

    def file_offset(rva: int) -> int:
        for i in range(sections):
            size, start, raw_size, raw = struct.unpack_from("<IIII", data, optional + optional_size + 40 * i + 8)
            if start <= rva < start + max(size, raw_size):
                return raw + rva - start
        raise ValueError(f"address 0x{rva:x} is in no section")

    base = file_offset(resources)

    def children(at: int) -> list[tuple[int, int]]:
        named, numbered = struct.unpack_from("<HH", data, base + at + 12)
        return [struct.unpack_from("<II", data, base + at + 16 + 8 * i) for i in range(named + numbered)]

    def first_data(at: int) -> bytes:
        while at & 0x80000000:
            at = children(at & 0x7FFFFFFF)[0][1]
        rva, size = struct.unpack_from("<II", data, base + at)
        start = file_offset(rva)
        return data[start:start + size]

    kinds = {kind: at & 0x7FFFFFFF for kind, at in children(0)}
    if RT_ICON not in kinds or RT_GROUP_ICON not in kinds:
        return []
    icons = dict(children(kinds[RT_ICON]))
    group = first_data(children(kinds[RT_GROUP_ICON])[0][1])
    (count,) = struct.unpack_from("<H", group, 4)
    return [first_data(icons[struct.unpack_from("<H", group, 6 + 14 * i + 12)[0]]) for i in range(count)]


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    try:
        with open(argv[1], "rb") as exe, open(argv[2], "rb") as ico:
            carried, wanted = pictures_of_exe(exe.read()), pictures_of_ico(ico.read())
    except (ValueError, KeyError, IndexError, struct.error) as e:
        print(f"error: {argv[1]}: {e!r}", file=sys.stderr)
        return 1
    if carried != wanted:
        print(f"error: {argv[1]} carries {len(carried)} icon pictures, not the {len(wanted)} of {argv[2]}", file=sys.stderr)
        return 1
    print(f"{argv[1]}: carries the {len(carried)} pictures of {argv[2]}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
