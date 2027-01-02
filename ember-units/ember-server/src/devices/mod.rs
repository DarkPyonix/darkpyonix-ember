//! Devices allowed to reach this server over the transport (SPEC `FR-N3`).
//!
//! A device is a transport peer id (a client's Ed25519 key) with a name. The table is the
//! allow-list of the server's network ([`Devices::feed`]): connections from peers not in it are closed at
//! accept, before any request is read. [`Devices::remove`] is revocation: the row goes and every
//! open connection of that peer is closed at once.
//!
//! Managing devices is a local, administrative action: the [`api`] router is served on the
//! server's TCP listener only, never over the transport (a device must not be able to add or
//! revoke devices).
//!
//! Rows come from two places, recorded in `source`: added by hand (`local`), or synced from the
//! user's darkpyonix.dev hub account (`hub`, opt-in: [`crate::hub`], `FR-N2`). A sync adds the
//! account's devices and removes `hub` rows whose device the hub no longer lists, so removing a
//! device on the hub revokes it here too. Rows added by hand are never touched by a sync.

use std::sync::{Arc, Mutex};

use ember_network::transport::{PeerGate, PeerId};
use rusqlite::params;
use serde::Serialize;

use crate::store::{now_ms, Store};

pub mod api;
pub mod schema;
pub mod scope;

pub use scope::Scope;

/// An allowed device.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Device {
    pub peer_id: PeerId,
    pub name: String,
    pub created_at: i64,
    /// `local` (added by hand) or `hub` (synced from the hub account).
    pub source: String,
    /// What the device may call over the transport (FR-N8, #366). `full` by default.
    pub scope: Scope,
}

/// Where a device row came from.
pub const SOURCE_LOCAL: &str = "local";
pub const SOURCE_HUB: &str = "hub";

/// What a hub sync changed.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct SyncReport {
    pub added: Vec<PeerId>,
    pub removed: Vec<PeerId>,
    /// Connections closed by the removals.
    pub closed: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    #[error("device {0} not found")]
    NotFound(String),
    #[error("{0}")]
    BadRequest(String),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<rusqlite::Error> for DeviceError {
    fn from(e: rusqlite::Error) -> Self {
        DeviceError::Other(e.into())
    }
}

/// Called with a device that has been removed.
type Removed = Box<dyn Fn(&PeerId) + Send + Sync>;

/// The devices table, and the gate it feeds once the server serves on a network. Cheap to share (`Arc`).
pub struct Devices {
    store: Arc<Store>,
    /// Locked while the gate is changed, so a removal cannot fall between reading the table and
    /// filling a new gate from it.
    gate: Mutex<Option<PeerGate>>,
    /// Called with every device that is removed, by hand or by a hub sync.
    on_removed: Mutex<Vec<Removed>>,
}

impl Devices {
    pub fn open(store: Arc<Store>) -> Result<Arc<Devices>, DeviceError> {
        let devices = Devices { store, gate: Mutex::new(None), on_removed: Mutex::new(Vec::new()) };
        // A table that does not read stops the start here, not when the first device connects.
        devices.list()?;
        Ok(Arc::new(devices))
    }

    /// Admits exactly the devices of the table on `gate`, now and after every later change.
    pub fn feed(&self, gate: &PeerGate) -> Result<(), DeviceError> {
        let mut fed = self.gate.lock().unwrap();
        gate.set_allowed(self.list()?.into_iter().map(|d| d.peer_id));
        *fed = Some(gate.clone());
        Ok(())
    }

    fn allow(&self, peer: PeerId) {
        if let Some(gate) = self.gate.lock().unwrap().as_ref() {
            gate.allow(peer);
        }
    }

    /// Calls `removed` with every device that is removed from now on, once its row is gone and its
    /// connections are closed.
    pub fn on_removed(&self, removed: impl Fn(&PeerId) + Send + Sync + 'static) {
        self.on_removed.lock().unwrap().push(Box::new(removed));
    }

    /// Closes the open connections of `peer`, whose row is gone, tells those who asked
    /// ([`Self::on_removed`]) and returns how many connections there were.
    fn revoke(&self, peer: &PeerId) -> usize {
        let closed = self.gate.lock().unwrap().as_ref().map_or(0, |gate| gate.revoke(peer));
        for removed in self.on_removed.lock().unwrap().iter() {
            removed(peer);
        }
        closed
    }

