// Persistent terminals (SPEC §P, FR-P5, FR-P6; docs/design/TERMINALS.md §3): the vscode-free
// parts. The /__terms client, the Pseudoterminal adapter, and which sessions a window shows on
// its own. Integrated terminals become Pseudoterminals whose process is a persistent session
// owned by ember node on the workspace's computer:
//
//   xterm.js <-> Pseudoterminal (EmberPty) <-> wss://<base>/__terms/{id}/attach <-> ember node <-> PTY
//
// No `vscode` import here, so vitest exercises it directly (test/unit/terminals.test.ts).
// `fetch` and `WebSocket` are injected: globals in the extension host, fakes in tests.

// ---------------------------------------------------------------------------------------------
// Encoding

export function bytesToBase64(bytes: Uint8Array): string {
  let s = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(s);
}

export function base64ToBytes(b64: string): Uint8Array {
  const s = atob(b64);
  const out = new Uint8Array(s.length);
  for (let i = 0; i < s.length; i++) out[i] = s.charCodeAt(i);
  return out;
}

const encoder = new TextEncoder();

export interface Disposable {
  dispose(): void;
}

/** The shape of vscode.Event<T>. */
export type Event<T> = (listener: (e: T) => unknown, thisArg?: unknown, disposables?: Disposable[]) => Disposable;

/** A minimal event emitter whose `event` has the shape of vscode.Event<T>. */
export class Emitter<T> {
  private readonly listeners = new Set<(e: T) => unknown>();
  readonly event: Event<T> = (listener, thisArg, disposables) => {
    const fn = thisArg ? listener.bind(thisArg) : listener;
    this.listeners.add(fn);
    const d = { dispose: () => void this.listeners.delete(fn) };
    if (Array.isArray(disposables)) disposables.push(d);
    return d;
  };
  fire(value: T): void {
    for (const l of [...this.listeners]) l(value);
  }
  dispose(): void {
    this.listeners.clear();
  }
}

// ---------------------------------------------------------------------------------------------
// The /__terms API

/** The part of a browser-style WebSocket the adapter uses. */
export interface SocketLike {
  readyState: number;
  send(data: string): void;
  close(): void;
  onopen: ((ev?: unknown) => void) | null;
  onmessage: ((m: { data: unknown }) => void) | null;
  onclose: ((ev?: unknown) => void) | null;
  onerror: ((ev?: unknown) => void) | null;
}
export type SocketCtor = new (url: string) => SocketLike;

export interface FetchInit {
  method: string;
  credentials: "include";
  headers: Record<string, string>;
  body?: string;
}
export type FetchLike = (url: string, init: FetchInit) => Promise<{ ok: boolean; status: number; text(): Promise<string> }>;

export interface Controller {
  client: number;
  device: string;
}

export interface TermClient {
  kind?: string;
  pid?: number;
  [k: string]: unknown;
}

/** A session as ember node lists it (`GET /__terms`). */
export interface TermInfo {
  id: string;
  title: string;
  origin: string;
  project?: string | null;
  state: string;
  tags?: Record<string, string>;
  clients?: TermClient[];
  controller?: Controller | null;
  has_screen?: boolean;
  finished_ms?: number | null;
}

export interface TermSize {
  rows: number;
  cols: number;
}

export type CreateBody = Record<string, unknown>;

/** An HTTP error from the API, with its status. */
export class TermApiError extends Error {
  constructor(message: string, readonly status: number) {
    super(message);
  }
}

export function wsUrl(base: string, path: string): string {
  if (base.startsWith("https://")) return "wss://" + base.slice(8) + path;
  if (base.startsWith("http://")) return "ws://" + base.slice(7) + path;
  return base + path;
}

export class TermApi {
  readonly baseUrl: string;
  private readonly fetch: FetchLike;
  private readonly WebSocket: SocketCtor;

