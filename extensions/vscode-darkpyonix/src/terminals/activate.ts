// Persistent terminals and debuggees (SPEC FR-P5, FR-P6, FR-P9; docs/design/TERMINALS.md §3): the
// part that needs the `vscode` module. The Node entry (src/extension.ts) calls it in the workspace
// extension host, which runs on the computer whose terminals these are: the terminals are
// keepers of the core darkpyonix package there, made and listed with `darkpyonix term` and
// attached over their socket or pipe. Patches nothing in VS Code.
//
// VS Code APIs used: window.registerTerminalProfileProvider + contributes.terminal.profiles
// (the "DarkPyonix (persistent)" profile), Pseudoterminal (open / handleInput / setDimensions /
// close, onDidWrite / onDidClose / onDidChangeName), window.createTerminal({ pty, isTransient })
// to re-show keepers after a reopen, window.onDidCloseTerminal + TerminalExitReason to tell
// "user closed the terminal" (kill) from "window went away" (detach), and
// workspace.getConfiguration().update for terminal.integrated.defaultProfile.* /
// automationProfile.* (tasks run through `darkpyonix term run`, see the setup command).
// Debuggees: debug.registerDebugConfigurationProvider ('*', {
// resolveDebugConfigurationWithSubstitutedVariables }), debug.onDidStart /
// onDidTerminateDebugSession and debug.startDebugging (re-attach).
import * as vscode from "vscode";
import {
  KeeperPty, PROFILE_ID, TAG, cliEnv, deviceLabel, planAutoAttach, randomId, readKeeper, setupSettings, titleOf,
  type KeeperInfo, type NewTerm,
} from "./core";
import { DEBUG_TAG, launchDebuggee, planDebugLaunch, planReattach, reattachConfig, type DebugConfig } from "./debug";
import { TermCli, frameRelay, netKeeper } from "./keepers";

const POLL_MS = 5000;
const DISMISSED_KEY = "ember.terminals.dismissed";

let deactivating = false;

/** Terminals closing from here on are the window going away, never a user's close. */
export function deactivateTerminals(): void {
  deactivating = true;
}

/** Which `terminal.integrated.*.<os>` applies here. */
function osKey(): "osx" | "linux" | "windows" {
  return process.platform === "darwin" ? "osx" : process.platform === "win32" ? "windows" : "linux";
}

