#!/usr/bin/env python3
"""Measure SPEC NFR-L1: what Ember costs in memory and how long it takes to start.

Runs a built `ember-app` against a real `ember-server`, RUNS times per state. Every process that
either of them started counts: the server, window programs and web views. Per process and in all it
prints five values together (procmem.py): working set, private working set, private bytes, shared
memory and graphics memory (dedicated, shared). The verdict uses the largest of them.

States (--state, one or more):
  alone    the app with no server to reach, on its main screen. It needs no ember-server, so a
           released app can be measured by itself. It is less than `home`, which has data to show
  empty    the app on a server with no project
  home     Home alone, with a project and its conversation on the server and nothing opened: what
           somebody has in front of them right after the start
  asked    as empty, after one reading through UI Automation (Windows): what `long` and `web` pay
           for being opened that way
  long     a project, with a conversation of 300 turns open (long_conversation.py)
  web      as long, with a web screen open in its own window
A VS Code window is not measured here yet: it needs a DarkPyonix manager with an editor server.
`asked`, `long` and `web` need Windows, where the conversation is opened through UI Automation.

Each state is read --settle seconds after it is reached, and again after --rest seconds without input.

  cold_start_ms  from just before the process starts to the renderer's line for the first frame in its log

Machine-readable lines, the medians of the runs:
  NFR-L1 os=.. scale=<percent> state=.. at=<seconds> part=<all|app|server|web> ws=.. private_ws=.. private=.. shared=.. gpu_dedicated=.. gpu_shared=.. runs=..
  NFR-L1 os=.. scale=.. state=.. cold_start_ms=.. runs=..
  NFR-L1 os=.. scale=.. state=.. at=.. verdict=<value's name> mb=.. target_mb=.. met=<yes|no>

`scale` is there when --scale gives it, and the run fails when the app's window is not at that scale
(Windows). On Windows every window of every process is listed with its size in pixels, hidden ones
too (winlist.py).

They go to stdout and to $GITHUB_STEP_SUMMARY when set. With --map, the last run also says who holds the
memory of each process: a line for each owner, and the whole table in that folder (memmap.py on Linux
and Windows, `vmmap --summary` on macOS).

Exit status: 1 when a state is not reached or a value cannot be read, or when a verdict is above
--target-mb (or NFR_L1_TARGET_MB; 0 or unset only reports). Nothing here empties a working set or
moves memory, and a value the system does not give is printed as `none`.

Usage: nfr-l1.py --app <ember-app> --server-bin <ember-server, or EMBER_SERVER_BIN> [--state empty long]
       nfr-l1.py --app <ember-app> --state alone
On headless Linux run it under `xvfb-run -a`. Reads the standard library only.
"""
import argparse
import os
import platform
import re
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import long_conversation  # noqa: E402
import memmap  # noqa: E402
import procmem  # noqa: E402
import winlist  # noqa: E402

# What the renderers write: macOS (behind the date and process NSLog adds) and Linux the first, Windows
# the second, when the frame is given to the screen.
FIRST_FRAME = re.compile(rb"compose-rust: (first frame drawn|dcomp: first frame shown)\b")
STATES = ("alone", "empty", "home", "asked", "long", "web")
WINDOWS_ONLY = ("asked", "long", "web")


def os_name(system=None):
    system = system or platform.system()
    return {"Darwin": "macos", "Linux": "linux", "Windows": "windows"}.get(system, system.lower())