  constructor({ baseUrl, fetch, WebSocket }: { baseUrl: string; fetch: FetchLike; WebSocket: SocketCtor }) {
    this.baseUrl = (baseUrl || "").replace(/\/+$/, "");
    this.fetch = fetch;
    this.WebSocket = WebSocket;
  }

  async request(method: string, path: string, body?: unknown): Promise<any> {
    const init: FetchInit = { method, credentials: "include", headers: {} };
    if (body !== undefined) {
      init.headers["content-type"] = "application/json";
      init.body = JSON.stringify(body);
    }
    const r = await this.fetch(this.baseUrl + path, init);
    const text = await r.text();
    let data: { error?: string } | null = null;
    try {
      data = text ? JSON.parse(text) : null;
    } catch {
      data = null;
    }
    if (!r.ok) throw new TermApiError((data && data.error) || `HTTP ${r.status}`, r.status);
    return data;
  }

  list(query: Record<string, string | boolean | undefined | null> = {}): Promise<TermInfo[]> {
    const qs = Object.entries(query)
      .filter(([, v]) => v !== undefined && v !== null && v !== "")
      .map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(String(v))}`)
      .join("&");
    return this.request("GET", "/__terms" + (qs ? "?" + qs : ""));
  }
  create(body: CreateBody): Promise<{ created: boolean; term: TermInfo }> {
    return this.request("POST", "/__terms", body);
  }
  get(id: string): Promise<TermInfo> {
    return this.request("GET", `/__terms/${encodeURIComponent(id)}`);
  }
  kill(id: string, signal?: string): Promise<unknown> {
    return this.request("POST", `/__terms/${encodeURIComponent(id)}/kill`, signal ? { signal } : {});
  }
  remove(id: string): Promise<unknown> {
    return this.request("DELETE", `/__terms/${encodeURIComponent(id)}`);
  }
  control(id: string, client: number, take: boolean): Promise<unknown> {
    return this.request("POST", `/__terms/${encodeURIComponent(id)}/control`, { client, take });
  }
  snapshot(id: string): Promise<{ text?: string } | null> {
    return this.request("GET", `/__terms/${encodeURIComponent(id)}/snapshot`);
  }
  connect(id: string): SocketLike {
    return new this.WebSocket(wsUrl(this.baseUrl, `/__terms/${encodeURIComponent(id)}/attach`));
  }
}

// ---------------------------------------------------------------------------------------------
// One terminal tab <-> one node session

const RECONNECT_MS = [250, 500, 1000, 2000, 5000, 10000];
const MAX_QUEUED_INPUT = 1 << 20;
const NOTICE_EVERY_MS = 3000;

export interface EmberPtyOptions {
  api: TermApi;
  device: string;
  sessionId?: string;
  create?: CreateBody;
  passive?: boolean;
  notify?: (msg: string) => void;
  onSession?: (pty: EmberPty) => void;
  onCreateSettled?: () => void;
  now?: () => number;
  setTimeout?: (fn: () => void, ms: number) => unknown;
}

/** vscode.TerminalDimensions. */
export interface Dimensions {
  rows: number;
  columns: number;
}

type Ev = { type: string; [k: string]: any };

/**
 * A vscode.Pseudoterminal attached to a persistent session. It either creates the session on
 * `open` (`create` given) or attaches to `sessionId`. Closing it only detaches.
 */
export class EmberPty {
  readonly api: TermApi;
  readonly device: string;
  sessionId: string | null;
  private readonly createBody: CreateBody | null;
  private readonly passive: boolean;
  private readonly notify: (msg: string) => void;
  private readonly onSession: (pty: EmberPty) => void;
  private readonly onCreateSettled: () => void;
  private readonly now: () => number;
  private readonly setTimeout: (fn: () => void, ms: number) => unknown;

  private readonly writeEmitter = new Emitter<string>();
  private readonly closeEmitter = new Emitter<number | void>();
  private readonly nameEmitter = new Emitter<string>();
  readonly onDidWrite = this.writeEmitter.event;
  readonly onDidClose = this.closeEmitter.event;
  readonly onDidChangeName = this.nameEmitter.event;

  private dims: TermSize | null = null;
  private ws: SocketLike | null = null;
  private client: number | null = null;
  term: TermInfo | null = null;
  private controller: Controller | null = null;
  clients: TermClient[] = [];
  private queue: string[] = [];
  private queued = 0;
  private decoder = new TextDecoder();
  private attachedOnce = false;
  private attempt = 0;
  exited = false;
  private closed = false;
  private fatal = false;
  private lastNotice = -Infinity;
  private lastName: string | null = null;

  constructor(o: EmberPtyOptions) {
    this.api = o.api;
    this.device = o.device;
    this.sessionId = o.sessionId || null;
    this.createBody = o.create || null;
    this.passive = o.passive ?? false;
    this.notify = o.notify ?? (() => {});
    this.onSession = o.onSession ?? (() => {});
    this.onCreateSettled = o.onCreateSettled ?? (() => {});
    this.now = o.now ?? Date.now;
    this.setTimeout = o.setTimeout ?? ((fn, ms) => setTimeout(fn, ms));
  }

  // --- vscode.Pseudoterminal -----------------------------------------------------------------

  async open(initialDimensions: Dimensions | undefined): Promise<void> {
    this.dims = initialDimensions ? { rows: initialDimensions.rows, cols: initialDimensions.columns } : null;
    if (!this.sessionId) {
      try {
        const body = Object.assign({}, this.createBody, this.dims ? { size: this.dims } : {});
        const res = await this.api.create(body);
        this.sessionId = res.term.id;
        this.term = res.term;
        this.onSession(this);
      } catch (e) {
        this.fatal = true;
        this.writeError(`could not start a persistent terminal: ${(e as Error).message}`);
        return;
      } finally {
        this.onCreateSettled();
      }
    } else {
      this.onSession(this);
    }
    this.connect();
  }

  handleInput(data: string): void {
    if (this.exited || this.closed) return;
    this.send({ type: "input", data: bytesToBase64(encoder.encode(data)) }, true);
  }

  setDimensions(d: Dimensions): void {
    this.dims = { rows: d.rows, cols: d.columns };
    this.send({ type: "resize", size: this.dims }, false);
  }

  close(): void {
    // The terminal tab went away (user close, window close or reload): detach only. Killing on
    // a user close is decided by the extension through onDidCloseTerminal's exit reason.
    this.closed = true;
    this.send({ type: "detach" }, false);
    if (this.ws) {
      try {
        this.ws.close();
      } catch {
        /* already closed */
      }
    }
  }

  // --- control -------------------------------------------------------------------------------

  takeControl(): void {
    this.send({ type: "take_control" }, false);
  }
  releaseControl(): void {
    this.send({ type: "release_control" }, false);
  }
  hasControl(): boolean {
    return !!(this.controller && this.controller.client === this.client);
  }

  // --- connection ----------------------------------------------------------------------------

  private connect(): void {
    if (this.closed || this.exited || this.fatal || !this.sessionId) return;
    const ws = this.api.connect(this.sessionId);
    this.ws = ws;
    this.client = null;
    ws.onopen = () => {
      ws.send(
        JSON.stringify({
          device: this.device,
          kind: "vscode-companion",
          size: this.dims || undefined,
          // A background re-show or a reconnect must not take the PTY to this window's size.
          active: !this.passive && !this.attachedOnce,
          read_only: false,
          snapshot: true,
        }),
      );
    };
    ws.onmessage = (m) => {
      let ev: Ev;
      try {
        ev = JSON.parse(typeof m.data === "string" ? m.data : String(m.data));
      } catch {
        return;
      }
      this.handleEvent(ev);
    };
    ws.onclose = () => {
      if (this.ws !== ws) return;
      this.ws = null;
      this.client = null;
      if (this.closed || this.exited || this.fatal) return;
      const delay = RECONNECT_MS[Math.min(this.attempt, RECONNECT_MS.length - 1)];
      if (this.attempt === 2) this.writeNote("connection to ember node lost; reconnecting...");
      this.attempt++;
      this.setTimeout(() => this.connect(), delay);
    };
    ws.onerror = () => {
      /* onclose follows */
    };
  }

  private send(msg: Ev, queueIfNotReady: boolean): void {
    const ready = this.ws && this.client !== null && this.ws.readyState === 1;
    if (ready) {
      this.ws!.send(JSON.stringify(msg));
    } else if (queueIfNotReady && this.queued < MAX_QUEUED_INPUT) {
      const s = JSON.stringify(msg);
      this.queue.push(s);
      this.queued += s.length;
    }
  }

  private handleEvent(ev: Ev): void {
    switch (ev.type) {
      case "attached": {
        this.client = ev.client;
        this.term = ev.term;
        this.controller = ev.term.controller || null;
        this.clients = ev.term.clients || [];
        this.attachedOnce = true;
        this.attempt = 0;
        for (const s of this.queue) this.ws!.send(s);
        this.queue = [];
        this.queued = 0;
        this.updateName();
        break;
      }
      case "snapshot":
        // Starts with a full reset (ESC c), so a re-attach redraws from scratch.
        this.decoder = new TextDecoder();
        this.writeEmitter.fire(this.decoder.decode(base64ToBytes(ev.data), { stream: true }));
        break;
      case "output":
        this.writeEmitter.fire(this.decoder.decode(base64ToBytes(ev.data), { stream: true }));
        break;
      case "control":
        this.controller = ev.controller || null;
        this.updateName();
        break;
      case "clients":
        this.clients = ev.clients || [];
        break;
      case "title":
        if (this.term) this.term.title = ev.title || this.term.title;
        this.updateName();
        break;
      case "refused": {
        this.controller = ev.controller || this.controller;
        const t = this.now();
        if (t - this.lastNotice >= NOTICE_EVERY_MS) {
          this.lastNotice = t;
          this.notify(refusalText(ev.reason, ev.controller));
        }
        this.updateName();
        break;
      }
      case "exit": {
        this.exited = true;
        const code = ev.code;
        const status = code !== null && code !== undefined ? `exit code ${code}` : ev.signal ? `signal ${ev.signal}` : "exited";
        this.writeNote(`process ended (${status})`);
        const tags = (this.term && this.term.tags) || {};
        // Task and debuggee terminals stay open with their output, like VS Code's own.
        const keep = tags["ember-term.mode"] === "task" || !!tags["vscode.debug.kind"];
        if (code === 0 && !keep) this.closeEmitter.fire(0);
        break;
      }
      case "error":
        if (/fell behind/.test(ev.message || "")) {
          // Dropped for being slow: the reconnect fetches a fresh snapshot.
          break;
        }
        this.fatal = true;
        this.writeError(ev.message || "error");
        break;
      default:
        break;
    }
  }

  displayName(): string {
    const base = (this.term && this.term.title) || "terminal";
    if (this.controller && this.controller.client !== this.client) return `${base} (controlled by ${this.controller.device})`;
    if (this.controller && this.controller.client === this.client) return `${base} (in control)`;
    return base;
  }

  private updateName(): void {
    const n = this.displayName();
    if (n !== this.lastName) {
      this.lastName = n;
      this.nameEmitter.fire(n);
    }
  }

  private writeNote(text: string): void {
    this.writeEmitter.fire(`\r\n\x1b[2m[${text}]\x1b[0m\r\n`);
  }
  private writeError(text: string): void {
    this.writeEmitter.fire(`\r\n\x1b[31m[${text}]\x1b[0m\r\n`);
  }
}

export function refusalText(reason: string | undefined, controller?: { device?: string } | null): string {
  if (reason === "controlled") return `Terminal is controlled by ${controller ? controller.device : "another device"}; your input was not sent.`;
  if (reason === "read_only") return "This terminal is attached read-only.";
  if (reason === "not_running") return "The terminal session has ended.";
  return "Input was not sent.";
}

// ---------------------------------------------------------------------------------------------
// Which sessions this window shows on its own

const RECENT_TASK_MS = 10 * 60 * 1000;

/**
 * Sessions to show in this window without being asked: this project's running VS Code
 * terminals, and VS Code tasks that finished in the last minutes (their output), minus those
 * already shown here, those dismissed here, and ember-term sessions whose ember-term runs in one
 * of this window's own terminals (`localPids`: Terminal.processId of this window's terminals).
 */
export function planAutoAttach(
  sessions: TermInfo[],
  { project, shown, dismissed, localPids, now }: {
    project?: string;
    shown: Map<string, unknown>;
    dismissed?: Set<string>;
    localPids: Set<number>;
    now: number;
  },
): TermInfo[] {
  return sessions.filter((s) => {
    if (s.origin !== "ide-vscode") return false;
    if (project && s.project !== project) return false;
    if (shown.has(s.id) || (dismissed && dismissed.has(s.id))) return false;
    const tags = s.tags || {};
    const termPid = tags["ember-term.pid"] ? Number(tags["ember-term.pid"]) : null;
    if (termPid && localPids.has(termPid)) return false;
    if ((s.clients || []).some((c) => c.kind === "ember-term" && c.pid && localPids.has(c.pid))) return false;
    if (s.state === "running") return true;
    return (
      s.state === "exited" &&
      tags["ember-term.mode"] === "task" &&
      !!s.has_screen &&
      s.finished_ms !== null &&
      s.finished_ms !== undefined &&
      now - s.finished_ms < RECENT_TASK_MS
    );
  });
}

export function deviceLabel(override: string | undefined, userAgent: string | undefined, machineId: string | undefined): string {
  if (override) return override;
  const ua = userAgent || "";
  const kind = /iPad/.test(ua)
    ? "iPad"
    : /iPhone/.test(ua)
      ? "iPhone"
      : /Android/.test(ua)
        ? "Android"
        : /Macintosh|Mac OS X/.test(ua)
          ? "Mac"
          : /Windows/.test(ua)
            ? "Windows"
            : /Linux|X11|CrOS/.test(ua)
              ? "Linux"
              : "browser";
  return `VS Code on ${kind}` + (machineId ? ` (${String(machineId).slice(0, 6)})` : "");
}

export function randomId(): string {
  const c = (globalThis as unknown as { crypto?: { randomUUID?: () => string } }).crypto;
  if (c && c.randomUUID) return c.randomUUID();
  return Math.random().toString(36).slice(2) + Date.now().toString(36);
}

// ---------------------------------------------------------------------------------------------
// The setup command

export const PROFILE_ID = "ember.terminal";
export const PROFILE_TITLE = "Ember (persistent)";

// The setup command's default for tasks: a bare `ember-term`, which the VS Code server finds on
// its PATH. Ember puts the folder of ember-term first on the PATH of the OSE it starts and
// points it at the built-in node (SPEC FR-P5, #26, [provisional]); with `code serve-web` started
// by hand, ember-term must be on that PATH (cargo install puts it in ~/.cargo/bin).
export const DEFAULT_EMBER_TERM = "ember-term";

/**
 * The `terminal.integrated.*` updates of the setup command: the default profile always, the
 * automation profile (tasks, debug runInTerminal) only when an ember-term path or name is given.
 */
export function setupSettings(emberTerm: string | undefined): [string, unknown][] {
  const out: [string, unknown][] = [];
  for (const os of ["osx", "linux"]) out.push([`defaultProfile.${os}`, PROFILE_TITLE]);
  if (emberTerm) {
    for (const os of ["osx", "linux"]) out.push([`automationProfile.${os}`, { path: emberTerm, args: [] }]);
  }
  return out;
}
