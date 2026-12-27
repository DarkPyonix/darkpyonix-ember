#!/usr/bin/env python3
"""Measure SPEC NFR-L1: launcher cold start and idle memory of a built `ember-app`.

Launches the binary RUNS times against a real server. Per run it starts a freshly built
`ember-server` (fresh EMBER_DATA_DIR, no projects, a free loopback port, the env the client tests
use in tests/server_bin/mod.rs without the test hooks), waits for GET /api/health, then launches
the client with EMBER_SERVER_URL, EMBER_SERVER_TOKEN and a fresh client EMBER_DATA_DIR, and stops
both at the end. Only the client is measured. Per run:

  cold_start_ms  from just before the process starts to the first time the log holds
                 `compose-rust: first frame drawn` (compose-rust prints it when the first frame
                 is on screen), polled every 10 ms.
  idle_mb        memory IDLE_SECS after that line, per OS:
                   macOS    physical footprint, `vmmap --summary` (compose-rust NFR-3's metric)
                   Linux    Pss from /proc/<pid>/smaps_rollup
                   Windows  private working set (WorkingSetPrivate, the Task Manager column)
  rss_mb         resident size, for comparison with the 2026-11-23 numbers in SPEC.

It prints per-run lines and then one machine-readable line, the median of the runs:

  NFR-L1 os=<macos|linux|windows> cold_start_ms=<n> idle_mb=<n> rss_mb=<n> metric=<..> runs=<n>

The line goes to stdout and to $GITHUB_STEP_SUMMARY when set. The metrics differ per OS, so the
numbers are recorded per OS and not compared across OSes.

Exit status: 1 when the app exits early or never draws a frame, or when idle_mb is above
--gate-mb (or NFR_L1_GATE_MB; 0 or unset only reports). test-nfr.yml sets it to 56, NFR-L1's line,
on macOS and Windows.

Usage: nfr-l1.py --app <path to ember-app> --server-bin <ember-server, or EMBER_SERVER_BIN> [--runs 5] [--idle-secs 5] [--timeout 60] [--gate-mb 56]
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
import time
import urllib.request

FIRST_FRAME = "compose-rust: first frame drawn"


def os_name(system=None):
    system = system or platform.system()
    return {"Darwin": "macos", "Linux": "linux", "Windows": "windows"}.get(system, system.lower())


def parse_vmmap_footprint(text):
    """MiB from the `Physical footprint:` line of `vmmap --summary` (K, M or G units)."""
    m = re.search(r"^Physical footprint:\s+([\d.]+)\s*([KMG])B?\b", text, re.M)
    if not m:
        raise ValueError("no 'Physical footprint' line in the vmmap output")
    return float(m.group(1)) * {"K": 1 / 1024, "M": 1.0, "G": 1024.0}[m.group(2)]


def parse_smaps_rollup(text):
    """(pss_mb, rss_mb) from /proc/<pid>/smaps_rollup text (values in kB)."""
    def field(name):
        m = re.search(r"^%s:\s+(\d+)\s+kB" % name, text, re.M)
        if not m:
            raise ValueError("no %s line in smaps_rollup" % name)
        return int(m.group(1)) / 1024
    return field("Pss"), field("Rss")


def format_line(os_, cold_ms, idle_mb, rss_mb, metric, runs):
    return "NFR-L1 os=%s cold_start_ms=%.1f idle_mb=%.2f rss_mb=%.2f metric=%s runs=%d" % (
        os_, cold_ms, idle_mb, rss_mb, metric, runs)


def sample_memory(pid, system=None):
    """(idle_mb, rss_mb, metric) of one live process."""
    system = system or platform.system()
    if system == "Darwin":
        out = subprocess.run(["vmmap", "--summary", str(pid)], capture_output=True, text=True,
                             check=True).stdout
        rss = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True,
                             check=True).stdout.strip()
        return parse_vmmap_footprint(out), int(rss) / 1024, "physical_footprint"
    if system == "Linux":
        with open("/proc/%d/smaps_rollup" % pid) as f:
            pss, rss = parse_smaps_rollup(f.read())
        return pss, rss, "pss"
    if system == "Windows":
        ps = ("$p = Get-CimInstance Win32_PerfFormattedData_PerfProc_Process "
              "-Filter \"IDProcess=%d\"; \"$($p.WorkingSetPrivate) $($p.WorkingSet)\"" % pid)
        out = subprocess.run(["powershell", "-NoProfile", "-Command", ps], capture_output=True,
                             text=True, check=True).stdout.split()
        return int(out[0]) / 1048576, int(out[1]) / 1048576, "private_working_set"
    raise RuntimeError("unsupported OS: %s" % system)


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
    os.makedirs(home)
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


def one_run(app, server_bin, idle_secs, timeout, index):
    root = tempfile.mkdtemp(prefix="nfr-l1-")
    data = os.path.join(root, "client-data")
    os.makedirs(data)
    log_path = os.path.join(root, "app.log")
    server = None
    sockets = None
    proc = None
    log = open(log_path, "wb")
    try:
        server, url, token, sockets = start_server(server_bin, root)
        # The client too keeps its key in a file, not in the keystore of whoever measures (FR-S13).
        env = dict(os.environ, EMBER_SERVER_URL=url, EMBER_SERVER_TOKEN=token, EMBER_DATA_DIR=data,
                   EMBER_KEYSTORE="file")
        started = time.monotonic()
        proc = subprocess.Popen([app], env=env, stdout=log, stderr=subprocess.STDOUT,
                                stdin=subprocess.DEVNULL)
        cold_ms = None
        while time.monotonic() - started < timeout:
            if proc.poll() is not None:
                break
            with open(log_path, "rb") as f:
                if FIRST_FRAME.encode() in f.read():
                    cold_ms = (time.monotonic() - started) * 1000
                    break
            time.sleep(0.01)
        if cold_ms is None:
            state = "exited with %s" % proc.poll() if proc.poll() is not None else "timed out"
            with open(log_path, "rb") as f:
                tail = f.read()[-2000:].decode("utf-8", "replace")
            raise RuntimeError("run %d: no '%s' (%s); the log ends:\n%s" % (index, FIRST_FRAME, state, tail))
        time.sleep(idle_secs)
        if proc.poll() is not None:
            raise RuntimeError("run %d: the app exited with %s during the idle wait" % (index, proc.poll()))
        idle_mb, rss_mb, metric = sample_memory(proc.pid)
        return cold_ms, idle_mb, rss_mb, metric
    finally:
        if proc:
            stop(proc)
        if server:
            stop(server)
        log.close()
        shutil.rmtree(root, ignore_errors=True)
        if sockets:
            shutil.rmtree(sockets, ignore_errors=True)


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--app", required=True, help="path to the built ember-app")
    ap.add_argument("--server-bin", default=os.environ.get("EMBER_SERVER_BIN"),
                    help="the ember-server binary (default: $EMBER_SERVER_BIN)")
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--idle-secs", type=float, default=5.0)
    ap.add_argument("--timeout", type=float, default=60.0, help="seconds to wait for the first frame")
    ap.add_argument("--gate-mb", type=float, default=float(os.environ.get("NFR_L1_GATE_MB") or 0),
                    help="fail when idle_mb is above this; 0 (default) only reports")
    args = ap.parse_args(argv)
    if not args.server_bin:
        ap.error("--server-bin or EMBER_SERVER_BIN is required")

    results = []
    try:
        for i in range(1, args.runs + 1):
            r = one_run(args.app, args.server_bin, args.idle_secs, args.timeout, i)
            print("run %d: cold_start_ms=%.1f idle_mb=%.2f rss_mb=%.2f (%s)" % ((i,) + r), flush=True)
            results.append(r)
    except (RuntimeError, OSError) as e:
        print("error: %s" % e, file=sys.stderr)
        return 1
    idle = statistics.median(r[1] for r in results)
    line = format_line(os_name(), statistics.median(r[0] for r in results), idle,
                       statistics.median(r[2] for r in results), results[0][3], len(results))
    print(line)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a") as f:
            f.write("```\n%s\n```\n" % line)
    if args.gate_mb and idle > args.gate_mb:
        print("error: idle_mb %.2f is above the %.0f MB gate (NFR-L1)" % (idle, args.gate_mb), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
