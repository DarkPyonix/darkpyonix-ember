// The web worker entry (`browser` in package.json): VS Code Web without a Node extension host
// runs this instead of src/extension.ts. Notebooks need Node (the manager is spawned and found
// through the file system), so only the persistent terminals and debuggees run here (FR-P5,
// FR-P6, #1184). /__terms is reached on the window's own origin, so the session cookie
// authenticates both fetch and the WebSocket and no token reaches the browser.
import type * as vscode from "vscode";
import { activateTerminals, deactivateTerminals, hostGlobals } from "./terminals/activate";

export function activate(ctx: vscode.ExtensionContext): void {
  const g = hostGlobals();
  activateTerminals(ctx, { ...g, os: /Mac/.test(g.userAgent) ? "osx" : "linux" });
}

export function deactivate(): void {
  deactivateTerminals();
}
