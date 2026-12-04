// Persistent terminals and debuggees (SPEC FR-P5, FR-P6; docs/design/TERMINALS.md §3): the part
// that needs the `vscode` module. Both entries call it: the desktop/server entry
// (src/extension.ts, Node extension host) and the web entry (src/web.ts, web worker extension
// host). Patches nothing in VS Code.
//
// VS Code APIs used: window.registerTerminalProfileProvider + contributes.terminal.profiles
// (the "Ember (persistent)" profile), Pseudoterminal (open / handleInput / setDimensions /
// close, onDidWrite / onDidClose / onDidChangeName), window.createTerminal({ pty, isTransient })
// to re-show sessions after a reopen, window.onDidCloseTerminal + TerminalExitReason to tell
// "user closed the terminal" (kill) from "window went away" (detach), Terminal.processId to
// recognise ember-term task terminals of this window, and workspace.getConfiguration().update
// for terminal.integrated.defaultProfile.* / automationProfile.* (tasks run through the
// ember-term binary, see the setup command). Debuggees: debug.registerDebugConfigurationProvider
// ('*', { resolveDebugConfigurationWithSubstitutedVariables }), debug.onDidStart /
// onDidTerminateDebugSession and debug.startDebugging (re-attach).
import * as vscode from "vscode";
import {
  DEFAULT_EMBER_TERM, EmberPty, PROFILE_ID, TermApi, deviceLabel, planAutoAttach, randomId, setupSettings,
  type CreateBody, type FetchLike, type SocketCtor, type SocketLike, type TermInfo,
} from "./core";
import { DEBUG_TAG, launchDebuggee, planDebugLaunch, planReattach, reattachConfig, type DebugConfig } from "./debug";

/** What the extension host offers the terminals module. */
export interface TerminalsHost {
  /** The window's origin in VS Code Web (same origin as /__terms); empty elsewhere. */
  origin: string;
  fetch?: FetchLike;
  WebSocket?: SocketCtor;
  /** Browser user agent, for the device label; empty in the Node extension host. */
  userAgent: string;
  /** Which `terminal.integrated.env.<os>` applies. */
  os: "osx" | "linux";
}

const POLL_MS = 5000;
const DISMISSED_KEY = "ember.terminals.dismissed";

let deactivating = false;

/** Terminals closing from here on are the window going away, never a user's close. */
export function deactivateTerminals(): void {
  deactivating = true;
}

const unavailable = (why: string): never => {
  throw new Error(why);
};

