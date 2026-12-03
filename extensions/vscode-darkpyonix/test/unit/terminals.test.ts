// Persistent terminals, the vscode-free parts (FR-P5, FR-P6, FR-P9): the keeper frames, the
// Pseudoterminal adapter against a fake keeper connection, the CLI arguments and environment,
// the auto-attach plan and the setup command's settings.
import assert from "node:assert/strict";
import { describe, it } from "vitest";
import {
  FrameReader, HELLO, INPUT, KeeperPty, OUTPUT, RESIZE, SET_CLI_HOOK, cliEnv, deviceLabel, frame, jsonFrame,
  newArgs, parseOutput, planAutoAttach, setupSettings, type KeeperInfo, type KeeperPtyOptions,
} from "../../src/terminals/core";
import { fakeCli, fakeConnect, keeper } from "./keeperFakes";

const enc = new TextEncoder();

function setup(opts: Partial<KeeperPtyOptions> = {}, made: Partial<KeeperInfo> = {}, error?: Error) {
  const { cli, calls } = fakeCli(made, error);
  const { connect, conns } = fakeConnect();
  const timers: { fn: () => void; ms: number }[] = [];
  const pty = new KeeperPty({ cli, connect, setTimeout: (fn, ms) => timers.push({ fn, ms }), ...opts });
  const out: string[] = [];
  const names: string[] = [];
  const closes: (number | void)[] = [];
  pty.onDidWrite((s) => out.push(s));
  pty.onDidChangeName((n) => names.push(n));
  pty.onDidClose((c) => closes.push(c));
  return { pty, calls, conns, timers, out, names, closes };
}

