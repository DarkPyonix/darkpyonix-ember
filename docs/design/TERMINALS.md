# Persistent terminals (SPEC §P)

Status: **partial.** Every persistent terminal is a terminal keeper of the core darkpyonix package
(`FR-P9`, `INTENT.md` D61; core SPEC FR-M11, FR-M12, core PROTOCOL §7). ember node's sessions and
the VS Code persistent terminals (`extensions/vscode-darkpyonix`) are clients of those keepers. The
extension's tests pass against real keepers; the Rust parts of `FR-P9` are not yet compiled (CI).
The Ember editor's terminal panel is not built and the acceptance runs are not verified (#26).
Requirements: `docs/SPEC.md` §P, FR-P1 to FR-P9, NFR-P1.

## 0. Gap table

Each acceptance criterion of SPEC §P against the code. "Built" means written with a test; nothing
here is verified on two machines or on a real systemd or launchd.

| Criterion | Status | Evidence |
|---|---|---|
| FR-P1 a process outlives every window | Built (node) | session independent of clients: `ember-units/ember-node/src/term/mod.rs` (`Terms`), test `session_outlives_every_client` (`ember-units/ember-node/tests/terms.rs`) |
| FR-P1 the same in the Ember editor | Open (UI) | the editor terminal panel is not built (#333 to #337 own it) |
| FR-P2 scrollback of at least 10,000 lines | Built | `SCROLLBACK_LINES = 10_000` (`ember-units/ember-node/src/term/screen.rs`), unit tests in `screen.rs` |
| FR-P2 screen, TUI and cursor carry over | Built, with gaps | snapshot `Screen::snapshot` (`screen.rs`): alternate screen, modes, cursor, title; gaps listed at the top of `screen.rs` (scroll region, origin mode, saved cursor, charsets, tab stops, OSC 8); test `create_attach_detach_and_reattach_with_snapshot` (`terms.rs`) |
| FR-P3 several devices attach at once | Built | any number of clients per session (`session.rs`); relay `/api/computers/{id}/terms/{tid}/attach` (`ember-units/ember-server/src/computers/terms.rs`); 100 ms on a LAN not measured |
| FR-P4 all clients type, in arrival order | Built | test `two_clients_type_and_both_see_everything_in_order` (`terms.rs`) |
| FR-P4 take and release control, refusal | Built | `TakeControl` / `ReleaseControl` attach inputs and the `TermControl` work kind; relay `POST /api/computers/{id}/terms/{tid}/control` in `computers/terms.rs`; test `take_and_release_control` (`terms.rs`); typed client `Api::computer_term_control` (`ember-units/ember-client/src/core/api.rs`) |
| FR-P4 size follows the controller | Built | test `size_follows_controller_else_most_recently_active_client` (`terms.rs`) |
| FR-P5 tasks and debuggees | Built (VS Code, macOS and Linux), not run against a real VS Code | tasks through `darkpyonix term run`, debuggees in keepers (§3); Ember editor run actions not built |
| FR-P6 listed per computer and project, with the origin | Built | `TermList` work kind with `project`, `origin`, `running` (`mod.rs`), relay `GET /api/computers/{id}/terms` in `computers/terms.rs`; typed client `Api::computer_terms` returns `TermSummary` with `origin` |
| FR-P6 kill from the list | Built | relay in `computers/terms.rs`, typed `Api::computer_term_kill` / `computer_term_remove` |
| FR-P6 survive an ember server restart | Built | the keepers outlive the server; its in-process local node (`ember-units/ember-server/src/main/local_node.rs`) finds them again like a standalone node (§1) |
| FR-P6 survive an ember node restart | Built | the keepers outlive the node; test `fr_p9_a_new_node_attaches_to_running_keepers_with_their_screen` (`terms.rs`); real systemd/launchd not verified |
| FR-P9 sessions are keepers, one list with VS Code's | Built, Rust not compiled | `fr_p9_sessions_are_keepers_with_the_nodes_tags`, `fr_p9_no_node_secret_reaches_a_terminal`, `fr_p9_a_keeper_made_outside_ember_is_in_the_nodes_list` (`terms.rs`); extension tests (§4) |
| NFR-P1 attach in 500 ms, 2 MB per idle session | Built on loopback | `ember-units/ember-node/tests/term_nfr.rs`; LAN not measured |

Terminals, tasks and other processes started from an IDE window must keep running when every
window is closed, and must reappear (same scrollback, same screen, same running TUI) on any
device. To get that, **a core terminal keeper owns the process**: one keeper process per terminal,
which holds the PTY (ConPTY on Windows), keeps an output ring with offsets and outlives whoever
started it (core FR-M11). ember node, the VS Code extension and the `darkpyonix term` CLI are its
clients. ember node adds what Ember needs on top: the screen model, control and the size policy,
and its own clients (the Ember editor, agents, A2A, people) over WebSockets.

```
 VS Code tab ─ Pseudoterminal ──────── keeper socket (Windows: ────────┐
 (vscode-darkpyonix, workspace ext host)  term attach --frames relay)    │
 VS Code task ─ darkpyonix term run ── keeper socket (macOS, Linux) ────┤
                                                                         ├── core terminal keeper
 Ember editor ───────────┐                                               │   (one per terminal: PTY,
 agent tool call ────────┼─ ember node: screen model, control, ─────────┘    output ring, outlives
 (via ember server / P2P)│  size policy, input order                         node, server, manager)
 A2A, people ────────────┘
```

Keepers are found by discovery (`darkpyonix term list --json`, multicast in the core package); no
one keeps terminal record files.

## 1. ember node: sessions

Code: `ember-units/ember-node/src/term/` (`mod.rs` registry, `session.rs` one session, `screen.rs`
VT model, `keeper.rs` the `darkpyonix term` CLI and the keeper connection, `model.rs` the node's
own session types), the work receiver in `ember-units/ember-node/src/work.rs`, the schema in
`drivers/ember-network/proto/work.proto`, typed client in `drivers/ember-network/src/work/client/term.rs`.

A persistent session is separate from `/exec` (whose PTY lives as long as its WebSocket) and
from jobs (pipes, no terminal). It is created by one request and runs until the program exits or
someone kills it. Attaching and detaching never start or stop it.

| Concern | Behaviour |
|---|---|
| Create | Runs `darkpyonix term new` (the CLI named by `DARKPYONIX_BIN`, else `darkpyonix` on `PATH`) with `--cwd`, `--size`, `--project`, one `--tag` per tag, one `--env` per environment addition, then `--` and the argv (or the user's login shell: `$SHELL`, `-l` on macOS as VS Code does; `COMSPEC` on Windows). The cwd must be inside the allowed roots. The keeper inherits the user's environment, so `env_clear` is refused. **Origin** (`ide-vscode`, `ide-ember`, `agent`, `user`), **project**, title and tags are kept on the keeper. `key` makes create idempotent: a running session with the same key is returned (`created: false`). The node then attaches to the new keeper. |
| Secrets | The CLI runs without the node's secrets (`EMBER_NODE_TOKEN` and every name holding `TOKEN`, `SECRET` or `PASSWORD` or ending in `_KEY`), and such names are dropped from the request's environment, so no keeper inherits them. |
| Node metadata | Keeper tags: `ember.origin`, `ember.key`, `ember.title`, `ember.session`, and each request tag as `ember.tag.<name>`. A keeper without `ember.origin` (made by hand, or by VS Code) is listed with origin `user`. |
| Keeper link | One connection per session to the keeper's control socket (POSIX) or named pipe (Windows; the node checks that the pipe server's SID is this user's, `GetNamedPipeServerProcessId`), length-prefixed frames (core PROTOCOL §7), served on its own thread. Keeper output feeds the model and the ring; input and resize go to the keeper; kill is the keeper's `KILL`; removing a finished session runs `darkpyonix term rm`. |
| Finding keepers | The node lists the keepers when it lists its sessions (at most every 5 s), before it creates one (so a keyed session from before a restart is found) and when asked for an id it does not know. It attaches to each keeper it does not have yet, running or exited (`adopted: true`). A node that is never asked about terminals runs no `darkpyonix`. |
| Attach | Any number of WebSocket clients. Each gets `attached`, then a **snapshot**, then the live byte stream, which continues exactly where the snapshot ends (both happen under the session lock). A client may resume from an (epoch, offset) pair instead of a snapshot while the session's 1 MiB output ring still holds that output (`FR-X9e`). |
| VT model | `alacritty_terminal` emulator fed with every byte. Scrollback: lines that scroll off are harvested and stored SGR-encoded (about text size), **10,000 logical lines** (soft-wrapped rows joined), capped at 3 MB. The snapshot is `ESC c` + scrollback + screen (primary, and the alternate screen when a TUI runs) + cursor, pen, input modes (app cursor/keypad, mouse modes, bracketed paste, focus, kitty keyboard flags, cursor style) + title. Gaps: scroll region, origin mode, saved cursor, charsets, tab stops, OSC 8 links; a TUI repaints these on its next full redraw (any resize causes one). When the node attaches to a keeper, the keeper replays its output ring, which rebuilds the model. |
| Input | All interactive clients may type. Input is queued to the keeper connection under the session lock, so keystrokes from all of the node's clients reach the keeper **in arrival order**, and a program that stops reading never blocks the node. Terminal *answers* (cursor position reports, device attributes, focus events, OSC/DCS replies) are forwarded only from the client whose size the PTY follows, so the program gets exactly one answer; with no interactive client attached, the model answers. |
| Control | `take_control` (any interactive client, also from another controller) makes everyone else read-only; their input is **refused** with a `refused` event naming the controller. Released by `release_control` or when the controller detaches. Also as the `TermControl` work kind (relayed as `POST /api/computers/{id}/terms/{tid}/control`) for UIs that hold the client id. |
| Size | The PTY (and the model) follow the **controller**; with none, the **most recently active** client (last to type, or an attach with `active: true`); with none, the last attached client that reported a size. A passive attach (`active: false`, e.g. restoring a terminal list) never resizes. Clients whose viewport differs render the PTY's size (`resized` events) and scale it to fit. |
| Slow clients | Each client has a 512-event queue; a client that falls further behind is dropped with `error` ("fell behind") and re-attaches for a fresh snapshot. A slow client never stalls the program or other clients. |
| Kill | The keeper's `KILL`: SIGHUP to the terminal's foreground process group and the shell's group (what closing a terminal does), SIGKILL after 3 s; or an explicit signal. On Windows the keeper ends the job. |
| Finished | `exit` is the last event to every client. The session stays listed (100 most recent finished); the 20 most recent keep their screen, so attaching to a finished task shows its output then `exit` (FR-P5). A keeper that goes away while its program runs ends the session with an unknown status (`exit_code` and `signal` both null). |
| Records | The node writes no terminal records: the keepers and their tags are the record. |
| Limit | The server's in-process local node runs at most 64 terminals at once (`MAX_LOCAL_TERMS`; one more create answers 409). A standalone node has no cap. |
| Events | `term_started` / `term_finished` (with the full `TermInfo`) on the node's `NodeEvents` work (SPEC `FR-X9m`), next to the job events, so ember server keeps a per-computer list without polling. A keeper found by listing emits `term_started` when it is running. |

### Surviving restarts (FR-P6)

- **Window close, client restart, VS Code server restart:** nothing happens to the terminal; the
  windows and clients only detach.
- **ember server or ember node restart:** the keeper keeps the program and its output ring. The
  restarted node (a standalone node, or the server's in-process local node) lists the keepers on
  its next terminal request, attaches to each one and rebuilds the screen from the replayed ring.
  A crash and a graceful stop behave the same. Output written while no node was attached is in
  the keeper's output ring (4 MiB by default, core FR-M11).
- **Service managers must not kill the keepers with the daemon.** A keeper started by the node is
  in the node's systemd cgroup. systemd: `KillMode=process` in the ember-node unit (the default
  `control-group` kills every process in the cgroup, including keepers and shells). launchd:
  `AbandonProcessGroup=true` in the plist, so stopping the job does not kill what remains of its
  process group. Both units are in `ember-units/ember-node/service/` (`ember-node.service`,
  `ember.node.plist`), and `.github/scripts/checks/check-service-units.sh` fails CI when a file or one
  of these keys is missing. Whether a real systemd or launchd keeps the keepers alive is not yet
  verified.
- **Machine reboot:** the keepers end with the machine. The core manager starts the terminals
  that were running again with the same ids, keeping only cwd, label and kind (no environment, no
  screen; core FR-M12, `FR-P8`).
- **Finished terminals:** a finished keeper keeps its exit status and output; it ends on its own
  after 24 hours with no client attached, or when `darkpyonix term rm` removes it (core FR-M11).

### Memory (NFR-P1)

Per idle session in node: the emulator's visible grid (24 B/cell: 80x24 is about 46 KB, 200x60
about 290 KB, two grids while a TUI uses the alternate screen) + encoded scrollback (10,000 lines
of typical output is about 0.5 to 1.5 MB, hard cap 3 MB for pathological long coloured lines) +
the 1 MiB output ring + the keeper connection's thread + alacritty's row cache, released by
`Screen::compact` after 10 s idle. The keeper process itself is not counted here. Measured in
`ember-units/ember-node/tests/term_nfr.rs` (`fifty_idle_sessions_cost_under_2_mb_each`, macOS arm64)
with the node's own PTY, before `FR-P9`: 50 idle sessions after `Screen::compact` added 2,326,528 B
of RSS total, or **46,530 B (45.4 KiB) per session** (limit 2 MiB); attach-to-snapshot over the node's
former loopback attach route was **662.25 µs** worst of 10 (limit 500 ms). The test is now
`attach_to_snapshot_is_under_500_ms_on_the_in_memory_transport` (the `TermAttach` work kind) and
its figure is not recorded here yet; both tests assert their bound and run in CI as a gate (ember-node feature `measure`, release build, SPEC FR-D6), with keepers; two-machine LAN attach latency is
not measured yet.

## 2. Attach API (for the Ember editor and any other client)

The node serves no terminal HTTP route (`FR-X9b`). Its terminals are work kinds on `ember.work.v1`
(`drivers/ember-network/proto/work.proto`, `docs/design/NODE-WORK.md`), reached over the transport
where the server's peer id is its identity (`FR-X9h`), or in process for the server's own computer.
Clients outside the server use ember server's relay under `/api/computers/{id}/terms`, which keeps
the JSON shapes below. VS Code uses neither: its terminals talk to the keepers directly (§3). In
the relay's JSON, binary data is base64.

| Work kind | Relay route | Request → Answer |
|---|---|---|
| `TermCreate` | POST `/api/computers/{id}/terms` | create request → `TermCreated` (relay: 201 created; 200 when `key` matched a running session) |
| `TermList` | GET `/api/computers/{id}/terms?project=&origin=&running=` | → `[TermInfo]`, oldest first |
| `TermGet` | GET `/api/computers/{id}/terms/{tid}` | → `TermInfo` |
| `TermSnapshotGet` | GET `/api/computers/{id}/terms/{tid}/snapshot` | → `{size, data (b64), text}` without attaching (409 when there is no screen) |
| `TermAttach` (stream) | GET (WS) `/api/computers/{id}/terms/{tid}/attach` | send `TermHello`, then `TermInput`s; receive `TermEvent`s |
| `TermControl` | POST `/api/computers/{id}/terms/{tid}/control` | `{client, take}` → 204 (409 if refused) |
| `TermKill` | POST `/api/computers/{id}/terms/{tid}/kill` | `{signal?}` → 204 (default SIGHUP, then SIGKILL) |
| `TermRemove` | DELETE `/api/computers/{id}/terms/{tid}` | → 204 (409 while running) |

```jsonc
// POST /api/computers/{id}/terms
{ "program": {"argv": ["/bin/zsh", "-l"]},       // or {"shell": "make -j8"}; omit: login shell
  "cwd": "/Users/me/proj", "env": {"EMBER_PROJECT": "/Users/me/proj"},
  "size": {"rows": 40, "cols": 120},
  "origin": "ide-ember", "project": "/Users/me/proj", "title": "server",
  "key": "ember:run:dev-server",                   // optional: attach-or-create
  "tags": {"ember.panel": "3"} }                   // kept on the keeper as ember.tag.<name>

// TermInfo (list / get / attached.term)
{ "id": "3f2a…", "key": null, "title": "zsh", "origin": "ide-vscode", "project": "/Users/me/proj",
  "argv": ["/bin/zsh","-l"], "cwd": "/Users/me/proj", "pid": 4242, "state": "running",  // running | exited
  "exit_code": null, "signal": null, "size": {"rows": 40, "cols": 120},
  "created_ms": 0, "finished_ms": null, "last_activity_ms": 0, "tags": {},
  "clients": [{"client": 7, "device": "Ember on iPad", "kind": "ember_client::editor",
               "pid": null, "read_only": false, "size": {"rows": 40, "cols": 120}, "attached_ms": 0}],
  "controller": null, "survives_node_restart": true, "adopted": false, "has_screen": true }
```

`id` is the keeper's `term_id`. `adopted` is true for a session the node found by listing the
keepers rather than created itself. `clients` lists the node's own clients only; a VS Code tab
attached to the keeper directly is not among them.

**Attach protocol** (one `TermAttach` stream, or one relay WebSocket, per attached view):

1. Client → `TermHello`:
   `{"device": "Ember on iPad", "kind": "ember_client::editor", "pid": null, "size": {"rows":50,"cols":90},
   "active": true, "read_only": false, "snapshot": true}`.
   `active: true` when the user opened or focused the terminal (the PTY may resize to this
   client); `false` for background restores. `read_only: true` for viewers (agents watching).
2. Node → `{"type":"attached","client":7,"term":TermInfo}` (or `{"type":"error",…}` and close:
   unknown session, bad hello).
3. Node → `{"type":"snapshot","size":{…},"data":"<b64>"}` (when asked). Write `data` to a fresh
   terminal of `size`; it starts with `ESC c`.
4. Then, in any order:
   `output {data}` · `resized {size}` (render at this size; scale to fit) ·
   `control {controller: TermClient|null}` (show "controlled by <device>"; disable typing when it
   is not you) · `refused {reason: controlled|read_only|not_running, controller}` (your input was
   dropped) · `clients {clients}` · `title {title}` ·
   `exit {code, signal}` (last; both null = unknown) · `error {message}` (last; "fell behind" →
   re-attach).
5. Client → `{"type":"input","data":"<b64>"}` · `{"type":"resize","size":{…}}` ·
   `{"type":"take_control"}` · `{"type":"release_control"}` · `{"type":"kill","signal":null}` ·
   `{"type":"detach"}` (or just close the socket). Closing never ends the session.

Guarantees: the snapshot and the stream neither overlap nor leave a gap; input from the node's
clients is applied in the order node receives it; every interactive client's terminal answers
queries, but only the size owner's answers reach the program. Rust clients of the node use
`WorkClient::{term_create, term_list, term_get, term_snapshot, term_attach, term_control,
term_kill, term_remove}` (`drivers/ember-network/src/work/client/term.rs`); `TermAttachment`
splits into `TermSender` / `TermEvents`. Rust clients of the server use the typed `Api::computer_term*`
calls.

**Ember editor checklist.** Terminal panel: `GET /api/computers/{id}/terms?project=<root>` (all origins, so
VS Code's and agents' sessions show with their origin badge) → attach each visible one with
`active: false`; on focus or first keystroke the node makes it the active client. "New terminal":
`POST` with `origin: ide-ember`, a fresh `key`, then attach `active: true`. Run actions: `program`
= the command, `origin: ide-ember`, `tags["ember.run"]`; show the exit status from `exit`. Closing a
terminal tab by the user = `kill`; the window going away = just close the sockets. Banner from
`control`; scale the PTY size to the viewport. Ember server relays the same messages to the node
as terminal work.

Built (#318, #352, #455, FR-X9b) [provisional]: ember server relays terminals under
`/api/computers/{id}/terms` (list, create, get, snapshot, control, kill, remove) and
`/api/computers/{id}/terms/{tid}/attach` (WebSocket), in `ember-units/ember-server/src/computers/terms.rs`,
with its own JSON types in `computers/terms/body.rs`. Each call is a work kind sent through
`Computers::work(id)`; for `id = local` that work runs in process on the server's own node
(`ember-units/ember-server/src/main/local_node.rs`). The server keeps no terminal state, so a
dropped client connection or a server restart leaves the terminals in their keepers. The attach
socket carries the `TermHello` first, then `TermInput` frames, and returns `TermEvent` frames, each
converted to and from the `TermAttach` stream. Tests: `ember-units/ember-server/tests/composed/terms_relay.rs`,
`ember-units/ember-server/tests/composed/fr_w4_local_terms.rs`.

## 3. VS Code (no VS Code source patch)

**a) Persistent terminals in `vscode-darkpyonix`: `extensions/vscode-darkpyonix/src/terminals/`**
(`core.ts` the keeper frames, `KeeperPty`, the auto-attach plan and the setup settings;
`keepers.ts` the `darkpyonix term` CLI, the socket connection and the Windows frame relay; `activate.ts` the VS Code
wiring; `debug.ts` debuggees). The extension has one entry, `main` (`src/extension.ts`), and
`extensionKind: workspace`, so it runs in the workspace (Node) extension host: on the machine of
the editor server, next to the keepers. In VS Code Web (OSE, `code serve-web`) that is the remote
Node extension host. OSE stages `vscode-darkpyonix` as a built-in extension
(`.github/scripts/ose/stage-extensions.sh`, FR-W6); elsewhere install its `.vsix` (`npm run package`).
It needs only the DarkPyonix CLI (`darkpyonix.cliPath`, default `darkpyonix`), no Ember.

It contributes the terminal profile **"DarkPyonix (persistent)"** (`contributes.terminal.profiles`
+ `window.registerTerminalProfileProvider`) whose `TerminalProfile` carries a **`Pseudoterminal`**
(`KeeperPty`):

- `open` runs `darkpyonix term new` with cwd and project = the first workspace folder, the window's
  size, `terminal.integrated.env.<os>` plus `EMBER_PROJECT`, and tags `vscode.profile=1` and
  `vscode.device`, then attaches to the keeper (below). `handleInput` and `setDimensions`
  send `INPUT` and `RESIZE`; `close` only detaches.
- Each attach sends `SET_CLI_HOOK` with the extension host's `VSCODE_IPC_HOOK_CLI`, so `code` in
  the terminal reaches the current editor server, also after it restarted.
- A dropped connection is retried with backoff and resumes from the last output offset.
- The CLI runs with the extension host's environment minus `VSCODE_*`, `ELECTRON_*` and
  `APPLICATION_INSIGHTS_*` (plus `DARKPYONIX_HOME` when `darkpyonix.home` is set).
- On macOS and Linux it connects to the keeper's socket after checking that the socket and its
  folder belong to this user and the folder is not writable by group or others (core PROTOCOL §3).
- On Windows it does not open the keeper's pipe itself, because Node cannot read a pipe server's
  account. It runs `darkpyonix term attach --frames <id>`, which checks that the pipe server's SID
  is this user's and relays the frames over its stdio. A refusal (exit code 1, with core's reason)
  is shown in the terminal and not retried.

