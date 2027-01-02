//! Server-side file transfer manager and HTTP API (SPEC `FR-F1`..`FR-F10`, `#487`, `#527`).
//!
//! Exposes the local device's file transfer state, offer inbox, active transfer controls
//! (pause, resume, cancel), chunk streaming, received-files folder (`<data_dir>/received/` by
//! default, mode `0644`, never overwriting existing files), the received files' bytes for an app
//! on another device (`FR-F8`, #1221) and transfer history over the owner API
//! (`/api/transfers*`).
//!
//! All name cleaning (`FR-F9`, `#527`), 4 GiB default size limit (`FR-F10`), receive mode
//! decisions (`FR-F9`), chunk SHA-256 verification and resume (`FR-F5`), and partial-file
//! cleanup (`FR-F4`) are delegated to [`ember_network::transfer`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::extract::{Path as AxumPath, State as AxumState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::Engine;
use ember_network::transfer::limits::{Limits, DEFAULT_MAX_BYTES, OFFER_TTL_MS};
use ember_network::transfer::mode::ReceiveMode;
use ember_network::transfer::names::clean_offer_paths;
use ember_network::transfer::store::{
    DeclaredFile, HistoryRecord, ReceiveWriter, StoreError, StoredFile, TransferDirection,
    TransferResult, EndReason,
};
use ember_network::transport::PeerId;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::computers::{self, Computers};
use crate::devices::scope::connected_peer;
use crate::devices::Devices;
use crate::session::Sessions;
use crate::store::now_ms;

