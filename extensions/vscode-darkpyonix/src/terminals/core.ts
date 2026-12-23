// Persistent terminals (SPEC FR-P5, FR-P6, FR-P9; docs/design/TERMINALS.md §3): the vscode-free
// parts. Each persistent terminal is a terminal keeper of the core darkpyonix package (core SPEC
// FR-M11, PROTOCOL §7) on the computer the workspace extension host runs on:
//
//   xterm.js <-> Pseudoterminal (KeeperPty) <-> keeper socket or named pipe <-> keeper <-> PTY
//
// The `darkpyonix term` CLI makes, lists, kills and removes keepers; this module speaks the
// keeper's frames itself. No `vscode` and no Node import here, so vitest exercises it directly
// (test/unit/terminals.test.ts); the CLI runner and the socket are injected (keepers.ts in the
// extension host, fakes in tests).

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
// Keeper frames (core PROTOCOL §7.2): u32 big-endian length (type byte and body), u8 type, body.

export const HELLO = 0x01;
export const INPUT = 0x02;
export const RESIZE = 0x03;
export const KILL = 0x04;
export const SET_CLI_HOOK = 0x05;
export const ATTACHED = 0x81;
export const SNAPSHOT = 0x82;
export const OUTPUT = 0x83;
export const INFO = 0x84;
export const EXIT = 0x85;
export const ERROR = 0x86;
export const PROTO = 1;
export const MAX_FRAME = 1 << 20;

const encoder = new TextEncoder();

export function frame(kind: number, body: Uint8Array): Uint8Array {
  const out = new Uint8Array(5 + body.length);
  new DataView(out.buffer).setUint32(0, body.length + 1);
  out[4] = kind;
  out.set(body, 5);
  return out;
}

export function jsonFrame(kind: number, value: unknown): Uint8Array {
  return frame(kind, encoder.encode(JSON.stringify(value)));
}

export interface Frame {
  kind: number;
  body: Uint8Array;
}

/** Splits a byte stream into frames; throws on a length the protocol does not allow. */
export class FrameReader {
  private buf = new Uint8Array(0);

  push(chunk: Uint8Array): Frame[] {
    const joined = new Uint8Array(this.buf.length + chunk.length);
    joined.set(this.buf);
    joined.set(chunk, this.buf.length);
    const out: Frame[] = [];
    let at = 0;
    while (joined.length - at >= 5) {
      const length = new DataView(joined.buffer, joined.byteOffset + at, 4).getUint32(0);
      if (length < 1 || length > MAX_FRAME) throw new Error(`bad keeper frame length ${length}`);
      if (joined.length - at < 4 + length) break;
      out.push({ kind: joined[at + 4], body: joined.slice(at + 5, at + 4 + length) });
      at += 4 + length;
    }
    this.buf = joined.slice(at);
    return out;
  }
}

export function parseJson(body: Uint8Array): any {
  try {
    return body.length ? JSON.parse(new TextDecoder().decode(body)) : {};
  } catch {
    return {};
  }
}

/** SNAPSHOT: u32 head length, `{offset, size}`, the ring's bytes. */
export function parseSnapshot(body: Uint8Array): { offset: number; data: Uint8Array } {
  const n = new DataView(body.buffer, body.byteOffset, 4).getUint32(0);
  const head = parseJson(body.subarray(4, 4 + n));
  return { offset: Number(head.offset) || 0, data: body.subarray(4 + n) };
}

/** OUTPUT: u64 offset of the first byte, the bytes. */
export function parseOutput(body: Uint8Array): { offset: number; data: Uint8Array } {
  const offset = Number(new DataView(body.buffer, body.byteOffset, 8).getBigUint64(0));
  return { offset, data: body.subarray(8) };
}

// ---------------------------------------------------------------------------------------------
// Keepers and the CLI

/** A keeper as it announces itself (core PROTOCOL §7.1, `darkpyonix term list --json`). */
export interface KeeperInfo {
  term_id: string;
  control: string;
  state: string;
  pid?: number;
  child_pid?: number | null;
  exit?: { code: number | null; signal: number | string | null; at?: string } | null;
  argv?: string[];
  cwd?: string;
  project?: string | null;
  tags?: Record<string, string>;
  title?: string;
  size?: TermSize;
  clients?: number;
  started_at?: string;
}

