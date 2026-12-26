//! Owner presence (SPEC `FR-S12`; INTENT D37 "Owner presence", #784).
//!
//! `<data dir>/server-token` is mode 0600. That stops other OS users, not the server user's own
//! processes: an agent's shell can read the file. So the routes that grant authority, admit a
//! party or change a secret ([`routes`]) need a second credential an agent never holds.
//!
//! - **The owner key.** `eok_` plus 32 random bytes in hex, minted per claim. The server keeps
//!   only its SHA-256, in memory ([`Owner`]). The holder keeps the key in memory. It never
//!   reaches a file, a log, a query string, an argument or an environment variable.
//! - **How it is sent.** Header `X-Ember-Owner: <key>` beside the bearer token, on owner routes.
//!   Missing or wrong: 403 `{"code": "owner_required"}`. 403 and not 401, so a client does not
//!   take it for a bad server token and re-read the token file.
//! - **The mode.** Enforced by default: a call without a key is refused with 403
//!   `owner_required`. `EMBER_OWNER_PRESENCE=warn` logs and serves it ([`Presence`]).
//! - **How it is claimed.** Over the unix socket `<data dir>/owner.sock`, or on Windows the
//!   named pipe `\\.\pipe\ember-owner-<hash of the data dir>` ([`door`], [`pipe_name`]). The
//!   key lives while that connection stays open.
//! - **The transport door** has no owner key: there the device key is the credential, and an
//!   owner route needs a device with scope `full` ([`crate::devices::scope`]). Routes that are
//!   local only (devices, the token, hub admin, enrol codes) stay local only, so a `full` device
//!   approves tool calls but does not manage devices.
//!
//! Voiding a key (its connection closed, or the server stopped) ends its future authority only.
//! Sessions it approved things for keep running and stop only on an explicit stop.

pub mod cli;
#[cfg(any(unix, windows))]
pub mod door;
pub mod preferences;
pub mod profile;
pub mod routes;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use chacha20poly1305::aead::{KeyInit, OsRng};
use chacha20poly1305::XChaCha20Poly1305;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

pub use routes::{classify, owner_route, RouteClass, ROUTES};

/// The header that carries the owner key.
pub const OWNER_HEADER: &str = "x-ember-owner";
/// Prefix of every owner key.
pub const KEY_PREFIX: &str = "eok_";
/// The claim socket's name in the data folder.
pub const SOCKET_FILE: &str = "owner.sock";
/// The start of the claim pipe's name on Windows; [`pipe_name`] adds the data folder's hash.
pub const PIPE_PREFIX: &str = r"\\.\pipe\ember-owner-";
/// `EMBER_OWNER_PRESENCE=warn`: logs an owner route called without a live key and serves it.
/// Unset or any other value: enforce, which refuses the call with 403 `owner_required`.
/// Unix (the socket) and Windows (the named pipe, #815) read it alike; a platform with neither
/// door always warns.
pub const PRESENCE_ENV: &str = "EMBER_OWNER_PRESENCE";
/// `EMBER_OWNER_CONFIRM=off`: a claim that passes the peer checks gets a key with no
/// confirmation (best effort). Unset or any other value: every claim is confirmed.
pub const CONFIRM_ENV: &str = "EMBER_OWNER_CONFIRM";

/// What the owner layer does with an owner route called without a live key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    /// 403 `owner_required` (the default on Unix and Windows).
    Enforce,
    /// Log and serve ([`PRESENCE_ENV`]`=warn`).
    Warn,
}

impl Presence {
    /// `Some("warn")` is [`Presence::Warn`]; everything else, unset included, enforces.
    pub fn from_value(v: Option<&str>) -> Presence {
        match v.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("warn") => Presence::Warn,
            _ => Presence::Enforce,
        }
    }

    /// The mode a server runs in for `v` (the value of [`PRESENCE_ENV`]). Unix has the claim
    /// socket and Windows the claim pipe (#815), so both follow `v`. Without a door no key can
    /// exist, so enforcing would only close the owner routes: any other platform always warns.
    pub fn for_platform(v: Option<&str>) -> Presence {
        if cfg!(any(unix, windows)) {
            Presence::from_value(v)
        } else {
            Presence::Warn
        }
    }
}

