#!/usr/bin/env python3
"""Compares release build settings (SPEC NFR-L1): one table for the runs of test-release-settings.yml.

  release_settings.py size <ember-app>   the size of a built program, as a `SIZE` line:
      file    the file as built, its symbol table included
      loaded  what the system maps when the program starts
      code    the part of it that is machine code
  release_settings.py table <folder>     Markdown from <folder>/<any>/result.out, each with
      SETTING os=.. name=.. build_s=..
      SIZE file=.. loaded=.. code=..        in MB
      NFR-L1 ..                             the lines of nfr-l1.py

A setting whose build or measurement failed keeps its row, with `none` for what is missing.
Reads ELF and PE files, and the standard library only.
"""
import os
import struct
import sys

MB = 1048576
VALUES = ("ws", "private_ws", "private", "shared", "gpu_dedicated", "gpu_shared")
STATES = ("empty", "home")


def size(data):
    """(loaded, code) in bytes."""
    if data[:4] == b"\x7fELF" and data[4] == 2 and data[5] == 1:
        start, = struct.unpack_from("<Q", data, 32)
        step, count = struct.unpack_from("<HH", data, 54)
        loaded = 0
        for i in range(count):
            kind, _, _, _, _, _, memory, _ = struct.unpack_from("<IIQQQQQQ", data, start + i * step)
            loaded += memory if kind == 1 else 0  # PT_LOAD
        start, = struct.unpack_from("<Q", data, 40)
        step, count = struct.unpack_from("<HH", data, 58)
        code = 0
        for i in range(count):
            _, _, flags, _, _, length = struct.unpack_from("<IIQQQQ", data, start + i * step)
            code += length if flags & 4 else 0  # SHF_EXECINSTR
        return loaded, code
    if data[:2] == b"MZ":
        pe, = struct.unpack_from("<I", data, 0x3C)
        if data[pe:pe + 4] == b"PE\0\0":
            count, = struct.unpack_from("<H", data, pe + 6)
            optional, = struct.unpack_from("<H", data, pe + 20)
            loaded, = struct.unpack_from("<I", data, pe + 24 + 56)  # SizeOfImage
            code = 0
            for i in range(count):
                at = pe + 24 + optional + i * 40
                length, = struct.unpack_from("<I", data, at + 8)
                flags, = struct.unpack_from("<I", data, at + 36)
                code += length if flags & 0x20 else 0  # IMAGE_SCN_CNT_CODE
            return loaded, code
    raise ValueError("neither a 64-bit ELF nor a PE file")


def fields(line):
    return dict(word.split("=", 1) for word in line.split() if "=" in word)


def read(text):
    """One result.out as {os, name, build_s, file, loaded, code, (state, value): ..}."""
    row = {}
    for line in text.splitlines():
        found = fields(line)
        if line.startswith("SETTING ") or line.startswith("SIZE "):
            row.update(found)
        elif line.startswith("NFR-L1 ") and "cold_start_ms" in found:
            row[found["state"], "start"] = found["cold_start_ms"]
        elif line.startswith("NFR-L1 ") and found.get("part") == "all":
            for value in VALUES:
                row[found["state"], value] = found.get(value, "none")
    return row


def table(rows):
    """Markdown: a table for each system, its first row the settings in use now."""
    out = []
    for system in sorted({row.get("os", "none") for row in rows}):
        out += ["### %s" % system, "", "| Setting | Build (s) | File (MB) | Loaded (MB) | Code (MB) | State | Start (ms) | "
                + " | ".join("%s (MB)" % value for value in VALUES) + " |", "|---" * (7 + len(VALUES)) + "|"]
        mine = [row for row in rows if row.get("os", "none") == system]
        for row in sorted(mine, key=lambda row: (row.get("name") != "now", row.get("name", ""))):
            for state in STATES:
                cells = [row.get(key, "none") for key in ("name", "build_s", "file", "loaded", "code")]
                cells += [state, row.get((state, "start"), "none")] + [row.get((state, value), "none") for value in VALUES]
                out.append("| " + " | ".join(cells) + " |")
        out.append("")
    return "\n".join(out)


def main(argv):
    if len(argv) != 2 or argv[0] not in ("size", "table"):
        sys.exit(__doc__)
    if argv[0] == "size":
        with open(argv[1], "rb") as program:
            data = program.read()
        loaded, code = size(data)
        print("SIZE file=%.1f loaded=%.1f code=%.1f" % (len(data) / MB, loaded / MB, code / MB))
        return
    rows = []
    for folder, _, names in sorted(os.walk(argv[1])):
        if "result.out" in names:
            with open(os.path.join(folder, "result.out"), encoding="utf-8", errors="replace") as result:
                rows.append(read(result.read()))
    if not rows:
        sys.exit("error: no result.out under %s" % argv[1])
    print(table(rows))


if __name__ == "__main__":
    main(sys.argv[1:])
