# The network driver: `drivers/ember-network` (FR-D2)

Status: **design, for review; no code.** Tracked in #1172. Basis: INTENT D58, SPEC `FR-D1`,
`FR-D2`, `FR-X9`, and the network rows `FR-N1` to `FR-N9.1`, `FR-F6`, `FR-F13`, `FR-F14`. Read
against develop `aa3c2817` (after #1164 removed iroh). One question is the owner's (section 6);
the rest is a proposal the Ember teammate and the leader can change.

## 1. What and why

D58 makes the network a driver. Every unit (ember-client, ember-server, ember-node) is given
the same network, built in one place, and no unit builds its own. Today the network is four crates in
`ember/` that the units link directly and partly re-implement:

| Today | What it does | Linked by |
|---|---|---|
| `ember/transport` | `Transport`, `Connection`, `BiStream`, path state, `PeerGate`, `Dialer`, the letify-link backend (punching, relay, pkarr directory), `MemNetwork`, and with feature `http` an axum router served over streams | app, client, server, node, hub, transfer |
| `ember/hub` | the darkpyonix.dev hub client: device links, registration, revocation watch, device list | app, server, node |
| `ember/transfer` | device-to-device file offers (JSON frames over a stream); chunks not built | server, node |
| `ember/gateway` | a loopback TCP listener that joins a webview's connection to the server's OSE relay WebSocket | app |

Beside those crates, each unit wraps the network itself. `server/src/transport.rs` serves the
API on service `ember-server` and dials nodes. `node/src/transport.rs` serves the node's HTTP
router on service `ember-node`. `node/src/hub.rs` holds registration, revocation and allowed
servers. The app joins a server as a device (`FR-N9`). Each of them repeats key loading, allow-lists,
relay configuration and hub discovery.

The driver gathers that into one place with layers, so that:

- every unit is on the same authenticated, encrypted path, configured the same way;
- a unit's tests swap the whole network for an in-memory one (`MemNetwork` today);
- the node stops serving HTTP (`FR-X9`) without each unit learning a new wire separately;
- a backend change (letify-link today) touches one layer.

## 2. Layers

OSI-like, as D58 asks: five layers, each depending only on the one below it. letify-link covers the
bottom three. The two above are Ember's.

```
units:  ember-client          ember-server            ember-node
           │                      │                       │
           └──────────── Network (injected handle) ───────┘
                                  │
 5 application   client-api · node-work · transfer* · loopback relay      (protocols)
 4 presentation  schema (message types, framing, versions)
 3 session       services, dialer, reconnection, path changes, per-peer scope
 2 security      identity, allow-lists, revocation, hub enrolment
 1 transport     letify-link backend (Noise, punching, relay, directory) · mem backend
```

`*` where transfer sits is the open question (section 6).

### 2.1 Transport

What it is: reaching a peer by its key and carrying byte streams to it.

- `Transport` (bind, connect, listen, close), `Connection` (`open_bi`, `open_bi_bulk`,
  `accept_bi`, `path_state`, `watch_path`, `closed`), `BiStream`, `PathState`, `CloseReason`,
  `PowerState`.
- The letify-link backend from `ember/transport/src/letify/`: punching, the relay role on the
  main server (`FR-N2`), the pkarr address directory, the signal worker, relay URLs.
- `MemNetwork`, the in-memory backend.
- **The only place that names letify-link** (`FR-N5`). Its public API names no backend type, as today.

letify-link also does the cryptographic handshake (Noise) and keeps the session alive. This
design does not split letify-link. Layers 2 and 3 are Ember's policy on top of what letify-link already does.

### 2.2 Security

What it is: who a peer is, and whether it may talk to us.

- `SecretKey`, `PeerId`, canonical identity parsing (`FR-N6`), key files (`load_or_generate`,
  mode 0600). The OS keystore comes later with `FR-S13`.
- `PeerGate`: allow-lists, revocation, and attaching both to letify-link's `PeerPolicy` and
  `Relay` (`FR-N3`, `FR-N7`).
- **Enrolment and trust from the hub**: `ember/hub` moves here whole. A device link, the
  registration file, the revocation long-poll and the account's device list are all "who is
  allowed". Its HTTP calls to darkpyonix.dev are this layer's own business. They do not go through the
  session layer, because the hub is not a peer. The directory half of the hub (pkarr) stays in
  layer 1, where it already is.
- The node's "allowed servers" (`EMBER_NODE_ALLOWED_PEERS`, `<state>/allowed-peers`, the hub
  opt-in) and the server's `devices` table become two sources feeding one `PeerGate`. The node
  and the server stop writing that glue themselves.

