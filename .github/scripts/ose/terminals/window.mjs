// The OSE half of SPEC FR-P9 acceptance (6) (#1238), run by .github/scripts/ose/terminals.sh.
//
// With only the DarkPyonix manager running (no Ember server or node), it starts the OSE editor
// server, opens its workbench in a headless Chromium (Playwright) on a workspace, has the built-in
// vscode-darkpyonix open one persistent terminal (through the probe extension), and checks:
//
//   1. the terminal is a core keeper: `darkpyonix term list --json` shows it running, tagged
//      `vscode.profile=1`, with the workspace as its project, and the window attached (clients >= 1);
//   2. window reload: after a reload of the page, the same keeper (term_id and child_pid) still
//      runs, and the new window shows a terminal again and is attached to it;
//   3. editor server restart: the server's process group is stopped and the server started again
//      on the same data dir and port; the keeper ran through it, and the reloaded window attaches.
//
// On success it writes FR_P9_OSE_* lines (the keeper, its home, the workspace) to $OSE_TERM_OUT for
// the Ember half (ember-units/ember-client/tests/fr_p9_ose_terminals.rs). The keeper is left
// running for it; terminals.sh ends every keeper and process at exit.
//
// Environment (terminals.sh sets all of it):
//   OSE_TERM_SERVER   the unpacked OSE build's bin/dpx-ose-server
//   OSE_TERM_DPX      the core `darkpyonix` binary
//   OSE_TERM_WORK     the work dir (workspace, server data, extensions, keeper home)
//   OSE_TERM_PW       a folder with node_modules/playwright
//   OSE_TERM_OUT      where the FR_P9_OSE_* lines go
//   DARKPYONIX_HOME   the keepers' home
import { spawn, execFileSync } from "node:child_process";
import { createRequire } from "node:module";
import fs from "node:fs";
import net from "node:net";
import path from "node:path";

const env = (k) => {
  const v = process.env[k];
  if (!v) throw new Error(`${k} is not set`);
  return v;
};
const SERVER = env("OSE_TERM_SERVER");
const DPX = env("OSE_TERM_DPX");
const WORK = env("OSE_TERM_WORK");
const HOME = env("DARKPYONIX_HOME");
const OUT = env("OSE_TERM_OUT");
const { chromium } = createRequire(path.join(env("OSE_TERM_PW"), "node_modules") + "/")("playwright");

const WS = fs.realpathSync(path.join(WORK, "ws"));
const DATA = path.join(WORK, "data");
const EXT = path.join(WORK, "ext");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const log = (...a) => console.log("[ose-terminals]", ...a);

/** `darkpyonix term list --json`: every keeper that answers discovery in HOME. */
function keepers() {
  const out = execFileSync(DPX, ["term", "list", "--json"], { env: process.env, encoding: "utf8" });
  try {
    return JSON.parse(out.trim() || "[]");
  } catch (e) {
    throw new Error(`darkpyonix term list --json is not JSON (${e.message}): ${out}`);
  }
}

async function until(what, secs, f) {
  const end = Date.now() + secs * 1000;
  for (;;) {
    const v = await f();
    if (v) return v;
    if (Date.now() > end) throw new Error(`timed out after ${secs} s waiting for ${what}`);
    await sleep(500);
  }
}

/** No Ember process runs: the survival part needs only the manager. */
function noEmber() {
  for (const name of ["ember-server", "ember-node"]) {
    let found = "";
    try {
      found = execFileSync("pgrep", ["-x", name], { encoding: "utf8" }).trim();
    } catch {
      // pgrep exits 1 when nothing matches.
    }
    if (found) throw new Error(`${name} is running (pids ${found}); this part runs with the manager alone`);
  }
}

function freePort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.listen(0, "127.0.0.1", () => {
      const { port } = s.address();
      s.close(() => resolve(port));
    });
    s.on("error", reject);
  });
}

let server = null;
const PORT = await freePort();

async function startServer() {
  const logFile = fs.openSync(path.join(WORK, "server.log"), "a");
  // The flags of smoke.sh and the live tests, plus a short reconnection grace so a reloaded
  // window's old extension host ends (and detaches from the keeper) soon after the reload. The
  // folder counts as trusted, as after a person's "Yes": vscode-darkpyonix does not run in
  // Restricted Mode, and a browser window ignores the server's setting that turns trust off.
  server = spawn(
    SERVER,
    [
      "--host", "127.0.0.1", "--port", String(PORT), "--without-connection-token", "--accept-server-license-terms",
      "--server-data-dir", DATA, "--extensions-dir", EXT, "--telemetry-level", "off", "--reconnection-grace-time", "5",
      "--disable-workspace-trust",
    ],
    { env: process.env, stdio: ["ignore", logFile, logFile], detached: true },
  );
  await until("the editor server to serve the workbench", 120, async () => {
    try {
      return (await fetch(`http://127.0.0.1:${PORT}/version`)).ok;
    } catch {
      return false;
    }
  });
  log(`editor server pid ${server.pid} on port ${PORT}`);
}