On activation (`onStartupFinished`), on window focus and every 5 s while focused, it runs
`darkpyonix term list --json` and shows, with `window.createTerminal({ name, pty, isTransient:
true })` and a passive attach, the keepers this extension made for this project (project equal to,
or cwd inside, the first workspace folder) that the window does not show yet: running profile
terminals and debuggees from any device, running tasks nobody is attached to, and tasks that
finished in the last 10 minutes (their output). A running task with an attached client is skipped,
because its `darkpyonix term run` is that client. `window.onDidCloseTerminal` with
`TerminalExitReason.User` kills the keeper (`ember.terminals.killOnClose`), or removes it when the
program has ended; a window close or reload only detaches. Commands: *Ember: Attach to a
Persistent Terminal…* (every keeper on the computer, any origin), *New Persistent Terminal*,
*Kill Persistent Terminal*, *Use Persistent Terminals for New Terminals and Tasks* (writes the
settings below), *Re-attach Debugger to a Running Debuggee…*. There is no take or release control
in VS Code: a VS Code tab is a direct keeper client, outside ember node's control policy.

**b) Tasks: `darkpyonix term run`.** The setup command writes (user scope):

```jsonc
"terminal.integrated.defaultProfile.osx":   "DarkPyonix (persistent)",   // and .linux, .windows
// Tasks and debug runInTerminal: VS Code runs automation shells as `<path> <args> -c "<command line>"`.
"terminal.integrated.automationProfile.osx": {                           // and .linux
  "path": "darkpyonix",                                                   // darkpyonix.cliPath
  "args": ["term", "run", "--tag", "vscode.mode=task"] }
```

