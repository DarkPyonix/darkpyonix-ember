#!/usr/bin/env python3
"""Record the MCP traffic of one real model turn that calls `channel_post` (SPEC FR-T12, #1350).

A person runs this once per harness (Claude Code, Codex, agy, one ACP agent). A real turn needs
a CLI credit, so no agent runs from CI or from a sub-agent. The recording becomes a fixture that
`ember-units/ember-server/tests/fr_t12_channel_post.rs` replays without a model.

Steps (per harness):

  1. python3 .github/scripts/record-channel-post-turn.py prepare .scratch/rec-claude \
         --real <path to the real ember-a2a> --raw .scratch/rec-claude/raw.jsonl
     This writes `.scratch/rec-claude/ember-a2a`, a wrapper that relays stdio to the real
     `ember-a2a mcp` and logs every JSON-RPC frame in both directions to the raw file.
  2. Start an Ember server whose `ember-a2a` is that wrapper (Ember finds the binary next to its
     own executable, so copy `ember-server` into the same directory). Check that the wrapper is
     the one used: the raw file appears when the harness starts its MCP server.
  3. Create a channel with the harness session as a member, mention the agent from the channel
     composer (`@<agent> ...`) and let the real model answer through `channel_post`.
  4. python3 .github/scripts/record-channel-post-turn.py finish .scratch/rec-claude/raw.jsonl \
         --harness claude-code --version <harness version>
     This checks the recording holds a successful `channel_post` call and writes
     `ember-units/ember-server/tests/fixtures/channel_post_turns/<harness>.jsonl`.

Harness names: claude-code, codex, agy, acp. Frames carry the model's text and the channel id
only. The runtime token travels in the child's environment, never in a frame, and `finish`
refuses a recording that mentions `EMBER_RUNTIME_TOKEN`.

Standard library only. Subcommand `wrap` is the relay `prepare` installs; it is not run by hand.
"""
import argparse
import datetime
import json
import os
import shlex
import stat
import subprocess
import sys
import threading
import time

HARNESSES = ("claude-code", "codex", "agy", "acp")
FIXTURE_DIR = os.path.join("ember-units", "ember-server", "tests", "fixtures", "channel_post_turns")


def cmd_prepare(a):
    os.makedirs(a.dir, exist_ok=True)
    real = os.path.abspath(a.real)
    raw = os.path.abspath(a.raw)
    me = os.path.abspath(__file__)
    wrapper = os.path.join(a.dir, "ember-a2a")
    with open(wrapper, "w") as f:
        f.write("#!/bin/sh\n")
        f.write(
            'exec python3 %s wrap --real %s --raw %s -- "$@"\n'
            % (shlex.quote(me), shlex.quote(real), shlex.quote(raw))
        )
    os.chmod(wrapper, os.stat(wrapper).st_mode | stat.S_IXUSR)
    print("wrapper: " + wrapper)
    print("raw log: " + raw)
    print("Next: copy ember-server next to the wrapper and start it from there (see the docstring).")


def cmd_wrap(a):
    child = subprocess.Popen([a.real] + a.args, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    lock = threading.Lock()
    start = time.monotonic()
    log = open(a.raw, "a", buffering=1)

    def record(side, line):
        try:
            frame = json.loads(line)
        except ValueError:
            frame = {"unparsed": line.decode("utf-8", "replace")}
        with lock:
            log.write(
                json.dumps({"ms": int((time.monotonic() - start) * 1000), "dir": side, "frame": frame}) + "\n"
            )

    def pump_in():
        for line in sys.stdin.buffer:
            record("client", line)
            try:
                child.stdin.write(line)
                child.stdin.flush()
            except (BrokenPipeError, OSError):
                break
        try:
            child.stdin.close()
        except OSError:
            pass

    threading.Thread(target=pump_in, daemon=True).start()
    for line in child.stdout:
        record("server", line)
        sys.stdout.buffer.write(line)
        sys.stdout.buffer.flush()
    sys.exit(child.wait())


def cmd_finish(a):
    if a.harness not in HARNESSES:
        sys.exit("harness must be one of: " + ", ".join(HARNESSES))
    with open(a.raw) as f:
        rows = [json.loads(l) for l in f if l.strip()]
    if any("EMBER_RUNTIME_TOKEN" in json.dumps(r) for r in rows):
        sys.exit("refused: the recording mentions EMBER_RUNTIME_TOKEN; inspect it before keeping it")
    calls = {}
    ok = 0
    for r in rows:
        f = r["frame"]
        is_call = f.get("method") == "tools/call" and f.get("params", {}).get("name") == "channel_post"
        if r["dir"] == "client" and is_call:
            calls[f.get("id")] = f
        elif r["dir"] == "server" and f.get("id") in calls and "result" in f and not f["result"].get("isError"):
            ok += 1
    if not calls:
        sys.exit("refused: no tools/call channel_post from the client; the model did not call the tool")
    if not ok:
        sys.exit("refused: no successful channel_post result; record a turn where the post went through")
    os.makedirs(FIXTURE_DIR, exist_ok=True)
    out = os.path.join(FIXTURE_DIR, a.harness + ".jsonl")
    meta = {
        "meta": {
            "harness": a.harness,
            "version": a.version,
            "recorded": datetime.date.today().isoformat(),
            "tool": "channel_post",
            "calls": len(calls),
            "successful": ok,
        }
    }
    with open(out, "w") as f:
        f.write(json.dumps(meta) + "\n")
        for r in rows:
            f.write(json.dumps(r) + "\n")
    print("wrote " + out)


def main():
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = p.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("prepare")
    s.add_argument("dir")
    s.add_argument("--real", required=True)
    s.add_argument("--raw", required=True)
    s.set_defaults(fn=cmd_prepare)
    s = sub.add_parser("wrap")
    s.add_argument("--real", required=True)
    s.add_argument("--raw", required=True)
    s.add_argument("args", nargs="*")
    s.set_defaults(fn=cmd_wrap)
    s = sub.add_parser("finish")
    s.add_argument("raw")
    s.add_argument("--harness", required=True)
    s.add_argument("--version", required=True)
    s.set_defaults(fn=cmd_finish)
    a = p.parse_args()
    a.fn(a)


if __name__ == "__main__":
    main()