/** Stops the editor server and everything in its process group, as the live tests do. */
async function stopServer() {
  const pid = server.pid;
  const exited = new Promise((r) => server.once("exit", r));
  try {
    process.kill(-pid, "SIGTERM");
  } catch {}
  await Promise.race([exited, sleep(10000)]);
  try {
    process.kill(-pid, "SIGKILL");
  } catch {}
  server = null;
  log(`editor server ${pid} stopped`);
}

/** The window reports of the probe (one file per window session). */
function windows() {
  return fs
    .readdirSync(WS)
    .filter((n) => n.startsWith(".fr-p9-window-"))
    .map((n) => {
      try {
        return JSON.parse(fs.readFileSync(path.join(WS, n), "utf8"));
      } catch {
        return null; // being written
      }
    })
    .filter(Boolean);
}

/** A window session not in `seen` that shows at least one terminal. */
async function newWindowWithTerminal(seen, what) {
  return until(what, 120, () => windows().find((w) => !seen.has(w.session) && w.terminals.length > 0));
}

/** The keeper `id`, running with the same child, and attached by at least one window. */
async function sameKeeperAttached(first, what) {
  return until(what, 120, () => {
    const k = keepers().find((x) => x.term_id === first.term_id);
    if (!k) throw new Error(`keeper ${first.term_id} no longer answers discovery (${what})`);
    if (k.state !== "running") throw new Error(`keeper ${first.term_id} is ${k.state} (${what})`);
    if (k.child_pid !== first.child_pid) throw new Error(`keeper ${first.term_id} runs a new child ${k.child_pid}, not ${first.child_pid} (${what})`);
    return (k.clients || 0) >= 1 ? k : null;
  });
}

const browser = await chromium.launch({ headless: true });
try {
  noEmber();
  await startServer();
  fs.writeFileSync(path.join(WS, ".fr-p9-new"), "");
  const page = await browser.newPage();
  await page.goto(`http://127.0.0.1:${PORT}/?folder=${encodeURIComponent(WS)}`);

  // 1. The terminal is a keeper made by the extension, and the window is attached to it.
  const first = await until("vscode-darkpyonix to make a keeper", 180, () =>
    keepers().find((k) => k.project === WS && k.tags && k.tags["vscode.profile"] === "1" && k.state === "running"),
  );
  log(`keeper ${first.term_id} (child ${first.child_pid}) made by the window`);
  await sameKeeperAttached(first, "the window to attach to the keeper");
  const seen = new Set(windows().map((w) => w.session));

  // 2. Window reload.
  await page.reload();
  const w2 = await newWindowWithTerminal(seen, "the reloaded window to show the terminal");
  seen.add(w2.session);
  await sameKeeperAttached(first, "the reloaded window to attach");
  noEmber();
  log(`after the window reload: keeper ${first.term_id} runs the same child, window ${w2.session} shows ${JSON.stringify(w2.terminals)}`);

  // 3. Editor server restart.
  await stopServer();
  const during = keepers().find((k) => k.term_id === first.term_id);
  if (!during || during.state !== "running" || during.child_pid !== first.child_pid) {
    throw new Error(`keeper ${first.term_id} did not run through the editor server's stop: ${JSON.stringify(during)}`);
  }
  await startServer();
  await page.goto(`http://127.0.0.1:${PORT}/?folder=${encodeURIComponent(WS)}`);
  const w3 = await newWindowWithTerminal(seen, "the window after the server restart to show the terminal");
  await sameKeeperAttached(first, "the window after the server restart to attach");
  noEmber();
  log(`after the editor server restart: keeper ${first.term_id} runs the same child, window ${w3.session} shows ${JSON.stringify(w3.terminals)}`);

  fs.writeFileSync(
    OUT,
    [`FR_P9_OSE_TERM_ID=${first.term_id}`, `FR_P9_OSE_PROJECT=${WS}`, `FR_P9_OSE_HOME=${HOME}`, `FR_P9_OSE_DARKPYONIX=${DPX}`, ""].join("\n"),
  );
  log("OSE part passed");
} finally {
  await browser.close();
  if (server) await stopServer();
}