### 2.3 Session

What it is: a conversation with one admitted peer for one service, and keeping it going.

- Named services (`ember-server`, `ember-node`, `ember-transfer/1` today) and versioned service
  names, so two versions can be served at once during an upgrade.
- `Dialer`: one cached connection per (peer, service), many streams over it. Today it is in
  `ember/transport`.
- Reconnection, path changes (direct to relayed and back), power state, and closing on
  revocation, reported to the unit as session events rather than raw connection errors.
- **Scope per session** (`FR-N8`): `full`, `read_only` or `chat_only`, fixed when the session
  opens. Today the server's transport door checks scope per HTTP route family. In the driver the
  application protocol asks the session for its scope, so the check is the same on every
  protocol, HTTP or not.
- `whoami` (`FR-N8a`) answers from the session: door, peer id, scope.

### 2.4 Presentation

What it is: the shape of a message on a stream.

- The schema of `FR-X9`: every message is a type in one schema with a kind, a version and a
  request id. Unknown kinds are refused with a typed error (`FR-X9` (3)).
- Framing: a length-prefixed frame with a ceiling checked before allocation. `ember/transfer`'s
  `wire.rs` does this already with JSON; that frame format becomes the presentation layer's
  only framing, and JSON goes.
- The schema format is `FR-X9`'s choice ("protobuf or the like"). This design assumes protobuf
  through `prost`, with the `.proto` files in the driver, because both units must build the
  same types without depending on each other (`FR-D1`). The schema's owner can change that
  without changing the layering.

### 2.5 Application

What it is: Ember's protocols, each a small module that a unit uses through the `Network` handle.

| Protocol | Between | Today | In the driver |
|---|---|---|---|
| **node-work** | server → node | node HTTP routes over transport streams (`ember/transport` `http`, `node/src/transport.rs`) | work messages of `FR-X9`: tool action, terminal, git operation, file transfer; results and stream data back. The node binds no HTTP (`FR-X9` (1)). |
| **client-api** | client → server | the server's HTTP API over service `ember-server` (`FR-N1`, `FR-N9`) | unchanged for now: HTTP/1.1 over a session stream. D58 rules out HTTP only on the node. Whether the client API also moves to the schema is a later decision (section 7, question 2). |
| **transfer** | device ↔ device | `ember/transfer` (offers only), node `/transfers` routes, server relay `/api/computers/{id}/transfers` (`FR-F13`, `FR-F14`) | section 6 |
| **loopback relay** | webview → server | `ember/gateway`: loopback TCP joined to a relay WebSocket dialled with the server token | the same joining over a session stream, so the relay uses the device key, not the server token (section 5.3) |

The `http` feature of today's transport (an axum router over streams) becomes part of
client-api, and only the server and the client use it. A check fails if the node links it.

## 3. What a unit is given

One handle, built by the unit's start-up code and passed down. Nothing below it is named by the
unit.

```rust
// drivers/ember-network (sketch; names are proposals)
pub struct Network { /* transport, gate, sessions, hub enrolment */ }

impl Network {
    /// The production network: letify-link, the key file, relays and hub from config.
    pub async fn start(config: NetworkConfig) -> Result<Network, NetworkError>;
    /// An in-memory network for tests; every handle made from one `MemNetwork` can reach the others.
    pub fn memory(net: &MemNetwork) -> Network;

    pub fn identity(&self) -> PeerId;
    pub fn trust(&self) -> &Trust;            // allow-lists, revocation, hub enrolment (layer 2)

    pub fn serve<P: Protocol>(&self, protocol: P) -> Result<Served<P>, NetworkError>;
    pub async fn open<P: Protocol>(&self, peer: PeerId) -> Result<P::Client, NetworkError>;
}

/// An application protocol: its service name and version, its message schema, its server and client halves.
pub trait Protocol { const SERVICE: &'static str; type Client; type Server; }
```

