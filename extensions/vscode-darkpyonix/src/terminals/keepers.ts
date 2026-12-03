// The Node half of the persistent terminals (SPEC FR-P9): `darkpyonix term` through
// child_process and the keeper's control socket (unix) or named pipe (Windows) through node:net.
// Runs in the workspace extension host, on the computer whose terminals these are.
import { execFile } from "node:child_process";
import { lstatSync } from "node:fs";
import { connect as netConnect } from "node:net";
import { dirname } from "node:path";
import { newArgs, type Connect, type KeeperCli, type KeeperInfo, type NewTerm } from "./core";

const CLI_TIMEOUT_MS = 20000;

/** `darkpyonix term` at `cli`, run with `env` (see `cliEnv`). */
export class TermCli implements KeeperCli {
  constructor(private readonly cli: () => string, private readonly env: () => Record<string, string>) {}

  private run(args: string[]): Promise<string> {
    return new Promise((resolve, reject) => {
      execFile(
        this.cli(),
        args,
        { env: this.env(), timeout: CLI_TIMEOUT_MS, maxBuffer: 16 * 1024 * 1024, windowsHide: true },
        (err, stdout, stderr) => {
          if (err) {
            const why = String(stderr || "").trim() || err.message;
            reject(new Error(`${this.cli()} ${args.slice(0, 2).join(" ")}: ${why}`));
          } else resolve(String(stdout));
        },
      );
    });
  }

  async list(): Promise<KeeperInfo[]> {
    const out = (await this.run(["term", "list", "--json"])).trim();
    return out ? (JSON.parse(out) as KeeperInfo[]) : [];
  }

  async create(t: NewTerm): Promise<KeeperInfo> {
    return JSON.parse((await this.run(newArgs(t))).trim()) as KeeperInfo;
  }

  async kill(id: string): Promise<void> {
    await this.run(["term", "kill", id]);
  }

  async remove(id: string): Promise<void> {
    await this.run(["term", "rm", id]);
  }
}

/**
 * Why `control` is not a keeper socket of this user, or null (core PROTOCOL §3: a client checks
 * the server is its own account). On unix the socket and its folder must be this user's and the
 * folder closed to others, so an announce from another account cannot point us at its socket.
 * Windows names a pipe; its server's account cannot be read from Node, see `netKeeper`.
 */
export function foreignControl(control: string, uid = process.getuid ? process.getuid() : -1): string | null {
  if (process.platform === "win32") return /^\\\\\.\\pipe\\darkpyonix-/.test(control) ? null : `not a darkpyonix pipe: ${control}`;
  try {
    const sock = lstatSync(control);
    const dir = lstatSync(dirname(control));
    if (!sock.isSocket()) return `not a socket: ${control}`;
    if (sock.uid !== uid || dir.uid !== uid) return `${control} belongs to another user`;
    if (!dir.isDirectory() || (dir.mode & 0o022) !== 0) return `${dirname(control)} is open to other users`;
    return null;
  } catch (e) {
    return (e as Error).message;
  }
}

/** A keeper connection over node:net (a unix socket path or a `\\.\pipe\...` name). */
export const netKeeper: Connect = (control) => {
  const why = foreignControl(control);
  if (why) throw new Error(why);
  const s = netConnect(control);
  s.on("error", () => {
    /* `close` follows */
  });
  return {
    write: (data) => void s.write(data),
    end: () => void s.end(),
    onData: (cb) => void s.on("data", (d: Buffer) => cb(new Uint8Array(d.buffer, d.byteOffset, d.length))),
    onClose: (cb) => void s.on("close", () => cb()),
  };
};