/// How a claim is confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirm {
    /// By the code shown on the server console, or by a holder of a live key (the default).
    Strict,
    /// Not at all: the peer checks are the only gate ([`CONFIRM_ENV`]`=off`).
    Off,
}

impl Confirm {
    /// `Some("off")` is [`Confirm::Off`]; everything else is strict.
    pub fn from_value(v: Option<&str>) -> Confirm {
        match v.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("off") => Confirm::Off,
            _ => Confirm::Strict,
        }
    }
}

/// Who made a claim: what the peer credentials and the process table say, plus the name the
/// claimant gave for itself (shown to the owner, never trusted).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claimant {
    pub pid: u32,
    pub exe: String,
    pub name: String,
}

/// What the holders of a live key are told over their claim connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum OwnerEvent {
    /// A claim waits for confirmation. A holder may approve or deny it.
    ClaimPending { claim: u64, pid: u32, exe: String, name: String },
    /// A pending claim ended (confirmed, denied, timed out or gone).
    ClaimClosed { claim: u64 },
    /// Another claimant got a key, so a foreign claim is visible.
    OwnerClaimed { claim: u64, pid: u32, exe: String, name: String },
    /// A key was voided.
    OwnerGone { claim: u64 },
}

struct Held {
    hash: [u8; 32],
    who: Claimant,
}

/// The owner a request on an owner route came from, put into the request's extensions by the
/// owner layer when a live key was presented: the name its claimant gave (shown, never trusted
/// for authority). The editor settings record who accepted the VS Code Server licence with it
/// (SPEC FR-W7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerCaller {
    pub name: String,
}

/// The live owner keys. In memory only; a restart voids every key.
pub struct Owner {
    presence: Presence,
    keys: Mutex<HashMap<u64, Held>>,
    next: AtomicU64,
    events: tokio::sync::broadcast::Sender<OwnerEvent>,
}

/// The claim pipe for the data folder whose canonical path is `canonical` (Windows, #815):
/// [`PIPE_PREFIX`] plus the first 8 bytes of the SHA-256 of the lower-cased path, in hex.
/// Lower case, because Windows paths ignore case. `ember-units/ember-client/src/core` computes the same name; the
/// test `fr_s12_client_pipe_name_matches_the_server` compares the two.
pub fn pipe_name_of(canonical: &str) -> String {
    let digest = Sha256::digest(canonical.to_lowercase().as_bytes());
    format!("{PIPE_PREFIX}{}", hex(&digest[..8]))
}

/// The claim pipe of `data_dir`: [`pipe_name_of`] its canonical path, or of the path as given
/// when it cannot be canonicalised (a folder that does not exist has no server).
pub fn pipe_name(data_dir: &std::path::Path) -> String {
    let dir = std::fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    pipe_name_of(&dir.to_string_lossy())
}