    pub fn list(&self) -> Result<Vec<Device>, DeviceError> {
        let conn = self.store.conn();
        let mut stmt =
            conn.prepare("SELECT peer_id, name, created_at, source, scope FROM devices ORDER BY created_at, name")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (peer, name, created_at, source, scope) = row?;
            // An unknown value (a newer server's scope) is read as the narrowest one.
            let scope = scope.parse::<Scope>().unwrap_or(Scope::ChatOnly);
            match peer.parse::<PeerId>() {
                Ok(peer_id) => out.push(Device { peer_id, name, created_at, source, scope }),
                Err(e) => tracing::warn!("ignoring device row with invalid peer id {peer:?}: {e}"),
            }
        }
        Ok(out)
    }

    /// Allows `peer`. Adding an existing peer renames it (and makes it a hand-added row, which a
    /// hub sync leaves alone).
    pub fn add(&self, peer: PeerId, name: &str) -> Result<Device, DeviceError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(DeviceError::BadRequest("device name must not be empty".into()));
        }
        let mut d = Device {
            peer_id: peer,
            name: name.to_string(),
            created_at: now_ms(),
            source: SOURCE_LOCAL.into(),
            scope: Scope::Full,
        };
        self.store.conn().execute(
            "INSERT INTO devices (peer_id, name, created_at, source) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(peer_id) DO UPDATE SET name = ?2, source = ?4",
            params![peer.to_string(), d.name, d.created_at, SOURCE_LOCAL],
        )?;
        // Renaming an existing row keeps its scope (FR-N8): re-adding is not a way to widen it.
        d.scope = self.scope_of(&peer).unwrap_or(Scope::Full);
        self.allow(peer);
        tracing::info!(peer = %peer.fmt_short(), name = %d.name, "device allowed");
        Ok(d)
    }

    /// The scope of an allowed device, `None` when the peer has no row (FR-N8). The transport
    /// door calls this on every request, so it is one indexed lookup.
    pub fn scope_of(&self, peer: &PeerId) -> Option<Scope> {
        let conn = self.store.conn();
        let v: Option<String> = conn
            .query_row("SELECT scope FROM devices WHERE peer_id = ?1", params![peer.to_string()], |r| r.get(0))
            .ok();
        v.map(|s| s.parse().unwrap_or(Scope::ChatOnly))
    }

    /// Sets the scope of an allowed device (FR-N8). A change closes the device's open connections:
    /// a terminal or a push stream opened under the old scope ends, and the device connects again
    /// under the new one. Owner only: the [`api`] router that calls
    /// this is served on the local listener, never on the transport.
    pub fn set_scope(&self, peer: &PeerId, scope: Scope) -> Result<Device, DeviceError> {
        let old = self.scope_of(peer);
        let n = self.store.conn().execute(
            "UPDATE devices SET scope = ?2 WHERE peer_id = ?1",
            params![peer.to_string(), scope.as_str()],
        )?;
        if n == 0 {
            return Err(DeviceError::NotFound(peer.to_string()));
        }
        tracing::info!(peer = %peer.fmt_short(), scope = scope.as_str(), "device scope set");
        if old != Some(scope) {
            if let Some(gate) = self.gate.lock().unwrap().as_ref() {
                gate.disconnect(peer, "device scope changed");
            }
        }
        self.list()?
            .into_iter()
            .find(|d| d.peer_id == *peer)
            .ok_or_else(|| DeviceError::NotFound(peer.to_string()))
    }

    /// Makes the `hub` rows equal to `listed` (the hub account's devices, without this server):
    /// adds missing ones, renames, and revokes `hub` rows no longer listed. Hand-added rows are
    /// not changed (a listed peer that already has a local row stays local).
    pub fn sync_from_hub(&self, listed: &[(PeerId, String)]) -> Result<SyncReport, DeviceError> {
        let current = self.list()?;
        let mut report = SyncReport::default();
        for (peer, name) in listed {
            let name = name.trim();
            let name = if name.is_empty() { "hub device" } else { name };
            match current.iter().find(|d| d.peer_id == *peer) {
                Some(d) if d.source != SOURCE_HUB => continue,
                Some(d) if d.name == name => continue,
                Some(_) => {
                    self.store.conn().execute(
                        "UPDATE devices SET name = ?2 WHERE peer_id = ?1 AND source = 'hub'",
                        params![peer.to_string(), name],
                    )?;
                }
                None => {
                    self.store.conn().execute(
                        "INSERT INTO devices (peer_id, name, created_at, source) VALUES (?1, ?2, ?3, 'hub')
                         ON CONFLICT(peer_id) DO NOTHING",
                        params![peer.to_string(), name, now_ms()],
                    )?;
                    self.allow(*peer);
                    report.added.push(*peer);
                }
            }
        }
        for d in current.iter().filter(|d| d.source == SOURCE_HUB) {
            if !listed.iter().any(|(p, _)| *p == d.peer_id) {
                self.store
                    .conn()
                    .execute("DELETE FROM devices WHERE peer_id = ?1 AND source = 'hub'", params![d.peer_id.to_string()])?;
                report.closed += self.revoke(&d.peer_id);
                report.removed.push(d.peer_id);
                tracing::info!(peer = %d.peer_id.fmt_short(), "device removed on the hub; revoked here");
            }
        }
        Ok(report)
    }

    /// Revokes `peer`: removes it and closes its open connections. Returns how many
    /// connections were closed.
    pub fn remove(&self, peer: &PeerId) -> Result<usize, DeviceError> {
        let n = self.store.conn().execute("DELETE FROM devices WHERE peer_id = ?1", params![peer.to_string()])?;
        // Revoke on the gate even if the row was already gone, so a stale live connection
        // cannot survive.
        let closed = self.revoke(peer);
        if n == 0 {
            return Err(DeviceError::NotFound(peer.to_string()));
        }
        tracing::info!(peer = %peer.fmt_short(), closed, "device revoked");
        Ok(closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_network::transport::SecretKey;

    /// `d` feeding a gate of its own.
    fn fed(d: &Devices) -> PeerGate {
        let gate = PeerGate::allow_list([]);
        d.feed(&gate).unwrap();
        gate
    }

    #[test]
    fn add_list_remove_feed_the_gate() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let a = SecretKey::generate().peer_id();
        let b = SecretKey::generate().peer_id();
        {
            let d = Devices::open(store.clone()).unwrap();
            let gate = fed(&d);
            assert!(!gate.is_allowed(&a));
            d.add(a, "phone").unwrap();
            d.add(b, "laptop").unwrap();
            d.add(b, "work laptop").unwrap();
            assert!(gate.is_allowed(&a) && gate.is_allowed(&b));
            assert!(matches!(d.add(a, " "), Err(DeviceError::BadRequest(_))));
        }
        // A new gate is filled from the table, and holds nobody else.
        let d = Devices::open(store).unwrap();
        let gate = PeerGate::allow_list([SecretKey::generate().peer_id()]);
        d.feed(&gate).unwrap();
        assert_eq!(gate.allowed().unwrap().len(), 2);
        let list = d.list().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list.iter().find(|x| x.peer_id == b).unwrap().name, "work laptop");
        assert!(gate.is_allowed(&b));
        d.remove(&b).unwrap();
        assert!(!gate.is_allowed(&b));
        assert!(matches!(d.remove(&b), Err(DeviceError::NotFound(_))));
        assert_eq!(d.list().unwrap().len(), 1);
    }

    #[test]
    fn hub_sync_adds_renames_and_revokes_only_hub_rows() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let d = Devices::open(store).unwrap();
        let (mine, h1, h2) =
            (SecretKey::generate().peer_id(), SecretKey::generate().peer_id(), SecretKey::generate().peer_id());
        let gate = fed(&d);
        d.add(mine, "by hand").unwrap();

        let r = d.sync_from_hub(&[(h1, "phone".into()), (h2, "tablet".into()), (mine, "renamed on hub".into())]).unwrap();
        assert_eq!(r.added, vec![h1, h2]);
        assert!(gate.is_allowed(&h1) && gate.is_allowed(&h2));
        let list = d.list().unwrap();
        let by = |p: PeerId| list.iter().find(|x| x.peer_id == p).unwrap().clone();
        assert_eq!((by(mine).name.as_str(), by(mine).source.as_str()), ("by hand", SOURCE_LOCAL));
        assert_eq!(by(h1).source, SOURCE_HUB);

        // h2 removed on the hub, h1 renamed, and the hand-added row is not listed at all.
        let r = d.sync_from_hub(&[(h1, "my phone".into())]).unwrap();
        assert_eq!(r.removed, vec![h2]);
        assert!(r.added.is_empty());
        assert!(!gate.is_allowed(&h2));
        assert!(gate.is_allowed(&mine), "hand-added devices survive a sync");
        assert_eq!(d.list().unwrap().iter().find(|x| x.peer_id == h1).unwrap().name, "my phone");
    }
}
