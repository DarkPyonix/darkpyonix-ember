"""Tests for release_settings.py (SPEC NFR-L1). Builds nothing."""
import importlib.util
import os
import struct
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("release_settings", os.path.join(HERE, "..", "release_settings.py"))
settings = importlib.util.module_from_spec(spec)
spec.loader.exec_module(settings)

RESULT = """SETTING os=linux name=%s build_s=412
SIZE file=187.4 loaded=133.0 code=90.9
run 1 state=home cold_start_ms=999.0
NFR-L1 os=linux state=home cold_start_ms=812.5 runs=5
NFR-L1 os=linux state=home at=10 part=app ws=1.0 private_ws=1.0 private=1.0 shared=1.0 gpu_dedicated=none gpu_shared=none runs=5
NFR-L1 os=linux state=home at=10 part=all ws=293.0 private_ws=245.1 private=120.2 shared=47.9 gpu_dedicated=none gpu_shared=none runs=5
"""


def elf():
    head = bytearray(64)
    head[:6] = b"\x7fELF\x02\x01"
    struct.pack_into("<Q", head, 32, 64)
    struct.pack_into("<Q", head, 40, 64 + 2 * 56)
    struct.pack_into("<HHHH", head, 54, 56, 2, 64, 2)
    load = struct.pack("<IIQQQQQQ", 1, 5, 0, 0, 0, 100, 5000, 4096)
    note = struct.pack("<IIQQQQQQ", 4, 4, 0, 0, 0, 100, 900, 4)
    text = struct.pack("<IIQQQQIIQQ", 1, 1, 6, 0, 0, 3000, 0, 0, 16, 0)
    data = struct.pack("<IIQQQQIIQQ", 7, 1, 2, 0, 0, 1500, 0, 0, 16, 0)
    return bytes(head) + load + note + text + data


def pe():
    data = bytearray(64 + 24 + 240 + 2 * 40)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 0x3C, 64)
    data[64:68] = b"PE\0\0"
    struct.pack_into("<H", data, 64 + 6, 2)
    struct.pack_into("<H", data, 64 + 20, 240)
    struct.pack_into("<I", data, 64 + 24 + 56, 9000)
    for i, (length, flags) in enumerate(((3000, 0x60000020), (1500, 0x40000040))):
        at = 64 + 24 + 240 + i * 40
        struct.pack_into("<I", data, at + 8, length)
        struct.pack_into("<I", data, at + 36, flags)
    return bytes(data)


class Settings(unittest.TestCase):
    def test_an_elf_file_counts_what_is_loaded_and_what_is_code(self):
        self.assertEqual(settings.size(elf()), (5000, 3000))

    def test_a_pe_file_counts_what_is_loaded_and_what_is_code(self):
        self.assertEqual(settings.size(pe()), (9000, 3000))

    def test_another_file_is_refused(self):
        with self.assertRaises(ValueError):
            settings.size(b"#!/bin/sh\n")

    def test_the_values_are_those_of_all_processes_together(self):
        row = settings.read(RESULT % "now")
        self.assertEqual((row["home", "ws"], row["home", "start"], row["code"]), ("293.0", "812.5", "90.9"))

    def test_the_settings_in_use_come_first_and_a_missing_value_says_none(self):
        text = settings.table([settings.read(RESULT % "a"), settings.read(RESULT % "now"), {"os": "linux", "name": "b"}])
        rows = [line for line in text.splitlines() if line.startswith("| ") and "Setting" not in line]
        self.assertEqual([row.split(" | ")[0] for row in rows], ["| now", "| now", "| a", "| a", "| b", "| b"])
        self.assertEqual(len({line.count("|") for line in text.splitlines() if line.startswith("|")}), 1)
        self.assertIn("| b | none | none |", text)


if __name__ == "__main__":
    unittest.main()