class Relay:
    """Passes the client's connections on to the server, and notes which conversations it asked for:
    the proof that the conversation was opened."""

    def __init__(self, server_port):
        self.server_port = server_port
        self.asked = threading.Event()
        self.wanted = ("/sessions/%s/events" % long_conversation.SESSION).encode()
        self.listener = socket.create_server(("127.0.0.1", 0))
        self.url = "http://127.0.0.1:%d" % self.listener.getsockname()[1]
        threading.Thread(target=self.accept, daemon=True).start()

    def accept(self):
        while True:
            try:
                client, _ = self.listener.accept()
            except OSError:
                return
            try:
                server = socket.create_connection(("127.0.0.1", self.server_port))
            except OSError:
                client.close()
                continue
            threading.Thread(target=self.pump, args=(client, server, True), daemon=True).start()
            threading.Thread(target=self.pump, args=(server, client, False), daemon=True).start()

    def pump(self, source, sink, from_client):
        before = b""
        try:
            while data := source.recv(65536):
                sink.sendall(data)
                if from_client:
                    if self.wanted in before + data:
                        self.asked.set()
                    before = data[-len(self.wanted):]
        except OSError:
            pass
        for side in (source, sink):
            try:
                side.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    def close(self):
        self.listener.close()


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
    if getattr(proc, "log_file", None):
        proc.log_file.close()


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def start_server(server_bin, root, timeout=30.0):
    """Starts ember-server on a free loopback port with a fresh data dir under `root`.
    Returns (process, url, token) once GET /api/health answers and the token file exists."""
    data = os.path.join(root, "server-data")
    home = os.path.join(root, "home")
    sockets = tempfile.mkdtemp(prefix="nfr-l1-sock-")  # short path: Unix socket names are limited
    os.makedirs(home, exist_ok=True)
    url = "http://127.0.0.1:%d" % free_port()
    env = dict(os.environ, EMBER_DATA_DIR=data, EMBER_SOCKET_DIR=sockets, HOME=home,
               USERPROFILE=home, EMBER_LISTEN=url.split("//")[1], EMBER_SESSION_SHIM="off",
               EMBER_OWNER_PRESENCE="warn", EMBER_NODE_KEEP_PTY="0", EMBER_KEYSTORE="file")
    log = open(os.path.join(root, "server.log"), "wb")
    proc = subprocess.Popen([server_bin], env=env, stdout=log, stderr=subprocess.STDOUT,
                            stdin=subprocess.DEVNULL)
    proc.log_file = log
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError("ember-server exited with %s before it was ready" % proc.poll())
        try:
            token_path = os.path.join(data, "server-token")
            with urllib.request.urlopen(url + "/api/health", timeout=1) as r:
                if r.status == 200 and os.path.exists(token_path):
                    with open(token_path) as f:
                        token = f.read().strip()
                    if token:
                        return proc, url, token, sockets
        except OSError:
            pass
        time.sleep(0.05)
    stop(proc)
    raise RuntimeError("ember-server was not ready on %s within %.0f s" % (url, timeout))


def ask_windows(pid, name):
    """press-named.ps1 on the process `pid`."""
    script = os.path.join(HERE, "press-named.ps1")
    done = subprocess.run(["powershell", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", script,
                           "-ProcessId", str(pid), "-Name", name], capture_output=True, text=True, encoding="utf-8",
                          errors="replace")
    if done.returncode:
        raise RuntimeError("could not press %r: %s%s" % (name, done.stdout, done.stderr))


def wait_first_frame(proc, log_path, started, timeout):
    while time.monotonic() - started < timeout:
        if proc.poll() is not None:
            break
        with open(log_path, "rb") as f:
            if FIRST_FRAME.search(f.read()):
                return (time.monotonic() - started) * 1000
        time.sleep(0.01)
    state = "exited with %s" % proc.poll() if proc.poll() is not None else "timed out"
    with open(log_path, "rb") as f:
        tail = f.read()[-2000:].decode("utf-8", "replace")
    raise RuntimeError("no first frame in the log (%s); it ends:\n%s" % (state, tail))


def reach(state, proc, relay, roots, timeout):
    """Brings the started app to `state`, or fails."""
    if state in ("alone", "empty", "home"):
        return
    if state == "asked":
        return ask_windows(proc.pid, "")
    if relay.asked.is_set():
        raise RuntimeError("the conversation was asked for before it was opened")
    ask_windows(proc.pid, long_conversation.TITLE)
    if not relay.asked.wait(timeout):
        raise RuntimeError("the app did not ask for the conversation after the press")
    until = time.monotonic() + timeout
    while state == "web" and not any(p["part"] == "web" for p in procmem.tree(roots)):
        if time.monotonic() > until:
            raise RuntimeError("the web screen's window did not open")
        time.sleep(1)