export interface TermSize {
  rows: number;
  cols: number;
}

/** What `darkpyonix term new` is given. */
export interface NewTerm {
  argv?: string[];
  cwd?: string;
  project?: string;
  size?: TermSize;
  env?: Record<string, string>;
  tags: Record<string, string>;
}

/** The `darkpyonix term` commands the extension uses (keepers.ts runs the real CLI). */
export interface KeeperCli {
  list(): Promise<KeeperInfo[]>;
  create(t: NewTerm): Promise<KeeperInfo>;
  kill(id: string): Promise<void>;
  remove(id: string): Promise<void>;
}

/** The arguments of `darkpyonix term new` for `t`. */
export function newArgs(t: NewTerm): string[] {
  const out = ["term", "new"];
  if (t.cwd) out.push("--cwd", t.cwd);
  if (t.size) out.push("--size", `${t.size.rows}x${t.size.cols}`);
  if (t.project) out.push("--project", t.project);
  for (const [k, v] of Object.entries(t.tags)) out.push("--tag", `${k}=${v}`);
  for (const [k, v] of Object.entries(t.env || {})) out.push("--env", `${k}=${v}`);
  if (t.argv && t.argv.length) out.push("--", ...t.argv);
  return out;
}

/** Variables of the extension host that must not reach a terminal's environment. */
const HOST_ONLY = /^(VSCODE_|ELECTRON_|APPLICATION_INSIGHTS_)/;

/**
 * The environment the CLI runs with (and a new keeper inherits): the extension host's without
 * its own VS Code and Electron variables, plus `DARKPYONIX_HOME` when the settings name one.
 * The keeper points `code` at the current editor server itself (SET_CLI_HOOK).
 */
export function cliEnv(env: Record<string, string | undefined>, home?: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(env)) if (v !== undefined && !HOST_ONLY.test(k)) out[k] = v;
  if (home) out.DARKPYONIX_HOME = home;
  return out;
}

/**
 * A connection to a keeper (keepers.ts: its socket through node:net on POSIX, the
 * `darkpyonix term attach --frames` relay on Windows). `onClose` gets the reason when the
 * connection was refused rather than lost (another account's keeper, an unknown id).
 */
export interface KeeperSocket {
  write(data: Uint8Array): void;
  end(): void;
  onData(cb: (data: Uint8Array) => void): void;
  onClose(cb: (refused?: string) => void): void;
}
export type Connect = (keeper: Pick<KeeperInfo, "term_id" | "control">) => KeeperSocket;

// ---------------------------------------------------------------------------------------------
// One terminal tab <-> one keeper

const RECONNECT_MS = [250, 500, 1000, 2000, 5000, 10000];
const MAX_QUEUED_INPUT = 1 << 20;

/** Tags of the terminals this extension makes. */
export const TAG = {
  profile: "vscode.profile", // "1": made from the profile or the New command
  mode: "vscode.mode", // "task": a VS Code task run through `darkpyonix term run`
  title: "vscode.title",
  device: "vscode.device",
} as const;

export interface KeeperPtyOptions {
  cli: KeeperCli;
  connect: Connect;
  /** Attach to this keeper; else `create` one on `open`. */
  info?: KeeperInfo;
  create?: NewTerm;
  /** A background re-show: never resizes the terminal to this window. */
  passive?: boolean;
  /** The current editor server's `VSCODE_IPC_HOOK_CLI`, handed to the keeper on attach. */
  cliHook?: string;
  onSession?: (pty: KeeperPty) => void;
  onCreateSettled?: () => void;
  setTimeout?: (fn: () => void, ms: number) => unknown;
}

/** vscode.TerminalDimensions. */
export interface Dimensions {
  rows: number;
  columns: number;
}

/**
 * A vscode.Pseudoterminal attached to a keeper. It either creates the keeper on `open` (`create`
 * given) or attaches to `info`. Closing it only detaches; the keeper and its program go on.
 */
export class KeeperPty {
  info: KeeperInfo | null;
  private readonly cli: KeeperCli;
  private readonly connectTo: Connect;
  private readonly createTerm: NewTerm | null;
  private readonly passive: boolean;
  private readonly cliHook: string | undefined;
  private readonly onSession: (pty: KeeperPty) => void;
  private readonly onCreateSettled: () => void;
  private readonly setTimeout: (fn: () => void, ms: number) => unknown;

