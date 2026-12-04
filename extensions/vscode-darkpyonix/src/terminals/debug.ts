// Debuggees in persistent sessions (FR-P5; docs/design/TERMINALS.md §3c): the vscode-free parts.
//
// VS Code serves a debug adapter's `runInTerminal` itself (extension host `$runInTerminal`), and
// an extension cannot answer it: trackers only observe, and a DebugAdapterDescriptorFactory may
// only be registered by the extension that defines the debug type. Even when that terminal is a
// node session (automationProfile = ember-term), a *launch* debuggee dies with its adapter
// (js-debug's watchdog kills the target, debugpy's launcher kills the debuggee). So the extension
// rewrites a `launch` + `console: integratedTerminal` configuration, in
// resolveDebugConfigurationWithSubstitutedVariables, into:
//   1. a node session (origin ide-vscode) running the program with the debugger listening on
//      127.0.0.1, port chosen by the OS (`node --inspect-brk=127.0.0.1:0`, debugpy.listen(0)),
//   2. an `attach` configuration to the port printed by the debuggee.
// An attach session leaves the debuggee running when it ends, and can be started again from any
// window while the debuggee runs ("Re-attach debugger").
import type { CreateBody, TermApi, TermInfo } from "./core";

export const DEBUG_TAG = {
  id: "vscode.debug.id", // our id; also `__emberDebugId` in the debug configuration
  name: "vscode.debug.name",
  type: "vscode.debug.type", // the configuration's type: node, pwa-node, debugpy, python
  kind: "vscode.debug.kind", // node-inspect | debugpy
  attach: "vscode.debug.attach", // JSON attach configuration without the endpoint
} as const;
const NODE_TYPES = new Set(["node", "pwa-node"]);
const PY_TYPES = new Set(["debugpy", "python"]);
const READY_TIMEOUT_MS = 30000;

export type DebugKind = "node-inspect" | "debugpy";
export type DebugConfig = Record<string, any>;

