"""Tests for nfr-l1.py, procmem.py, memmap.py and long_conversation.py (SPEC NFR-L1). No app, no display."""
import importlib.util
import json
import os
import socket
import sqlite3
import stat
import struct
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("nfr_l1", os.path.join(HERE, "..", "nfr-l1.py"))
nfr = importlib.util.module_from_spec(spec)
spec.loader.exec_module(nfr)

procmem = nfr.procmem
memmap = nfr.memmap

VMMAP = """Physical footprint:         155.2M
Physical footprint (peak):  160.1M
"""
SMAPS = """Rss:               54321 kB
Pss:               43210 kB
Pss_Anon:          30000 kB
Private_Clean:      1024 kB
Private_Dirty:      2048 kB
Swap:               1024 kB
"""
MIB = 1048576


def windows(processes, gpu=()):
    """What WINDOWS_QUERY answers: (pid, ppid, name, born, ws, private_ws, private) in MiB."""
    return {
        "processes": [dict(pid=p, ppid=pp, name=n, helper=n == "helper.exe", born=b) for p, pp, n, b, *_ in processes],
        "memory": [dict(pid=p, ws=ws * MIB, private_ws=pws * MIB, private=pb * MIB) for p, _, _, _, ws, pws, pb in processes],
        "gpu": [dict(name="pid_%d_luid_0x0_0x1_phys_0" % p, dedicated=d * MIB, shared=s * MIB) for p, d, s in gpu] or None,
    }
DRAWN = "echo 'compose-rust: first frame drawn'\nsleep 30\n"


class Parse(unittest.TestCase):
    def test_footprint_units(self):
        self.assertAlmostEqual(procmem.parse_footprint(VMMAP), 155.2)
        self.assertAlmostEqual(procmem.parse_footprint("Physical footprint:  2048K\n"), 2.0)
        self.assertAlmostEqual(procmem.parse_footprint("Physical footprint:  1.5G\n"), 1536.0)
        with self.assertRaises(ValueError):
            procmem.parse_footprint("nothing")

    def test_smaps_rollup(self):
        v = procmem.parse_smaps_rollup(SMAPS)
        self.assertAlmostEqual(v["ws"], 54321 / 1024)
        self.assertEqual((v["private_ws"], v["private"]), (3.0, 3.0))
        self.assertAlmostEqual(v["shared"], 54321 / 1024 - 3)

    def test_ps_names_the_program_and_not_its_arguments(self):
        out = procmem.parse_ps("  7     1  2048 /a b/ember-app --vscode-window --folder /x\n 8 7 1024 /a b/ember-ide-webview\n")
        self.assertEqual((out[7]["name"], out[7]["helper"], out[7]["ws"]), ("ember-app", True, 2.0))
        self.assertEqual((out[8]["name"], out[8]["ppid"]), ("ember-ide-webview", 7))

    def test_os_names(self):
        self.assertEqual(nfr.os_name("Darwin"), "macos")
        self.assertEqual(nfr.os_name("Windows"), "windows")


class Tree(unittest.TestCase):
    """Every process an application started counts, to the part it belongs to."""

    def tree(self, answer, roots):
        query = procmem.run
        procmem.run = lambda argv: json.dumps(answer)
        try:
            return procmem.tree(roots, "Windows")
        finally:
            procmem.run = query

    ALL = [
        (10, 1, "ember-app.exe", 5, 200, 120, 300), (20, 1, "ember-server.exe", 4, 60, 40, 50),
        (11, 10, "ember-web-window.exe", 6, 90, 50, 80), (12, 11, "msedgewebview2.exe", 7, 100, 30, 60),
        (13, 10, "helper.exe", 6, 30, 20, 25), (14, 13, "ember-ide-webview.exe", 7, 40, 30, 35), (15, 14, "msedgewebview2.exe", 8, 150, 100, 130),
        (21, 20, "node.exe", 9, 10, 5, 6), (99, 1, "other.exe", 3, 999, 999, 999),
    ]

    def test_parts_and_totals(self):
        found = self.tree(windows(self.ALL, gpu=[(10, 50, 70), (12, 5, 6), (99, 999, 999)]), {10: "app", 20: "server"})
        parts = procmem.parts(found)
        self.assertEqual(list(parts), ["app", "server", "vscode", "web"])
        self.assertEqual([parts[p]["ws"] for p in parts], [200, 70, 220, 190])
        whole = procmem.total(found)
        self.assertEqual((whole["ws"], whole["private_ws"], whole["private"], whole["shared"]), (680, 395, 686, 285))
        self.assertEqual((whole["gpu_dedicated"], whole["gpu_shared"]), (55, 76))
        self.assertEqual(procmem.largest(whole), ("private", 686))

    def test_a_missing_value_is_not_zero(self):
        whole = procmem.total(self.tree(windows(self.ALL), {10: "app", 20: "server"}))
        self.assertIsNone(whole["gpu_dedicated"])
        self.assertIn("gpu_dedicated=none", procmem.show(whole))

    def test_a_reused_parent_number_is_no_parent(self):
        found = self.tree(windows([(10, 1, "ember-app.exe", 50, 1, 1, 1), (11, 10, "old.exe", 7, 1, 1, 1)]), {10: "app"})
        self.assertEqual([p["pid"] for p in found], [10])

    def test_a_root_without_values_fails(self):
        with self.assertRaises(RuntimeError):
            self.tree(windows([(11, 1, "other.exe", 7, 1, 1, 1)]), {10: "app"})


