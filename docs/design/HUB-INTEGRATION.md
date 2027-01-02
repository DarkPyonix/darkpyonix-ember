# Hub integration: Ember on darkpyonix.dev (FR-N2)

Status: **implemented** (#50, #57); tests run in CI against `ember_network::hub::fake::FakeHub`, not yet
against the real hub. Hub paths are unversioned (`/config`, `/devices`, ...; `/v1/*` is `404`, core NFR-V1),
as in the vendored contract `drivers/ember-network/tests/fixtures/hub.openapi.yaml` (darkpyonix-core
`docs/api/hub.openapi.yaml` at `daa80b5`); `drivers/ember-network/tests/openapi_paths.rs` checks every path
the client uses against it. Planned: the default hub address off the root domain (#62, draft
PR #75). Contract: `darkpyonix-core` `docs/api/hub.openapi.yaml` and SPEC FR-H1, FR-H8–H11,
NFR-H2 as merged for review in darkpyonix-core PR #34 (branch `feat/m4-hub-ember-gaps`, base
`feat/m4-hub-workers`). Worker source `drivers/ember-network/worker/src/`.

> Update 2026-11-27 (#1163): the iroh backend is removed. The sections below that describe iroh's pkarr publisher, resolver and hub relay are history; the letify-link backend publishes and resolves its own signed records at the hub's `/pkarr` (`drivers/ember-network/src/transport/letify/pkarr.rs`).

> Update 2026-10-30 (`INTENT.md` D36): the relay rows below describe the iroh backend. With letify-link the main server is the relay and the hub keeps the directory and sign-in only; `relay_urls` then goes unused.

## What it does

| Need (SPEC) | How |
| ----------- | --- |
| A computer joins by signing in; no address or port entered (FR-N2) | Device link: `POST /device-links` → user code + verification URL → person approves (browser, or Ember as the account's main server for `computer` / `client` links) → device polls `POST /device-links/{id}/token` with an Ed25519 signature over `darkpyonix-hub/v2/link\n<link_id>\n<challenge>` → device token (`dpd_`, headers only) + resolve token (`dpr_`). A restarted device resumes with `GET /device-links/{id}`. |
| Address directory | The transport publishes its signed record to `PUT /pkarr/{z32 key}` and resolves peers with `GET /pkarr/{key}?token=<resolve token>` (a device token there is refused, NFR-H2). |
| Relay | `GET /config` `relay_urls`; fallback none: no relay is derived from the hub host since #229 (INTENT D36). On the letify backend the relay URL comes from the main server's device record, then `EMBER_RELAY_URL` overrides. |
| Add a computer without pasting a `PeerAddr` | `GET /devices` → pick → `POST /api/hub/devices/{endpoint_id}/computer {token}`; the computer row stores the bare peer id, resolved through the directory. |
| FR-N3 allow-list from the account | Opt-in sync: `hub` rows of the server's `devices` table = account devices (minus the server). |
| Revocation on the hub | `401 {code: device_removed}` (or a code-less `401` from a hub older than the codes) = removed; seen by a held `GET /devices?wait=25` (FR-H9) within the hub's ~2 s check when `/config` is served, else by `GET /me` every 60 s. Recorded, surfaced, token no longer used. `401 {code: invalid_credentials}` is not a revocation. |
| Leaving / rejoining | `forget` removes the device on the hub with its own token (`DELETE /devices/{own id}`). A removed key rejoins after the owner re-admits it (`POST /devices/{id}/readmit`, session, 15 min) and approves its new link in the browser (FR-H11). |
| What a device runs | `PATCH /devices/{own id} {app: {kind, version, services}}` after registering and at start: `ember-server` / `ember-node` (FR-H10). |

## Design choice: iroh's pkarr publisher/resolver, behind the transport's own type

The hub's `/pkarr` **is** iroh's pkarr relay protocol (the spec says the stock `PkarrPublisher` and
`PkarrResolver` work against it). So the directory is not a custom `AddressDirectory`; it is
`ember_network::transport::HubDirectory { pkarr_url, token, publish_direct }` (plain data in
`TransportConfig::hub`), which the iroh backend turns into iroh's `PkarrPublisher` plus a
`PkarrResolver` whose URL carries the token.

Why not a `HubDirectory: AddressDirectory` outside the transport:

- **Signing.** `PUT /pkarr` needs a pkarr `SignedPacket` (BEP 44 signature over a DNS packet with
  `_iroh` TXT records). `AddressDirectory::publish(&PeerAddr)` has no key and no packet encoder;
  re-implementing iroh-dns's encoding outside the transport would duplicate iroh internals and
  break FR-N5 in spirit.
- **End-to-end verification.** iroh's resolver verifies the packet against the peer's key, so the
  hub cannot redirect a peer. A JSON resolver (`/devices/{id}/addresses`) would trust the hub.
- **Republish, TTL, backoff** come with iroh's publisher.
- **FR-N5 holds:** no iroh type leaves `drivers/ember-network/src/transport/`; the hub crate, server and node only see
  `HubDirectory`, `Transport::enable_hub`, `Transport::set_directory_token`, `Transport::set_relays`.

The `AddressDirectory` slot stays (tests, `MemoryDirectory`). The in-memory backend ignores
`HubDirectory` (it resolves by id already).

Runtime switching: the server and the node can register while running.
`Transport::enable_hub` adds the publisher and resolver to the running endpoint (iroh's
`AddressLookupServices::add` replays the last address data to a new service), and
`Transport::set_relays` swaps the relay map (`Endpoint::insert_relay` / `remove_relay`).
`set_directory_token(None)` disables resolving after a revocation.

`publish_direct` is on: the hub shows a record only to devices of the same account, and direct
addresses let peers skip the relay. Turning it off keeps IP addresses away from the hub.

## Hub additions used (PR #34)

**Discovery (FR-H8).** `HubConfig::discover()` asks `GET /config` (public, cacheable 5
minutes; 5 s timeout):
`{hub_version, relay_urls, pkarr_url, link_url}`. There is no `api_version`: the API only grows
(core INTENT D16) and Ember looks for the fields it needs.

- `relay_urls` (legacy iroh hubs) replace the absent relay (all go to the transport as
  `RelayConfig::Custom`, trailing `/` trimmed); `EMBER_HUB_RELAY_URL` still wins, and
  `EMBER_RELAY_URL` wins over both. `pkarr_url` replaces `<hub>/pkarr`. `link_url` is where Ember
  sends a person to approve codes it may not approve itself.
- `404` / `405` / `501`, an unreachable hub, or an undecodable answer: the default directory
  values remain; no relay is derived from the hub host.
- When it is asked: ember server at start only when registered (or `EMBER_HUB_URL` is set), and
  when a registration completes, so an unregistered server does not contact the hub; ember node
  when it binds the transport (registered or `EMBER_HUB_URL`), on SIGHUP after a new
  registration, and once per watch. `GET /api/hub` shows `relay_urls`, `relay_source`
  (`derived` / `explicit` / `hub`), `pkarr_url` and `long_poll`.

**Device list: `ETag` and long-poll (FR-H9).** `HubClient::devices_since(etag, wait)` sends
`If-None-Match` and, with `wait`, `?wait=<1..25>` (request timeout `wait + 15 s`). The weak
`ETag` (`W/"v12"`) is the list's version: it changes on add, restore, remove, rename, app, or
on/offline, not on `last_seen` alone. `304` = unchanged; `200` = new list and `ETag`; the hub
checks about every 2 s, and a waiting device that is removed gets `401 device_removed`.
`DeviceWatcher` loops on it: the first call returns the list at once, later calls return only
when it changed.

- Long-poll is the default whenever `/config` is served (the spec documents `wait` on
  `GET /devices` there). Without `/config` the watcher polls every 60 s (still conditional).
- A hub that answers `wait` at once three times in a row, or rejects it with `400`, drops the
  watcher to polling. Errors back off (1 s doubling, capped at the period and 30 s).
- A watcher on a device token also treats its own absence from the list as removal.
- Users: `ember_network::hub::watch_registration_with`, `ServerHub::spawn_watch` (revocation + devices
  allow-list sync, on change), ember node's `hub::spawn_watch` (revocation + admitting main
  servers).

**Removed device vs bad token.** Every `401` has a `code`. `device_removed` →
`HubError::DeviceRemoved` → revocation (recorded, token dropped). `invalid_credentials` →
`HubError::InvalidCredentials` → `RegistrationState::Rejected`: logged and shown
(`POST /api/hub/check` → `rejected`, `ember-node hub status`), the token kept. A code-less
`401` (only from a hub older than the codes) is still read as removal. The hub does not use
`410`; Ember does not treat it specially.

**Resolve token (NFR-H2).** The pkarr resolver's URL carries the read-only `dpr_` token; a device
token in `?token=` is refused (`401 invalid_credentials`). The claim returns it; a registration
from before gets one with `POST /me/resolve-token` (device token in the header; rotates, so
only when missing). ember node keeps it in `hub.json`; ember server seals it like the device token
(AAD `ember/hub-resolve-token/v1:<endpoint>`, store migration 11 adds `resolve_nonce`,
`resolve_ciphertext`).

**Approving codes (FR-H1).** The main server's token approves `computer` and `client` links; a
link asking for `main_server`, or a re-admitted key's link, needs a signed-in browser session
(the hub answers `403`, denying is allowed). `POST /api/hub/link-codes/{code}` then answers
`403` pointing to `<link_url>?code=<code>`.

**Leaving and rejoining (FR-H1, FR-H11).** `DELETE /api/hub/registration` and
`ember-node hub forget` remove the device on the hub with its own token, then forget it locally
(`?local=1` / `--local`: local only). A device the hub removed may link again with the same key;
until the owner re-admits it (`POST /devices/{id}/readmit`, a session, valid 15 minutes) the
hub answers `409`, which Ember turns into those instructions. The re-admitted key's link is
approved in the browser and the same device row comes back with new tokens.

**Link resume (FR-H1).** ember server stores the pending `link_id` (`hub_pending_link`, store
migration 11) and ember node `<state dir>/hub-link.json`; after a restart
`DeviceLink::resume_by_id` reads `GET /device-links/{id}` and keeps polling a pending or
approved link (a denied, expired or claimed one is reported and forgotten).

**App record (FR-H10).** `PATCH /devices/{own id} {app}` after registering and at start:
`{kind: "ember-server", version: <crate version>, services: ["ember-server"]}` and
`{kind: "ember-node", …, services: ["ember-node"]}`. Service labels are the transport service
names in the hub's `^[a-z][a-z0-9-]{0,31}$` form (`/` → `-v`).

**Client role (FR-H1, provisional).** `Role::Client` exists in the hub crate (connect, list,
publish / resolve, relay; no account rights, names or shares). The Ember app registers with it
(`ember-units/ember-client/src/app/hub_pairing.rs`, #1044): its device key links as a `client`, the registration is
kept in `<data dir>/hub.json` (0600), and pairing with a main server saves that server's hub peer
id and the `letify://` relay from its record. A removed client is refused and `revoked_at` is set.

**The main server's relay in its record (FR-N2 Defaults, #1044).** A letify endpoint that runs
the relay role puts its relay address in the `relay` field of its signed address record;
`ember_network::transport::relay_urls_from_txt` reads it back as `letify://<peer id>@<ip>:<port>`, and the
hub's `GET /devices/{id}/addresses` lists it in `relay_urls`
(`AddressRecord::letify_relays`). Only the relay itself publishes one.

## Pieces

| Where | What |
| ----- | ---- |
| `drivers/ember-network/src/transport/config.rs` | `HubDirectory`; `TransportConfig::hub`. |
| `drivers/ember-network/src/transport/iroh_backend.rs` | `enable_hub` (iroh `PkarrPublisher` + token-switchable `HubResolver`), `set_directory_token`, `set_relays`. |
| `drivers/ember-network/src/transport/key.rs` | `SecretKey::sign`, `PeerId::verify` (the link proof of possession). |
| `drivers/ember-network/src/hub/` (`ember_network::hub`, new) | `HubConfig` (`EMBER_HUB_URL`, default `https://api.darkpyonix.dev`; relay and directory from `/config` via `discover`, else no relay (none is derived any more); override `EMBER_HUB_RELAY_URL`; `EMBER_RELAY_URL` wins), `HubInfo`, `HubClient` (`config`, `devices_since`), `DeviceWatcher`, `DeviceLink`, `Registration` / `RegistrationFile` (0600), `check_registration` / `watch_registration` / `watch_registration_with`, `z32`, `fake::FakeHub` (the PR #34 contract: `/config`, versioned weak `ETag` + `?wait=0..25`, `device_removed` / `invalid_credentials`, resolve tokens, `PATCH`, self-removal, readmit, link status, `client` role). |
| `ember-units/ember-server/src/hub/` | `ServerHub`: link as `main_server` (resumed after a restart), device and resolve tokens sealed with `secret.key` in `hub_registration` (migrations 10 and 11), revocation watch (long-poll, else 60 s), app record, device list, add computer, approve codes, devices sync, leave. `api::router` (status, devices, add computer: also over the transport) and `api::admin_router` (link, check, forget, remove, codes, sync: TCP only). |
| `ember-units/ember-server/src/devices/` | `source` column (`local` / `hub`), `Devices::sync_from_hub`. |
| `ember-units/ember-node/src/hub.rs` | `ember-node hub register|status|forget [--local]`, `<state dir>/hub.json` (+ `hub-link.json` while waiting), app record, transport config from the registration, watch (revocation → `revoked_at`, token cleared), `EMBER_NODE_HUB_ALLOW_SERVERS=1` admits the account's main servers. SIGHUP picks up a new registration. |

### Server API

Shared (TCP + transport): `GET /api/hub`, `GET /api/hub/devices`,
`POST /api/hub/devices/{endpoint_id}/computer {name?}`.
Local only: `GET|POST|DELETE /api/hub/link` (the only answers with a pending link's code, owner
routes; `GET /api/hub` says that a link waits and until when), `POST /api/hub/check`,
`DELETE /api/hub/registration[?local=1]`, `DELETE /api/hub/devices/{id}`,
`GET|POST /api/hub/link-codes/{code}`, `POST|PUT /api/hub/sync-devices`.
A revoked registration answers `410 Gone`; the hub being off (no `EMBER_TRANSPORT`, or
`EMBER_HUB_URL=off`) answers `503`.

### When the hub is used

- Server: only with `EMBER_TRANSPORT=1`. The transport uses the hub directory and, for legacy iroh, any hub-provided relay when registered, or when `EMBER_HUB_URL` is set explicitly; otherwise it starts as
  before (no address is sent to darkpyonix.dev by an unregistered server) and switches when
  registration completes.
- Node: same rule, from `hub.json`.
- The node's API bearer token is still required when adding a computer (FR-N3 keeps it as a
  second factor); the hub does not carry it.

## Tests (not run yet)

- `drivers/ember-network/tests/link_flow.rs`: approve in browser, claim once (with a resolve token), re-link
  refused; the main server approves computer and client links, a computer cannot, a
  `main_server` link needs the browser; deny, expiry, wrong-key proof, malformed request; resume
  by link id after a restart (pending, claimed, denied, unknown); a removed key rejoins only after
  readmission approved in the browser, as the same device row.
- `drivers/ember-network/tests/revocation.rs`: watch sees `Revoked` after removal, stops; unreachable ≠ revoked;
  a removed device gets `DeviceRemoved`, a bogus token `InvalidCredentials`.
- `drivers/ember-network/tests/config_longpoll.rs`: `/config` discovery (relays, pkarr, explicit relay kept);
  fallback on `404` and when unreachable; weak `ETag` → `304`, held `304` at `wait`, `200` on
  change (online bumps the version); `wait=26` is `400`; long-poll returns within ~0.2 s of a
  change; `watch_registration_with` sees a removal within 1.5 s with a one-hour period; polling
  without `/config`, and fallback when a hub ignores `wait`; `device_removed` is revocation,
  `invalid_credentials` is not; a watcher expecting itself treats its absence as removal; a device
  token in `/pkarr?token=` is refused and a resolve token accepted, an old registration gets one
  (rotation revokes the previous); rename, app (own token only), client without account rights,
  self-removal.
- `drivers/ember-network/tests/directory.rs`: two real (iroh) endpoints on localhost publish to the fake hub's
  `/pkarr` and dial by peer id alone (resolving with resolve tokens); an unregistered endpoint is
  not stored, a tokenless one or one with a device token resolves nothing, the resolve token set
  at runtime works.
- `ember-units/ember-server/tests/hub.rs`: link via API (sealed token), add a computer from the device list and
  reach it over the (fake) transport, approve a node's code, devices sync + revocation through
  it, revocation detected by `check`, by any hub call, and the watcher; the long-poll watcher
  (60 s period) syncs a new device and stops on removal within 2 s; a rejected token is not a
  revocation; the resolve token is stored sealed and read back, the app is reported; approving a
  `main_server` code answers 403 with the browser link; leaving removes the server on the hub
  (`?local=1` does not); a link pending at restart is resumed; a removed server relinks after
  readmission; 503 when off.
- `ember-units/ember-node/tests/hub.rs`: `register` writes 0600 `hub.json` and configures the transport (and the
  discovered legacy relay, with no derived relay when `/config` is `404`), resolving with the resolve
  token, reporting its app; removal marks `revoked_at` and drops hub-admitted servers (through
  the long-poll); re-registering is refused until readmitted, then works; an old registration
  gets a resolve token on bind; `forget` leaves the account (`--local` does not); an interrupted
  `register` resumes the same link.
- `.github/scripts/checks/check-transport-isolation.sh` passes (run).

## Spec gaps (for the darkpyonix leader)

The eleven gaps Ember reported against v0.3.0 are answered by PR #34: 1 `/config` (FR-H8),
2 `401` codes, 3 `client` role (provisional), 4 `main_server` links need a session, 5 self-removal,
6 readmit (FR-H11, provisional), 7 `ETag` + long-poll (FR-H9, provisional), 8 `app` (FR-H10,
provisional), 9 resolve tokens and no URL logging (NFR-H2), 10 `PATCH` rename, 11 link status.
Left open or worth confirming:

- The long-poll wakes on a ~2 s check, so revocation and list changes reach Ember within about
  2 s plus a round trip, not instantly.
- There is no version to bump: if the hub withdrew the long-poll, Ember would still send `wait`
  (harmless: the hub would answer at once and Ember would fall back to polling after three
  immediate answers).
- App `services` labels: Ember uses `ember-server` / `ember-node` (transport service names
  do not fit the label pattern). The hub's example uses names like `kernel-manager`; say if there
  is a preferred vocabulary.
- A device whose claim succeeded but which lost its tokens (crash between claim and save) can
  only recover by remove + readmit; a claimed link's status does not say whether tokens were
  delivered.

## Open (Ember-side)

- The native client crate has no hub calls yet (`ember-units/ember-client/src/core/api.rs` has no computers calls
  either); the routes are ready for it.
- Approving codes from a phone over the transport is local-only for now (it grants account
  membership).
- The Ember client does not register yet; `Role::Client` and the link flow are ready for it.
- Lock files: `server`, `node`, `transport` `Cargo.lock` must be refreshed for the new
  dependencies before CI's `cargo test --locked` passes.