Each unit uses the protocols it needs:

- **ember-server**: serves client-api; opens node-work to each enrolled node; runs the relay role
  (layer 1) when it is the main server.
- **ember-node**: serves node-work for the servers it is enrolled to (`FR-X9` (4)); serves transfer
  (section 6).
- **ember-client**: opens client-api to its server; the loopback relay for the editor's webview;
  transfer.

The handle is a concrete type with the backend chosen inside it, not a generic parameter. A
unit's types do not carry the backend, the same reason `Transport` hides its backend today.

## 4. Isolation checks

- **FR-D2 (1)**, widening `FR-N5`: a unit's `Cargo.toml` names only `ember-network` (and the
  schema crate, if it is separate). It never names `letify-link`, the layer crates, `axum` for
  the network, or `reqwest` for the hub. This is a script in `scripts/tests/`, the same way the `FR-N5` check
  works today.
- **Layer order**: each layer crate depends only on the layers below it. The same script reads
  the driver's `Cargo.toml` files.
- **FR-X9 (1)**: the node's dependency tree has no HTTP server framework.
- **FR-D2 (2)**: every unit's test suite runs on `Network::memory`. A grep fails on a
  `Network::start` in a unit's tests that is not marked as a live test.

## 5. What moves where

### 5.1 Layout

`drivers/ember-network/` is a Cargo workspace of small crates, one per layer, plus the facade.
Today each Ember crate has its own lock. The driver gets one lock for all of its crates, so the
layers always build together.

```
drivers/ember-network/
  Cargo.toml                 workspace
  network/                   ember-network: the facade, Network, NetworkConfig, Protocol
  transport/                 layer 1 (from ember/transport, without gate, key, dialer, http)
  security/                  layer 2 (key, gate, from ember/transport; all of ember/hub)
  session/                   layer 3 (dialer, services, scope, session events)
  schema/                    layer 4 (frames, the FR-X9 messages)
  protocols/                 layer 5 (node-work, client-api, transfer per section 6, loopback relay)
```

Why separate crates and not modules: a crate boundary is what makes "no letify-link type above
layer 1" a compiler error rather than a review comment, the same reason `ember/transport` is
its own crate today.

### 5.2 From the units

| From | To |
|---|---|
| `server/src/transport.rs` (bind, key, relay role, dialer to nodes, door for clients) | `Network::start` (layers 1 to 3); the door's scope check moves to session scope; what is left is the server serving client-api |
| `node/src/transport.rs` (serving the HTTP router over streams) | node-work server; removed with the HTTP router (`FR-X9`) |
| `node/src/hub.rs` (registration, revocation, allowed servers) | layer 2 `Trust`; the `ember-node hub register` / `forget` commands stay in the node and call it |
| the server's `devices` allow-list wiring | a `Trust` source |
| `NODE_SERVICE`, `SERVER_SERVICE`, `transfer::SERVICE` | each protocol's `SERVICE` |
| the app's device join (`FR-N9`) and its key file | `Network::start` with the client's key path |

### 5.3 The gateway

