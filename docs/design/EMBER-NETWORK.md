# The network driver: injecting `ember-network` into the units (`FR-D2`)

Status: **design, for review; no code** (#1172). Basis: INTENT D58, SPEC `FR-D1`, `FR-D2`,
`FR-X9`, `FR-N1` to `FR-N9`. Read against develop on 2026-12-23; nothing was built or run. The
crate, its modules and the node's work wire exist. What is missing is the injection: each unit
still starts its own network. Where file transfer sits is the owner's decision (section 6).

## 1. What exists

`drivers/ember-network` is one crate with one module per concern (D58, owner 2026-11-29).

| Module | What it holds | D58 layer |
|---|---|---|
| `transport` | `Transport`, `Connection`, `BiStream`, `PathState`; the letify-link backend; the in-memory `MemNetwork`; `SecretKey`, `PeerId`, `PeerGate`; `Dialer`; HTTP over a stream (feature `http`) | transport, security, session |
| `hub` | the darkpyonix.dev client: registration, revocation watch, device list, relay and directory discovery | security (who is trusted), and where to find a peer |
| `work` | the `ember-work` protobuf messages and their framing | application, server to node |
| `node_proto` | the key store, the enrolment seal, value types both units use | security, application |
| `editor_config` | the editor settings both units read | application |
| `transfer` | names, limits, receive mode, state, file writing, and an offer protocol of its own | application (section 6) |

The node serves no HTTP. It accepts one service, `ember-work` (`FR-X9h`). The client reaches the
server's API as HTTP over a transport stream, service `ember-server` (`FR-N9`).

## 2. What is missing

Each unit loads a key, reads the environment, asks the hub, builds a `TransportConfig`, binds a
`Transport` and makes a `Dialer` or a gate, in its own code and its own order:

| Unit | Where |
|---|---|
| ember-server | `src/main.rs` (key, hub, resolve token, discovery, bind, hub watch), `src/transport.rs` (`config_with_hub`, `bind`, `ServerTransport`) |
| ember-node | `src/transport.rs` (`bind`, allow-list), `src/hub.rs` (`hub_in_use`, `discovered_transport_config`) |
| ember-client | `src/app/device_link.rs` (`load_key`, `transport_config`, `DeviceLink::bind`) |

Three things follow:

- The same rule is written more than once. "Use the hub when registered or when named explicitly"
  is in the server's `main.rs`, its `config_with_hub` and the node's `hub_in_use`.
- They drift apart. `FR-S13` puts device keys in the OS key store too. The server and the node do
  that (`keystore::load_transport_key`); the client's `load_key` reads a file only.
- A unit's start-up cannot run on the in-memory network, because it binds letify itself. Tests
  build the parts around it instead, so the start-up path is the untested one.

## 3. What a unit is given

The driver gets one type, `Network`: a running network with an identity. The binary builds it and
hands it to the unit. A unit's library code never builds one.

```rust
// drivers/ember-network/src/network.rs (sketch; names are proposals)
#[derive(Clone)]
pub struct Network { /* transport, dialer, gate, hub enrolment */ }

pub struct NetworkConfig {
    pub key: KeySource,                  // key store with a file fallback, or a given key
    pub listen: Option<SocketAddr>,
    pub relay: RelayChoice,              // the relay order and the main server's relay role
    pub hub: Option<HubEnrolment>,       // hub address and registration store
}

impl Network {
    /// Production: loads the key, asks the hub, binds.
    pub async fn start(config: NetworkConfig) -> Result<Network, NetworkError>;
    /// Tests: a peer of an in-memory network.
    pub fn in_memory(net: &MemNetwork) -> Network;

    pub fn peer_id(&self) -> PeerId;
    pub fn gate(&self) -> &PeerGate;     // allow, revoke; fed by the unit
    pub fn listen(&self, service: &str) -> Result<Listener, NetworkError>; // admitted peers only
    pub async fn open(&self, peer: &PeerAddr, service: &str) -> Result<BiStream, NetworkError>;
    pub fn status(&self) -> watch::Receiver<NetworkStatus>; // online, relayed or direct, revoked
}
```

- **The gate is not optional.** `listen` returns admitted connections only. Today a unit can take
  a listener from `Transport` and forget the gate.
- **The unit keeps its own data.** The server's `devices` table, the node's `allowed-peers` file
  and the registration store stay in the units. They feed `gate()` and `HubEnrolment`.
- **It is a concrete type.** The backend is chosen inside it, as `Transport` does today, so no
  unit type carries a backend parameter.
- **Environment variables are read in the binaries**, which fill `NetworkConfig`. Their names and
  meanings do not change.
- **One process, two units.** On one machine the server binary also composes the local node
  (D58 "(나)"). That work is handed over in memory and crosses no network, so the local node
  needs no second `Network`.

What each unit does with it:

| Unit | Listens on | Opens |
|---|---|---|
| ember-server | `ember-server`, for devices | `ember-work`, to each enrolled node |
| ember-node | `ember-work`, for its servers | nothing |
| ember-client | nothing | `ember-server` |

## 4. What stays as it is

- **The modules.** They are not split into five layer modules. letify-link already does
  transport, security and session as one, and moving files would change no rule a check can hold.
- **The client API over HTTP on a stream.** D58 removes HTTP from the node only.
- **The device scope check** (`FR-N8`). It is decided per route, which only the server knows.
- **The loopback gateway** (`ember-client/src/gateway`). It serves a webview, which cannot use the
  network directly. It opens its relay stream through the client's API.
- **`FR-N5`.** letify-link is named only under `src/transport/`.

## 5. Checks (`FR-D2` (1) and (2))

1. `check-transport-isolation.sh` also fails when a unit's `src/` names `Transport::bind` or
   `TransportConfig`. Only a unit's binary entry may name `Network::start`.
2. Each unit has a start-up test on `Network::in_memory`: the server and a node exchange one unit
   of work, and a client makes one API call. A peer the gate does not admit is refused in both.
3. `--self-test` plants one violation of each kind, as the check does today.

## 6. Open: where file transfer sits (`FR-D2` (3))

The owner decides this, and the answer goes into INTENT before any transfer code moves.

**Today.** The shared rules are already in the driver: safe names, limits, receive modes, the
writer that resumes and checks hashes (`src/transfer/`). Each receiving unit has its own manager
on top (`ember-server/src/transfers.rs`, `ember-node/src/transfers.rs`): the pending list, who
may accept, the folder and the history. A file for a computer goes from the client to the server,
and the server forwards it as transfer work (`FR-X9d`, `FR-F14`). The driver also holds an offer
protocol of its own (`transfer::session`, service `ember-transfer/1`) that no unit uses.

| Option | For | Against |
|---|---|---|
| **A.** In the network driver; each unit supplies the folder and decides who may accept | One implementation of the rules that protect files; closest to today | The network driver also knows about files |
| **B.** In the units; the driver only carries bytes | The driver is purely a network | Server and node each carry a copy of the same safety rules, because units share no code (`FR-D1`) |
| **C.** A third driver for transfer | Network and files are cleanly apart | D58 names two drivers, so the structure changes; one more crate |

**Recommendation: A.** The safety rules must not exist twice, and A needs the smallest change.

Whichever is chosen, `transfer::session` and `ember-transfer/1` need an answer: either the
direct device-to-device path of `FR-F6` is built on them, or they are deleted as unused code.

## 7. Steps

Each step is one PR that deletes the code it replaces (AGENTS.md "No legacy or interim code").

| # | What | Proof |
|---|---|---|
| 1 | SPEC: `FR-D2` names `Network`, the gate rule and the checks of section 5 | document checks |
| 2 | `Network` in the driver, with the hub and relay rules moved out of the units, and ember-node on it. `ember-node/src/transport.rs` keeps the allow-list; `hub.rs` keeps its commands | the node's start-up test in memory; the existing `fr_n*` and `fr_x9*` tests |
| 3 | ember-server on it. The network block of `main.rs`, `config_with_hub`, `bind` and `ServerTransport` go | the server's start-up test; `fr_n7_*`, `fr_n9_*` |
| 4 | ember-client on it. `DeviceLink::bind` goes; the device key moves into the key store by the migration `FR-S13` already defines | `fr_n9_*`; `fr_s13_*` for the client |
| 5 | The widened check | its `--self-test` |
| 6 | File transfer, after the owner's answer | the `fr_f*` tests |

Steps 2 to 4 change no wire. Step 4 changes where a device's key rests, so a failed migration
would make the server see a new device. Its test covers a present, a missing and an unreadable
file, and a refused key store.

## 8. Question for review

Does the leader agree that the modules stay as they are (section 4), with D58's layers read as
responsibilities rather than folders?
