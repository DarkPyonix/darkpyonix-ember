// Routing debuggees into persistent sessions (FR-P5, #1184): which launch configurations are
// rewritten, the session they create, the endpoint parsing, the attach configuration, and the
// re-attach plan. Ported from the former companion's node --test suite, same cases.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { describe, it } from "vitest";
import type { TermInfo } from "../../src/terminals/core";
import {
  DEBUG_TAG as T, attachFor, launchDebuggee, loginShellArgv, parseDebugEndpoint, planDebugLaunch, planReattach,
  reattachConfig, shQuote, type DebugConfig, type DebugPlan, type LaunchApi,
} from "../../src/terminals/debug";

const ctx = { project: "/p", device: "laptop", debugId: "d1" };

type Planned = Exclude<DebugPlan, { skip: string }>;
function planned(plan: DebugPlan): Planned {
  if (plan.skip !== undefined) throw new Error(`skipped: ${plan.skip}`);
  return plan;
}

function hasPython(): boolean {
  try {
    execFileSync("python3", ["-c", "0"]);
    return true;
  } catch {
    return false;
  }
}

describe("persistent debuggees", () => {
  it("shell quoting and the login-shell wrapper", () => {
    assert.equal(shQuote("/usr/bin/node"), "/usr/bin/node");
    assert.equal(shQuote("a b"), "'a b'");
    assert.equal(shQuote("it's"), "'it'\\''s'");
    assert.equal(shQuote(""), "''");
    const argv = loginShellArgv(["node", "my app.js"]);
    assert.deepEqual(argv.slice(0, 4), ["/bin/sh", "-c", 'exec "${SHELL:-/bin/sh}" -l -i -c "$1"', "ember-debug"]);
    assert.equal(argv[4], "node 'my app.js'");
  });

  it("node launch in the integrated terminal becomes a session + attach", () => {
    const plan = planned(planDebugLaunch(
      {
        type: "pwa-node", request: "launch", name: "server", console: "integratedTerminal",
        program: "/p/server.js", args: ["--port", "3000"], runtimeArgs: ["--enable-source-maps"],
        env: { A: "1", B: 2, C: null }, skipFiles: ["<node_internals>/**"], outFiles: ["/p/dist/**"],
      },
      ctx,
    ));
    assert.equal(plan.kind, "node-inspect");
    const c = plan.create;
    assert.equal(c.origin, "ide-vscode");
    assert.equal(c.project, "/p");
    assert.equal(c.cwd, "/p");
    assert.equal(c.title, "server");
    assert.equal(c.key, "vscode:debug:d1");
    assert.deepEqual(c.env, { A: "1", B: "2", EMBER_PROJECT: "/p" });
    assert.equal(c.program.argv.at(-1), "node --inspect-brk=127.0.0.1:0 --enable-source-maps /p/server.js --port 3000");
    assert.equal(c.tags[T.id], "d1");
    assert.equal(c.tags[T.kind], "node-inspect");
    assert.equal(c.tags[T.type], "pwa-node");
    assert.equal(c.tags["vscode.device"], "laptop");
    assert.deepEqual(JSON.parse(c.tags[T.attach]), plan.attach);
    assert.deepEqual(plan.attach, {
      type: "pwa-node", request: "attach", name: "server", continueOnAttach: true,
      skipFiles: ["<node_internals>/**"], outFiles: ["/p/dist/**"],
    });
    for (const v of Object.values(c.tags)) assert.equal(typeof v, "string");

    const brk = planned(planDebugLaunch({ type: "node", request: "launch", console: "integratedTerminal", program: "a.js", stopOnEntry: true, cwd: "/p/sub", runtimeExecutable: "/opt/node/bin/node" }, ctx));
    assert.equal(brk.attach.continueOnAttach, false);
    assert.equal(brk.attach.type, "node");
    assert.equal(brk.create.cwd, "/p/sub");
    assert.match(brk.create.program.argv.at(-1)!, /^\/opt\/node\/bin\/node --inspect-brk/);
  });

  it("debugpy launch becomes a session running the bootstrap + attach", () => {
    const plan = planned(planDebugLaunch(
      { type: "debugpy", request: "launch", name: "app", console: "integratedTerminal", program: "/p/app.py", args: ["-v"], python: "/p/.venv/bin/python", justMyCode: false },
      Object.assign({ debugpyPath: "/ext/bundled/libs" }, ctx),
    ));
    assert.equal(plan.kind, "debugpy");
    const cmd = plan.create.program.argv.at(-1)!;
    assert.match(cmd, /^\/p\/\.venv\/bin\/python -c '/);
    assert.match(cmd, /debugpy\.listen\(\(\\?'127\.0\.0\.1\\?', 0\)\)|debugpy\.listen/);
    assert.ok(cmd.endsWith(" -f /p/app.py -v"));
    assert.equal((plan.create.env as Record<string, string>).EMBER_DEBUGPY_PATH, "/ext/bundled/libs");
    assert.deepEqual(plan.attach, { type: "debugpy", request: "attach", name: "app", justMyCode: false });

    const mod = planned(planDebugLaunch({ type: "python", request: "launch", console: "integratedTerminal", module: "pkg.main", python: ["/usr/bin/python3", "-X", "dev"] }, ctx));
    assert.match(mod.create.program.argv.at(-1)!, /^\/usr\/bin\/python3 -X dev -c '.*' -m pkg\.main$/s);
    assert.equal((mod.create.env as Record<string, string>).EMBER_DEBUGPY_PATH, undefined);
  });

  it.skipIf(!hasPython())("the debugpy bootstrap is valid Python", () => {
    const plan = planned(planDebugLaunch({ type: "debugpy", request: "launch", console: "integratedTerminal", program: "x.py" }, ctx));
    const argv = plan.create.program.argv;
    // Recover the -c argument through a real shell, then compile it without running it.
    const code = execFileSync("/bin/sh", ["-c", `eval "set -- $1"; printf %s "$3"`, "sh", argv[4]]).toString();
    execFileSync("python3", ["-c", 'import sys; compile(sys.stdin.read(), "boot", "exec")'], { input: code });
  });

  it("what is left alone", () => {
    const base = { type: "pwa-node", request: "launch", console: "integratedTerminal", program: "a.js" };
    const skip = (over: DebugConfig, extra: Record<string, unknown> = {}) =>
      planDebugLaunch(Object.assign({}, base, over), Object.assign({}, ctx, extra)).skip ?? "";
    assert.ok(!skip({}));
    assert.match(skip({}, { enabled: false }), /disabled/);
    assert.match(skip({ request: "attach" }), /not a launch/);
    assert.match(skip({ console: "internalConsole" }), /integratedTerminal/);
    assert.match(skip({ console: undefined }), /integratedTerminal/);
    assert.match(skip({ emberPersistent: false }), /opted out/);
    assert.match(skip({ __emberDebugId: "x" }), /opted out/);
    assert.match(skip({ runtimeExecutable: "npm", runtimeArgs: ["run", "dev"] }), /not node/);
    assert.match(skip({ program: undefined }), /no program/);
    assert.match(skip({ args: "--a --b" }), /no program/);
    assert.match(skip({ type: "lldb" }), /not supported/);
    assert.match(skip({ type: "go" }), /not supported/);
    assert.match(skip({ type: "debugpy", program: undefined }), /no program or module/);
  });

  it("endpoint parsing", () => {
    const node = "\x1b[0mDebugger listening on ws://127.0.0.1:41234/1b2c-3d\r\nFor help, see: https://nodejs.org/en/docs/inspector\r\n";
    assert.deepEqual(parseDebugEndpoint("node-inspect", node), { host: "127.0.0.1", port: 41234 });
    // A restart prints a new line: the last one wins.
    assert.deepEqual(parseDebugEndpoint("node-inspect", node + "Debugger listening on ws://127.0.0.1:5000/x\n"), { host: "127.0.0.1", port: 5000 });
    assert.deepEqual(parseDebugEndpoint("node-inspect", "Debugger listening on ws://[::1]:9229/x"), { host: "::1", port: 9229 });
    assert.equal(parseDebugEndpoint("node-inspect", "Debugger attached."), null);
    assert.deepEqual(parseDebugEndpoint("debugpy", "$ \x1b[2m[ember] debugpy listening on 127.0.0.1:50123\x1b[0m\n"), { host: "127.0.0.1", port: 50123 });
    assert.equal(parseDebugEndpoint("debugpy", ""), null);
  });

  it("attach configurations", () => {
    assert.deepEqual(attachFor("node-inspect", { type: "pwa-node", request: "attach" }, { host: "127.0.0.1", port: 9 }, { debugId: "d", termId: "t" }), {
      type: "pwa-node", request: "attach", address: "127.0.0.1", port: 9, __emberDebugId: "d", __emberTermId: "t",
    });
    assert.deepEqual(attachFor("debugpy", { type: "debugpy", request: "attach" }, { host: "127.0.0.1", port: 9 }, { debugId: "d", termId: "t" }), {
      type: "debugpy", request: "attach", connect: { host: "127.0.0.1", port: 9 }, __emberDebugId: "d", __emberTermId: "t",
    });
  });

  const session = (over: Partial<TermInfo> = {}): TermInfo =>
    Object.assign(
      {
        id: "s1", title: "server", origin: "ide-vscode", project: "/p", state: "running",
        tags: { [T.id]: "d1", [T.kind]: "node-inspect", [T.name]: "server", [T.attach]: JSON.stringify({ type: "pwa-node", request: "attach", name: "server", continueOnAttach: true }) },
      },
      over,
    );

  it("re-attach plan and configuration", () => {
    const sessions = [
      session(),
      session({ id: "s2", tags: Object.assign({}, session().tags, { [T.id]: "attached" }) }),
      session({ id: "s3", tags: Object.assign({}, session().tags, { [T.id]: "offered" }) }),
      session({ id: "s4", state: "exited" }),
      session({ id: "s5", project: "/q" }),
      session({ id: "s6", tags: {} }),
      session({ id: "s7", origin: "agent" }),
    ];
    const plan = planReattach(sessions, { project: "/p", attached: new Set(["attached"]), offered: new Set(["offered"]) });
    assert.deepEqual(plan.map((s) => s.id), ["s1"]);

    const cfg = reattachConfig(session(), "Debugger listening on ws://127.0.0.1:41234/x\nlots of output\n");
    assert.deepEqual(cfg, { type: "pwa-node", request: "attach", name: "server", address: "127.0.0.1", port: 41234, __emberDebugId: "d1", __emberTermId: "s1" });
    assert.equal(reattachConfig(session(), "scrolled away"), null);
    assert.equal(reattachConfig(session({ tags: {} }), "Debugger listening on ws://127.0.0.1:1/x"), null);
  });

  // A fake TermApi: the session prints its endpoint after `readyAfter` snapshots, or exits.
  function fakeApi({ readyAfter = 2, text = "Debugger listening on ws://127.0.0.1:41234/x", exitAfter = Infinity, createError }: {
    readyAfter?: number; text?: string; exitAfter?: number; createError?: Error;
  } = {}) {
    const calls: [string, unknown][] = [];
    let snaps = 0;
    const api = {
      async create(body: Record<string, unknown>) {
        calls.push(["create", body]);
        if (createError) throw createError;
        return { created: true, term: { id: "t1", title: body.title, tags: body.tags } };
      },
      async request(method: string, path: string) {
        calls.push([method, path]);
        snaps++;
        if (snaps === 1) throw Object.assign(new Error("no screen"), { status: 409 });
        return { text: snaps > readyAfter ? text : "$ " };
      },
      async get(id: string) {
        calls.push(["get", id]);
        return { id, state: snaps >= exitAfter ? "exited" : "running" };
      },
      async kill(id: string) {
        calls.push(["kill", id]);
      },
    };
    return { api: api as unknown as LaunchApi, calls };
  }

  it("launchDebuggee: creates, shows, waits for the endpoint, returns the attach configuration", async () => {
    const plan = planned(planDebugLaunch({ type: "pwa-node", request: "launch", name: "server", console: "integratedTerminal", program: "a.js" }, ctx));
    const { api, calls } = fakeApi();
    const shown: string[] = [];
    const cfg = await launchDebuggee(plan, { api, debugId: "d1", show: (t) => shown.push(t.id), sleep: async () => {} });
    assert.deepEqual(shown, ["t1"]);
    assert.equal(cfg.request, "attach");
    assert.equal(cfg.port, 41234);
    assert.equal(cfg.__emberTermId, "t1");
    assert.equal(cfg.__emberDebugId, "d1");
    assert.equal((calls[0][1] as { tags: Record<string, string> }).tags[T.id], "d1");
    assert.ok(!calls.some((c) => c[0] === "kill"));
  });

  it("launchDebuggee: the debuggee ends first, or never reports a port", async () => {
    const plan = planned(planDebugLaunch({ type: "debugpy", request: "launch", name: "app", console: "integratedTerminal", program: "a.py" }, ctx));
    await assert.rejects(
      launchDebuggee(plan, { api: fakeApi({ readyAfter: 99, exitAfter: 2, text: "" }).api, debugId: "d", sleep: async () => {} }),
      /ended before the debugger could attach/,
    );

    let t = 0;
    const slow = fakeApi({ readyAfter: Infinity });
    await assert.rejects(
      launchDebuggee(plan, { api: slow.api, debugId: "d", sleep: async (ms) => (t += ms), now: () => t, timeoutMs: 1000 }),
      /did not report a debugger port/,
    );
    assert.deepEqual(slow.calls.at(-1), ["kill", "t1"]);

    // No node: the error reaches the caller before anything was shown (it falls back to a plain launch).
    const shown: unknown[] = [];
    await assert.rejects(
      launchDebuggee(plan, {
        api: fakeApi({ createError: Object.assign(new Error("ember node is not running"), { status: 503 }) }).api,
        debugId: "d",
        show: (x) => shown.push(x),
        sleep: async () => {},
      }),
      /not running/,
    );
    assert.deepEqual(shown, []);
  });
});