describe("persistent terminals on core keepers", () => {
  it("fr_p9_frames_round_trip_whole_and_split", () => {
    const a = jsonFrame(HELLO, { proto: 1 });
    const b = frame(INPUT, enc.encode("ls\r"));
    const both = new Uint8Array(a.length + b.length);
    both.set(a);
    both.set(b, a.length);
    const r = new FrameReader();
    // Split inside the length of the second frame.
    const first = r.push(both.subarray(0, a.length + 2));
    const second = r.push(both.subarray(a.length + 2));
    assert.deepEqual(first.map((f) => f.kind), [HELLO]);
    assert.deepEqual(second.map((f) => [f.kind, new TextDecoder().decode(f.body)]), [[INPUT, "ls\r"]]);
    assert.throws(() => new FrameReader().push(new Uint8Array([0, 0, 0, 0, 1])), /bad keeper frame length 0/);
    assert.throws(() => new FrameReader().push(new Uint8Array([0, 0x20, 0, 0, 1])), /bad keeper frame length/);
    const o = new Uint8Array(8 + 2);
    new DataView(o.buffer).setBigUint64(0, 5n);
    o.set(enc.encode("hi"), 8);
    const parsed = parseOutput(o);
    assert.equal(parsed.offset, 5);
    assert.equal(new TextDecoder().decode(parsed.data), "hi");
  });

  it("fr_p9_creates_a_keeper_on_open_attaches_and_shows_its_screen", async () => {
    const t = setup({ create: { cwd: "/p", project: "/p", tags: { "vscode.profile": "1" } }, cliHook: "/run/vscode-ipc.sock" }, { term_id: "t_9", control: "/run/t_9.sock" });
    t.pty.handleInput("early"); // before the keeper exists: queued, sent after HELLO
    await t.pty.open({ rows: 30, columns: 100 });
    assert.deepEqual(t.calls[0], ["create", { cwd: "/p", project: "/p", tags: { "vscode.profile": "1" }, size: { rows: 30, cols: 100 } }]);
    const c = t.conns[0];
    assert.equal(c.control, "/run/t_9.sock");
    assert.deepEqual(c.json(HELLO), [{ proto: 1 }]);
    assert.deepEqual(c.json(SET_CLI_HOOK), [{ path: "/run/vscode-ipc.sock" }]);
    assert.deepEqual(c.json(RESIZE), [{ rows: 30, cols: 100 }], "a tab the user opened takes its size");
    assert.equal(t.pty.sessionId, "t_9");

    t.pty.handleInput("ls\r");
    assert.deepEqual(c.raw(INPUT), ["early", "ls\r"]);
    c.attached(keeper({ term_id: "t_9", title: "zsh" }));
    assert.deepEqual(t.names, ["zsh"]);
    c.snapshot("old screen", 10);
    // A UTF-8 character split across two output frames is decoded whole.
    const han = enc.encode("한");
    c.emit(outputFrame(10, han.subarray(0, 1)));
    c.emit(outputFrame(11, han.subarray(1)));
    assert.equal(t.out.join(""), "\x1bcold screen한");

    t.pty.setDimensions({ rows: 20, columns: 70 });
    assert.deepEqual(c.json(RESIZE).at(-1), { rows: 20, cols: 70 });
  });

  it("fr_p9_a_background_reshow_never_resizes_and_a_dropped_connection_resumes_from_its_offset", async () => {
    const t = setup({ info: keeper(), passive: true });
    await t.pty.open({ rows: 24, columns: 80 });
    let c = t.conns[0];
    assert.deepEqual(c.json(RESIZE), [], "a background re-show is passive");
    c.attached(keeper(), "e1");
    c.snapshot("abc", 3);
    t.pty.handleInput("x");
    c.drop();
    t.pty.handleInput("y"); // while disconnected: queued
    assert.equal(t.timers.length, 1);
    t.timers[0].fn();
    c = t.conns[1];
    assert.deepEqual(c.json(HELLO), [{ proto: 1, from_offset: 3, epoch: "e1" }]);
    assert.deepEqual(c.raw(INPUT), ["y"]);
    assert.deepEqual(c.json(RESIZE), [], "a reconnect does not take the terminal size");
    // The keeper replays from the offset; bytes already shown are not written twice.
    c.attached(keeper(), "e1");
    c.output(1, "bcdef");
    assert.equal(t.out.join(""), "\x1bcabcdef");
  });

  it("fr_p9_close_detaches_and_never_reconnects_and_errors_stop", async () => {
    const t = setup({ info: keeper() });
    await t.pty.open(undefined);
    const c = t.conns[0];
    t.pty.close();
    assert.ok(c.ended);
    c.drop();
    assert.equal(t.timers.length, 0);

    const u = setup({ info: keeper() });
    await u.pty.open(undefined);
    u.conns[0].emit(jsonFrame(0x86, { code: "unsupported_proto", message: "proto 1" }));
    u.conns[0].drop();
    assert.equal(u.timers.length, 0);
    assert.match(u.out.join(""), /proto 1/);
  });

  it("fr_p9_exit_closes_a_shell_on_code_0_and_keeps_a_task_open", async () => {
    const t = setup({ info: keeper() });
    await t.pty.open(undefined);
    t.conns[0].attached(keeper());
    t.conns[0].exit(0);
    assert.deepEqual(t.closes, [0]);

    const u = setup({ info: keeper({ tags: { "vscode.mode": "task" } }) });
    await u.pty.open(undefined);
    const c = u.conns[0];
    c.attached(keeper({ tags: { "vscode.mode": "task" } }));
    c.exit(0);
    c.exit(0); // the keeper repeats EXIT on every attach
    assert.deepEqual(u.closes, []);
    assert.equal(u.out.join("").match(/process ended \(exit code 0\)/g)!.length, 1);
    u.pty.handleInput("x");
    assert.deepEqual(c.raw(INPUT), []);
  });

  it("fr_p9_create_failure_is_reported_and_settles", async () => {
    let settled = 0;
    const t = setup({ create: { cwd: "/", tags: {} }, onCreateSettled: () => settled++ }, {}, new Error("darkpyonix term new: no such directory"));
    await t.pty.open({ rows: 24, columns: 80 });
    assert.equal(settled, 1);
    assert.equal(t.conns.length, 0);
    assert.match(t.out.join(""), /no such directory/);
  });

  it("fr_p9_a_keeper_that_cannot_be_reached_is_reported", async () => {
    const { cli } = fakeCli();
    const pty = new KeeperPty({ cli, info: keeper(), connect: () => { throw new Error("/run/t_1.sock belongs to another user"); } });
    const out: string[] = [];
    pty.onDidWrite((s) => out.push(s));
    await pty.open(undefined);
    assert.match(out.join(""), /another user/);
  });

  it("fr_p9_a_refused_connection_is_reported_and_not_retried", async () => {
    const t = setup({ info: keeper() });
    await t.pty.open(undefined);
    t.conns[0].drop("the pipe is served by another account");
    assert.equal(t.timers.length, 0);
    assert.match(t.out.join(""), /served by another account/);
  });

  it("fr_p9_cli_arguments_and_environment", () => {
    assert.deepEqual(
      newArgs({ argv: ["/bin/sh", "-l"], cwd: "/p", project: "/p", size: { rows: 30, cols: 100 }, env: { A: "1=2" }, tags: { "vscode.profile": "1" } }),
      ["term", "new", "--cwd", "/p", "--size", "30x100", "--project", "/p", "--tag", "vscode.profile=1", "--env", "A=1=2", "--", "/bin/sh", "-l"],
    );
    assert.deepEqual(newArgs({ tags: {} }), ["term", "new"]);
    assert.deepEqual(
      cliEnv({ PATH: "/bin", VSCODE_IPC_HOOK_CLI: "/x", ELECTRON_RUN_AS_NODE: "1", APPLICATION_INSIGHTS_NO_DIAGNOSTIC_CHANNEL: "1", HOME: "/h", U: undefined }, "/dpx"),
      { PATH: "/bin", HOME: "/h", DARKPYONIX_HOME: "/dpx" },
    );
  });

  it("fr_p9_auto_attach_plan", () => {
    const now = Date.parse("2026-12-03T10:00:00Z");
    const ago = (ms: number) => new Date(now - ms).toISOString();
    const keepers = [
      keeper({ term_id: "mine" }),
      keeper({ term_id: "shown" }),
      keeper({ term_id: "other-project", project: "/q", cwd: "/q" }),
      keeper({ term_id: "not-ours", tags: {} }),
      keeper({ term_id: "task-running-here", project: null, cwd: "/p/sub", tags: { "vscode.mode": "task" }, clients: 1 }),
      keeper({ term_id: "task-orphaned", project: null, cwd: "/p/sub", tags: { "vscode.mode": "task" }, clients: 0 }),
      keeper({ term_id: "task-cwd-elsewhere", project: null, cwd: "/pp", tags: { "vscode.mode": "task" }, clients: 0 }),
      keeper({ term_id: "done-task", state: "exited", tags: { "vscode.mode": "task" }, exit: { code: 0, signal: null, at: ago(60_000) } }),
      keeper({ term_id: "old-task", state: "exited", tags: { "vscode.mode": "task" }, exit: { code: 0, signal: null, at: ago(3_600_000) } }),
      keeper({ term_id: "done-shell", state: "exited", exit: { code: 0, signal: null, at: ago(1000) } }),
      keeper({ term_id: "debuggee", tags: { "vscode.debug.kind": "debugpy" }, clients: 2 }),
      keeper({ term_id: "dismissed" }),
    ];
    const plan = planAutoAttach(keepers, { project: "/p", shown: new Map([["shown", {}]]), dismissed: new Set(["dismissed"]), now });
    assert.deepEqual(plan.map((k) => k.term_id), ["mine", "task-orphaned", "done-task", "debuggee"]);
  });

  it("fr_p9_device_label", () => {
    assert.equal(deviceLabel("desk", "abcdef123"), "desk");
    assert.equal(deviceLabel("", "abcdef123"), "VS Code (abcdef)");
    assert.equal(deviceLabel("", ""), "VS Code");
  });

  it("fr_p5_setup_writes_the_default_profile_and_term_run_for_tasks", () => {
    const all = setupSettings("/opt/darkpyonix");
    assert.deepEqual(all.map(([k]) => k), [
      "defaultProfile.osx", "defaultProfile.linux", "defaultProfile.windows", "automationProfile.osx", "automationProfile.linux",
    ]);
    assert.equal(all[0][1], "DarkPyonix (persistent)");
    assert.deepEqual(all[3][1], { path: "/opt/darkpyonix", args: ["term", "run", "--tag", "vscode.mode=task"] });
  });
});

function outputFrame(offset: number, data: Uint8Array): Uint8Array {
  const body = new Uint8Array(8 + data.length);
  new DataView(body.buffer).setBigUint64(0, BigInt(offset));
  body.set(data, 8);
  return frame(OUTPUT, body);
}