  private readonly writeEmitter = new Emitter<string>();
  private readonly closeEmitter = new Emitter<number | void>();
  private readonly nameEmitter = new Emitter<string>();
  readonly onDidWrite = this.writeEmitter.event;
  readonly onDidClose = this.closeEmitter.event;
  readonly onDidChangeName = this.nameEmitter.event;

  private dims: TermSize | null = null;
  private sock: KeeperSocket | null = null;
  private epoch: unknown = undefined;
  private offset: number | null = null;
  private queue: Uint8Array[] = [];
  private queued = 0;
  private decoder = new TextDecoder();
  private attachedOnce = false;
  private attempt = 0;
  exited = false;
  private closed = false;
  private fatal = false;
  private lastName: string | null = null;

  constructor(o: KeeperPtyOptions) {
    this.cli = o.cli;
    this.connectTo = o.connect;
    this.info = o.info || null;
    this.createTerm = o.create || null;
    this.passive = o.passive ?? false;
    this.cliHook = o.cliHook;
    this.onSession = o.onSession ?? (() => {});
    this.onCreateSettled = o.onCreateSettled ?? (() => {});
    this.setTimeout = o.setTimeout ?? ((fn, ms) => setTimeout(fn, ms));
  }

  get sessionId(): string | null {
    return this.info ? this.info.term_id : null;
  }

  // --- vscode.Pseudoterminal -----------------------------------------------------------------

  async open(initialDimensions: Dimensions | undefined): Promise<void> {
    this.dims = initialDimensions ? { rows: initialDimensions.rows, cols: initialDimensions.columns } : null;
    if (!this.info) {
      try {
        this.info = await this.cli.create(Object.assign({}, this.createTerm, this.dims ? { size: this.dims } : {}));
      } catch (e) {
        this.fatal = true;
        this.writeError(`could not start a persistent terminal: ${(e as Error).message}`);
        return;
      } finally {
        this.onCreateSettled();
      }
    }
    this.onSession(this);
    this.updateName();
    this.connect();
  }

  handleInput(data: string): void {
    if (this.exited || this.closed) return;
    this.send(frame(INPUT, encoder.encode(data)), true);
  }

  setDimensions(d: Dimensions): void {
    this.dims = { rows: d.rows, cols: d.columns };
    this.send(jsonFrame(RESIZE, this.dims), false);
  }

  close(): void {
    // The terminal tab went away (user close, window close or reload): detach only. Killing on
    // a user close is decided by the extension through onDidCloseTerminal's exit reason.
    this.closed = true;
    const s = this.sock;
    this.sock = null;
    if (s) s.end();
  }

  // --- connection ----------------------------------------------------------------------------

  private connect(): void {
    if (this.closed || this.fatal || !this.info) return;
    let sock: KeeperSocket;
    try {
      sock = this.connectTo(this.info);
    } catch (e) {
      this.writeError(`cannot reach the terminal keeper: ${(e as Error).message}`);
      this.fatal = true;
      return;
    }
    this.sock = sock;
    const reader = new FrameReader();
    sock.onData((chunk) => {
      if (this.sock !== sock) return;
      let frames: Frame[];
      try {
        frames = reader.push(chunk);
      } catch (e) {
        this.writeError((e as Error).message);
        this.fatal = true;
        sock.end();
        return;
      }
      for (const f of frames) this.handleFrame(f);
    });
    sock.onClose((refused) => {
      if (this.sock !== sock) return;
      this.sock = null;
      if (this.closed || this.fatal) return;
      if (refused) {
        this.fatal = true;
        this.writeError(`cannot reach the terminal keeper: ${refused}`);
        return;
      }
      const delay = RECONNECT_MS[Math.min(this.attempt, RECONNECT_MS.length - 1)];
      if (this.attempt === 2) this.writeNote("connection to the terminal keeper lost; reconnecting...");
      this.attempt++;
      this.setTimeout(() => this.connect(), delay);
    });
    const hello: Record<string, unknown> = { proto: PROTO };
    if (this.offset !== null) Object.assign(hello, { from_offset: this.offset, epoch: this.epoch });
    sock.write(jsonFrame(HELLO, hello));
    if (this.cliHook) sock.write(jsonFrame(SET_CLI_HOOK, { path: this.cliHook }));
    // The first attach of a tab the user opened takes the terminal to this window's size; a
    // background re-show or a reconnect does not.
    if (this.dims && !this.passive && !this.attachedOnce) sock.write(jsonFrame(RESIZE, this.dims));
    for (const q of this.queue) sock.write(q);
    this.queue = [];
    this.queued = 0;
  }

