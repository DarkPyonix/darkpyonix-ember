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


FAKE_SERVER = """import os, http.server
data = os.environ["EMBER_DATA_DIR"]
os.makedirs(data, exist_ok=True)
open(os.path.join(data, "server-token"), "w").write("tok\\n")
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200); self.end_headers(); self.wfile.write(b'{"ok":true}')
    def log_message(self, *a): pass
host, port = os.environ["EMBER_LISTEN"].split(":")
http.server.HTTPServer((host, int(port)), H).serve_forever()
"""


@unittest.skipIf(sys.platform == "win32", "the fake app is a POSIX script")
@unittest.skipIf(sys.platform not in ("darwin", "linux"), "needs vmmap or /proc")
class EndToEnd(unittest.TestCase):
    def fake(self, body, name="fake-app"):
        d = tempfile.mkdtemp()
        p = os.path.join(d, name)
        with open(p, "w") as f:
            f.write("#!/bin/sh\n" + body)
        os.chmod(p, os.stat(p).st_mode | stat.S_IXUSR)
        return p

    def server(self):
        """A fake ember-server: writes server-token and answers GET /api/health on EMBER_LISTEN."""
        py = os.path.join(tempfile.mkdtemp(), "server.py")
        with open(py, "w") as f:
            f.write(FAKE_SERVER)
        return self.fake('exec "%s" "%s"\n' % (sys.executable, py), "fake-server")

    def run_main(self, app, *extra, server=None):
        return nfr.main(["--app", app, "--server-bin", server or self.server(), "--runs", "1",
                         "--idle-secs", "0.2", "--timeout", "5", *extra])

    def test_never_draws_fails(self):
        self.assertEqual(self.run_main(self.fake("echo hello\n")), 1)

    def test_client_gets_the_server_and_keeps_its_data_and_key_apart(self):
        app = self.fake(
            '[ -d "$EMBER_DATA_DIR" ] || exit 3\n'
            'case "$EMBER_SERVER_URL" in http://127.0.0.1:*) ;; *) exit 4 ;; esac\n'
            '[ "$EMBER_SERVER_TOKEN" = tok ] || exit 5\n'
            '[ "$EMBER_KEYSTORE" = file ] || exit 6\n' + DRAWN)
        self.assertEqual(self.run_main(app), 0)

    def test_draws_reports(self):
        self.assertEqual(self.run_main(self.fake(DRAWN)), 0)

    def test_gate_fails_above_line(self):
        self.assertEqual(self.run_main(self.fake(DRAWN), "--gate-mb", "0.001"), 1)

    def test_server_that_dies_fails(self):
        self.assertEqual(self.run_main(self.fake(DRAWN), server=self.fake("exit 1\n", "dead")), 1)


if __name__ == "__main__":
    unittest.main()
