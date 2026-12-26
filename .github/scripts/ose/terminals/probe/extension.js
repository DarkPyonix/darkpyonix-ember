// Test probe of .github/scripts/ose/terminals.sh (SPEC FR-P9 acceptance (6), #1238). Not part of
// any product: the harness installs it into its own --extensions-dir.
//
// In the workspace folder it reads and writes:
//   .fr-p9-new                 present: run vscode-darkpyonix's `ember.terminals.new` once, then delete it
//   .fr-p9-window-<session>    this window's terminals, rewritten when they change:
//                              {"session": <an id of this activation>, "terminals": [<names>]}
// so the harness can tell a reloaded window (a new session) from the one before. The id is made
// here, because `vscode.env.sessionId` is the same text in every browser window.
const vscode = require("vscode");
const crypto = require("crypto");
const fs = require("fs");
const path = require("path");

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

exports.activate = async function (context) {
  const folder = vscode.workspace.workspaceFolders && vscode.workspace.workspaceFolders[0];
  if (!folder) return;
  const dir = folder.uri.fsPath;
  const session = crypto.randomUUID();
  const report = () => {
    const names = vscode.window.terminals.map((t) => t.name);
    fs.writeFileSync(path.join(dir, ".fr-p9-window-" + session), JSON.stringify({ session, terminals: names }));
  };
  report();
  context.subscriptions.push(vscode.window.onDidOpenTerminal(report), vscode.window.onDidCloseTerminal(report));

  const marker = path.join(dir, ".fr-p9-new");
  if (!fs.existsSync(marker)) return;
  fs.unlinkSync(marker);
  // The built-in vscode-darkpyonix registers the command when it activates (onStartupFinished too).
  for (let i = 0; i < 240; i++) {
    if ((await vscode.commands.getCommands(true)).includes("ember.terminals.new")) break;
    await sleep(500);
  }
  await vscode.commands.executeCommand("ember.terminals.new");
};

exports.deactivate = function () {};