K = 1024


def kotlin_memory(size):
    """A reader of `size` bytes that hold two heap pages, equal blocks and then a chain of blocks."""
    memory = bytearray(size)
    struct.pack_into("<II", memory, 24, 3, (16 * K - 32) // 8 // 3 * 3)
    cells, at, cell = (256 * K - 24) // 8, 16 * K, 1
    for used, count in ((1, 10), (0, 90), (1, cells - 101)):
        struct.pack_into("<II", memory, at + 24 + 8 * cell, used, count)
        cell += count
    return lambda start, n: bytes(memory[start:start + n])


class Map(unittest.TestCase):
    def owners(self, parts):
        return {row[0]: row[2:] for row in memmap.owners(parts)}

    def test_kotlin_pages_are_known_by_their_header(self):
        read = kotlin_memory(300 * K)
        self.assertEqual(memmap.kotlin_page(read, 0), 16 * K)
        self.assertEqual(memmap.kotlin_page(read, 16 * K), 256 * K)
        for other in (4 * K, 20 * K, 272 * K, 300 * K - 8):
            self.assertEqual(memmap.kotlin_page(read, other), 0, other)
        self.assertEqual(memmap.kotlin_page(lambda at, n: b"\xff" * n, 0), 0)

    def test_linux_memory_by_owner(self):
        def one(start, size, perms, name, rss, clean, dirty):
            return "%x-%x %s 00000000 08:01 7 %s\nSize: 1 kB\nRss: %d kB\nPrivate_Clean: %d kB\nPrivate_Dirty: %d kB\n" % (
                start, start + size * K, perms, name, rss, clean, dirty)
        arena = 64 * MIB
        text = "".join([
            one(0x10000, 40, "r-xp", "/opt/ember app", 40, 40, 0),
            one(0x1a000, 8, "rw-p", "/opt/ember app", 8, 0, 8),
            one(0x1c000, 8, "rw-p", "", 4, 0, 4),
            one(0x100000, 100, "rw-p", "[heap]", 50, 0, 50),
            one(arena, 200, "rw-p", "", 150, 0, 150), one(arena + 200 * K, 64 * K - 200, "---p", "", 0, 0, 0),
            one(0x10000000, 4, "---p", "", 0, 0, 0), one(0x10001000, 8 * K, "rw-p", "", 16, 0, 16),
            one(0x20000000, 300, "rw-p", "", 300, 0, 300),
            one(0x30000000, 900, "r-xp", "/usr/lib/libLLVM.so.20.1", 800, 700, 0),
            one(0x40000000, 90, "r-xp", "/usr/lib/libc.so.6", 80, 0, 0),
            one(0x50000000, 90, "r--p", "/usr/share/fonts/a.ttf", 20, 20, 0),
            one(0x60000000, 90, "rwxp", "", 12, 0, 12),
            one(0x70000000, 90, "rw-s", "/dev/shm/x (deleted)", 30, 0, 0),
        ])
        symbols = memmap.parse_nm("0000000000000000 T _RNvC3app4main\n0000000000005000 T kfun:com.example#draw(){}\n")
        parts = memmap.linux_parts(
            memmap.parse_smaps(text), "/opt/ember app", lambda start, end: list(range(start, end, memmap.PAGE)),
            lambda start, end: [(start, 256 * K)] if start == 0x20000000 else [], symbols)
        self.assertEqual({k: tuple(round(v / K) for v in values) for k, values in self.owners(parts).items()}, {
            "program code": (40, 40, 0), "program data": (12, 12, 12), "C and Rust heap": (200, 200, 200),
            "thread stacks": (16, 16, 16), "Kotlin heap": (256, 256, 256), "other private memory": (44, 44, 44),
            "graphics libraries": (800, 700, 0), "other libraries": (80, 0, 0), "fonts": (20, 20, 0),
            "generated code": (12, 12, 12), "shared memory": (30, 0, 0)})
        code = {p.what: round(p.ws / K) for p in parts if p.owner == "program code" and p.ws}
        self.assertEqual(code, {"Rust": 20, "Kotlin": 20})

    def test_symbols_by_whose_they_are(self):
        for name, owner in (("_ZN4core3fmt5write17h0123456789abcdefE", "Rust"), ("kclass:kotlin.String", "Kotlin"),
                            ("_ZN6kotlin2gc4markEv", "Kotlin"), ("_ZN8SkCanvas8drawRectEv", "Skia and its libraries"),
                            ("hb_shape", "Skia and its libraries"), ("memcpy", "other symbols")):
            self.assertEqual(memmap.whose(name), owner, name)

    def test_windows_memory_by_owner(self):
        r = memmap.Region
        disk = "\\Device\\HarddiskVolume1\\"
        parts = memmap.windows_parts([
            r("image", disk + "ember-app.exe", 1, 100 * K, 80 * K, 8 * K, 0x20), r("image", disk + "ember-app.exe", 1, 20 * K, 4 * K, 4 * K, 0x04),
            r("image", disk + "d3d10warp.dll", 2, 50 * K, 40 * K, 0, 0x20), r("image", disk + "ntdll.dll", 3, 50 * K, 30 * K, 0, 0x02),
            r("mapped", "", 4, 10 * K, 10 * K, 0, 0x04), r("mapped", disk + "Fonts\\a.ttf", 5, 10 * K, 6 * K, 0, 0x02),
            r("private", "", 6, 4 * K, 0, 0, 0x104), r("private", "", 6, 20 * K, 12 * K, 12 * K, 0x04),
            r("private", "", 7, 40 * K, 24 * K, 24 * K, 0x04), r("private", "", 8, 256 * K, 200 * K, 200 * K, 0x04),
            r("private", "", 9, 3 * MIB, 2 * MIB, 2 * MIB, 0x04),
        ], {7: "heap", 8: "kotlin"}.get)
        self.assertEqual({k: values[0] // K for k, values in self.owners(parts).items()}, {
            "program code": 80, "program data": 4, "graphics libraries": 40, "other libraries": 30, "shared memory": 10,
            "fonts": 6, "thread stacks": 12, "C and Rust heap": 24, "Kotlin heap": 200, "other private memory": 2048})
        self.assertIn("other private memory: allocations to 4 MiB", memmap.table(parts, 40))

    def test_what_is_not_shown_is_counted(self):
        text = memmap.table([memmap.Part("fonts", str(i), MIB, MIB, 0, 0) for i in range(3)], 1)
        self.assertIn("2 more", text)
        self.assertEqual([line.split()[1:] for line in text.splitlines() if line.startswith("all")], [["3.00", "3.00", "0.00", "0.00"]] * 2)


@unittest.skipUnless(sys.platform in ("linux", "win32"), "reads a real process")
class RealMap(unittest.TestCase):
    def test_the_owners_add_up_to_the_process(self):
        child = subprocess.Popen([sys.executable, "-c", "x = bytearray(b'1' * 30_000_000); print('ready', flush=True); input()"],
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        try:
            child.stdout.readline()
            values = procmem.tree({child.pid: "app"})[0]
            parts = memmap.read(child.pid)
            self.assertAlmostEqual(sum(p.ws for p in parts) / MIB, values["ws"], delta=values["ws"] * 0.1)
            self.assertAlmostEqual(sum(p.private_ws for p in parts) / MIB, values["private_ws"], delta=values["ws"] * 0.1)
            self.assertGreater(sum(p.ws for p in parts if p.owner == "other private memory"), 25_000_000)
        finally:
            child.communicate(b"\n")


class FirstFrame(unittest.TestCase):
    """The line each renderer writes, and lines near it that are no frame."""

    def drawn(self, text):
        return bool(nfr.FIRST_FRAME.search(text.encode()))

    def test_the_lines_of_the_three_systems(self):
        for line in (
            "2027-01-02 19:33:01.078 ember-app[65546:176691458] compose-rust: first frame drawn, 1440x900",
            "compose-rust: first frame drawn, 1440x900",
            "compose-rust: dcomp: first frame shown (a GPU frame): commit 0, surface 1440x900, fitted 1440x900",
        ):
            self.assertTrue(self.drawn("before\r\n" + line + "\r\n"), line)

    def test_what_comes_before_the_first_frame_is_none(self):
        # From the same Windows log, before the frame.
        self.assertFalse(self.drawn("""compose-rust: dcomp: first Commit 0x00000000
compose-rust: composition surface on a visual of the window, 1440x900; size changes painted into the window's redirection surface (#319)
compose-rust: resize-mode: draw texture -> 2048x1280 because a frame needed more room
"""))


class Report(unittest.TestCase):
    def process(self, mb):
        return dict(part="app", ws=mb, private_ws=mb / 2, private=mb * 2, shared=mb / 2, gpu_dedicated=None, gpu_shared=None)

    def test_medians_parts_and_verdict(self):
        runs = [(ms, [(10, [self.process(mb)]), (300, [self.process(mb / 10)])]) for ms, mb in ((100, 30), (300, 50), (200, 40))]
        lines, met = nfr.report("long", runs, 50)
        self.assertFalse(met)
        self.assertIn("cold_start_ms=200.0 runs=3", lines[0])
        self.assertTrue(any("at=10 part=all ws=40.0 private_ws=20.0 private=80.0" in x and "gpu_shared=none" in x for x in lines), lines)
        self.assertTrue(any("at=10 verdict=private mb=80.0 target_mb=50 met=no" in x for x in lines), lines)
        self.assertTrue(any("at=300 verdict=private mb=8.0 target_mb=50 met=yes" in x for x in lines), lines)


    def test_the_scale_is_in_every_line(self):
        lines, _ = nfr.report("home", [(100, [(10, [self.process(30)])])], 0, 200)
        self.assertTrue(all(x.startswith("NFR-L1 os=%s scale=200 state=home " % nfr.os_name()) for x in lines), lines)


class Windows(unittest.TestCase):
    def window(self, **values):
        return dict(dict(pid=10, cls="Main", title="Ember", visible=True, width=2880, height=1800, dpi=192), **values)

    def test_a_line_says_what_is_hidden(self):
        line = nfr.winlist.show(self.window(visible=False))
        self.assertEqual(line, "window process=10 class=Main title='Ember' visible=no px=2880x1800 dpi=192")

    def test_another_scale_than_asked_fails(self):
        hidden = self.window(visible=False, dpi=96)
        nfr.check_scale([self.window(), hidden], 200)
        nfr.check_scale([], None)
        for windows in ([self.window(dpi=96)], [hidden], []):
            with self.assertRaises(RuntimeError):
                nfr.check_scale(windows, 200)


class Conversation(unittest.TestCase):
    def test_rows(self):
        d = tempfile.mkdtemp()
        db = sqlite3.connect(os.path.join(d, "ember.db"))
        db.executescript("CREATE TABLE projects (name, created_at); CREATE TABLE events (session_id, seq, at, event);"
                         "CREATE TABLE sessions (id, project, agent, cwd, status, title, created_at, updated_at, last_seq, chat_mode);"
                         "CREATE TABLE web_screens (id, title, source_json, session, created_at);")
        db.close()
        written = nfr.long_conversation.write(d, d)
        db = sqlite3.connect(os.path.join(d, "ember.db"))
        self.assertEqual(db.execute("SELECT last_seq FROM sessions").fetchone()[0], written)
        self.assertEqual(db.execute("SELECT count(*), min(seq), max(seq) FROM events").fetchone(), (written, 1, written))
        self.assertGreater(written, 1000)


class Passing(unittest.TestCase):
    def test_the_relay_passes_bytes_and_hears_the_conversation(self):
        server = socket.create_server(("127.0.0.1", 0))
        relay = nfr.Relay(server.getsockname()[1])
        client = socket.create_connection(("127.0.0.1", int(relay.url.rsplit(":", 1)[1])))
        there, _ = server.accept()
        wanted = b"GET /api/sessions/nfr-long/events?after=0 HTTP/1.1"
        # In two pieces, as the network may cut it.
        client.sendall(wanted[:25])
        self.assertEqual(there.recv(100), wanted[:25])
        self.assertFalse(relay.asked.is_set())
        client.sendall(wanted[25:])
        self.assertEqual(there.recv(100), wanted[25:])
        self.assertTrue(relay.asked.wait(5))
        there.sendall(b"answer")
        self.assertEqual(client.recv(100), b"answer")
        for s in (client, there, server):
            s.close()
        relay.close()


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
                         "--settle", "0.2", "--rest", "0", "--timeout", "5", *extra])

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

    def test_alone_needs_no_server(self):
        app = self.fake('case "$EMBER_SERVER_URL" in http://127.0.0.1:*) ;; *) exit 4 ;; esac\n'
                        "echo 'compose-rust: dcomp: first frame shown (a GPU frame): commit 0'\nsleep 30\n")
        self.assertEqual(nfr.main(["--app", app, "--state", "alone", "--runs", "1", "--settle", "0.2", "--rest", "0"]), 0)

    def test_gate_fails_above_line(self):
        self.assertEqual(self.run_main(self.fake(DRAWN), "--target-mb", "0.001"), 1)

    def test_server_that_dies_fails(self):
        self.assertEqual(self.run_main(self.fake(DRAWN), server=self.fake("exit 1\n", "dead")), 1)


if __name__ == "__main__":
    unittest.main()