  private send(data: Uint8Array, queueIfNotReady: boolean): void {
    if (this.sock) this.sock.write(data);
    else if (queueIfNotReady && this.queued < MAX_QUEUED_INPUT) {
      this.queue.push(data);
      this.queued += data.length;
    }
  }

  private handleFrame(f: Frame): void {
    switch (f.kind) {
      case ATTACHED: {
        const m = parseJson(f.body);
        this.epoch = m.epoch;
        if (m.info) this.info = m.info;
        this.attachedOnce = true;
        this.attempt = 0;
        this.updateName();
        break;
      }
      case SNAPSHOT: {
        // The whole ring from its start: redraw from scratch.
        const s = parseSnapshot(f.body);
        this.decoder = new TextDecoder();
        this.writeEmitter.fire("\x1bc" + this.decoder.decode(s.data, { stream: true }));
        this.offset = s.offset;
        break;
      }
      case OUTPUT: {
        const o = parseOutput(f.body);
        const end = o.offset + o.data.length;
        if (this.offset !== null && end <= this.offset) break; // already shown
        const skip = this.offset !== null && o.offset < this.offset ? this.offset - o.offset : 0;
        this.writeEmitter.fire(this.decoder.decode(o.data.subarray(skip), { stream: true }));
        this.offset = end;
        break;
      }
      case INFO: {
        const m = parseJson(f.body);
        if (m && m.term_id) this.info = Object.assign({}, this.info, m);
        this.updateName();
        break;
      }
      case EXIT: {
        if (this.exited) break;
        this.exited = true;
        const m = parseJson(f.body);
        const status = m.code !== null && m.code !== undefined ? `exit code ${m.code}` : m.signal ? `signal ${m.signal}` : "exited";
        this.writeNote(`process ended (${status})`);
        if (m.code === 0 && !keepsOutput(this.info)) this.closeEmitter.fire(0);
        break;
      }
      case ERROR: {
        const m = parseJson(f.body);
        this.fatal = true;
        this.writeError(m.message || m.code || "error");
        break;
      }
      default:
        break;
    }
  }