mod push;
use push::TransferPush;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActiveStatus {
    Queued,
    Sending,
    Paused,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferItem {
    pub id: String,
    pub name: String,
    pub device: String,
    /// The sending device, as the transport authenticated it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<String>,
    pub direction: TransferDirection,
    pub total: u64,
    pub done: u64,
    pub bytes_per_sec: Option<u64>,
    pub state: ActiveStatus,
    pub files: Vec<DeclaredFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingOfferItem {
    pub id: String,
    pub from: String,
    pub peer_id: Option<String>,
    pub files: Vec<DeclaredFile>,
    pub cleaned_names: Vec<String>,
    pub total: u64,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferDeviceItem {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub online: bool,
    pub peer_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferSettingsView {
    /// `"ask"`, `"auto_accept"`, or `"off"`.
    pub receive_mode: String,
    pub auto_accept_peers: Vec<String>,
    pub max_bytes: u64,
    pub received_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransfersSnapshot {
    pub ready: bool,
    pub devices: Vec<TransferDeviceItem>,
    pub transfers: Vec<TransferItem>,
    pub pending_offers: Vec<PendingOfferItem>,
    pub received: Vec<StoredFile>,
    pub history: Vec<HistoryRecord>,
    pub settings: TransferSettingsView,
}

/// An offer, active transfer or history record from the receiver snapshot.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum TransferUpdate {
    Offered(PendingOfferItem),
    Active(TransferItem),
    Ended(HistoryRecord),
}

impl TransferUpdate {
    fn id(&self) -> &str {
        match self {
            Self::Offered(offer) => &offer.id,
            Self::Active(transfer) => &transfer.id,
            Self::Ended(record) => &record.id,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TransferApiError {
    #[error("{0}")]
    NotFound(String),
    #[error("offer {0} expired")]
    Expired(String),
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    PayloadTooLarge(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Internal(String),
}

impl IntoResponse for TransferApiError {
    fn into_response(self) -> Response {
        let code = match &self {
            TransferApiError::NotFound(_) => StatusCode::NOT_FOUND,
            TransferApiError::Expired(_) => StatusCode::GONE,
            TransferApiError::BadRequest(_) => StatusCode::BAD_REQUEST,
            TransferApiError::Forbidden(_) => StatusCode::FORBIDDEN,
            TransferApiError::PayloadTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            TransferApiError::Conflict(_) => StatusCode::CONFLICT,
            TransferApiError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (code, Json(json!({ "error": self.to_string() }))).into_response()
    }
}

struct Inner {
    received_dir: PathBuf,
    history_path: PathBuf,
    limits: Limits,
    mode: ReceiveMode,
    /// Canonical data folder, for the `received_dir` setting check (`FR-F12`).
    data_dir: PathBuf,
    pending_offers: Vec<PendingOfferItem>,
    transfers: Vec<TransferItem>,
    writers: HashMap<String, ReceiveWriter>,
    received: Vec<StoredFile>,
    history: Vec<HistoryRecord>,
    push: Option<Arc<TransferPush>>,
}

impl PendingOfferItem {
    fn ended(self, result: TransferResult, now: i64) -> HistoryRecord {
        HistoryRecord {
            id: self.id,
            name: self.cleaned_names.into_iter().next().unwrap_or_else(|| "file".into()),
            device: self.from,
            direction: TransferDirection::Receive,
            size: self.total,
            result,
            reason: None,
            timestamp_ms: now,
        }
    }
}

impl TransferItem {
    fn cancelled(self, now: i64) -> HistoryRecord {
        HistoryRecord {
            id: self.id,
            name: self.name,
            device: self.device,
            direction: self.direction,
            size: self.total,
            result: TransferResult::Cancelled,
            reason: None,
            timestamp_ms: now,
        }
    }
}

impl Inner {
    fn publish(&self, update: TransferUpdate) {
        if let Some(push) = &self.push {
            push.changed(update);
        }
    }

    fn expire_pending(&mut self, now: i64) {
        let cutoff = now.saturating_sub(OFFER_TTL_MS);
        let mut expired = 0;
        for offer in self.pending_offers.extract_if(.., |offer| offer.created_at <= cutoff) {
            self.history.insert(0, offer.ended(TransferResult::Expired, now));
            expired += 1;
        }
        if expired != 0 {
            self.save_history();
            for record in self.history[..expired].iter().rev() {
                self.publish(TransferUpdate::Ended(record.clone()));
            }
        }
    }

    fn missing_offer(&self, id: &str) -> TransferApiError {
        if self.history.iter().any(|r| r.id == id && r.result == TransferResult::Expired) {
            TransferApiError::Expired(id.to_owned())
        } else if self.history.iter().any(|r| r.id == id && r.reason == Some(EndReason::DeviceRemoved)) {
            TransferApiError::Forbidden(format!("the device that offered {id} was removed"))
        } else {
            TransferApiError::NotFound(format!("offer {id} not found"))
        }
    }

    fn save_history(&self) {
        if let Ok(bytes) = serde_json::to_vec_pretty(&self.history) {
            let _ = std::fs::write(&self.history_path, bytes);
        }
    }
}

/// Server-side file transfer manager (`FR-F1`..`FR-F10`).
pub struct TransferManager {
    inner: Mutex<Inner>,
    devices: Option<Arc<Devices>>,
    computers: Option<Arc<Computers>>,
}

impl TransferManager {
    pub fn new(
        data_dir: &Path,
        devices: Option<Arc<Devices>>,
        computers: Option<Arc<Computers>>,
    ) -> Arc<Self> {
        let received_dir = data_dir.join("received");
        let _ = std::fs::create_dir_all(&received_dir);
        // No transfer state survives a restart, so every partial folder left behind is stale
        // and is removed before any offer can meet it (`FR-F11`, #773).
        let _ = std::fs::remove_dir_all(received_dir.join(".partial"));
        let data_dir = std::fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
        let history_path = data_dir.join("transfers-history.json");
        let history: Vec<HistoryRecord> = std::fs::read(&history_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let manager = Arc::new(Self {
            inner: Mutex::new(Inner {
                received_dir,
                history_path,
                limits: Limits { max_bytes: DEFAULT_MAX_BYTES },
                mode: ReceiveMode::Ask,
                data_dir,
                pending_offers: Vec::new(),
                transfers: Vec::new(),
                writers: HashMap::new(),
                received: Vec::new(),
                history,
                push: None,
            }),
            devices,
            computers,
        });
        if let Some(devices) = &manager.devices {
            let manager = Arc::downgrade(&manager);
            devices.on_removed(move |peer| {
                if let Some(manager) = manager.upgrade() {
                    manager.end_device(peer);
                }
            });
        }
        manager
    }

    /// Ends everything of a device that was removed (`FR-F9`): its waiting offers are withdrawn, its
    /// transfers end and their partial files go. The history says why.
    fn end_device(&self, peer: &PeerId) {
        let peer = peer.to_string();
        let now = now_ms();
        let mut g = self.inner.lock().unwrap();
        g.expire_pending(now);
        let of_peer = |id: &Option<String>| id.as_deref() == Some(peer.as_str());
        let mut ended: Vec<HistoryRecord> = g
            .pending_offers
            .extract_if(.., |offer| of_peer(&offer.peer_id))
            .map(|offer| offer.ended(TransferResult::Cancelled, now))
            .collect();
        let transfers: Vec<TransferItem> = g.transfers.extract_if(.., |tr| of_peer(&tr.peer_id)).collect();
        for tr in transfers {
            // A transfer that failed at its end has no writer, and may have left files.
            let writer = match g.writers.remove(&tr.id) {
                Some(writer) => Ok(writer),
                None => ReceiveWriter::open(&g.received_dir, &tr.id, &tr.device, &tr.files, g.limits),
            };
            match writer {
                Ok(writer) => writer.abort(),
                Err(error) => tracing::warn!(%error, transfer = %tr.id, "the partial files of a removed device could not be opened"),
            }
            ended.push(tr.cancelled(now));
        }
        if ended.is_empty() {
            return;
        }
        for record in &mut ended {
            record.reason = Some(EndReason::DeviceRemoved);
            g.history.insert(0, record.clone());
        }
        g.save_history();
        for record in ended {
            g.publish(TransferUpdate::Ended(record));
        }
    }

    /// Connect the receiver's state changes to the server push socket.
    pub fn publish_updates_to(&self, sessions: Arc<Sessions>) {
        self.inner.lock().unwrap().push = Some(TransferPush::new(sessions));
    }

    fn is_peer_registered(&self, peer_id: &str) -> bool {
        let Ok(peer) = peer_id.parse::<PeerId>() else {
            return false;
        };
        if let Some(devs) = &self.devices {
            if devs.scope_of(&peer).is_some() {
                return true;
            }
        }
        if let Some(comps) = &self.computers {
            if let Ok(list) = comps.registry().list() {
                if list.iter().any(|c| c.peer.as_ref().is_some_and(|p| p.peer == peer)) {
                    return true;
                }
            }
        }
        false
    }

    fn known_devices(&self) -> Vec<TransferDeviceItem> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        if let Some(devs) = &self.devices {
            if let Ok(list) = devs.list() {
                for d in list {
                    let id = d.peer_id.to_string();
                    if seen.insert(id.clone()) {
                        out.push(TransferDeviceItem {
                            id: id.clone(),
                            name: d.name,
                            kind: "device".into(),
                            online: true,
                            peer_id: Some(id),
                        });
                    }
                }
            }
        }
        if let Some(comps) = &self.computers {
            if let Ok(list) = comps.registry().list() {
                for c in list {
                    if c.id == computers::LOCAL {
                        continue;
                    }
                    let peer_str = c.peer.as_ref().map(|p| p.peer.to_string());
                    if seen.insert(c.id.clone()) {
                        out.push(TransferDeviceItem {
                            id: c.id,
                            name: c.name,
                            kind: "computer".into(),
                            online: true,
                            peer_id: peer_str,
                        });
                    }
                }
            }
        }
        out
    }

    pub fn snapshot(&self) -> TransfersSnapshot {
        let mut g = self.inner.lock().unwrap();
        g.expire_pending(now_ms());
        let (mode_str, auto_peers) = match &g.mode {
            ReceiveMode::Ask => ("ask".to_string(), Vec::new()),
            ReceiveMode::Off => ("off".to_string(), Vec::new()),
            ReceiveMode::AutoAcceptFrom(set) => (
                "auto_accept".to_string(),
                set.iter().map(|p| p.to_string()).collect(),
            ),
        };
        TransfersSnapshot {
            ready: true,
            devices: self.known_devices(),
            transfers: g.transfers.clone(),
            pending_offers: g.pending_offers.clone(),
            received: g.received.clone(),
            history: g.history.clone(),
            settings: TransferSettingsView {
                receive_mode: mode_str,
                auto_accept_peers: auto_peers,
                max_bytes: g.limits.max_bytes,
                received_dir: g.received_dir.to_string_lossy().into_owned(),
            },
        }
    }

    /// Submits an incoming offer (`FR-F3`, `FR-F9`, `FR-F10`).
    ///
    /// Enforces:
    /// 1. Registered peer check when `peer_id` is supplied (`FR-F9`, `FR-F10`).
    /// 2. Non-empty file list, file count cap (`MAX_OFFER_FILES`), and `Limits` size check (`FR-F10`).
    /// 3. Path/name cleaning and intra-offer collision disambiguation (`FR-F9`, `#527`).
    /// 4. Receive mode (`Off` refuses immediately; `AutoAcceptFrom` starts receiving immediately;
    ///    `Ask` queues in `pending_offers`).
    pub fn receive_offer(
        &self,
        from: &str,
        peer_id: Option<&str>,
        files: Vec<DeclaredFile>,
    ) -> Result< serde_json::Value, TransferApiError> {
        if files.is_empty() {
            return Err(TransferApiError::BadRequest("the offer has no files".into()));
        }
        if files.len() > ember_network::transfer::names::MAX_OFFER_FILES {
            return Err(TransferApiError::BadRequest("the offer has too many files".into()));
        }
        let mut total: u64 = 0;
        for f in &files {
            total = total
                .checked_add(f.size)
                .ok_or_else(|| TransferApiError::BadRequest("file sizes overflow".into()))?;
        }

        let mut g = self.inner.lock().unwrap();
        // Asked under the lock: a device removed meanwhile is either refused here, or its offer is
        // in the list when `end_device` looks.
        if let Some(pid) = peer_id {
            if !self.is_peer_registered(pid) {
                return Err(TransferApiError::Forbidden("NotRegistered: peer is not a registered device".into()));
            }
        }
        if let Err(e) = g.limits.check_total(total) {
            return Err(TransferApiError::PayloadTooLarge(format!("TooLarge: {e}")));
        }
        if matches!(g.mode, ReceiveMode::Off) {
            return Err(TransferApiError::Forbidden("ReceiveOff: receive mode is off".into()));
        }

        let raw_names: Vec<String> = files.iter().map(|f| f.name.clone()).collect();
        let cleaned_comps = clean_offer_paths(&raw_names);
        let cleaned_names: Vec<String> = cleaned_comps.into_iter().map(|c| c.join("/")).collect();
        let cleaned_files: Vec<DeclaredFile> = files
            .into_iter()
            .zip(cleaned_names.iter())
            .map(|(f, clean)| DeclaredFile {
                name: clean.clone(),
                size: f.size,
                sha256: f.sha256,
            })
            .collect();

        // 128 random bits, so ids never repeat across restarts (`FR-F11`, #773).
        let id = format!("tr-{}", uuid::Uuid::new_v4().simple());

        let auto_accept = match (&g.mode, peer_id.and_then(|p| p.parse::<PeerId>().ok())) {
            (ReceiveMode::AutoAcceptFrom(set), Some(peer)) => set.contains(&peer),
            _ => false,
        };

        let offer = PendingOfferItem {
            id: id.clone(),
            from: from.trim().to_string(),
            peer_id: peer_id.map(String::from),
            files: cleaned_files,
            cleaned_names,
            total,
            created_at: now_ms(),
        };
        g.expire_pending(offer.created_at);
        g.pending_offers.push(offer.clone());
        if !auto_accept {
            g.publish(TransferUpdate::Offered(offer.clone()));
        }
        drop(g);

        if auto_accept {
            let tr = self.accept_offer(&id)?;
            Ok(json!({ "status": "accepted", "id": id, "transfer": tr }))
        } else {
            Ok(json!({ "status": "offered", "id": id, "offer": offer }))
        }
    }

    /// Accepts a pending offer and opens its partial receive writer (`FR-F3`, `FR-F5`).
    pub fn accept_offer(&self, id: &str) -> Result<TransferItem, TransferApiError> {
        let mut g = self.inner.lock().unwrap();
        g.expire_pending(now_ms());
        let pos = g
            .pending_offers
            .iter()
            .position(|o| o.id == id)
            .ok_or_else(|| g.missing_offer(id))?;
        let offer = g.pending_offers.remove(pos);
        let writer = ReceiveWriter::open(
            &g.received_dir,
            &offer.id,
            &offer.from,
            &offer.files,
            g.limits,
        )
        .map_err(|e| TransferApiError::BadRequest(e.to_string()))?;
        let done = writer.total_written();
        g.writers.insert(offer.id.clone(), writer);
        let label = offer
            .cleaned_names
            .first()
            .cloned()
            .unwrap_or_else(|| "file".into());
        let item = TransferItem {
            id: offer.id,
            name: label,
            device: offer.from,
            peer_id: offer.peer_id,
            direction: TransferDirection::Receive,
            total: offer.total,
            done,
            bytes_per_sec: None,
            state: ActiveStatus::Sending,
            files: offer.files,
        };
        g.transfers.insert(0, item.clone());
        g.publish(TransferUpdate::Active(item.clone()));
        Ok(item)
    }

    /// Declines a pending offer (`FR-F3`).
    pub fn decline_offer(&self, id: &str) -> Result<HistoryRecord, TransferApiError> {
        let mut g = self.inner.lock().unwrap();
        let now = now_ms();
        g.expire_pending(now);
        let pos = g
            .pending_offers
            .iter()
            .position(|o| o.id == id)
            .ok_or_else(|| g.missing_offer(id))?;
        let offer = g.pending_offers.remove(pos);
        let rec = offer.ended(TransferResult::Declined, now);
        g.history.insert(0, rec.clone());
        g.save_history();
        g.publish(TransferUpdate::Ended(rec.clone()));
        Ok(rec)
    }

    /// Returns the verified resume byte offset for `file` in transfer `id` (`FR-F5`).
    pub fn resume_offset(&self, id: &str, file: usize) -> Result<u64, TransferApiError> {
        let mut g = self.inner.lock().unwrap();
        if !g.writers.contains_key(id) {
            let tr = g
                .transfers
                .iter()
                .find(|t| t.id == id)
                .cloned()
                .ok_or_else(|| TransferApiError::NotFound(format!("transfer {id} not found")))?;
            let writer = ReceiveWriter::open(
                &g.received_dir,
                &tr.id,
                &tr.device,
                &tr.files,
                g.limits,
            )
            .map_err(|e| TransferApiError::BadRequest(e.to_string()))?;
            g.writers.insert(id.to_string(), writer);
        }
        let writer = g
            .writers
            .get(id)
            .ok_or_else(|| TransferApiError::NotFound(format!("transfer {id} not found")))?;
        writer
            .resume_offset(file)
            .map_err(|e| TransferApiError::BadRequest(e.to_string()))
    }

    /// Appends a chunk to an active transfer (`FR-F5`, `FR-F10`).
    pub fn write_chunk(
        &self,
        id: &str,
        file: usize,
        offset: u64,
        data: &[u8],
        sha256: Option<&str>,
    ) -> Result<TransferItem, TransferApiError> {
        let mut g = self.inner.lock().unwrap();
        let state = g
            .transfers
            .iter()
            .find(|t| t.id == id)
            .map(|t| t.state)
            .ok_or_else(|| TransferApiError::NotFound(format!("transfer {id} not found")))?;
        if state == ActiveStatus::Paused {
            return Err(TransferApiError::Conflict("transfer is paused".into()));
        }
        if state != ActiveStatus::Sending && state != ActiveStatus::Queued {
            return Err(TransferApiError::Conflict(format!(
                "transfer is in state {state:?}"
            )));
        }
        if !g.writers.contains_key(id) {
            let tr = g.transfers.iter().find(|t| t.id == id).cloned().unwrap();
            let writer = ReceiveWriter::open(
                &g.received_dir,
                &tr.id,
                &tr.device,
                &tr.files,
                g.limits,
            )
            .map_err(|e| TransferApiError::BadRequest(e.to_string()))?;
            g.writers.insert(id.to_string(), writer);
        }
        let writer = g.writers.get_mut(id).unwrap();
        let done = writer
            .write_chunk(file, offset, data, sha256)
            .map_err(|e| match e {
                StoreError::LimitExceeded { .. } | StoreError::FileSizeExceeded { .. } => {
                    TransferApiError::PayloadTooLarge(e.to_string())
                }
                StoreError::OffsetMismatch { .. } => TransferApiError::Conflict(e.to_string()),
                _ => TransferApiError::BadRequest(e.to_string()),
            })?;
        let tr = g.transfers.iter_mut().find(|t| t.id == id).unwrap();
        tr.state = ActiveStatus::Sending;
        let changed = tr.done != done;
        tr.done = done;
        let transfer = tr.clone();
        if changed {
            g.publish(TransferUpdate::Active(transfer.clone()));
        }
        Ok(transfer)
    }

    /// Finalizes a transfer, verifying final SHA-256 hashes and moving files to `received_dir`
    /// with mode `0644` (`FR-F5`, `FR-F8`, `FR-F9`).
    pub fn complete_transfer(&self, id: &str) -> Result<Vec<StoredFile>, TransferApiError> {
        let mut g = self.inner.lock().unwrap();
        let writer = g
            .writers
            .remove(id)
            .ok_or_else(|| TransferApiError::NotFound(format!("active transfer {id} not found")))?;
        let stored = writer.finalize().map_err(|e| {
            if let Some(tr) = g.transfers.iter_mut().find(|t| t.id == id) {
                tr.state = ActiveStatus::Failed;
                let transfer = tr.clone();
                g.publish(TransferUpdate::Active(transfer));
            }
            TransferApiError::BadRequest(e.to_string())
        })?;
        if let Some(pos) = g.transfers.iter().position(|t| t.id == id) {
            let mut tr = g.transfers.remove(pos);
            tr.done = tr.total;
            tr.state = ActiveStatus::Done;
            for s in &stored {
                g.received.insert(0, s.clone());
                g.history.insert(
                    0,
                    HistoryRecord {
                        id: tr.id.clone(),
                        name: s.name.clone(),
                        device: tr.device.clone(),
                        direction: tr.direction,
                        size: s.size,
                        result: TransferResult::Done,
                        reason: None,
                        timestamp_ms: now_ms(),
                    },
                );
            }
            g.save_history();
            if !stored.is_empty() {
                g.publish(TransferUpdate::Ended(g.history[0].clone()));
            }
        }
        Ok(stored)
    }

    pub fn pause_transfer(&self, id: &str) -> Result<TransferItem, TransferApiError> {
        let mut g = self.inner.lock().unwrap();
        let tr = g
            .transfers
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| TransferApiError::NotFound(format!("transfer {id} not found")))?;
        if tr.state != ActiveStatus::Sending {
            return Err(TransferApiError::Conflict(format!(
                "cannot pause transfer in state {:?}",
                tr.state
            )));
        }
        tr.state = ActiveStatus::Paused;
        let transfer = tr.clone();
        g.publish(TransferUpdate::Active(transfer.clone()));
        Ok(transfer)
    }

    pub fn resume_transfer(&self, id: &str) -> Result<TransferItem, TransferApiError> {
        let mut g = self.inner.lock().unwrap();
        let tr = g
            .transfers
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| TransferApiError::NotFound(format!("transfer {id} not found")))?;
        if tr.state != ActiveStatus::Paused && tr.state != ActiveStatus::Failed {
            return Err(TransferApiError::Conflict(format!(
                "cannot resume transfer in state {:?}",
                tr.state
            )));
        }
        tr.state = ActiveStatus::Sending;
        let transfer = tr.clone();
        g.publish(TransferUpdate::Active(transfer.clone()));
        Ok(transfer)
    }

    /// Cancels a pending offer or active transfer and removes partial files (`FR-F4`).
    pub fn cancel_transfer(&self, id: &str) -> Result<HistoryRecord, TransferApiError> {
        let mut g = self.inner.lock().unwrap();
        let now = now_ms();
        g.expire_pending(now);
        if let Some(writer) = g.writers.remove(id) {
            writer.abort();
        }
        if let Some(pos) = g.pending_offers.iter().position(|o| o.id == id) {
            let offer = g.pending_offers.remove(pos);
            let rec = offer.ended(TransferResult::Cancelled, now);
            g.history.insert(0, rec.clone());
            g.save_history();
            g.publish(TransferUpdate::Ended(rec.clone()));
            return Ok(rec);
        }
        let pos = g
            .transfers
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| TransferApiError::NotFound(format!("transfer {id} not found")))?;
        let tr = g.transfers.remove(pos);
        let rec = tr.cancelled(now);
        g.history.insert(0, rec.clone());
        g.save_history();
        g.publish(TransferUpdate::Ended(rec.clone()));
        Ok(rec)
    }

    /// Clears transfer history without deleting received files on disk (`FR-F8`).
    pub fn clear_history(&self) {
        let mut g = self.inner.lock().unwrap();
        g.expire_pending(now_ms());
        g.history.clear();
        g.save_history();
    }

    pub fn update_settings(
        &self,
        receive_mode: Option<&str>,
        auto_accept_peers: Option<Vec<String>>,
        max_bytes: Option<u64>,
        received_dir: Option<PathBuf>,
    ) -> Result<TransferSettingsView, TransferApiError> {
        let mut g = self.inner.lock().unwrap();
        // Check the folder first so a refused request changes nothing (`FR-F12`).
        let received_dir = match received_dir {
            Some(dir) => Some(check_received_dir(&g.data_dir, &dir)?),
            None => None,
        };
        if let Some(m) = receive_mode {
            g.mode = match m {
                "ask" => ReceiveMode::Ask,
                "off" => ReceiveMode::Off,
                "auto_accept" => {
                    let mut set = HashSet::new();
                    for p in auto_accept_peers.unwrap_or_default() {
                        let pid = p.parse::<PeerId>().map_err(|e| {
                            TransferApiError::BadRequest(format!("invalid peer_id {p:?}: {e}"))
                        })?;
                        set.insert(pid);
                    }
                    ReceiveMode::AutoAcceptFrom(set)
                }
                other => {
                    return Err(TransferApiError::BadRequest(format!(
                        "unknown receive_mode {other:?}"
                    )))
                }
            };
        }
        if let Some(max) = max_bytes {
            if max == 0 {
                return Err(TransferApiError::BadRequest(
                    "max_bytes must be greater than zero".into(),
                ));
            }
            g.limits = Limits { max_bytes: max };
        }
        if let Some(dir) = received_dir {
            g.received_dir = dir;
        }
        drop(g);
        Ok(self.snapshot().settings)
    }
}

impl TransferManager {
    /// The received file `name` (the path below the received-files folder, `/`-separated, as
    /// the snapshot lists it) as a canonical path inside the current `received_dir` (`FR-F8`,
    /// #1221). A name with an empty, `.` or `..` part, a part with a leading dot (the
    /// `.partial/` folder, and nothing received starts with one, `FR-F9`), a backslash, a NUL or
    /// a drive prefix is [`TransferApiError::BadRequest`]; a path that a symlink carries outside
    /// the folder is [`TransferApiError::Forbidden`]; a missing file or a folder is
    /// [`TransferApiError::NotFound`].
    pub fn received_file(&self, name: &str) -> Result<PathBuf, TransferApiError> {
        let parts = received_name_parts(name)
            .ok_or_else(|| TransferApiError::BadRequest(format!("invalid received file path {name:?}")))?;
        let root = self.inner.lock().unwrap().received_dir.clone();
        let root = std::fs::canonicalize(&root)
            .map_err(|_| TransferApiError::NotFound("the received-files folder is missing".into()))?;
        let mut path = root.clone();
        path.extend(parts);
        let not_found = || TransferApiError::NotFound(format!("received file {name:?} not found"));
        let canonical = std::fs::canonicalize(&path).map_err(|_| not_found())?;
        if !canonical.starts_with(&root) {
            return Err(TransferApiError::Forbidden(format!(
                "received file {name:?} is outside the received-files folder"
            )));
        }
        if !std::fs::metadata(&canonical).map_err(|_| not_found())?.is_file() {
            return Err(not_found());
        }
        Ok(canonical)
    }
}

/// The parts of a received file's name, or `None` when one of them could leave the folder or
/// name something that is not a received file (`FR-F8`, #1221).
fn received_name_parts(name: &str) -> Option<Vec<&str>> {
    use std::path::Component;
    if name.is_empty() || name.contains('\\') || name.contains('\0') {
        return None;
    }
    let parts: Vec<&str> = name.split('/').collect();
    for part in &parts {
        if part.is_empty() || part.starts_with('.') {
            return None;
        }
        let mut comps = Path::new(part).components();
        if !matches!((comps.next(), comps.next()), (Some(Component::Normal(_)), None)) {
            return None;
        }
    }
    Some(parts)
}

/// Checks a requested received-files folder and returns its canonical path (`FR-F12`, #773).
/// The rules are shared with the node (`FR-F13`): [`ember_network::transfer::received_dir::check`].
fn check_received_dir(data_dir: &Path, dir: &Path) -> Result<PathBuf, TransferApiError> {
    ember_network::transfer::received_dir::check(data_dir, dir)
        .map_err(|why| TransferApiError::BadRequest(format!("invalid received_dir: {why}")))
}

#[derive(Deserialize)]
struct CreateOfferBody {
    from: String,
    files: Vec<DeclaredFile>,
}

#[derive(Deserialize)]
struct WriteChunkBody {
    #[serde(default)]
    file: usize,
    offset: u64,
    data_base64: String,
    #[serde(default)]
    sha256: Option<String>,
}

#[derive(Deserialize)]
struct UpdateSettingsBody {
    #[serde(default)]
    receive_mode: Option<String>,
    #[serde(default)]
    auto_accept_peers: Option<Vec<String>>,
    #[serde(default)]
    max_bytes: Option<u64>,
    #[serde(default)]
    received_dir: Option<String>,
}

pub fn router(mgr: Arc<TransferManager>) -> Router {
    Router::new()
        .route("/api/transfers", get(get_snapshot))
        .route("/api/transfers/offers", post(post_offer))
        .route("/api/transfers/offers/{id}/accept", post(post_accept))
        .route("/api/transfers/offers/{id}/decline", post(post_decline))
        .route("/api/transfers/{id}/chunks", post(post_chunk))
        .route("/api/transfers/{id}/resume-offset/{file}", get(get_resume_offset))
        .route("/api/transfers/{id}/complete", post(post_complete))
        .route("/api/transfers/{id}/pause", post(post_pause))
        .route("/api/transfers/{id}/resume", post(post_resume))
        .route("/api/transfers/{id}/cancel", post(post_cancel))
        .route("/api/transfers/history", get(get_history).delete(delete_history))
        .route("/api/transfers/settings", put(put_settings))
        .route("/api/transfers/received/{*path}", get(get_received_file))
        .with_state(mgr)
}

async fn get_snapshot(
    AxumState(mgr): AxumState<Arc<TransferManager>>,
) -> Result<impl IntoResponse, TransferApiError> {
    Ok(Json(mgr.snapshot()))
}

/// How much of a received file is read per body chunk.
const RECEIVED_READ_CHUNK: usize = 64 * 1024;

/// `GET /api/transfers/received/{*path}`: a received file's bytes, streamed (`FR-F8`, #1221).
async fn get_received_file(
    AxumState(mgr): AxumState<Arc<TransferManager>>,
    AxumPath(path): AxumPath<String>,
) -> Result<Response, TransferApiError> {
    use axum::http::header;
    use tokio::io::AsyncReadExt;
    let file = mgr.received_file(&path)?;
    let f = tokio::fs::File::open(&file)
        .await
        .map_err(|_| TransferApiError::NotFound(format!("received file {path:?} not found")))?;
    let len = f
        .metadata()
        .await
        .map_err(|e| TransferApiError::Internal(format!("reading a received file failed: {e}")))?
        .len();
    // Only the length the file had when it was opened is sent, so the body matches the
    // `Content-Length` even if the file grows meanwhile.
    let stream = futures::stream::try_unfold((f.take(len), vec![0u8; RECEIVED_READ_CHUNK]), |(mut f, mut buf)| async move {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            return Ok::<_, std::io::Error>(None);
        }
        let chunk = axum::body::Bytes::copy_from_slice(&buf[..n]);
        Ok(Some((chunk, (f, buf))))
    });
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_LENGTH, len.to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ],
        axum::body::Body::from_stream(stream),
    )
        .into_response())
}

/// The sender is the device the transport authenticated (`FR-F9`), whatever the body says:
/// auto-accept decides by it.
async fn post_offer(
    AxumState(mgr): AxumState<Arc<TransferManager>>,
    caller: axum::http::Extensions,
    Json(body): Json<CreateOfferBody>,
) -> Result<impl IntoResponse, TransferApiError> {
    let peer = connected_peer(&caller).map(|p| p.to_string());
    let val = mgr.receive_offer(&body.from, peer.as_deref(), body.files)?;
    Ok((StatusCode::CREATED, Json(val)))
}

async fn post_accept(
    AxumState(mgr): AxumState<Arc<TransferManager>>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, TransferApiError> {
    Ok(Json(mgr.accept_offer(&id)?))
}

async fn post_decline(
    AxumState(mgr): AxumState<Arc<TransferManager>>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, TransferApiError> {
    Ok(Json(mgr.decline_offer(&id)?))
}

async fn post_chunk(
    AxumState(mgr): AxumState<Arc<TransferManager>>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<WriteChunkBody>,
) -> Result<impl IntoResponse, TransferApiError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(body.data_base64.trim())
        .map_err(|e| TransferApiError::BadRequest(format!("invalid base64 chunk: {e}")))?;
    let tr = mgr.write_chunk(&id, body.file, body.offset, &bytes, body.sha256.as_deref())?;
    Ok(Json(tr))
}

async fn get_resume_offset(
    AxumState(mgr): AxumState<Arc<TransferManager>>,
    AxumPath((id, file)): AxumPath<(String, usize)>,
) -> Result<impl IntoResponse, TransferApiError> {
    let offset = mgr.resume_offset(&id, file)?;
    Ok(Json(json!({ "id": id, "file": file, "offset": offset })))
}

async fn post_complete(
    AxumState(mgr): AxumState<Arc<TransferManager>>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, TransferApiError> {
    let stored = mgr.complete_transfer(&id)?;
    Ok(Json(json!({ "stored": stored })))
}

async fn post_pause(
    AxumState(mgr): AxumState<Arc<TransferManager>>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, TransferApiError> {
    Ok(Json(mgr.pause_transfer(&id)?))
}

async fn post_resume(
    AxumState(mgr): AxumState<Arc<TransferManager>>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, TransferApiError> {
    Ok(Json(mgr.resume_transfer(&id)?))
}

async fn post_cancel(
    AxumState(mgr): AxumState<Arc<TransferManager>>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, TransferApiError> {
    Ok(Json(mgr.cancel_transfer(&id)?))
}

async fn get_history(
    AxumState(mgr): AxumState<Arc<TransferManager>>,
) -> Result<impl IntoResponse, TransferApiError> {
    Ok(Json(mgr.snapshot().history))
}

async fn delete_history(
    AxumState(mgr): AxumState<Arc<TransferManager>>,
) -> Result<impl IntoResponse, TransferApiError> {
    mgr.clear_history();
    Ok(Json(json!({ "cleared": true })))
}

async fn put_settings(
    AxumState(mgr): AxumState<Arc<TransferManager>>,
    Json(body): Json<UpdateSettingsBody>,
) -> Result<impl IntoResponse, TransferApiError> {
    let settings = mgr.update_settings(
        body.receive_mode.as_deref(),
        body.auto_accept_peers,
        body.max_bytes,
        body.received_dir.map(PathBuf::from),
    )?;
    Ok(Json(settings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_f3_receiver_records_an_expired_offer_without_a_sender() {
        let dir = tempfile::tempdir().unwrap();
        let receiver = TransferManager::new(dir.path(), None, None);
        let offer = receiver.receive_offer("laptop", None, vec![DeclaredFile {
            name: "late.bin".into(),
            size: 12,
            sha256: None,
        }]).unwrap();
        let id = offer["id"].as_str().unwrap();
        receiver.inner.lock().unwrap().pending_offers[0].created_at = now_ms() - 301_000;

        let snapshot = receiver.snapshot();
        assert!(snapshot.pending_offers.is_empty());
        assert!(snapshot.transfers.is_empty());
        assert_eq!(snapshot.history.len(), 1);
        assert_eq!(snapshot.history[0].id, id);
        assert_eq!(serde_json::to_value(snapshot.history[0].result).unwrap(), "expired");
        assert!(receiver.accept_offer(id).is_err());
        assert!(receiver.decline_offer(id).is_err());
        assert!(!dir.path().join("received/.partial").exists());
    }

    #[test]
    fn fr_f3_receiver_refuses_a_late_first_answer() {
        let dir = tempfile::tempdir().unwrap();
        let receiver = TransferManager::new(dir.path(), None, None);
        let offer = receiver.receive_offer("laptop", None, vec![DeclaredFile {
            name: "late.bin".into(),
            size: 12,
            sha256: None,
        }]).unwrap();
        let id = offer["id"].as_str().unwrap();
        receiver.inner.lock().unwrap().pending_offers[0].created_at = now_ms() - 301_000;

        let error = receiver.accept_offer(id).unwrap_err().into_response();
        assert_eq!(error.status(), StatusCode::GONE);
        assert!(!dir.path().join("received/.partial").exists());
    }
}
