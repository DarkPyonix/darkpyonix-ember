#!/usr/bin/env python3
"""SPEC NFR-R3 (#1566): fails when a Linux program asks for a newer glibc or libstdc++ than the
oldest Linux that Ember supports has.

    elf-glibc.py <program or folder>...

Of a folder every ELF file directly in it is read, whatever its name. A folder without one fails,
and so does an executable in it that is neither an ELF file nor a script (an empty or cut program).

A program names the version of each library function it uses, and does not start where one is
missing. The limits are those of Ubuntu 22.04; Debian 12 has the same or newer.
"""

import os
import struct
import sys

LIMITS = {"GLIBC": (2, 35), "GLIBCXX": (3, 4, 30)}
DYNSYM, VERSYM, VERNEED = 11, 0x6FFFFFFF, 0x6FFFFFFE


def newer(data: bytes) -> dict[str, list[str]]:
    """The versions above the limits, each with the functions that ask for it."""
    if data[:6] != b"\x7fELF\x02\x01":
        raise ValueError("not a 64-bit little-endian ELF file")
    (at,) = struct.unpack_from("<Q", data, 0x28)
    size, count = struct.unpack_from("<HH", data, 0x3A)
    # type, offset, size and linked section of each section
    sections = []
    for i in range(count):
        s = struct.unpack_from("<IIQQQQIIQQ", data, at + i * size)
        sections.append((s[1], s[4], s[5], s[6]))
    by_type = {s[0]: s for s in sections}
    if DYNSYM not in by_type:
        raise ValueError("no dynamic symbols: it is stripped of what this check reads, or static")

    def text(offset: int) -> str:
        return data[offset : data.index(b"\0", offset)].decode()

    versions = {}
    if VERNEED in by_type:
        _, need, _, link = by_type[VERNEED]
        strings = sections[link][1]
        while True:
            _, entries, _, first, following = struct.unpack_from("<HHIII", data, need)
            entry = need + first
            for _ in range(entries):
                _, _, index, name, step = struct.unpack_from("<IHHII", data, entry)
                versions[index] = text(strings + name)
                entry += step
            if not following:
                break
            need += following
    found = {}
    for index, version in versions.items():
        library, _, number = version.partition("_")
        limit = LIMITS.get(library)
        parts = number.split(".")
        if limit and all(p.isdigit() for p in parts) and tuple(map(int, parts)) > limit:
            found[index] = []
    if found:
        _, symbols, length, link = by_type[DYNSYM]
        strings, table = sections[link][1], by_type[VERSYM][1]
        for i in range(length // 24):
            (index,) = struct.unpack_from("<H", data, table + 2 * i)
            if index & 0x7FFF in found:
                (name,) = struct.unpack_from("<I", data, symbols + 24 * i)
                found[index & 0x7FFF].append(text(strings + name))
    return {versions[index]: sorted(names) for index, names in found.items()}


def programs(folder: str) -> list[str]:
    """The ELF files directly in a folder."""
    found = []
    for name in sorted(os.listdir(folder)):
        path = os.path.join(folder, name)
        if not os.path.isfile(path):
            continue
        with open(path, "rb") as f:
            start = f.read(4)
        if start == b"\x7fELF":
            found.append(path)
        elif os.access(path, os.X_OK) and start[:2] != b"#!":
            raise ValueError(f"{name}: executable, but neither an ELF file nor a script")
    if not found:
        raise ValueError("holds no ELF file")
    return found


def main(paths: list[str]) -> int:
    if not paths:
        print(__doc__, file=sys.stderr)
        return 2
    failed = 0
    files = []
    for path in paths:
        try:
            files += programs(path) if os.path.isdir(path) else [path]
        except (OSError, ValueError) as e:
            print(f"error: {path}: {e}", file=sys.stderr)
            failed = 1
    for path in files:
        try:
            with open(path, "rb") as f:
                asked = newer(f.read())
        except (OSError, ValueError, struct.error) as e:
            print(f"error: {path}: {e}", file=sys.stderr)
            failed = 1
            continue
        for version, names in sorted(asked.items()):
            print(f"error: {path} asks for {version}: {', '.join(names)}", file=sys.stderr)
            failed = 1
        if not asked:
            print(f"ok: {path} asks for nothing newer than Ubuntu 22.04 has")
    return failed


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
