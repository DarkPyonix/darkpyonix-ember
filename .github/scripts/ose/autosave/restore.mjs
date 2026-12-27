// SPEC FR-P8 (3) (#1618), run by .github/scripts/ose/autosave.sh: unsaved text that comes back in a
// VS Code window is not written to its file while the folder's settings are late or unreadable.
//
// The window's page is the OSE workbench in a headless Chromium, with the settings defaults that
// `ember-ide-webview` gives it (`WORKBENCH_DEFAULTS_JSON` through defaults.js). Each case types into a
// file, closes the page, opens it again with another file in front, and watches the file on disk.
// The first case leaves the defaults out. The text must be written there, or the others prove nothing.
//
// Environment (autosave.sh sets it): OSE_AUTOSAVE_SERVER, OSE_AUTOSAVE_WORK, OSE_AUTOSAVE_PW;
// OSE_AUTOSAVE_CHROMIUM names another browser.
import { spawn } from "node:child_process";
import { createRequire } from "node:module";
import fs from "node:fs";
import net from "node:net";
import path from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

const HERE = import.meta.dirname;
const CLIENT = path.join(HERE, "../../../../ember-units/ember-client");
const env = (k) => process.env[k] ?? (() => { throw new Error(`${k} is not set`); })();
const WORK = fs.realpathSync(env("OSE_AUTOSAVE_WORK"));
const { chromium } = createRequire(path.join(env("OSE_AUTOSAVE_PW"), "node_modules") + "/")("playwright");

const opener = fs.readFileSync(path.join(CLIENT, "src/ide_webview/opener.rs"), "utf8");
const defaults = opener.match(/^pub const WORKBENCH_DEFAULTS_JSON: &str = r#"(.*)"#;$/m)?.[1];
if (!defaults) throw new Error("WORKBENCH_DEFAULTS_JSON not found in opener.rs");
const DEFAULTS = `(${fs.readFileSync(path.join(CLIENT, "assets/ide-webview/defaults.js"), "utf8")})(${defaults});`;

const LATE = "2500";
const CASES = [
  { name: "without the window's defaults, settings late", bare: true, folder: "off", settings: LATE, written: true },
  { name: "settings late", folder: "off", settings: LATE, written: false },
  { name: "settings unreadable", folder: "off", settings: "fail", written: false },
  { name: "auto save turned on by the user", user: "afterDelay", written: true },
];

async function until(what, secs, f) {
  for (const end = Date.now() + secs * 1000; ; await sleep(100)) {
    const v = await f();
    if (v) return v;
    if (Date.now() > end) throw new Error(`timed out after ${secs} s waiting for ${what}`);
  }
}
const freePort = () =>
  new Promise((resolve) => {
    const s = net.createServer().listen(0, "127.0.0.1", () => {
      const { port } = s.address();
      s.close(() => resolve(port));
    });
  });

async function run(browser, port, slow, { name, bare, folder, user, settings, written }, i) {
  const dir = path.join(WORK, `case-${i}`);
  const [file, front] = [path.join(dir, "text.txt"), path.join(dir, "front.txt")];
  fs.mkdirSync(path.join(dir, ".vscode"), { recursive: true });
  fs.writeFileSync(file, "base\n");
  fs.writeFileSync(front, "front\n");
  if (folder) fs.writeFileSync(path.join(dir, ".vscode/settings.json"), JSON.stringify({ "files.autoSave": folder }));

  const context = await browser.newContext();
  if (!bare) await context.addInitScript(DEFAULTS);
  const open = async (shown) => {
    const page = await context.newPage();
    const payload = JSON.stringify([["openFile", `vscode-remote://127.0.0.1:${port}${shown}`]]);
    await page.goto(`http://127.0.0.1:${port}/?folder=${encodeURIComponent(dir)}&payload=${encodeURIComponent(payload)}`);
    await page.locator(".tab.active", { hasText: path.basename(shown) }).waitFor({ timeout: 60000 });
    await page.locator(".editor-instance .view-line").first().waitFor({ timeout: 60000 });
    return page;
  };
  try {
    const typed = await open(file);
    await sleep(1500);
    await typed.locator(".editor-instance .view-line").first().click();
    await typed.keyboard.insertText("UNSAVED ");
    await typed.locator(".tab.active.dirty").waitFor({ timeout: 10000 });
    // The workbench keeps the text a second after the last key.
    await sleep(3000);
    if (fs.readFileSync(file, "utf8") !== "base\n") throw new Error(`${name}: written while it was typed`);
    if (user) {
      await typed.evaluate(
        (text) =>
          new Promise((resolve, reject) => {
            const db = indexedDB.open("vscode-web-db");
            db.onerror = () => reject(db.error);
            db.onsuccess = () => {
              const put = db.result.transaction("vscode-userdata-store", "readwrite").objectStore("vscode-userdata-store");
              const asked = put.put(new TextEncoder().encode(text), "/User/settings.json");
              asked.onsuccess = () => resolve();
              asked.onerror = () => reject(asked.error);
            };
          }),
        JSON.stringify({ "files.autoSave": user }),
      );
      await sleep(500);
    }
    await typed.close();
    if (settings) fs.writeFileSync(slow, settings);
    const again = await open(front);
    await again.locator(".tab", { hasText: "text.txt" }).waitFor({ timeout: 30000 });
    let got = false;
    for (const end = Date.now() + 10000; !got && Date.now() < end; await sleep(100)) got = fs.readFileSync(file, "utf8") !== "base\n";
    if (got !== written) throw new Error(`${name}: the restored text was ${got ? "" : "not "}written to its file`);
    console.log(`[ose-autosave] ok: ${name}: ${got ? "written" : "not written"}`);
    if (!written) {
      // It did come back: the file in the window still has it.
      await again.locator(".tab", { hasText: "text.txt" }).click();
      await again.locator(".view-line", { hasText: "UNSAVED" }).waitFor({ timeout: 30000 });
    }
  } finally {
    fs.rmSync(slow, { force: true });
    await context.close();
  }
}

const slow = path.join(WORK, "slow-settings");
const port = await freePort();
const out = fs.openSync(path.join(WORK, "server.log"), "a");
const server = spawn(
  env("OSE_AUTOSAVE_SERVER"),
  [
    "--host", "127.0.0.1", "--port", String(port), "--without-connection-token", "--accept-server-license-terms",
    "--server-data-dir", path.join(WORK, "data"), "--telemetry-level", "off", "--disable-workspace-trust",
  ],
  {
    env: { ...process.env, NODE_OPTIONS: `--require=${path.join(HERE, "slow-settings.cjs")}`, SLOW_SETTINGS: slow },
    stdio: ["ignore", out, out],
    detached: true,
  },
);
let browser;
try {
  await until("the editor server", 120, () => fetch(`http://127.0.0.1:${port}/version`).then((r) => r.ok, () => false));
  browser = await chromium.launch({ headless: true, executablePath: process.env.OSE_AUTOSAVE_CHROMIUM });
  for (const [i, c] of CASES.entries()) await run(browser, port, slow, c, i);
  console.log("[ose-autosave] passed");
} finally {
  await browser?.close();
  const ended = new Promise((done) => server.once("exit", done));
  try {
    process.kill(-server.pid, "SIGTERM");
    await Promise.race([ended, sleep(10000)]);
    process.kill(-server.pid, "SIGKILL");
  } catch {}
}
