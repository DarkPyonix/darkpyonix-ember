"""Tests for .github/scripts/measure/nfr-l1.py (SPEC NFR-L1). No app, no display."""
import importlib.util
import os
import stat
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("nfr_l1", os.path.join(HERE, "..", "nfr-l1.py"))
nfr = importlib.util.module_from_spec(spec)
spec.loader.exec_module(nfr)

VMMAP = """Physical footprint:         155.2M
Physical footprint (peak):  160.1M
"""
SMAPS = """Rss:               54321 kB
Pss:               43210 kB
Pss_Anon:          30000 kB
"""
DRAWN = "echo 'compose-rust: first frame drawn'\nsleep 30\n"


class Parse(unittest.TestCase):
    def test_vmmap_units(self):
        self.assertAlmostEqual(nfr.parse_vmmap_footprint(VMMAP), 155.2)
        self.assertAlmostEqual(nfr.parse_vmmap_footprint("Physical footprint:  2048K\n"), 2.0)
        self.assertAlmostEqual(nfr.parse_vmmap_footprint("Physical footprint:  1.5G\n"), 1536.0)

    def test_vmmap_missing(self):
        with self.assertRaises(ValueError):
            nfr.parse_vmmap_footprint("nothing")

    def test_smaps_rollup(self):
        pss, rss = nfr.parse_smaps_rollup(SMAPS)
        self.assertAlmostEqual(pss, 43210 / 1024)
        self.assertAlmostEqual(rss, 54321 / 1024)

    def test_line_is_machine_readable(self):
        line = nfr.format_line("linux", 385.84, 43.2, 54.0, "pss", 5)
        self.assertEqual(
            line, "NFR-L1 os=linux cold_start_ms=385.8 idle_mb=43.20 rss_mb=54.00 metric=pss runs=5")
        fields = dict(p.split("=") for p in line.split()[1:])
        self.assertEqual(fields["os"], "linux")

    def test_os_names(self):
        self.assertEqual(nfr.os_name("Darwin"), "macos")
        self.assertEqual(nfr.os_name("Windows"), "windows")


@unittest.skipIf(sys.platform == "win32", "the fake app is a POSIX script")
@unittest.skipIf(sys.platform not in ("darwin", "linux"), "needs vmmap or /proc")
class EndToEnd(unittest.TestCase):
    def fake(self, body):
        d = tempfile.mkdtemp()
        p = os.path.join(d, "fake-app")
        with open(p, "w") as f:
            f.write("#!/bin/sh\n" + body)
        os.chmod(p, os.stat(p).st_mode | stat.S_IXUSR)
        return p

    def test_never_draws_fails(self):
        app = self.fake("echo hello\n")
        self.assertEqual(nfr.main(["--app", app, "--runs", "1", "--idle-secs", "0", "--timeout", "2"]), 1)

    def test_draws_reports(self):
        app = self.fake(DRAWN)
        self.assertEqual(nfr.main(["--app", app, "--runs", "2", "--idle-secs", "0.2", "--timeout", "5"]), 0)

    def test_gate_fails_above_line(self):
        app = self.fake(DRAWN)
        self.assertEqual(
            nfr.main(["--app", app, "--runs", "1", "--idle-secs", "0.2", "--gate-mb", "0.001"]), 1)


if __name__ == "__main__":
    unittest.main()