export function activateTerminals(context: vscode.ExtensionContext): void {
  deactivating = false;
  const cfg = () => vscode.workspace.getConfiguration("ember.terminals");
  const dcfg = () => vscode.workspace.getConfiguration("ember.debug");
  const dpx = () => vscode.workspace.getConfiguration("darkpyonix");
  const cliPath = () => dpx().get<string>("cliPath") || "darkpyonix";
  const env = () => cliEnv(process.env, dpx().get<string>("home") || undefined);
  const cli = new TermCli(cliPath, env);
  // Windows: core checks the pipe server's account and relays the frames (PROTOCOL §3.2).
  const connect = process.platform === "win32" ? frameRelay(cliPath, env) : netKeeper;
  // The current editor server's `code` hook: each attach hands it to the keeper, so `code` in a
  // terminal reaches this server even when the terminal is older than it (core FR-M11).
  const cliHook = process.env.VSCODE_IPC_HOOK_CLI || undefined;
  const device = deviceLabel(cfg().get<string>("device"), vscode.env.machineId);
  const shown = new Map<string, KeeperPty>(); // term_id -> KeeperPty
  let pendingCreates = 0;
  let polling = false;

  const project = (): string | undefined => {
    const f = vscode.workspace.workspaceFolders && vscode.workspace.workspaceFolders[0];
    return f ? f.uri.fsPath : undefined;
  };
  const dismissed = () => new Set(context.workspaceState.get<string[]>(DISMISSED_KEY, []));
  const dismiss = (id: string) => {
    const list = context.workspaceState.get<string[]>(DISMISSED_KEY, []).filter((x) => x !== id).concat([id]).slice(-200);
    void context.workspaceState.update(DISMISSED_KEY, list);
  };
  const ptyOf = (t: vscode.Terminal | undefined): KeeperPty | null => {
    const p = t && (t.creationOptions as vscode.ExtensionTerminalOptions).pty;
    return p instanceof KeeperPty ? p : null;
  };

  function newTerm(): NewTerm {
    const p = project();
    // terminal.integrated.env.* applies to ordinary terminals; pass it on (variables such as
    // ${workspaceFolder} are not resolved here).
    const env: Record<string, string> = Object.assign({}, vscode.workspace.getConfiguration("terminal.integrated").get<Record<string, string>>(`env.${osKey()}`) || {});
    if (p) env.EMBER_PROJECT = p;
    return { cwd: p, project: p, env, tags: { [TAG.profile]: "1", [TAG.device]: device } };
  }

  function makePty(opts: { create?: NewTerm; info?: KeeperInfo; passive?: boolean }): KeeperPty {
    if (opts.create) pendingCreates++;
    return new KeeperPty({
      cli,
      connect,
      cliHook,
      ...opts,
      onSession: (p) => void shown.set(p.sessionId!, p),
      onCreateSettled: () => void pendingCreates--,
    });
  }

  function showKeeper(info: KeeperInfo, { passive, focus }: { passive: boolean; focus: boolean | "preserve" }): void {
    const existing = shown.get(info.term_id);
    if (existing) {
      const t = vscode.window.terminals.find((x) => ptyOf(x) === existing);
      if (t && focus) t.show();
      return;
    }
    const pty = makePty({ info, passive });
    shown.set(info.term_id, pty);
    const t = vscode.window.createTerminal({ name: titleOf(info), pty, isTransient: true });
    if (focus) t.show(focus === "preserve");
  }

  async function poll(): Promise<void> {
    const auto = cfg().get<boolean>("autoAttach");
    const offer = dcfg().get<boolean>("offerReattach");
    if (polling || pendingCreates > 0 || (!auto && !offer)) return;
    polling = true;
    try {
      const keepers = await cli.list();
      if (auto) {
        for (const k of planAutoAttach(keepers, { project: project(), shown, dismissed: dismissed(), now: Date.now() })) {
          showKeeper(k, { passive: true, focus: false });
        }
      }
      if (offer) {
        const attached = new Set([...debugSessions.values()].map((d) => d.debugId));
        for (const k of planReattach(keepers, { project: project(), attached, offered: debugOffered })) {
          debugOffered.add(k.tags![DEBUG_TAG.id]);
          void offerReattach(k);
        }
      }
    } catch {
      // No `darkpyonix` here, or it failed: try again next round.
    } finally {
      polling = false;
    }
  }

  // --- debuggees (FR-P5) ---------------------------------------------------------------------

  const debugSessions = new Map<string, { debugId: string; termId: string; name: string }>(); // DebugSession.id ->
  const debugOffered = new Set<string>(); // debug ids offered for re-attach (or started) in this window

  async function reattach(keeper: KeeperInfo): Promise<boolean> {
    const text = await readKeeper(connect, keeper, { timeoutMs: 5000 }).catch(() => "");
    const config = reattachConfig(keeper, text);
    if (!config) {
      void vscode.window.showWarningMessage(`DarkPyonix: could not find the debugger port of "${titleOf(keeper)}" in its terminal output.`);
      return false;
    }
    const folder = vscode.workspace.workspaceFolders && vscode.workspace.workspaceFolders[0];
    showKeeper(keeper, { passive: false, focus: "preserve" });
    return vscode.debug.startDebugging(folder, config as vscode.DebugConfiguration);
  }

  async function offerReattach(keeper: KeeperInfo): Promise<void> {
    const name = keeper.tags?.[DEBUG_TAG.name] || titleOf(keeper);
    const choice = await vscode.window.showInformationMessage(
      `DarkPyonix: "${name}" is still running from an earlier debug session. Re-attach the debugger?`,
      "Re-attach",
      "Stop It",
    );
    if (choice === "Re-attach") await reattach(keeper);
    else if (choice === "Stop It") await cli.kill(keeper.term_id).catch((e: Error) => vscode.window.showErrorMessage(`DarkPyonix: ${e.message}`));
  }

  async function afterDebugStop(d: { termId: string; name: string }): Promise<void> {
    if (deactivating) return; // the window is going away: the debuggee keeps running
    const mode = dcfg().get<string>("onStop");
    if (mode === "keep") return;
    // The adapter often notices a debuggee's exit before the keeper announces it.
    await new Promise((r) => setTimeout(r, 500));
    const info = (await cli.list().catch(() => [] as KeeperInfo[])).find((k) => k.term_id === d.termId);
    if (deactivating || !info || info.state !== "running") return;
    if (mode !== "kill") {
      const choice = await vscode.window.showInformationMessage(
        `DarkPyonix: "${d.name}" keeps running in a persistent terminal after the debugger detached.`,
        "Stop It",
        "Keep Running",
      );
      if (choice !== "Stop It") return;
    }
    await cli.kill(d.termId).catch(() => {});
  }

  async function resolveDebuggee(folder: vscode.WorkspaceFolder | undefined, config: vscode.DebugConfiguration): Promise<vscode.DebugConfiguration | undefined> {
    const debugId = randomId();
    const plan = planDebugLaunch(config as DebugConfig, {
      project: (folder && folder.uri.fsPath) || project(),
      device,
      debugId,
      debugpyPath: dcfg().get<string>("debugpyPath") || undefined,
      // The debuggee runs through a POSIX login shell (debug.ts loginShellArgv).
      enabled: dcfg().get<boolean>("persistent") && process.platform !== "win32",
    });
    if (plan.skip !== undefined) return config;
    debugOffered.add(debugId);
    pendingCreates++;
    let settled = false;
    try {
      return (await launchDebuggee(plan, {
        cli,
        connect,
        debugId,
        show: (keeper) => {
          pendingCreates--;
          settled = true;
          showKeeper(keeper, { passive: false, focus: "preserve" });
        },
      })) as vscode.DebugConfiguration;
    } catch (e) {
      if (!settled) {
        // No keeper was started (no `darkpyonix` here): debug as usual.
        void vscode.window.showWarningMessage(`DarkPyonix: "${config.name}" runs without a persistent terminal: ${(e as Error).message}`);
        return config;
      }
      void vscode.window.showErrorMessage(`DarkPyonix: could not start "${config.name}" in a persistent terminal: ${(e as Error).message}`);
      return undefined;
    } finally {
      if (!settled) pendingCreates--;
    }
  }

  context.subscriptions.push(
    vscode.window.registerTerminalProfileProvider(PROFILE_ID, {
      provideTerminalProfile() {
        return new vscode.TerminalProfile({ name: "terminal", pty: makePty({ create: newTerm() }), isTransient: true });
      },
    }),

    vscode.window.onDidCloseTerminal((t) => {
      const p = ptyOf(t);
      if (!p) return;
      if (p.sessionId) shown.delete(p.sessionId);
      const userClosed = t.exitStatus && t.exitStatus.reason === vscode.TerminalExitReason.User;
      if (!p.sessionId || deactivating || !userClosed || !cfg().get<boolean>("killOnClose")) {
        // A finished task the user looked at elsewhere stays dismissed only when closed by hand.
        return;
      }
      dismiss(p.sessionId);
      if (p.exited) cli.remove(p.sessionId).catch(() => {});
      else cli.kill(p.sessionId).catch(() => {});
    }),

    vscode.commands.registerCommand("ember.terminals.new", () => {
      const t = vscode.window.createTerminal({ name: "terminal", pty: makePty({ create: newTerm() }), isTransient: true });
      t.show();
    }),

    vscode.commands.registerCommand("ember.terminals.attach", async () => {
      let keepers: KeeperInfo[];
      try {
        keepers = await cli.list();
      } catch (e) {
        void vscode.window.showErrorMessage(`DarkPyonix: could not list terminals: ${(e as Error).message}`);
        return;
      }
      const items = keepers.map((k) => ({
        label: titleOf(k),
        description: `${k.cwd || ""}${k.project ? " · " + k.project : ""}`,
        detail: `${k.state} · ${k.clients || 0} attached` + (k.tags?.[TAG.device] ? ` · from ${k.tags[TAG.device]}` : ""),
        keeper: k,
      }));
      const choice = await vscode.window.showQuickPick(items, { placeHolder: "Persistent terminals on this computer" });
      if (choice) showKeeper(choice.keeper, { passive: false, focus: true });
    }),

    vscode.commands.registerCommand("ember.terminals.kill", async () => {
      const p = ptyOf(vscode.window.activeTerminal);
      if (!p || !p.sessionId) return;
      await cli.kill(p.sessionId).catch((e: Error) => vscode.window.showErrorMessage(`DarkPyonix: ${e.message}`));
    }),

    vscode.commands.registerCommand("ember.terminals.setup", async () => {
      const term = vscode.workspace.getConfiguration("terminal.integrated");
      const target = vscode.ConfigurationTarget.Global;
      for (const [key, value] of setupSettings(cliPath())) {
        await term.update(key, value, target);
      }
      void vscode.window.showInformationMessage(
        process.platform === "win32"
          ? "DarkPyonix: new terminals now run in persistent terminals (tasks unchanged on Windows)."
          : "DarkPyonix: new terminals and tasks now run in persistent terminals.",
      );
    }),

    // Every debug type: only `launch` + `console: integratedTerminal` of node/pwa-node and
    // debugpy/python are rewritten (planDebugLaunch); everything else passes through unchanged.
    vscode.debug.registerDebugConfigurationProvider("*", {
      resolveDebugConfigurationWithSubstitutedVariables: (folder, config) => resolveDebuggee(folder, config),
    }),

    vscode.debug.onDidStartDebugSession((s) => {
      const c = s.configuration;
      if (c.__emberDebugId) {
        debugSessions.set(s.id, { debugId: c.__emberDebugId, termId: c.__emberTermId, name: c.name });
        debugOffered.add(c.__emberDebugId);
      }
    }),

    vscode.debug.onDidTerminateDebugSession((s) => {
      const d = debugSessions.get(s.id);
      if (!d) return;
      debugSessions.delete(s.id);
      void afterDebugStop(d);
    }),

    vscode.commands.registerCommand("ember.debug.reattach", async () => {
      let keepers: KeeperInfo[];
      try {
        keepers = await cli.list();
      } catch (e) {
        void vscode.window.showErrorMessage(`DarkPyonix: could not list terminals: ${(e as Error).message}`);
        return;
      }
      const attached = new Set([...debugSessions.values()].map((d) => d.debugId));
      const items = planReattach(keepers, { project: project(), attached, offered: new Set() }).map((k) => ({
        label: k.tags?.[DEBUG_TAG.name] || titleOf(k),
        description: k.tags?.[DEBUG_TAG.type],
        detail: `started on ${k.tags?.[TAG.device] || "another device"}`,
        keeper: k,
      }));
      if (!items.length) return vscode.window.showInformationMessage("DarkPyonix: no running debuggee to re-attach to.");
      const choice = await vscode.window.showQuickPick(items, { placeHolder: "Running debuggees in persistent terminals" });
      if (choice) await reattach(choice.keeper);
    }),

    vscode.window.onDidChangeWindowState((s) => {
      if (s.focused) void poll();
    }),
  );

  const timer = setInterval(() => {
    if (vscode.window.state.focused) void poll();
  }, POLL_MS);
  context.subscriptions.push({ dispose: () => clearInterval(timer) });
  void poll();
}

