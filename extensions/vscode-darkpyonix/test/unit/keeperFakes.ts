// Fakes for the persistent terminal tests: a keeper connection that records the client's frames
// and lets the test send the keeper's (core PROTOCOL §7.2), and a `darkpyonix term` CLI.
import {
  ATTACHED, EXIT, FrameReader, OUTPUT, SNAPSHOT, frame, jsonFrame, parseJson,
  type Connect, type Frame, type KeeperCli, type KeeperInfo, type KeeperSocket, type NewTerm,
} from "../../src/terminals/core";

const enc = new TextEncoder();

export class FakeConn implements KeeperSocket {
  sent: Frame[] = [];
  ended = false;
  private reader = new FrameReader();
  private data: ((d: Uint8Array) => void) | null = null;
  private close: ((refused?: string) => void) | null = null;
  constructor(readonly control: string) {}

  write(d: Uint8Array): void {
    this.sent.push(...this.reader.push(d));
  }
  end(): void {
    this.ended = true;
  }
  onData(cb: (d: Uint8Array) => void): void {
    this.data = cb;
  }
  onClose(cb: (refused?: string) => void): void {
    this.close = cb;
  }

  // --- test side ---
  /** The client's frames of `kind`, JSON bodies parsed. */
  json(kind: number): any[] {
    return this.sent.filter((f) => f.kind === kind).map((f) => parseJson(f.body));
  }
  raw(kind: number): string[] {
    return this.sent.filter((f) => f.kind === kind).map((f) => new TextDecoder().decode(f.body));
  }
  emit(bytes: Uint8Array): void {
    this.data!(bytes);
  }
  attached(info: KeeperInfo, epoch = "e1"): void {
    this.emit(jsonFrame(ATTACHED, { proto: 1, epoch, info }));
  }
  snapshot(text: string, offset?: number): void {
    const data = enc.encode(text);
    const head = enc.encode(JSON.stringify({ offset: offset ?? data.length, size: data.length }));
    const body = new Uint8Array(4 + head.length + data.length);
    new DataView(body.buffer).setUint32(0, head.length);
    body.set(head, 4);
    body.set(data, 4 + head.length);
    this.emit(frame(SNAPSHOT, body));
  }
  output(offset: number, text: string): void {
    const data = enc.encode(text);
    const body = new Uint8Array(8 + data.length);
    new DataView(body.buffer).setBigUint64(0, BigInt(offset));
    body.set(data, 8);
    this.emit(frame(OUTPUT, body));
  }
  exit(code: number | null, signal: number | null = null): void {
    this.emit(jsonFrame(EXIT, { code, signal }));
  }
  drop(refused?: string): void {
    this.close!(refused);
  }
}

/** A Connect that hands out FakeConns, newest last. */
export function fakeConnect(): { connect: Connect; conns: FakeConn[] } {
  const conns: FakeConn[] = [];
  return {
    conns,
    connect: (k) => {
      const c = new FakeConn(k.control);
      conns.push(c);
      return c;
    },
  };
}

export function keeper(over: Partial<KeeperInfo> = {}): KeeperInfo {
  return Object.assign(
    { term_id: "t_1", control: "/run/t_1.sock", state: "running", project: "/p", cwd: "/p", title: "zsh", tags: { "vscode.profile": "1" }, clients: 0 },
    over,
  );
}

/** A `darkpyonix term` CLI that records its calls. */
export function fakeCli(made: Partial<KeeperInfo> = {}, error?: Error): { cli: KeeperCli; calls: [string, unknown][] } {
  const calls: [string, unknown][] = [];
  return {
    calls,
    cli: {
      async list() {
        calls.push(["list", null]);
        return [];
      },
      async create(t: NewTerm) {
        calls.push(["create", t]);
        if (error) throw error;
        return keeper(Object.assign({ tags: t.tags }, made));
      },
      async kill(id: string) {
        calls.push(["kill", id]);
      },
      async remove(id: string) {
        calls.push(["remove", id]);
      },
    },
  };
}