def one_run(app, server_bin, state, settle, rest, timeout, map_to=None, scale=None):
    """(cold_ms, [(seconds, processes)]) of one start."""
    root = tempfile.mkdtemp(prefix="nfr-l1-")
    data = os.path.join(root, "client-data")
    os.makedirs(data)
    log_path = os.path.join(root, "app.log")
    server = relay = proc = None
    sockets = []
    log = open(log_path, "wb")
    try:
        if state == "alone":
            url, token = "http://127.0.0.1:%d" % free_port(), ""
        else:
            server, url, token, folder = start_server(server_bin, root)
            sockets.append(folder)
        if state in ("home", "long", "web"):
            # The server made its database; the conversation is written while it is stopped.
            stop(server)
            long_conversation.write(os.path.join(root, "server-data"), root)
            server, url, token, folder = start_server(server_bin, root)
            sockets.append(folder)
        if state == "web":
            long_conversation.record_open_screen(data)
        if server:
            relay = Relay(int(url.rsplit(":", 1)[1]))
        # The client too keeps its key in a file, not in the keystore of whoever measures (FR-S13).
        env = dict(os.environ, EMBER_SERVER_URL=relay.url if relay else url, EMBER_SERVER_TOKEN=token, EMBER_DATA_DIR=data,
                   EMBER_KEYSTORE="file")
        started = time.monotonic()
        proc = subprocess.Popen([app], env=env, stdout=log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
        cold_ms = wait_first_frame(proc, log_path, started, timeout)
        running = [("app", proc)] + ([("server", server)] if server else [])
        roots = {process.pid: name for name, process in running}
        reach(state, proc, relay, roots, timeout)
        readings = []
        reached = time.monotonic()
        for seconds in [settle] + ([rest] if rest else []):
            time.sleep(max(0.0, reached + seconds - time.monotonic()))
            for name, process in running:
                if process.poll() is not None:
                    raise RuntimeError("the %s exited with %s before the reading at %g s" % (name, process.poll(), seconds))
            readings.append((seconds, procmem.tree(roots)))
            if platform.system() == "Windows":
                windows = winlist.read({p["pid"] for p in readings[-1][1]})
                for window in windows:
                    print("state=%s at=%g %s" % (state, seconds, winlist.show(window)), flush=True)
                check_scale(windows, scale)
            if map_to:
                # After the values are read, because this can bring pages of the process back into RAM.
                for process in readings[-1][1]:
                    write_map(map_to, "%s%s-%g" % (state, "-%d" % scale if scale else "", seconds), process)
        return cold_ms, readings
    finally:
        if proc:
            stop(proc)
        if relay:
            relay.close()
        if server:
            stop(server)
        log.close()
        shutil.rmtree(root, ignore_errors=True)
        for folder in sockets:
            shutil.rmtree(folder, ignore_errors=True)


def write_map(folder, reading, process):
    """Writes what `process` is made of to `folder`, and prints a line for each owner."""
    os.makedirs(folder, exist_ok=True)
    if platform.system() == "Darwin":
        text = procmem.run(["vmmap", "--summary", str(process["pid"])])
    else:
        # In this process: Linux lets only an ancestor read a process's memory.
        parts = memmap.read(process["pid"])
        text = memmap.table(parts, 60)
        for owner, _, *values in memmap.owners(parts):
            print("state=%s process=%s owner=%s %s" % (
                reading, process["name"], owner.replace(" ", "-"),
                " ".join("%s=%.1f" % (n, v / memmap.MIB) for n, v in zip(("ws", "private_ws", "written"), values))), flush=True)
    with open(os.path.join(folder, "%s-%s-%d.txt" % (reading, process["name"], process["pid"])), "w", encoding="utf-8") as f:
        f.write(text)


def check_scale(windows, scale):
    """Fails when `scale` is given and the visible windows are not all drawn at it."""
    shown = [w for w in windows if w["visible"] and w["width"] and w["height"]]
    if scale and (not shown or any(w["dpi"] * 100 != scale * 96 for w in shown)):
        raise RuntimeError("not at %d%%: the windows are at dpi %s" % (scale, [w["dpi"] for w in shown]))


def middle(totals):
    """The median of each value over the runs. A value one run lacks is lacking."""
    return {v: None if any(t[v] is None for t in totals) else statistics.median(t[v] for t in totals)
            for v in procmem.VALUES}


def report(state, runs, target, scale=None):
    """(lines, whether every verdict is within `target`) of the runs of one state."""
    start = "NFR-L1 os=%s%s state=%s" % (os_name(), " scale=%d" % scale if scale else "", state)
    lines = ["%s cold_start_ms=%.1f runs=%d" % (start, statistics.median(r[0] for r in runs), len(runs))]
    met = True
    for i, (seconds, _) in enumerate(runs[0][1]):
        processes = [r[1][i][1] for r in runs]
        at = "%s at=%g" % (start, seconds)
        whole = middle([procmem.total(p) for p in processes])
        lines.append("%s part=all %s runs=%d" % (at, procmem.show(whole), len(runs)))
        by_part = [procmem.parts(p) for p in processes]
        for part in by_part[0]:
            if all(part in p for p in by_part):
                lines.append("%s part=%s %s runs=%d" % (at, part, procmem.show(middle([p[part] for p in by_part])), len(runs)))
        name, mb = procmem.largest(whole)
        ok = not target or mb <= target
        met = met and ok
        lines.append("%s verdict=%s mb=%.1f target_mb=%g met=%s" % (at, name, mb, target, "yes" if ok else "no") if target
                     else "%s verdict=%s mb=%.1f target_mb=none" % (at, name, mb))
    return lines, met


def main(argv=None):
    # A window's title may be Korean, and Windows gives a pipe a code page that has no Hangul.
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--app", required=True, help="path to the built ember-app")
    ap.add_argument("--server-bin", default=os.environ.get("EMBER_SERVER_BIN"),
                    help="the ember-server binary (default: $EMBER_SERVER_BIN)")
    ap.add_argument("--state", nargs="+", choices=STATES, default=["empty"])
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--settle", type=float, default=10.0, help="seconds before the first reading")
    ap.add_argument("--rest", type=float, default=300.0, help="seconds before the second reading; 0 leaves it out")
    ap.add_argument("--timeout", type=float, default=60.0, help="seconds to wait for a frame or a state")
    ap.add_argument("--map", help="a folder for what each process is made of")
    ap.add_argument("--scale", type=int, help="the display scale in percent this runs at; written in the lines and checked (Windows)")
    ap.add_argument("--target-mb", type=float, default=float(os.environ.get("NFR_L1_TARGET_MB") or 0),
                    help="fail when a verdict is above this; 0 (default) only reports")
    args = ap.parse_args(argv)
    if not args.server_bin and args.state != ["alone"]:
        ap.error("--server-bin or EMBER_SERVER_BIN is required, except for the state alone")
    only = [s for s in args.state if s in WINDOWS_ONLY]
    if only and platform.system() != "Windows":
        ap.error("the state %s is opened through UI Automation, which is on Windows" % only[0])

    all_lines, failed, met = [], False, True
    for state in args.state:
        runs = []
        try:
            for i in range(1, args.runs + 1):
                r = one_run(args.app, args.server_bin, state, args.settle, args.rest, args.timeout, args.map if i == args.runs else None, args.scale)
                runs.append(r)
                print("run %d state=%s cold_start_ms=%.1f" % (i, state, r[0]))
                for seconds, processes in r[1]:
                    for p in sorted(processes, key=lambda p: -p["ws"]):
                        print("run %d state=%s at=%g part=%s process=%s %s" % (i, state, seconds, p["part"], p["name"], procmem.show(p)),
                              flush=True)
        except (RuntimeError, OSError, ValueError, subprocess.CalledProcessError) as e:
            print("error: state %s: %s %s" % (state, e, getattr(e, "stderr", "") or ""), file=sys.stderr)
            failed = True
            continue
        lines, ok = report(state, runs, args.target_mb, args.scale)
        met = met and ok
        all_lines += lines
    print("\n".join(all_lines))
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as f:
            f.write("```\n%s\n```\n" % "\n".join(all_lines))
    if not met:
        print("error: above %g MB (NFR-L1)" % args.target_mb, file=sys.stderr)
    return 1 if failed or not met else 0


if __name__ == "__main__":
    sys.exit(main())