The gateway exists because a webview page cannot carry the server token. Moved to the loopback
relay protocol, it joins the loopback connection to a session stream instead of a WebSocket
dialled with the server token. The device key then authenticates the relay (`FR-N7`), and the
server token leaves the client. Its per-launch cookie stays: any local process can reach the
loopback port. When the `webview` element of the window host (compose-multiplatform-core-extended #332)
lands, its custom scheme handler (`app://`) can answer the page from the session directly. Then
the loopback port is no longer needed, and the gateway can be retired then.

## 6. Where file transfer sits (open: the owner's decision)

`FR-D2` (3): the answer goes into INTENT before transfer moves. What transfer is, independent of where it
sits:

- the offer handshake (`ember/transfer` today: offer, accept, decline, cancel, names cleaning,
  receive mode, size limit, state machine);
- chunk streaming with resume across connection drops, path changes and restarts (`FR-F5`; not
  built);
- storage at the two ends only (`FR-F6`), in a per-device folder (`FR-F8`);
- prompts and progress, which belong to the client's UI (`FR-F3`, `FR-F4`).

The protocol (frames, offer, chunks, resume) is the same at every end. Storage and prompts
differ per end: a phone, a computer node, the client UI.

**Option A. In the driver, as an application protocol; storage and prompts injected.**
`protocols/transfer` holds the handshake, chunking and resume. A unit hands it a
`TransferStore` (where bytes go, free space, `FR-F16`) and a `TransferPolicy` (receive mode,
prompts, limits). The store can come from ember-platform (`FR-D3`).
- For: one implementation for client and node; resume reuses the session layer's path and
  reconnection events, which only the driver sees; node-work can name a transfer as a unit of
  work (`FR-X9` lists file transfer as work) while the bytes go on a bulk stream of the same
  session.
- Against: the network driver grows a feature with product behaviour (limits, modes). The line
  "protocol in the driver, policy in the unit" has to be kept.

**Option B. In the units; the driver gives a stream and nothing more.**
Each unit that sends or receives implements transfer on a raw session stream.
- For: the driver stays purely the network.
- Against: client and node both receive, so the protocol is written twice or shared. Shared code
  would need a home that is neither unit (`FR-D1`), and that home would be a driver anyway. Resume needs
  session events the unit would have to re-derive.

**Option C. A third driver, `drivers/ember-transfer`, above the network driver.**
Transfer is its own driver that depends on ember-network (sessions) and ember-platform (files).
- For: keeps ember-network to the layers, and keeps the file system out of it entirely; transfer
  can evolve on its own.
- Against: D58 names two drivers. A third is a change to D58's structure, and that is the
  owner's to make.

**Option D. Transfer as node work only; device to device through the server.**
A file to a computer is a node-work message. A file between client devices goes up to the server
and down.
- For: one protocol fewer.
- Against: it breaks `FR-F6` (bytes only at the two ends; the server is not in the path) and
  D24's AirDrop-like intent, and it costs the server's bandwidth.

**Recommendation: A.** It is the only option that keeps a single protocol implementation,
`FR-F6`, and the "two drivers" of D58 together. Its one risk (policy creeping into the driver) is
handled by the two injected traits and a check that `protocols/transfer` does not touch the
file system directly. C is the fallback if the owner prefers the network driver to know nothing
about files.

## 7. Questions besides section 6

1. **The schema format** of `FR-X9` (protobuf through `prost` assumed). This belongs to whoever owns the node protocol;
   the layering does not depend on it.
2. **Does the client API leave HTTP too?** D58 forbids HTTP on the node only. Keeping client-api
   as HTTP over a session for now is the smallest step; moving it to the schema later is a
   protocol swap inside layer 5.
3. **Crate names**: `ember-network` for the facade, `ember-network-<layer>` for the layers.

## 8. Migration, as small PRs

Each step builds and passes on its own. Steps 1 to 3 are moves with no behaviour change.

1. **Move** `ember/transport`, `ember/hub`, `ember/transfer` under `drivers/ember-network/`.
   Done by the units move, #1176 (D58 lane A1), with crate names unchanged. #1176 put
   `ember/gateway` in `ember-units/ember-client/gateway`. It joins the driver at step 8, when it
   becomes the loopback relay protocol. The paths in sections 1 and 5 are the ones before #1176.
2. **Facade** `ember-network` re-exporting what the units use today; switch every unit's
   dependency to it; add the section 4 checks (allow-list of names, layer order).
3. **Split** `ember-network-transport` into transport, security (key, gate, hub) and session
   (dialer, services), with no API change through the facade.
4. **`Network` handle**: `Network::start` and `Network::memory`. The server's and node's
   `transport.rs` and the node's `hub.rs` shrink to calls on it. Unit tests move to
   `Network::memory`.
5. **Session scope**: the `FR-N8` check moves from the server's route door to the session; `whoami`
   reads it.
6. **Schema and node-work** with `FR-X9`, together with the node rework. The node's HTTP router and the
   `http` feature on the node side go away in the same series.
7. **Transfer** per the owner's answer to section 6, then chunks and resume (`FR-F5`).
8. **Loopback relay** on a session stream; the server token leaves the client.

Steps 1 to 5 change no wire and no behaviour, so they can start before the owner answers
section 6 and before `FR-X9`'s schema is chosen.
