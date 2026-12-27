# Node work protocol (FR-X9)

Status: design, not built (#1171). *[user, 2026-11-27, INTENT D58]* The server sends work to the
node and the node exposes no resource over HTTP. Everything below that D58 does not say is
*[provisional]* until the owner reviews it.

## What changes

Today ember-node serves an axum HTTP/WebSocket router (`ember/node/src/api.rs`, about 60
routes) over TCP and over the transport service `ember-node`, one HTTP/1.1 connection per
stream. ember-server calls it through `NodeClient`. Whoever holds the node's bearer token can
read and change any allowed file, start any process and use the network through the node.

With this protocol the node takes units of work from the server it is enrolled to. It never
listens for HTTP. Each unit of work is one message of a closed set. The node checks it and
carries it out, then returns results or a stream of events. A kind of work that is not in the
schema is refused.

## Layers

| Layer | What | Where |
|---|---|---|
| Transport, security, session | letify connection between two peer ids, encrypted and authenticated | `ember-transport` today, `drivers/ember-network` later (FR-D2) |
| Admission | the node accepts a connection only from a server peer on its allow-list (FR-N3), which enrolment writes (FR-C2) | node, at accept |
| Work | one bidirectional stream per unit of work, carrying length-delimited protobuf frames | this document |

The transport service name is `ember-work`. The server dials the node by peer id, as it does
today for `ember-node`. A connection carries any number of streams. Opening a stream is
cheap, so each unit of work gets one, and closing the stream ends it.

## Framing

A frame is an unsigned LEB128 varint giving the length in bytes, then a body of that length:
a protobuf message (the protobuf "length-delimited" stream form), compressed or not as the
framing policy below says. The largest frame is 1 MiB; a byte payload (output, input, file
data) is cut into chunks of about 48 KiB, so one chunk fits one letify-link data frame (48 KiB
of payload, sealed into one record). A frame longer than
the limit, or one that does not decode, ends the stream with `Refused { code: BAD_FRAME }`.

On each stream:

1. The server sends one `Work` frame. Its `oneof kind` names the unit of work and carries its
   arguments.
2. The node answers with `Output` frames. A unary kind gets exactly one `Output`: its result
   or `Refused`. A streaming kind gets events, and its last frame is a terminal event (`Exit`,
   `Error`) or `Refused`.
3. For a streaming kind the server may send `Input` frames after the `Work` frame (stdin,
   resize, kill, control). An `Input` that does not belong to the stream's kind is refused.
4. Either side finishing its send half means it sends nothing more. The node finishes after
   the last frame. Only an explicit `Cancel` input cancels. If the stream is lost without it,
   a terminal attach detaches, and an exec is detached and kept for 10 minutes so a new
   stream with the same work id can re-attach (FR-X9c).

### Git work (FR-X9k)

The start frame names one Git operation and its repository. The request arguments and result are
encoded as protobuf values and sent in Git chunks, each below the byte payload limit. Signed and
unsigned integers have separate representations, which keeps GitHub IDs exact. The receiver reads
through the last request chunk before starting Git. It keeps the complete result under the work ID
and frames it for each reply. Application failures carry a Git failure code and message. The server
translates those to the public project API's JSON and status.

### Job and event work (FR-X9m)

Replaces `/jobs`, `/jobs/{id}`, `/jobs/{id}/kill` and the `/events` WebSocket. `JobStart`,
`JobList`, `JobGet`, `JobKill` and `JobRemove` are unary and kept by work id like other unary
work, so a `JobStart` sent again starts one job. A job belongs to the node: the stream that
started it may end at once. `NodeEvents { after }` streams the node's event log: the events
after `after` it still holds, then each new one (`job_started`, `job_finished` with the output
tail, `term_started`, `term_finished`). It takes only `Cancel`, is not kept by work id, and a
subscriber that falls behind the history has its stream ended, so it subscribes again from the
last `seq` it received.

## Framing policy and stability (FR-X9c to FR-X9g)

*[user, 2026-11-29, INTENT D58]* The wire is chosen by transfer efficiency and link stability
first. The measurements behind this section are in the D58 schema analysis (probe
`probe/schema-traffic`, CI run 46226863431).

- **Fixed cost per message.** Each frame becomes one letify record (41 bytes: frame header 13,
  record header 12, Noise tag 16) and at least one TCP/IP segment (about 52 bytes). Sending
  fewer frames saves more than any format could: the format difference between protobuf and
  postcard is 3 bytes a terminal message, the transport's fixed cost 93.
- **Compression.** Negotiated through `Describe` and `Work`. Small-message kinds use one zstd
  stream per work stream, flushed every frame. Byte chunks are compressed one by one and go
  raw, with a flag, when that does not make them smaller, so a chunk stays independent for
  resumption.
- **Merging and rate limits.** Terminal output merges only while busy, for at most 20 ms;
  progress goes at most 5 times a second.
- **Priority.** Bulk kinds open bulk streams, interactive kinds interactive streams. letify
  schedules retransmissions, then control, then interactive, then bulk, and caps bulk in
  flight at about two bandwidth-delay products.
- **What letify already guarantees.** Within a session: ordered, reliable delivery across
  paths, retransmission, per-record authentication, flow control, and resumption on a new
  path within the resume window (1 hour for node sessions). The work layer adds no per-chunk
  checksum, heartbeat or per-chunk acknowledgement.
- **What the work layer adds.** For what outlives a session (the resume window passing, a
  restart): work ids that make a resent `Work` run once (FR-X9c), transfers resumed from a
  committed offset and checked by a whole-file hash (FR-X9d), and terminal output offsets with
  re-attach (FR-X9e).
- **One stream per unit of work.** letify orders frames across the whole session, so a gap
  delays every stream until it is filled, whatever we do. Multiplexing units on one stream
  would add our own head-of-line blocking and lose per-unit flow control and priority.

## Schema

The schema is `drivers/ember-network/proto/work.proto`, package `ember.work.v1`, compiled with
`prost`. `protox` parses the `.proto` in Rust, so building needs no `protoc` binary. The module
`ember_network::work` (feature `work`) holds the generated types and the framing codec. It
lives in the network driver because FR-X9 has the schema reach both units through the driver,
not through a unit's crate. Neither ember-node nor ember-server owns it.

Rules for changing the schema:

- A field number is never reused or renumbered. A removed field's number is `reserved`.
- A new kind of work is a new `oneof` member. An old node decodes it as `kind` unset and
  refuses it with `UNKNOWN_KIND`, which is FR-X9 criterion 3.
- A change an old peer would misread goes in a new package (`ember.work.v2`). `Describe`
  says which versions a node speaks.

### Envelope

```proto
message Work {
  oneof kind {
    Describe describe = 1;
    ExecStart exec = 10;
    TermCreate term_create = 20;
    TermList term_list = 21;
    TermGet term_get = 22;
    TermSnapshotGet term_snapshot = 23;
    TermAttach term_attach = 24;
    TermControl term_control = 25;
    TermKill term_kill = 26;
  }
  WorkContext context = 2;   // work id, agent, session, deadline (FR-X9c)
  Encoding encoding = 3;     // encoding of the frames after this one (FR-X9f)
}

message Input {
  oneof kind {
    ExecInput exec = 10;
    TermInput term = 24;
  }
}

message Output {
  oneof kind {
    Refused refused = 1;
    NodeDescription description = 2;
    ExecEvent exec = 10;
    TermCreated term_created = 20;
    TermInfoList term_list = 21;
    TermInfo term = 22;
    TermSnapshot term_snapshot = 23;
    TermEvent term_event = 24;
    Done done = 25;
  }
}

message Refused {
  RefusalCode code = 1;
  string message = 2;
  // For a failed file operation: the portable errno name (ENOENT, EACCES, ...).
  string errno = 3;
}
```

`RefusalCode` replaces `ErrorCode` in `ember/node/src/proto.rs`, keeping its members (not found,
forbidden path, conflict, timeout, too large and the rest) and adding `UNKNOWN_KIND`,
`BAD_FRAME`, `WRONG_INPUT` and `UNSUPPORTED_VERSION`. HTTP status codes are gone; the code is
the whole answer.

`Describe` returns `NodeDescription { versions, kinds, node_version, os, arch }`. `kinds` lists
the node kinds of FR-X10 (`COMMON_AGENT`, `COMPUTER_USE`, `MOBILE_USE`, `BROWSER_USE`). The
server sends `Describe` on the first stream of each connection and sends a kind of work only to
a node that announced it, which is FR-X10 criterion 1.

`Describe { environment: true }` also fills `NodeDescription.environment` (`NodeEnvironment`: OS
release, kernel, host name, user, home, shell, roots and the toolchains on the node's `PATH`),
the description of the computer the server gives the agent (FR-X3, FR-S7, FR-X9n). It replaces
`GET /env`. The negotiating `Describe` leaves it unset, because probing the toolchains takes
time; the server asks for it on each computer probe and switch and never keeps it.

### Exec (first group)

Replaces `GET /exec` (WebSocket). The messages carry what `ExecRequest`, `ExecInput` and
`ExecEvent` carry today, with the base64 strings replaced by `bytes`.

```proto
message ExecStart {
  oneof program { Argv argv = 1; string shell = 2; }
  string cwd = 3;
  map<string, string> env = 4;
  bool env_clear = 5;
  PtySize pty = 6;          // unset: pipes
}
message ExecInput {
  oneof kind { bytes stdin = 1; Empty close_stdin = 2; PtySize resize = 3; int32 kill = 4; }
}
message ExecEvent {
  oneof kind {
    uint32 started = 1;     // pid
    bytes stdout = 2;
    bytes stderr = 3;
    ExitStatus exit = 4;    // last
    string error = 5;       // last
  }
}
```

### Terminals (first group)

Replaced `/terms`, `/terms/{id}` and `/terms/{id}/{snapshot,attach,control,kill}`, which are gone
(`FR-X9b`). `TermCreate`, `TermList`, `TermGet`, `TermSnapshotGet`, `TermControl`, `TermKill` and
`TermRemove` are unary; `TermRemove` answers `Done`, or `CONFLICT` while the session runs. `TermAttach`
streams: it carries what `TermHello` carries, its inputs are `TermInput` (input, resize, take
or release control, kill, detach) and its events are `TermEvent` (attached, snapshot, output,
resized, control, refused, clients, title, exit, error). The messages are in
`drivers/ember-network/proto/work.proto`; `TermOrigin` and `TermState` are enums.

### Files (FR-X9j)

Replaces `/fs/*`. `FsStat`, `FsLstat`, `FsList`, `FsReadlink`, `FsMkdir`,
`FsRemove`, `FsRename`, `FsSymlink`, `FsSetattr`, `FsGlob` and `FsGrep` are unary. `FsRead`
answers a `FileReadHead` (size, modification time and inode of the file read, so a caller that reads a
file in ranges can tell that it changed) and then `FileChunk` frames with exactly the bytes it names. `FsWrite`
and `FsPwrite` name their size and take the bytes as `FileChunk` inputs; the node acts once all
of them arrived. The three data kinds open bulk streams and compress chunk by chunk. A refused
file operation carries the portable `errno`, and a failed `FsWrite` precondition is
`PRECONDITION_FAILED` with `actual_sha256`. The server's own computer takes the same work as values,
handed over in memory (SPEC `FR-D1`). `FsWatch` streams one watched path: `watching`, then `changes` and
`overflow` events, until the server cancels or drops the stream.

## Calls from the node (FR-X8)

*[user, 2026-11-29 and 2026-11-30; #1170]* A CLI registered on the server (FR-S14) runs on the
server, with its I/O relayed to the node's terminal, in the session's project folder. It is the
one kind of work the node opens.

- The server puts the registered command names and the project folder in the work that starts
  a process: `ExecStart.server_clis` and `TermCreate.server_clis` (`ServerClis`). It records that
  work's id, for that node, with the session the work serves (or the project, for a terminal of
  no session) and the project folder.
- For that work the node makes a directory of shims, one link per name to its
  `ember-server-cli` binary, and puts it in front of the process's `PATH`.
  *[leader decision, 2026-12-11]* It binds one socket for that
  work alone (a Unix domain socket of mode 0600, owner-only, in the per-user socket directory of
  `FR-D3a`, because a state folder can be longer than a socket path may be; on Windows a named pipe per work of
  a random name whose ACL lets in the node's user alone (owner-only) and that refuses remote
  clients) and sets only `EMBER_SERVER_CLI_SOCKET` to it. The
  socket a call arrives on names the work; no token variable exists, because the terminal keeper
  drops every variable named like a secret (FR-P9). The socket is closed and removed,
  and the folder with it, when the work ends (release).
- A shim connects to that socket and sends a `Work { server_cli: ServerCliCall }`.
  The node puts the socket's work id in `ServerCliCall.origin`, whatever the shim sent, sets
  `project_cwd` to the shim's directory relative to the project folder (refusing a call from
  outside it with `FORBIDDEN_PATH`), and opens a stream on the `ember-work` connection the server
  dialed. It relays the frames as they are, both
  legs with encoding `ENCODING_NONE`.
- On that stream the roles turn around: the node sends the `Work` and `Input` frames
  (`ExecInput`: stdin, close stdin, resize, kill; or `Cancel`), the server sends `Output` frames
  (`ExecEvent`, or one `Refused`). A node sent `server_cli` work refuses it with
  `WRONG_DIRECTION`; so does the server for any other kind on a stream a node opened.
- The server takes the session, project and agent from its own record of the origin, never from
  the node, and applies the CLI's Tools access when the call is made: `ACCESS_DENIED` for deny or
  a denied ask, `UNKNOWN_ORIGIN` for work it did not send to that node, `NOT_FOUND` for a name no
  longer registered. Ask with a session raises the session's approval; ask with no session sends
  `ServerCliAsk`, the shim asks the person on its terminal and the node relays the
  `ServerCliAnswer`. Then the server opens the project folder through its project mount (the
  node's folder served over the node's file work, at the same path on macOS and Linux and in a
  directory of the mount's own on Windows; `NO_PROJECT_FILES` when it cannot), runs its own binary in `project_cwd` there under a PTY of the caller's size (or with
  pipes) and streams events as for an exec. `Cancel`, or a lost stream, kills the process group.
  When the shim goes away the node sends `Cancel`.

The code: `ember-units/ember-server/src/api/tools/server_cli.rs` (`ServerClis`, `CallOrigins`) and
`ember-units/ember-node/src/server_cli.rs` (`ServerCliShims`, `opener`). The shim itself is
`drivers/ember-network/src/work/server_cli.rs`, because the server and the node each install it and
neither names the other (`FR-D1`); each has its `src/bin/ember-server-cli.rs`. The work client and the work receiver of the exec and terminal
group call them: the server's client accepts the streams a node opens on its work connection and
passes them to `ServerClis::serve`; the node's receiver prepares and releases the shims around each
exec and terminal, each with its own socket.

## Moving callers

The node serves both the HTTP router and `ember-work` while callers move, one group per pull
request. Each group's HTTP routes are removed in the pull request that moves its last caller.

1. Exec and terminals: `computers/terms.rs` (moved, the node's `/terms` routes are removed), the
   `ember-exec` shim and its loopback bridge, the ACP adapter's terminal calls.
2. The server-owned Codex executor endpoint translates process and filesystem requests into exec and file work. The node does not run Codex (#1196).
3. Files and file watching (`FR-X9j`: the `Fs*` kinds, `FileChunk` data on bulk streams, `FsWatch`).
4. Git, including the `gh` routes.
5. Transfers, metrics (done: `MetricsGet`, FR-X7), ports, jobs and node events (done: `FR-X9m`), egress, the editor and OSE
   routes, health and environment (environment done: `Describe { environment: true }`, FR-X9n;
   health done: the server's probe is a fresh `Describe`, whose `NodeDescription` carries
   `os_name` and `os_version`, FR-X10a).
6. The router, the TCP listener, `local.json` and the axum and hyper dependencies leave
   ember-node (done, 2026-12-04: with them go the `ember-node` transport service, the node
   client and its token, and the local node's loopback listener in ember-server; FR-X9h,
   FR-W4). The repository check of FR-X9 criterion 1 is added
   (`fr_x9_node_depends_on_no_http_server_framework`).

Local terminal clients do not need the node's HTTP: a local user's terminals are core terminal
keepers, which `darkpyonix term` and the VS Code extension reach directly (`FR-P9`). How other
local programs reach the node without a node HTTP listener is open; the candidates are going
through ember-server like every other client (FR-D1), or a work stream over a local socket that
only the node's user can open.
