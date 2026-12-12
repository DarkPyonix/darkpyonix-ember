//! Transfer work (SPEC `FR-X9d`): the `Transfer*` kinds, carried out by the node's file receiver
//! ([`crate::transfers`], `FR-F13`). Each call of the server's relay is one unit of work.
//!
//! The unary kinds answer one `Output`. A `TransferWrite` first takes its bytes from `FileChunk`
//! inputs (`super::files::receive`) and then writes them ([`write`]). The receiver writes and
//! hashes files, so every call runs off the async threads.

use ember_network::transfer::store::{DeclaredFile, HistoryRecord, StoredFile, TransferDirection, TransferResult};
use ember_network::work as wire;
use ember_network::work::{output, transfer_offered, work, RefusalCode};

use super::out;
use crate::api::Node;
use crate::transfers::{Offer, Offered, PendingOffer, ReceivePolicy, Receiver, RecvError, Snapshot, Status, Transfer};

/// The refusal for a failed receiver call. The message keeps the receiver's words
/// (`ReceiveOff`, `NoSpace`, `SHA-256 mismatch`), which clients match.
fn refusal(error: &RecvError) -> wire::Output {
    let code = match error {
        RecvError::NotFound(_) => RefusalCode::NotFound,
        RecvError::Expired(_) => RefusalCode::TransferExpired,
        RecvError::BadRequest(_) => RefusalCode::BadRequest,
        RecvError::ReceiveOff(_) => RefusalCode::ReceiveOff,
        RecvError::TooLarge(_) => RefusalCode::TooLarge,
        RecvError::Conflict(_) => RefusalCode::Conflict,
        RecvError::NoSpace(_) => RefusalCode::NoSpace,
        RecvError::Internal(_) => RefusalCode::Internal,
    };
    wire::refused(code, error.to_string())
}

/// Runs a receiver call off the async threads.
async fn on_receiver<T, F>(node: &Node, f: F) -> Result<T, Box<wire::Output>>
where
    T: Send + 'static,
    F: FnOnce(&Receiver) -> Result<T, RecvError> + Send + 'static,
{
    let receiver = node.transfers().clone();
    match tokio::task::spawn_blocking(move || f(&receiver)).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(Box::new(refusal(&error))),
        Err(error) => Err(Box::new(wire::refused(RefusalCode::Internal, error.to_string()))),
    }
}

/// Carries out a unary transfer kind.
pub(super) async fn unary(node: &Node, kind: work::Kind) -> wire::Output {
    let answer = match kind {
        work::Kind::TransferState(_) => {
            on_receiver(node, |r| r.snapshot()).await.map(|s| output::Kind::TransferState(state(s)))
        }
        work::Kind::TransferOffer(offer) => {
            let offer = Offer {
                from: offer.from,
                peer_id: offer.peer_id,
                files: offer.files.into_iter().map(declared).collect(),
                owner: offer.owner,
            };
            on_receiver(node, move |r| r.offer(offer)).await.map(|offered| {
                let kind = match offered {
                    Offered::Accepted(t) => transfer_offered::Kind::Accepted(row(t)),
                    Offered::Waiting(p) => transfer_offered::Kind::Offered(pending(p)),
                };
                output::Kind::TransferOffered(wire::TransferOffered { kind: Some(kind) })
            })
        }
        work::Kind::TransferAnswer(answer) if answer.accept => {
            on_receiver(node, move |r| r.accept(&answer.id)).await.map(|t| output::Kind::TransferRow(row(t)))
        }
        work::Kind::TransferAnswer(answer) => {
            on_receiver(node, move |r| r.decline(&answer.id)).await.map(|h| output::Kind::TransferRecord(record(h)))
        }
        work::Kind::TransferResumeOffset(at) => on_receiver(node, move |r| r.resume_offset(&at.id, at.file as usize))
            .await
            .map(|offset| output::Kind::TransferOffset(wire::TransferOffset { offset })),
        work::Kind::TransferControl(control) => {
            let id = control.id;
            match wire::TransferOp::try_from(control.op) {
                Ok(wire::TransferOp::Complete) => on_receiver(node, move |r| r.complete(&id)).await.map(|files| {
                    output::Kind::TransferStored(wire::TransferStoredList { files: files.into_iter().map(stored).collect() })
                }),
                Ok(wire::TransferOp::Pause) => {
                    on_receiver(node, move |r| r.pause(&id)).await.map(|t| output::Kind::TransferRow(row(t)))
                }
                Ok(wire::TransferOp::Resume) => {
                    on_receiver(node, move |r| r.resume(&id)).await.map(|t| output::Kind::TransferRow(row(t)))
                }
                Ok(wire::TransferOp::Cancel) => {
                    on_receiver(node, move |r| r.cancel(&id)).await.map(|h| output::Kind::TransferRecord(record(h)))
                }
                Ok(wire::TransferOp::Unspecified) | Err(_) => {
                    Err(Box::new(wire::refused(RefusalCode::BadRequest, format!("unknown transfer operation {}", control.op))))
                }
            }
        }
        work::Kind::TransferHistoryClear(_) => {
            on_receiver(node, |r| r.clear_history()).await.map(|()| output::Kind::Done(wire::Done {}))
        }
        other => Err(Box::new(wire::refused(RefusalCode::Internal, format!("{} is not transfer work", wire::work_name(&other))))),
    };
    match answer {
        Ok(kind) => out(kind),
        Err(refusal) => *refusal,
    }
}

