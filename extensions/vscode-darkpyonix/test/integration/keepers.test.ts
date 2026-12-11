// FR-P9: the extension's terminals against real keepers of the core darkpyonix package.
// DARKPYONIX_CORE names a core checkout; CI sets it and fails without it, a local run without it
// skips. Each test has its own DARKPYONIX_HOME in the repository's .scratch, and ends every keeper
// it made.
import { chmodSync, lstatSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { KeeperPty, readKeeper } from "../../src/terminals/core";
import { TermCli, foreignControl, frameRelay, netKeeper } from "../../src/terminals/keepers";

const CORE = process.env.DARKPYONIX_CORE || "";
const SCRATCH = resolve(__dirname, "../../../../.scratch");

async function until<T>(f: () => T | Promise<T>, ms: number, what: string): Promise<T> {
  const deadline = Date.now() + ms;
  for (;;) {
    const v = await f();
    if (v) return v;
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 100));
  }
}

describe.skipIf((!CORE && !process.env.CI) || process.platform === "win32")("terminals on real core keepers", () => {
  let dir: string;
  let bin: string;
  let cli: TermCli;

  beforeEach(() => {
    if (!CORE) throw new Error("DARKPYONIX_CORE must name a darkpyonix core checkout (the terminal keepers, FR-P9)");
    mkdirSync(SCRATCH, { recursive: true });
    dir = mkdtempSync(join(SCRATCH, "vx-keepers-"));
    mkdirSync(join(dir, "src"));
    symlinkSync(join(CORE, "darkpyonix", "kernel"), join(dir, "src", "darkpyonix"));
    bin = join(dir, "darkpyonix");
    writeFileSync(
      bin,
      `#!/bin/sh\nexport DARKPYONIX_HOME='${join(dir, "home")}'\nexport PYTHONPATH='${join(dir, "src")}'\n[ "$1" = term ] && shift\nexec python3 -m darkpyonix._term "$@"\n`,
    );
    chmodSync(bin, 0o755);
    cli = new TermCli(() => bin, () => ({ ...(process.env as Record<string, string>) }));
  });

  afterEach(async () => {
    if (!dir) return;
    for (let i = 0; i < 50; i++) {
      const left = await cli.list();
      if (!left.length) break;
      for (const k of left) {
        await cli.kill(k.term_id).catch(() => {});
        await cli.remove(k.term_id).catch(() => {});
      }
      await new Promise((r) => setTimeout(r, 200));
    }
    rmSync(dir, { recursive: true, force: true });
  });

  it("fr_p9_a_terminal_is_a_keeper_that_outlives_its_tab", async () => {
    const pty = new KeeperPty({
      cli,
      connect: netKeeper,
      create: { argv: ["/bin/sh"], cwd: dir, project: dir, env: { PS1: "$ " }, tags: { "vscode.profile": "1" } },
    });
    const out: string[] = [];
    pty.onDidWrite((s) => out.push(s));
    await pty.open({ rows: 24, columns: 80 });
    const id = pty.sessionId!;
    expect(foreignControl(pty.info!.control)).toBeNull();
    await until(async () => {
      pty.handleInput("echo fr-$((40+2))\r");
      await new Promise((r) => setTimeout(r, 300));
      return out.join("").includes("fr-42");
    }, 15000, "the shell's echo");

    const listed = (await cli.list()).find((k) => k.term_id === id)!;
    expect(listed.tags).toMatchObject({ "vscode.profile": "1" });
    expect(listed.project).toBe(dir);

    // The tab goes away; the keeper and its screen stay.
    pty.close();
    const text = await readKeeper(netKeeper, listed, { timeoutMs: 10000 });
    expect(text).toContain("fr-42");

    await cli.kill(id);
    await until(async () => (await cli.list()).find((k) => k.term_id === id)?.state === "exited", 10000, "the exit");
    await cli.remove(id);
    await until(async () => !(await cli.list()).some((k) => k.term_id === id), 10000, "the removal");
  }, 60000);

  it("fr_p9_the_frames_relay_attaches_like_the_socket_and_refuses_an_open_folder", async () => {
    const relay = frameRelay(() => bin, () => ({ ...(process.env as Record<string, string>) }));
    const made = await cli.create({ argv: ["/bin/sh"], cwd: dir, env: { PS1: "$ " }, tags: { "vscode.profile": "1" } });
    const pty = new KeeperPty({ cli, connect: relay, info: made });
    const out: string[] = [];
    pty.onDidWrite((s) => out.push(s));
    await pty.open({ rows: 24, columns: 80 });
    await until(async () => {
      pty.handleInput("echo relay-$((6*7))\r");
      await new Promise((r) => setTimeout(r, 300));
      return out.join("").includes("relay-42");
    }, 15000, "the echo through the relay");
    pty.close();

    // A socket folder other users may write to: both paths refuse it.
    const folder = dirname(made.control);
    const mode = lstatSync(folder).mode & 0o777;
    chmodSync(folder, mode | 0o022);
    try {
      expect(foreignControl(made.control)).toMatch(/open to other users/);
      await expect(readKeeper(relay, made, { timeoutMs: 10000 })).rejects.toThrow(/open to other users/);
    } finally {
      chmodSync(folder, mode);
    }
  }, 60000);
});