`darkpyonix term run` starts a keeper for the command, attaches the terminal it runs in, and ends
with the command's exit code. Tasks (`tasks.json`, `type: shell` or `process`) then run in keepers
tagged `vscode.mode=task`. Closing the window: VS Code (eventually) disposes the task terminal, the
`term run` client goes away, and the build keeps running in its keeper. Reopening on any device:
the extension shows the task's keeper with its output; it ends with its exit status. VS Code's
own task state (problem matchers, "task is running") does not carry over to a re-shown terminal.
On Windows the setup command writes only the default profile: tasks run as usual there and are
not persistent.

**c) Debuggees (FR-P5), in `vscode-darkpyonix` (macOS and Linux).** Requirement: a program started
under the debugger keeps running when the window closes; re-attaching the debugger is best-effort.

*Why not just serve `runInTerminal` from a persistent terminal.* With `"console":
"integratedTerminal"` the adapter sends the DAP reverse request `runInTerminal`, which VS Code
answers itself in the extension host that runs the adapter (`ExtHostDebugService.$runInTerminal`,
[`src/vs/workbench/api/node/extHostDebugService.ts`](https://github.com/microsoft/vscode/blob/main/src/vs/workbench/api/node/extHostDebugService.ts)):
it creates a terminal with `getDefaultShell(true)` / `getDefaultShellArgs(true)`, the
**automation profile** (`terminal.integrated.automationProfile.<os>`, "for automation-related
terminal usage like tasks and debug",
[`terminalPlatformConfiguration.ts`](https://github.com/microsoft/vscode/blob/main/src/vs/platform/terminal/common/terminalPlatformConfiguration.ts);
`_defaultAutomationProfile` in
[`extHostTerminalService.ts`](https://github.com/microsoft/vscode/blob/main/src/vs/workbench/api/common/extHostTerminalService.ts)),
types the command into it with `sendText`, reuses idle debug terminals (`DebugTerminalCollection`
checks `hasChildProcesses(terminal.processId)`) and returns the shell's pid.
- `terminal.integrated.defaultProfile` has **no effect**: a default naming an extension-contributed
  profile (ours has no `path`) falls back to the system shell (`_getUnresolvedDefaultProfile`,
  [`terminalProfileResolverService.ts`](https://github.com/microsoft/vscode/blob/main/src/vs/workbench/contrib/terminal/browser/terminalProfileResolverService.ts)).
  `automationProfile` = `darkpyonix term run` (the setup command writes it) *does* put the
  debuggee into a keeper (but that is not enough, see below), and since the program runs in the
  keeper, not under `term run`, VS Code may consider that terminal idle and type the next debug
  launch into it.
- A **`DebugAdapterTracker`** (`vscode.debug.registerDebugAdapterTrackerFactory`) only observes:
  `onWillReceiveMessage` / `onDidSendMessage` return `void`, and the message is forwarded right
  after the call (`$startDASession` in
  [`common/extHostDebugService.ts`](https://github.com/microsoft/vscode/blob/main/src/vs/workbench/api/common/extHostDebugService.ts)).
  It cannot answer or swallow `runInTerminal`. Trackers also only see adapters running in the
  tracker's own extension host; js-debug and debugpy run in the server's extension host, as does
  `vscode-darkpyonix`.
- A **`DebugAdapterDescriptorFactory`** could wrap the adapter (an inline adapter that answers
  `runInTerminal` itself), but `registerDebugAdapterDescriptorFactory` throws "a
  DebugAdapterDescriptorFactory can only be registered from the extension that defines the '<type>'
  debugger" (same file). Not possible for `pwa-node` / `debugpy`.
- Most importantly, a *launch* debuggee dies with its adapter, wherever its terminal is:
  js-debug's watchdog kills the target when its connection to the debug server closes
  (`if (info.pid && !info.dynamicAttach && …) process.kill(…)`,
  [`src/targets/node/watchdog.ts`](https://github.com/microsoft/vscode-js-debug/blob/main/src/targets/node/watchdog.ts));
  debugpy's launcher kills the debuggee on disconnect (`disconnect()` → `debuggee.kill()`,
  [`src/debugpy/launcher/handlers.py`](https://github.com/microsoft/debugpy/blob/main/src/debugpy/launcher/handlers.py)).
  The adapter lives in the server's extension host, which ends with the window (reload) or
  after the reconnection grace time.

*Mechanism: launch → keeper + attach.* The extension registers
`vscode.debug.registerDebugConfigurationProvider('*', { resolveDebugConfigurationWithSubstitutedVariables })`
(configuration providers are routed through the main thread, so the extension sees every debug
type, after the type's own extension has resolved `python`, `cwd`…; `onDebug` activates it in
time). For a `launch` with `"console": "integratedTerminal"` of a supported type
(`planDebugLaunch` in `src/terminals/debug.ts`):

1. `darkpyonix term new` with the project, the configuration's `env` (+ `EMBER_PROJECT`), cwd, and
   tags `vscode.device`, `vscode.title`, `vscode.debug.id` (a fresh id, also put into the debug
   configuration as `__emberDebugId`; VS Code's `DebugSession.id` does not exist yet when
   configurations are resolved, `onDidStartDebugSession` maps one to the other),
   `vscode.debug.name`, `vscode.debug.type`, `vscode.debug.kind` and `vscode.debug.attach` (the
   attach configuration as JSON, without its port). The program runs through the user's
   interactive login shell (`/bin/sh -c 'exec "$SHELL" -l -i -c "$1"'`), as runInTerminal's typed
   command would, so nvm/pyenv PATHs apply:
   - Node (`node`, `pwa-node`): `<runtimeExecutable or node> --inspect-brk=127.0.0.1:0
     <runtimeArgs> <program> <args>`; port 0 lets the OS choose; Node prints `Debugger listening
     on ws://127.0.0.1:<port>/<uuid>`.
   - Python (`debugpy`, `python`): `<python> -c <bootstrap> -f <program>|-m <module> <args>`; the
     bootstrap calls `debugpy.listen(("127.0.0.1", 0))` (returns the port actually used,
     [`public_api.py`](https://github.com/microsoft/debugpy/blob/main/src/debugpy/public_api.py)),
     prints `[ember] debugpy listening on 127.0.0.1:<port>`, `wait_for_client()`, then runs the
     program with `runpy`. debugpy must be importable by that interpreter (for a uv project, `uv add debugpy`),
     or `ember.debug.debugpyPath` names the directory that contains it (e.g. the Python Debugger
     extension's `bundled/libs`).
2. The keeper's terminal is shown in the window right away (it is the debuggee's console, also
   on every other device); the extension reads the keeper's output over its socket until the
   endpoint line appears (30 s; the keeper is killed on timeout; if the program ends first the
   debug start fails with its last output).
3. The configuration returned to VS Code is an **attach**: js-debug `{request: attach, address,
   port, continueOnAttach: !stopOnEntry, skipFiles, outFiles, sourceMaps…}` (`continueOnAttach`
   leaves `--inspect-brk` once breakpoints are set), debugpy `{request: attach, connect: {host,
   port}, justMyCode, rules, subProcess…}`.

When `darkpyonix` cannot start a keeper the configuration is returned unchanged (an ordinary,
non-persistent launch, with a warning). On Windows debuggees are not routed (the debuggee runs
through a POSIX login shell). Per-configuration opt-out: `"emberPersistent": false`; global:
`ember.debug.persistent`.

*Lifetime.* Closing or reloading the window ends the attach session; js-debug and debugpy leave an
attached process running. Stopping the debug session by hand leaves it running too (attach
semantics), so on `onDidTerminateDebugSession` the extension asks "Stop it / Keep running"
(`ember.debug.onStop`: `ask` | `kill` | `keep`; never acted on while the extension deactivates).
Closing the debuggee's terminal with the trash icon kills it, like any persistent terminal; its
terminal stays open after the program exits, with the output.

*Re-attach (best-effort).* Every poll (activation, focus, 5 s) also lists this project's running
keepers tagged `vscode.debug.kind` whose debug id no debug session of this window is attached to,
and offers once per window "Re-attach the debugger? Re-attach / Stop It". Re-attach reads the
endpoint again from the keeper's output and calls `vscode.debug.startDebugging(folder, <attach
configuration>)`. The command *Ember: Re-attach Debugger to a Running Debuggee…* does the same on
demand. `ember.debug.offerReattach` turns the offer off.

| Adapter / configuration | Debuggee survives the window | Re-attach |
|---|---|---|
| js-debug `node` / `pwa-node`, launch, `integratedTerminal`, runtime `node` | yes (keeper + `--inspect-brk`) | yes, by inspector port (any device; the port is on 127.0.0.1 of the workspace computer, where the adapter runs). Breakpoints, stepping, source maps as in attach. Not carried over: child-process auto-attach (`autoAttachChildProcesses`), restart of the process from the debug toolbar, `envFile` (not read), `console` output in the Debug Console. |
| js-debug with `runtimeExecutable` npm/yarn/tsx/…, `program`-less configs, `args` as a string | no, passed through unchanged | (none) |
| debugpy / python, launch, `integratedTerminal`, `program` or `module` | yes, if `debugpy` is importable (or `ember.debug.debugpyPath`) | yes, `connect` to the listening port (assumes debugpy's listener accepts a new client after the previous one disconnected; not verified). Not carried over: `stopOnEntry`, `envFile`, `sudo`, `autoReload`, `redirectOutput`. |
| `internalConsole` / `externalTerminal`, `pwa-chrome`/`msedge`, `lldb`, `cppdbg`, `go`, others | no (unchanged; the adapter owns the debuggee) | (none) |

Not taken: relying on `automationProfile` = `darkpyonix term run` for debug (it applies to tasks
and debug alike and is already what the setup command writes) does not make a launch debuggee
survive, for the adapter reasons above.

## 4. Tests

- `ember-units/ember-node/tests/terms.rs`, against real keepers from a core checkout named by
  `DARKPYONIX_CORE` (`ember_platform::test_support::CoreKeepers`; CI checks core out at a pinned
  commit): create / attach / detach / re-attach with snapshot; a session outliving every client (a
  socket dropped without detach); two clients typing alternately (both see both inputs in order);
  take control / refusal / release over HTTP / release on detach; size follows the controller,
  else the most recently active client (checked with `stty size`), passive attaches don't resize;
  kill (SIGHUP first; `exit` is the last event); a finished task replays its output then its exit
  status; remove; idempotent `key`; list filters; cwd outside the roots; `fr_p9_*`: sessions are
  keepers with the node's tags, no node secret reaches a terminal, a new node attaches to running
  keepers with their screen, a keeper made outside Ember is in the node's list.
- Unit tests in `ember-units/ember-node/src/term/screen.rs` (round trips of plain text, colours,
  wide characters, alternate screen + modes, title, 10,000-line scrollback size, soft-wrap joining,
  shrink) and `session.rs` (terminal-answer detection).
- Server: `ember-units/ember-server/tests/composed/terms_relay.rs` and `fr_w4_local_terms.rs`.
- In `extensions/vscode-darkpyonix` (vitest, `npm test`): `test/unit/terminals.test.ts` and
  `test/unit/terminals-debug.test.ts` (fake keeper connections; the profile creates a keeper and
  re-attaches by id from its offset, the setup settings, auto-attach, debug routing: which
  configurations are rewritten, the keeper request, endpoint parsing, attach / re-attach
  configurations, the launch-and-wait loop; the debugpy bootstrap is compiled with `python3`), and
  `test/integration/keepers.test.ts` against real core keepers (`DARKPYONIX_CORE`), including
  `fr_p9_a_terminal_is_a_keeper_that_outlives_its_tab`.

## 5. Open problems

- Debuggees (FR-P5), not run against a real VS Code / js-debug / debugpy yet: only `node`/`pwa-node`
  with runtime `node` and debugpy are persistent (table in §3c), and only on macOS and Linux. The
  re-attach endpoint is read from the keeper's output, so a debuggee whose endpoint line has left
  the keeper's output ring can no longer be re-attached (a small per-keeper note would fix it).
  Reusing a debug terminal: with `automationProfile` = `darkpyonix term run`, VS Code may still
  type a *non-routed* debug launch into a busy `term run` debug terminal (the program runs in the
  keeper, so `hasChildProcesses` may say idle). The debuggee's interactive login shell sources the
  user's rc files (as runInTerminal's shell does) and may print to the terminal before the program.
  The re-attach offer cannot tell a debuggee being re-attached from another window right now from
  an orphaned one (both are "not attached here"); the user may get an offer for a debuggee
  another device is debugging (what a second simultaneous attach does is adapter-specific and untested).
- A VS Code tab and ember node are separate keeper clients. ember node's control and size policy
  (FR-P4) covers the node's own clients only: a VS Code tab on the same keeper types and resizes it
  directly and does not see a "controlled by" banner.
- On Windows only profile terminals are persistent in VS Code: tasks get no `automationProfile`
  and debuggees are not routed into keepers.
- VS Code cannot render an extension terminal at a fixed size: a passive viewer whose viewport is
  smaller than the PTY sees wrapped lines instead of a scaled view (the Ember editor can scale).
- `NFR-P1` idle-session memory and attach-to-snapshot latency were measured on loopback with the
  node's own PTY (§1, Memory), not with keepers; two-machine LAN attach latency is not measured yet.