/// Writes the bytes of a `TransferWrite` at its offset (`FR-F5`).
pub(super) async fn write(node: &Node, write: wire::TransferWrite, data: Vec<u8>) -> wire::Output {
    match on_receiver(node, move |r| r.write(&write.id, write.file as usize, write.offset, &data)).await {
        Ok(t) => out(output::Kind::TransferRow(row(t))),
        Err(refusal) => *refusal,
    }
}

fn file(f: DeclaredFile) -> wire::TransferFile {
    wire::TransferFile { name: f.name, size: f.size, sha256: f.sha256 }
}

fn declared(f: wire::TransferFile) -> DeclaredFile {
    DeclaredFile { name: f.name, size: f.size, sha256: f.sha256 }
}

fn status(s: Status) -> wire::TransferStatus {
    match s {
        Status::Queued => wire::TransferStatus::Queued,
        Status::Sending => wire::TransferStatus::Sending,
        Status::Paused => wire::TransferStatus::Paused,
        Status::Done => wire::TransferStatus::Done,
        Status::Failed => wire::TransferStatus::Failed,
        Status::Cancelled => wire::TransferStatus::Cancelled,
    }
}

fn direction(d: TransferDirection) -> wire::TransferDirection {
    match d {
        TransferDirection::Send => wire::TransferDirection::Send,
        TransferDirection::Receive => wire::TransferDirection::Receive,
    }
}

fn result(r: TransferResult) -> wire::TransferResult {
    match r {
        TransferResult::Done => wire::TransferResult::Done,
        TransferResult::Failed => wire::TransferResult::Failed,
        TransferResult::Declined => wire::TransferResult::Declined,
        TransferResult::Expired => wire::TransferResult::Expired,
        TransferResult::Cancelled => wire::TransferResult::Cancelled,
    }
}

fn mode(p: ReceivePolicy) -> wire::TransferReceiveMode {
    match p {
        ReceivePolicy::Owner => wire::TransferReceiveMode::Owner,
        ReceivePolicy::Ask => wire::TransferReceiveMode::Ask,
        ReceivePolicy::Off => wire::TransferReceiveMode::Off,
    }
}

fn row(t: Transfer) -> wire::TransferRow {
    wire::TransferRow {
        id: t.id,
        name: t.name,
        device: t.device,
        direction: direction(t.direction) as i32,
        total: t.total,
        done: t.done,
        bytes_per_sec: t.bytes_per_sec,
        state: status(t.state) as i32,
        files: t.files.into_iter().map(file).collect(),
    }
}

fn pending(p: PendingOffer) -> wire::TransferPending {
    wire::TransferPending {
        id: p.id,
        from: p.from,
        peer_id: p.peer_id,
        files: p.files.into_iter().map(file).collect(),
        cleaned_names: p.cleaned_names,
        total: p.total,
        created_at: p.created_at,
        owner: p.owner,
    }
}

fn stored(s: StoredFile) -> wire::TransferStored {
    wire::TransferStored {
        name: s.name,
        path: s.path.to_string_lossy().into_owned(),
        size: s.size,
        sha256: s.sha256,
        from: s.from,
    }
}

fn record(h: HistoryRecord) -> wire::TransferRecord {
    wire::TransferRecord {
        id: h.id,
        name: h.name,
        device: h.device,
        direction: direction(h.direction) as i32,
        size: h.size,
        result: result(h.result) as i32,
        timestamp_ms: h.timestamp_ms,
    }
}

fn state(s: Snapshot) -> wire::TransferState {
    wire::TransferState {
        transfers: s.transfers.into_iter().map(row).collect(),
        pending_offers: s.pending_offers.into_iter().map(pending).collect(),
        received: s.received.into_iter().map(stored).collect(),
        history: s.history.into_iter().map(record).collect(),
        receive_mode: mode(s.policy) as i32,
        max_bytes: s.max_bytes,
        received_dir: s.received_dir.to_string_lossy().into_owned(),
    }
}