export function activateTerminals(context: vscode.ExtensionContext, host: TerminalsHost): void {
  deactivating = false;
  const cfg = () => vscode.workspace.getConfiguration("ember.terminals");
  const dcfg = () => vscode.workspace.getConfiguration("ember.debug");
  const baseUrl = cfg().get<string>("proxyUrl") || host.origin;
  // Without an endpoint (desktop VS Code with no Ember, or a host without WebSocket) the profile
  // and commands stay registered and say why they fail; polling and debug routing stay off, so
  // ordinary debugging is untouched.
  const available = !!baseUrl && !!host.fetch && !!host.WebSocket;
  const api = new TermApi({
    baseUrl,
    fetch: baseUrl && host.fetch
      ? host.fetch
      : async () => unavailable("no /__terms endpoint here: set ember.terminals.proxyUrl"),
    WebSocket: host.WebSocket ?? (class {
      constructor() {
        unavailable("this extension host has no WebSocket");
      }
    } as unknown as SocketCtor),
  });
  const device = deviceLabel(cfg().get<string>("device"), host.userAgent, vscode.env.machineId);
  const shown = new Map<string, EmberPty>(); // session id -> EmberPty
  let pendingCreates = 0;
  let polling = false;

  const project = (): string | undefined => {
    const f = vscode.workspace.workspaceFolders && vscode.workspace.workspaceFolders[0];
    return f ? f.uri.path : undefined;
  };
  const dismissed = () => new Set(context.workspaceState.get<string[]>(DISMISSED_KEY, []));
  const dismiss = (id: string) => {
    const list = context.workspaceState.get<string[]>(DISMISSED_KEY, []).filter((x) => x !== id).concat([id]).slice(-200);
    void context.workspaceState.update(DISMISSED_KEY, list);
  };
  const notify = (msg: string) => void vscode.window.showWarningMessage(msg);
  const ptyOf = (t: vscode.Terminal | undefined): EmberPty | null => {
    const p = t && (t.creationOptions as vscode.ExtensionTerminalOptions).pty;
    return p instanceof EmberPty ? p : null;
  };

  function createBody(): CreateBody {
    const p = project();
    // terminal.integrated.env.* applies to ordinary terminals; pass it on (variables such as
    // ${workspaceFolder} are not resolved here).
    const env: Record<string, string> = Object.assign({}, vscode.workspace.getConfiguration("terminal.integrated").get<Record<string, string>>(`env.${host.os}`) || {});
    if (p) env.EMBER_PROJECT = p;
    return {
      cwd: p,
      project: p,
      origin: "ide-vscode",
      key: `vscode:${randomId()}`,
      env,
      tags: { "vscode.device": device, "vscode.companion": "1" },
    };
  }

  function makePty(opts: { create?: CreateBody; sessionId?: string; passive?: boolean }): EmberPty {
    if (opts.create) pendingCreates++;
    return new EmberPty({
      api,
      device,
      notify,
      ...opts,
      onSession: (p) => void shown.set(p.sessionId!, p),
      onCreateSettled: () => void pendingCreates--,
    });
  }

  function showSession(info: TermInfo, { passive, focus }: { passive: boolean; focus: boolean | "preserve" }): void {
    const existing = shown.get(info.id);
    if (existing) {
      const t = vscode.window.terminals.find((x) => ptyOf(x) === existing);
      if (t && focus) t.show();
      return;
    }
    const pty = makePty({ sessionId: info.id, passive });
    shown.set(info.id, pty);
    const t = vscode.window.createTerminal({ name: info.title || "terminal", pty, isTransient: true });
    if (focus) t.show(focus === "preserve");
  }

  async function poll(): Promise<void> {
    const auto = cfg().get<boolean>("autoAttach");
    const offer = dcfg().get<boolean>("offerReattach");
    if (!available || polling || pendingCreates > 0 || (!auto && !offer)) return;
    polling = true;
    try {
      const sessions = await api.list({ project: project() });
      if (auto) {
        const pids = await Promise.all(vscode.window.terminals.map((t) => Promise.resolve(t.processId).catch(() => undefined)));
        const localPids = new Set(pids.filter((x): x is number => typeof x === "number"));
        const plan = planAutoAttach(sessions, { project: project(), shown, dismissed: dismissed(), localPids, now: Date.now() });
        for (const s of plan) showSession(s, { passive: true, focus: false });
      }
      if (offer) {
        const attached = new Set([...debugSessions.values()].map((d) => d.debugId));
        for (const s of planReattach(sessions, { project: project(), attached, offered: debugOffered })) {
          debugOffered.add(s.tags![DEBUG_TAG.id]);
          void offerReattach(s);
        }
      }
    } catch {
      // The endpoint or the node is not reachable; try again next round.
    } finally {
      polling = false;
    }
  }

  // --- debuggees (FR-P5) ---------------------------------------------------------------------

  const debugSessions = new Map<string, { debugId: string; termId: string; name: string }>(); // DebugSession.id ->
  const debugOffered = new Set<string>(); // debug ids offered for re-attach (or started) in this window

  async function snapshotText(id: string): Promise<string> {
    const snap = await api.snapshot(id).catch(() => null);
    return (snap && snap.text) || "";
  }

  async function reattach(session: TermInfo): Promise<boolean> {
    const config = reattachConfig(session, await snapshotText(session.id));
    if (!config) {
      void vscode.window.showWarningMessage(`Ember: could not find the debugger port of "${session.title}" in its terminal output.`);
      return false;
    }
    const folder = vscode.workspace.workspaceFolders && vscode.workspace.workspaceFolders[0];
    showSession(session, { passive: false, focus: "preserve" });
    return vscode.debug.startDebugging(folder, config as vscode.DebugConfiguration);
  }

  async function offerReattach(session: TermInfo): Promise<void> {
    const name = session.tags?.[DEBUG_TAG.name] || session.title;
    const choice = await vscode.window.showInformationMessage(
      `Ember: "${name}" is still running from an earlier debug session. Re-attach the debugger?`,
      "Re-attach",
      "Stop It",
    );
    if (choice === "Re-attach") await reattach(session);
    else if (choice === "Stop It") await api.kill(session.id).catch((e: Error) => vscode.window.showErrorMessage(`Ember: ${e.message}`));
  }

  async function afterDebugStop(d: { termId: string; name: string }): Promise<void> {
    if (deactivating) return; // the window is going away: the debuggee keeps running
    const mode = dcfg().get<string>("onStop");
    if (mode === "keep") return;
    // The adapter often notices a debuggee's exit before node reports it.
    await new Promise((r) => setTimeout(r, 500));
    const info = await api.get(d.termId).catch(() => null);
    if (deactivating || !info || info.state !== "running") return;
    if (mode !== "kill") {
      const choice = await vscode.window.showInformationMessage(
        `Ember: "${d.name}" keeps running in a persistent terminal after the debugger detached.`,
        "Stop It",
        "Keep Running",
      );
      if (choice !== "Stop It") return;
    }
    await api.kill(d.termId).catch(() => {});
  }

  async function resolveDebuggee(folder: vscode.WorkspaceFolder | undefined, config: vscode.DebugConfiguration): Promise<vscode.DebugConfiguration | undefined> {
    if (!available) return config;
    const debugId = randomId();
    const plan = planDebugLaunch(config as DebugConfig, {
      project: (folder && folder.uri.path) || project(),
      device,
      debugId,
      debugpyPath: dcfg().get<string>("debugpyPath") || undefined,
      enabled: dcfg().get<boolean>("persistent"),
    });
    if (plan.skip !== undefined) return config;
    debugOffered.add(debugId);
    pendingCreates++;
    let settled = false;
    try {
      return (await launchDebuggee(plan, {
        api,
        debugId,
        sleep: (ms) => new Promise((r) => setTimeout(r, ms)),
        show: (term) => {
          pendingCreates--;
          settled = true;
          showSession(term, { passive: false, focus: "preserve" });
        },
      })) as vscode.DebugConfiguration;
    } catch (e) {
      if (!settled) {
        // No session was started (ember node or the endpoint is not there): debug as usual.
        void vscode.window.showWarningMessage(`Ember: "${config.name}" runs without a persistent terminal: ${(e as Error).message}`);
        return config;
      }
      void vscode.window.showErrorMessage(`Ember: could not start "${config.name}" in a persistent terminal: ${(e as Error).message}`);
      return undefined;
    } finally {
      if (!settled) pendingCreates--;
    }
  }

  context.subscriptions.push(
    vscode.window.registerTerminalProfileProvider(PROFILE_ID, {
      provideTerminalProfile() {
        return new vscode.TerminalProfile({ name: "ember", pty: makePty({ create: createBody() }), isTransient: true });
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
      if (p.exited) api.remove(p.sessionId).catch(() => {});
      else api.kill(p.sessionId).catch(() => {});
    }),

    vscode.commands.registerCommand("ember.terminals.new", () => {
      const t = vscode.window.createTerminal({ name: "ember", pty: makePty({ create: createBody() }), isTransient: true });
      t.show();
    }),

    vscode.commands.registerCommand("ember.terminals.attach", async () => {
      let sessions: TermInfo[];
      try {
        sessions = await api.list({});
      } catch (e) {
        void vscode.window.showErrorMessage(`Ember: could not list terminals: ${(e as Error).message}`);
        return;
      }
      const items = sessions
        .filter((s) => s.state === "running" || s.has_screen)
        .reverse()
        .map((s) => ({
          label: s.title,
          description: `${s.origin}${s.project ? " · " + s.project : ""}`,
          detail:
            `${s.state === "running" ? "running" : s.state}` +
            ` · ${(s.clients || []).length} attached` +
            (s.controller ? ` · controlled by ${s.controller.device}` : ""),
          session: s,
        }));
      const choice = await vscode.window.showQuickPick(items, { placeHolder: "Persistent terminals on this computer" });
      if (choice) showSession(choice.session, { passive: false, focus: true });
    }),

    vscode.commands.registerCommand("ember.terminals.takeControl", () => {
      const p = ptyOf(vscode.window.activeTerminal);
      if (!p) return vscode.window.showInformationMessage("Ember: the active terminal is not a persistent terminal.");
      p.takeControl();
    }),

    vscode.commands.registerCommand("ember.terminals.releaseControl", () => {
      const p = ptyOf(vscode.window.activeTerminal);
      if (p) p.releaseControl();
    }),

    vscode.commands.registerCommand("ember.terminals.kill", async () => {
      const p = ptyOf(vscode.window.activeTerminal);
      if (!p || !p.sessionId) return;
      await api.kill(p.sessionId).catch((e: Error) => vscode.window.showErrorMessage(`Ember: ${e.message}`));
    }),

    vscode.commands.registerCommand("ember.terminals.setup", async () => {
      const term = vscode.workspace.getConfiguration("terminal.integrated");
      const target = vscode.ConfigurationTarget.Global;
      const path = await vscode.window.showInputBox({
        prompt: "ember-term for tasks: a bare name is looked up on the VS Code server PATH (Ember puts it there); leave empty to skip",
        value: cfg().get<string>("emberTermPath") || DEFAULT_EMBER_TERM,
      });
      if (path) await cfg().update("emberTermPath", path, target);
      for (const [key, value] of setupSettings(path)) {
        await term.update(key, value, target);
      }
      void vscode.window.showInformationMessage(
        path
          ? "Ember: new terminals and tasks now run in persistent sessions."
          : "Ember: new terminals now run in persistent sessions (tasks unchanged).",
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
      let sessions: TermInfo[];
      try {
        sessions = await api.list({ project: project(), running: true });
      } catch (e) {
        void vscode.window.showErrorMessage(`Ember: could not list terminals: ${(e as Error).message}`);
        return;
      }
      const attached = new Set([...debugSessions.values()].map((d) => d.debugId));
      const items = planReattach(sessions, { project: project(), attached, offered: new Set() }).map((s) => ({
        label: s.tags?.[DEBUG_TAG.name] || s.title,
        description: s.tags?.[DEBUG_TAG.type],
        detail: `started on ${s.tags?.["vscode.device"] || "another device"}`,
        session: s,
      }));
      if (!items.length) return vscode.window.showInformationMessage("Ember: no running debuggee to re-attach to.");
      const choice = await vscode.window.showQuickPick(items, { placeHolder: "Running debuggees in persistent terminals" });
      if (choice) await reattach(choice.session);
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

/** The host globals, read without DOM typings (tsconfig has no "dom" lib). */
export function hostGlobals(): { fetch?: FetchLike; WebSocket?: SocketCtor; origin: string; userAgent: string } {
  const g = globalThis as unknown as {
    fetch?: (...a: unknown[]) => Promise<unknown>;
    WebSocket?: new (url: string) => SocketLike;
    location?: { origin?: string };
    navigator?: { userAgent?: string };
  };
  const origin = g.location && g.location.origin && g.location.origin !== "null" ? g.location.origin : "";
  return {
    fetch: g.fetch ? (g.fetch.bind(globalThis) as unknown as FetchLike) : undefined,
    WebSocket: g.WebSocket as SocketCtor | undefined,
    origin,
    userAgent: (g.navigator && g.navigator.userAgent) || "",
  };
}