fn hash(key: &str) -> [u8; 32] {
    Sha256::digest(key.as_bytes()).into()
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// 32 bytes from the operating system's random source.
pub(crate) fn random_32() -> [u8; 32] {
    let key = XChaCha20Poly1305::generate_key(&mut OsRng);
    let mut out = [0u8; 32];
    out.copy_from_slice(key.as_slice());
    out
}

impl Owner {
    pub fn new(presence: Presence) -> Arc<Owner> {
        let (events, _) = tokio::sync::broadcast::channel(64);
        Arc::new(Owner { presence, keys: Mutex::new(HashMap::new()), next: AtomicU64::new(1), events })
    }

    /// The mode from [`PRESENCE_ENV`], as [`Presence::for_platform`] reads it.
    pub fn from_env() -> Arc<Owner> {
        Owner::new(Presence::for_platform(std::env::var(PRESENCE_ENV).ok().as_deref()))
    }

    pub fn presence(&self) -> Presence {
        self.presence
    }

    /// A fresh claim id (also used for a pending claim before it has a key).
    pub fn next_claim(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    /// Mints a key for `who` under `claim` and returns it. Only its hash is kept. The claim is
    /// logged without the key, and the other holders are told.
    pub fn grant(&self, claim: u64, who: Claimant) -> String {
        let key = format!("{KEY_PREFIX}{}", hex(&random_32()));
        tracing::info!(claim, pid = who.pid, exe = %who.exe, name = %who.name, "owner key claimed");
        let event = OwnerEvent::OwnerClaimed { claim, pid: who.pid, exe: who.exe.clone(), name: who.name.clone() };
        self.keys.lock().unwrap_or_else(|e| e.into_inner()).insert(claim, Held { hash: hash(&key), who });
        let _ = self.events.send(event);
        key
    }

    /// Voids the key of `claim`. From then on it gets 403; nothing it started is stopped.
    pub fn void(&self, claim: u64) {
        let gone = self.keys.lock().unwrap_or_else(|e| e.into_inner()).remove(&claim);
        if let Some(h) = gone {
            tracing::info!(claim, pid = h.who.pid, "owner key voided");
            let _ = self.events.send(OwnerEvent::OwnerGone { claim });
        }
    }

    /// Voids every key (the claim socket closed for good).
    pub fn void_all(&self) {
        let ids: Vec<u64> = self.keys.lock().unwrap_or_else(|e| e.into_inner()).keys().copied().collect();
        for id in ids {
            self.void(id);
        }
    }

    /// True when `presented` is a live key. Every held hash is compared without an early exit.
    pub fn check(&self, presented: &str) -> bool {
        if !presented.starts_with(KEY_PREFIX) {
            return false;
        }
        let h = hash(presented);
        let keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        let mut ok = false;
        for held in keys.values() {
            let diff = held.hash.iter().zip(h.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y));
            ok |= diff == 0;
        }
        ok
    }

    /// The claimant of `presented` when it is a live key. Every held hash is compared without an
    /// early exit, as in [`Owner::check`].
    pub fn holder_of(&self, presented: &str) -> Option<Claimant> {
        if !presented.starts_with(KEY_PREFIX) {
            return None;
        }
        let h = hash(presented);
        let keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        let mut found = None;
        for held in keys.values() {
            let diff = held.hash.iter().zip(h.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y));
            if diff == 0 {
                found = Some(held.who.clone());
            }
        }
        found
    }

    /// True when `claim` holds a live key.
    pub fn is_live(&self, claim: u64) -> bool {
        self.keys.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&claim)
    }

    /// The live holders.
    pub fn holders(&self) -> Vec<(u64, Claimant)> {
        let keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        let mut v: Vec<(u64, Claimant)> = keys.iter().map(|(id, h)| (*id, h.who.clone())).collect();
        v.sort_by_key(|(id, _)| *id);
        v
    }

    /// Claim events, for the claim connections of the holders.
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<OwnerEvent> {
        self.events.subscribe()
    }

    pub(crate) fn announce(&self, event: OwnerEvent) {
        let _ = self.events.send(event);
    }
}

/// 403 `{"code": "owner_required"}`.
pub fn owner_required() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "code": "owner_required",
            "error": "this route needs owner presence: the Ember app, or `ember-server owner` in a terminal",
        })),
    )
        .into_response()
}