  displayName(): string {
    return titleOf(this.info);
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

/** Task and debuggee terminals stay open with their output after a clean exit, like VS Code's own. */
export function keepsOutput(info: KeeperInfo | null): boolean {
  const tags = (info && info.tags) || {};
  return tags[TAG.mode] === "task" || !!tags["vscode.debug.kind"];
}

export function titleOf(info: KeeperInfo | null): string {
  if (!info) return "terminal";
  return (info.tags && info.tags[TAG.title]) || info.title || "terminal";
}

// ---------------------------------------------------------------------------------------------
// Reading a keeper's text (debuggee endpoints)

/**
 * Attaches to `keeper`, reads the screen text and detaches. Resolves once `until(text)` holds,
 * or with the snapshot when no `until` is given; rejects when the program ends first (with the
 * last lines) or after `timeoutMs` (`Error` with `timeout: true`).
 */
export function readKeeper(
  connect: Connect,
  keeper: Pick<KeeperInfo, "term_id" | "control">,
  { until, timeoutMs = 30000, setTimeout: st = setTimeout, clearTimeout: ct = clearTimeout }: {
    until?: (text: string) => boolean;
    timeoutMs?: number;
    setTimeout?: (fn: () => void, ms: number) => unknown;
    clearTimeout?: (t: any) => void;
  } = {},
): Promise<string> {
  return new Promise((resolve, reject) => {
    let text = "";
    let done = false;
    const decoder = new TextDecoder();
    const sock = connect(keeper);
    const finish = (err: Error | null) => {
      if (done) return;
      done = true;
      ct(timer);
      sock.end();
      if (err) reject(err);
      else resolve(text);
    };
    const timer = st(() => finish(Object.assign(new Error("timed out"), { timeout: true })), timeoutMs);
    const reader = new FrameReader();
    sock.onData((chunk) => {
      let frames: Frame[];
      try {
        frames = reader.push(chunk);
      } catch (e) {
        finish(e as Error);
        return;
      }
      for (const f of frames) {
        if (f.kind === SNAPSHOT) text += decoder.decode(parseSnapshot(f.body).data, { stream: true });
        else if (f.kind === OUTPUT) text += decoder.decode(parseOutput(f.body).data, { stream: true });
        else if (f.kind === EXIT) {
          if (until && until(text)) return finish(null);
          const tail = text.trim().split("\n").slice(-3).join(" / ");
          return finish(new Error(`the program ended${tail ? ": " + tail : ""}`));
        } else if (f.kind === ERROR) return finish(new Error(parseJson(f.body).message || "keeper error"));
        if ((f.kind === SNAPSHOT || f.kind === OUTPUT) && (!until || until(text))) return finish(null);
      }
    });
    sock.onClose((refused) => finish(new Error(refused || "the terminal keeper closed the connection")));
    sock.write(jsonFrame(HELLO, { proto: PROTO }));
  });
}

// ---------------------------------------------------------------------------------------------
// Which keepers this window shows on its own

const RECENT_TASK_MS = 10 * 60 * 1000;

function within(path: string | undefined | null, folder: string | undefined): boolean {
  if (!path || !folder) return false;
  const f = folder.replace(/[\\/]+$/, "");
  return path === f || path.startsWith(f + "/") || path.startsWith(f + "\\");
}

/** True for keepers this extension made: profile terminals, tasks and debuggees. */
export function isOurs(k: KeeperInfo): boolean {
  const tags = k.tags || {};
  return tags[TAG.profile] === "1" || tags[TAG.mode] === "task" || !!tags["vscode.debug.kind"];
}

/**
 * Keepers to show in this window without being asked: this project's running VS Code terminals,
 * running tasks nobody is attached to (their `term run` went with an earlier window), and tasks
 * that finished in the last minutes (their output), minus those already shown or dismissed here.
 */
export function planAutoAttach(
  keepers: KeeperInfo[],
  { project, shown, dismissed, now }: { project?: string; shown: Map<string, unknown>; dismissed?: Set<string>; now: number },
): KeeperInfo[] {
  return keepers.filter((k) => {
    if (!isOurs(k)) return false;
    if (project && k.project !== project && !within(k.cwd, project)) return false;
    if (shown.has(k.term_id) || (dismissed && dismissed.has(k.term_id))) return false;
    const task = (k.tags || {})[TAG.mode] === "task";
    if (k.state === "running") return !task || !k.clients;
    if (k.state !== "exited" || !task || !k.exit || !k.exit.at) return false;
    const at = Date.parse(k.exit.at);
    return Number.isFinite(at) && now - at < RECENT_TASK_MS;
  });
}

export function deviceLabel(override: string | undefined, machineId: string | undefined): string {
  if (override) return override;
  return "VS Code" + (machineId ? ` (${String(machineId).slice(0, 6)})` : "");
}

export function randomId(): string {
  const c = (globalThis as unknown as { crypto?: { randomUUID?: () => string } }).crypto;
  if (c && c.randomUUID) return c.randomUUID();
  return Math.random().toString(36).slice(2) + Date.now().toString(36);
}

// ---------------------------------------------------------------------------------------------
// The setup command

export const PROFILE_ID = "ember.terminal";
export const PROFILE_TITLE = "DarkPyonix (persistent)";

/**
 * The `terminal.integrated.*` updates of the setup command: the default profile on every OS, and
 * on macOS and Linux the automation profile (tasks, debug runInTerminal) = `darkpyonix term run`,
 * which VS Code calls with `-c <command>` and which ends with the command's exit code.
 */
export function setupSettings(cli: string): [string, unknown][] {
  const out: [string, unknown][] = [];
  for (const os of ["osx", "linux", "windows"]) out.push([`defaultProfile.${os}`, PROFILE_TITLE]);
  for (const os of ["osx", "linux"]) {
    out.push([`automationProfile.${os}`, { path: cli, args: ["term", "run", "--tag", `${TAG.mode}=task`] }]);
  }
  return out;
}