/** POSIX shell quoting. */
export function shQuote(s: unknown): string {
  const t = String(s);
  return /^[A-Za-z0-9_\/.,:=+@%-]+$/.test(t) ? t : `'${t.replace(/'/g, `'\\''`)}'`;
}

/**
 * Runs `argv` through the user's interactive login shell, as VS Code's runInTerminal does (the
 * command is typed into a shell), so PATH from the shell profile (nvm, pyenv...) applies.
 */
export function loginShellArgv(argv: string[]): string[] {
  return ["/bin/sh", "-c", 'exec "${SHELL:-/bin/sh}" -l -i -c "$1"', "ember-debug", argv.map(shQuote).join(" ")];
}

function basename(p: unknown): string {
  return String(p).split(/[\\/]/).pop() ?? "";
}

function stringEnv(env: unknown): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries((env as Record<string, unknown>) || {})) if (v !== null && v !== undefined) out[k] = String(v);
  return out;
}

function pick(obj: DebugConfig, keys: string[]): DebugConfig {
  const out: DebugConfig = {};
  for (const k of keys) if (obj[k] !== undefined) out[k] = obj[k];
  return out;
}

// Debuggee side of debugpy: listen on an OS-chosen port, print it, wait for the client, run the
// program like `python file` / `python -m module`. `debugpy` must be importable (e.g. `uv add
// debugpy`), or EMBER_DEBUGPY_PATH = the directory that contains the debugpy package.
const DEBUGPY_BOOT = [
  "import os, sys, runpy",
  "p = os.environ.pop('EMBER_DEBUGPY_PATH', '')",
  "if p: sys.path.insert(0, p)",
  "import debugpy",
  "h, port = debugpy.listen(('127.0.0.1', 0))",
  "sys.stderr.write('[ember] debugpy listening on %s:%d\\n' % (h, port)); sys.stderr.flush()",
  "debugpy.wait_for_client()",
  "mode, target = sys.argv[1], sys.argv[2]",
  "sys.argv = [target] + sys.argv[3:]",
  "if mode == '-m': runpy.run_module(target, run_name='__main__', alter_sys=True)",
  "else:",
  "    sys.path.insert(0, os.path.dirname(os.path.abspath(target)))",
  "    runpy.run_path(target, run_name='__main__')",
].join("\n");

export type DebugPlan =
  | { skip: string }
  | { skip?: undefined; kind: DebugKind; attach: DebugConfig; create: CreateBody & { program: { argv: string[] }; tags: Record<string, string> } };

export interface DebugContext {
  project?: string;
  device: string;
  debugId: string;
  debugpyPath?: string;
  enabled?: boolean;
}

/**
 * Decides whether a resolved debug configuration is routed into a persistent session, and how.
 * Returns `{ skip: reason }` or `{ kind, create, attach }`: `create` is the POST /__terms body,
 * `attach` the attach configuration without its endpoint (see `attachFor`).
 */
export function planDebugLaunch(config: DebugConfig | undefined, { project, device, debugId, debugpyPath, enabled = true }: DebugContext): DebugPlan {
  if (!enabled) return { skip: "disabled" };
  if (!config || config.request !== "launch") return { skip: "not a launch" };
  if (config.__emberDebugId || config.emberPersistent === false) return { skip: "opted out" };
  if (config.console !== "integratedTerminal") return { skip: "console is not integratedTerminal" };
  const cwd = config.cwd || project;
  const env = stringEnv(config.env);
  if (project) env.EMBER_PROJECT = project;
  const name: string = config.name || "debug";
  const common = pick(config, ["cwd", "skipFiles", "outFiles", "sourceMaps", "resolveSourceMapLocations", "smartStep", "sourceMapPathOverrides", "pauseForSourceMap", "showAsyncStacks"]);
  let kind: DebugKind;
  let argv: string[];
  let attach: DebugConfig;
  if (NODE_TYPES.has(config.type)) {
    const runtime: string = config.runtimeExecutable || "node";
    if (!/^node(\.exe)?$/i.test(basename(runtime))) return { skip: `runtimeExecutable ${basename(runtime)} is not node` };
    const rest: string[] = ([] as string[]).concat(config.program ? [config.program] : [], config.args || []);
    if (typeof config.args === "string" || rest.length === 0) return { skip: "no program" };
    kind = "node-inspect";
    argv = [runtime, "--inspect-brk=127.0.0.1:0", ...(config.runtimeArgs || []), ...rest];
    attach = Object.assign(common, {
      type: config.type,
      request: "attach",
      name,
      // --inspect-brk waits on the first line until breakpoints are set; then go on.
      continueOnAttach: !config.stopOnEntry,
    });
  } else if (PY_TYPES.has(config.type)) {
    const py: string[] = Array.isArray(config.python) ? config.python : [config.python || config.pythonPath || "python3"];
    const target = config.module ? ["-m", config.module] : config.program ? ["-f", config.program] : null;
    if (!target) return { skip: "no program or module" };
    if (typeof config.args === "string") return { skip: "args as a string" };
    kind = "debugpy";
    argv = [...py, ...(config.pythonArgs || []), "-c", DEBUGPY_BOOT, ...target, ...(config.args || [])];
    if (debugpyPath) env.EMBER_DEBUGPY_PATH = debugpyPath;
    attach = Object.assign(pick(config, ["cwd", "justMyCode", "rules", "showReturnValue", "subProcess", "django", "jinja", "pyramid", "gevent"]), {
      type: config.type,
      request: "attach",
      name,
    });
  } else {
    return { skip: `debug type ${config.type} is not supported` };
  }
  return {
    kind,
    attach,
    create: {
      program: { argv: loginShellArgv(argv) },
      cwd,
      env,
      project,
      origin: "ide-vscode",
      title: name,
      key: `vscode:debug:${debugId}`,
      tags: {
        "vscode.device": device,
        "vscode.companion": "1",
        [DEBUG_TAG.id]: debugId,
        [DEBUG_TAG.name]: name,
        [DEBUG_TAG.type]: String(config.type),
        [DEBUG_TAG.kind]: kind,
        [DEBUG_TAG.attach]: JSON.stringify(attach),
      },
    },
  };
}

const ANSI = /\x1b\[[0-9;?]*[ -\/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g;

export interface Endpoint {
  host: string;
  port: number;
}

/** The debugger endpoint the debuggee printed, from its terminal text; the last one wins. */
export function parseDebugEndpoint(kind: string, text: string | undefined | null): Endpoint | null {
  const t = String(text || "").replace(ANSI, "").replace(/\r?\n/g, "\n");
  // `Debugger listening on ws://127.0.0.1:9229/<uuid>` (node), our debugpy bootstrap's line.
  const re = kind === "node-inspect" ? /Debugger listening on ws:\/\/([^\s/]+):(\d+)\//g : /\[ember\] debugpy listening on ([^\s:]+):(\d+)/g;
  let m: RegExpExecArray | null;
  let last: Endpoint | null = null;
  while ((m = re.exec(t))) last = { host: m[1].replace(/^\[|\]$/g, ""), port: Number(m[2]) };
  return last;
}

/** The attach configuration for a debuggee listening on `ep`, tied to its session. */
export function attachFor(kind: string, attach: DebugConfig, ep: Endpoint, { debugId, termId }: { debugId: string; termId: string }): DebugConfig {
  const out: DebugConfig = Object.assign({}, attach, { __emberDebugId: debugId, __emberTermId: termId });
  if (kind === "node-inspect") Object.assign(out, { address: ep.host, port: ep.port });
  else out.connect = { host: ep.host, port: ep.port };
  return out;
}

/** The attach configuration for a running debuggee session (re-attach), or null. */
export function reattachConfig(session: TermInfo, text: string): DebugConfig | null {
  const tags = session.tags || {};
  const kind = tags[DEBUG_TAG.kind];
  if (!kind || !tags[DEBUG_TAG.attach]) return null;
  const ep = parseDebugEndpoint(kind, text);
  if (!ep) return null;
  let attach: DebugConfig;
  try {
    attach = JSON.parse(tags[DEBUG_TAG.attach]);
  } catch {
    return null;
  }
  // Re-attaching never resumes on its own: the debuggee is already past --inspect-brk.
  delete attach.continueOnAttach;
  return attachFor(kind, attach, ep, { debugId: tags[DEBUG_TAG.id], termId: session.id });
}

/**
 * Debuggee sessions to offer "Re-attach debugger" for: running, of this project, with a debug
 * id that no debug session in this window is attached to and that was not offered here yet.
 */
export function planReattach(sessions: TermInfo[], { project, attached, offered }: { project?: string; attached: Set<string>; offered: Set<string> }): TermInfo[] {
  return sessions.filter((s) => {
    const tags = s.tags || {};
    const id = tags[DEBUG_TAG.id];
    if (!id || !tags[DEBUG_TAG.kind] || s.state !== "running" || s.origin !== "ide-vscode") return false;
    if (project && s.project !== project) return false;
    return !attached.has(id) && !offered.has(id);
  });
}

/** The part of TermApi that launchDebuggee uses (a fake in tests). */
export type LaunchApi = Pick<TermApi, "create" | "request" | "get" | "kill">;

/**
 * Starts a debuggee in a node session and waits for its debugger endpoint. `api` is a TermApi;
 * `show(term)` shows the session's terminal. Resolves to the attach configuration; rejects with
 * the reason (and kills the session) when the debuggee ends or prints nothing in time.
 */
export async function launchDebuggee(
  plan: Exclude<DebugPlan, { skip: string }>,
  { api, debugId, show = () => {}, sleep, now = Date.now, timeoutMs = READY_TIMEOUT_MS, pollMs = 150 }: {
    api: LaunchApi;
    debugId: string;
    show?: (term: TermInfo) => void;
    sleep: (ms: number) => Promise<unknown>;
    now?: () => number;
    timeoutMs?: number;
    pollMs?: number;
  },
): Promise<DebugConfig> {
  const res = await api.create(plan.create);
  const term = res.term;
  show(term);
  const deadline = now() + timeoutMs;
  let text = "";
  for (;;) {
    try {
      const snap = await api.request("GET", `/__terms/${encodeURIComponent(term.id)}/snapshot`);
      text = (snap && snap.text) || "";
      const ep = parseDebugEndpoint(plan.kind, text);
      if (ep) return attachFor(plan.kind, plan.attach, ep, { debugId, termId: term.id });
    } catch (e) {
      if ((e as { status?: number }).status !== 409) throw e; // 409: no screen yet
    }
    const info = await api.get(term.id).catch(() => null);
    if (info && info.state !== "running") {
      const tail = text.trim().split("\n").slice(-3).join(" / ");
      throw new Error(`the debuggee ended before the debugger could attach${tail ? ": " + tail : ""}`);
    }
    if (now() >= deadline) {
      await api.kill(term.id).catch(() => {});
      throw new Error("the debuggee did not report a debugger port in time");
    }
    await sleep(pollMs);
  }
}