async fn guard(State(owner): State<Arc<Owner>>, mut req: Request<Body>, next: Next) -> Response {
    // The key goes no further than this layer, whatever the route.
    let presented = req.headers_mut().remove(OWNER_HEADER);
    if !owner_route(req.method(), req.uri().path()) {
        return next.run(req).await;
    }
    let who = presented.as_ref().and_then(|v| v.to_str().ok()).and_then(|k| owner.holder_of(k.trim()));
    if let Some(who) = who {
        req.extensions_mut().insert(OwnerCaller { name: who.name });
        return next.run(req).await;
    }
    match owner.presence {
        Presence::Warn => {
            tracing::warn!(method = %req.method(), path = req.uri().path(), "owner route served without owner presence (warn mode; EMBER_OWNER_PRESENCE=enforce refuses it)");
            next.run(req).await
        }
        Presence::Enforce => {
            tracing::info!(method = %req.method(), path = req.uri().path(), "owner_required");
            owner_required()
        }
    }
}

/// Wraps `router` (the local listener's app) so that every owner route needs a live owner key.
/// Apply it inside [`crate::auth::protect`], so the server token is checked first
/// ([`crate::auth::protect_with_owner`] does both).
pub fn require(router: Router, owner: Arc<Owner>) -> Router {
    router.layer(middleware::from_fn_with_state(owner, guard))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn who() -> Claimant {
        Claimant { pid: 1, exe: "app".into(), name: "test".into() }
    }

    #[test]
    fn fr_s12_a_key_is_live_until_voided_and_only_its_hash_is_kept() {
        let o = Owner::new(Presence::Enforce);
        let id = o.next_claim();
        let key = o.grant(id, who());
        assert!(key.starts_with(KEY_PREFIX));
        assert_eq!(key.len(), KEY_PREFIX.len() + 64);
        assert!(o.check(&key));
        assert!(!o.check("eok_nope"));
        assert!(!o.check(""));
        // A second key does not disturb the first.
        let id2 = o.next_claim();
        let key2 = o.grant(id2, who());
        assert_ne!(key, key2);
        assert!(o.check(&key) && o.check(&key2));
        o.void(id);
        assert!(!o.check(&key));
        assert!(o.check(&key2));
        o.void_all();
        assert!(!o.check(&key2));
    }

    #[test]
    fn fr_s12_modes_default_to_strict_confirm_and_enforce_presence() {
        assert_eq!(Presence::from_value(None), Presence::Enforce);
        assert_eq!(Presence::from_value(Some("off")), Presence::Enforce);
        assert_eq!(Presence::from_value(Some("warn")), Presence::Warn);
        assert_eq!(Presence::from_value(Some(" ENFORCE ")), Presence::Enforce);
        // Unix and Windows have a door and follow the value; another platform never enforces.
        let enforced = Presence::for_platform(Some("enforce"));
        assert_eq!(enforced, if cfg!(any(unix, windows)) { Presence::Enforce } else { Presence::Warn });
        assert_eq!(Presence::for_platform(Some("warn")), Presence::Warn);
        let default_mode = Presence::for_platform(None);
        assert_eq!(default_mode, if cfg!(any(unix, windows)) { Presence::Enforce } else { Presence::Warn });
        assert_eq!(Confirm::from_value(None), Confirm::Strict);
        assert_eq!(Confirm::from_value(Some("1")), Confirm::Strict);
        assert_eq!(Confirm::from_value(Some("off")), Confirm::Off);
    }

    #[test]
    fn fr_s12_pipe_name_is_a_short_hash_of_the_data_dir() {
        let a = pipe_name_of(r"\\?\C:\Users\me\.ember");
        assert!(a.starts_with(r"\\.\pipe\ember-owner-"), "{a}");
        let hash = a.strip_prefix(PIPE_PREFIX).unwrap();
        assert_eq!(hash.len(), 16);
        assert!(hash.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        // Case does not matter on Windows; the folder does.
        assert_eq!(a, pipe_name_of(r"\\?\c:\users\ME\.ember"));
        assert_ne!(a, pipe_name_of(r"\\?\C:\Users\me\.ember2"));
        // The same folder by two spellings gets one name.
        let dir = tempfile::tempdir().unwrap();
        let dotted = dir.path().join(".");
        assert_eq!(pipe_name(dir.path()), pipe_name(&dotted));
    }
}
