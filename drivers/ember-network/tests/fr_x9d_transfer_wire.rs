//! The transfer kinds of the work wire (SPEC `FR-X9d` criterion 4): every kind, input and answer
//! round-trips through the codec, a transfer write alone takes file chunks and opens a bulk stream.

use std::sync::{Arc, Mutex};

use ember_network::transport::mem::MemNetwork;
use ember_network::work::*;
use ember_network::Network;
use futures::future::BoxFuture;

fn file() -> TransferFile {
    TransferFile { name: "photos/a b.png".into(), size: 1 << 33, sha256: Some("ab".repeat(32)) }
}

fn row() -> TransferRow {
    TransferRow {
        id: "tr-0123456789abcdef0123456789abcdef".into(),
        name: "a b.png".into(),
        device: "MacBook".into(),
        direction: TransferDirection::Receive as i32,
        total: 1 << 33,
        done: 4096,
        bytes_per_sec: Some(1 << 20),
        state: TransferStatus::Sending as i32,
        files: vec![file()],
    }
}

fn pending() -> TransferPending {
    TransferPending {
        id: "tr-1".into(),
        from: "MacBook".into(),
        peer_id: None,
        files: vec![TransferFile { name: "a".into(), size: 1, sha256: None }],
        cleaned_names: vec!["a".into()],
        total: 1,
        created_at: 1_800_000_000_000,
        owner: true,
    }
}

fn record() -> TransferRecord {
    TransferRecord {
        id: "tr-1".into(),
        name: "a".into(),
        device: "MacBook".into(),
        direction: TransferDirection::Receive as i32,
        size: 1,
        result: TransferResult::Declined as i32,
        timestamp_ms: 1_800_000_000_001,
    }
}

fn stored() -> TransferStored {
    TransferStored {
        name: "a b.png".into(),
        path: "/home/me/.ember-node/received/a b.png".into(),
        size: 12,
        sha256: "cd".repeat(32),
        from: "MacBook".into(),
    }
}

fn works() -> Vec<work::Kind> {
    vec![
        work::Kind::TransferState(Empty {}),
        work::Kind::TransferOffer(TransferOffer {
            from: "MacBook".into(),
            peer_id: Some("peer".into()),
            files: vec![file()],
            owner: true,
        }),
        work::Kind::TransferAnswer(TransferAnswer { id: "tr-1".into(), accept: true }),
        work::Kind::TransferWrite(TransferWrite { id: "tr-1".into(), file: 2, offset: 1 << 33, size: 3 }),
        work::Kind::TransferResumeOffset(TransferResumeOffset { id: "tr-1".into(), file: 2 }),
        work::Kind::TransferControl(TransferControl { id: "tr-1".into(), op: TransferOp::Complete as i32 }),
        work::Kind::TransferHistoryClear(Empty {}),
    ]
}

fn outputs() -> Vec<output::Kind> {
    vec![
        output::Kind::TransferState(TransferState {
            transfers: vec![row()],
            pending_offers: vec![pending()],
            received: vec![stored()],
            history: vec![record()],
            receive_mode: TransferReceiveMode::Ask as i32,
            max_bytes: 4 << 30,
            received_dir: "/home/me/.ember-node/received".into(),
        }),
        output::Kind::TransferOffered(TransferOffered { kind: Some(transfer_offered::Kind::Accepted(row())) }),
        output::Kind::TransferOffered(TransferOffered { kind: Some(transfer_offered::Kind::Offered(pending())) }),
        output::Kind::TransferRow(row()),
        output::Kind::TransferRecord(record()),
        output::Kind::TransferOffset(TransferOffset { offset: 1 << 33 }),
        output::Kind::TransferStored(TransferStoredList { files: vec![stored()] }),
        output::Kind::Refused(Refused {
            code: RefusalCode::NoSpace as i32,
            message: "NoSpace: 5 bytes to receive, 0 bytes free on this computer".into(),
            errno: String::new(),
            actual_sha256: None,
        }),
    ]
}

async fn round_trip<M: prost::Message + Default + PartialEq + std::fmt::Debug>(message: M) {
    let mut wire = Vec::new();
    write_frame(&mut wire, &message).await.unwrap();
    let mut reader = wire.as_slice();
    let back: M = read_frame(&mut reader).await.unwrap().expect("a frame");
    assert_eq!(back, message);
    assert!(read_frame::<_, M>(&mut reader).await.unwrap().is_none(), "one frame, then a clean end");
}

#[tokio::test]
async fn fr_x9d_every_transfer_kind_round_trips() {
    for kind in works() {
        round_trip(Work { kind: Some(kind), context: None, encoding: Encoding::Zstd as i32 }).await;
    }
    round_trip(Input { kind: Some(input::Kind::FileChunk(FileChunk { offset: 1 << 33, data: vec![0, 1, 255] })) }).await;
    for kind in outputs() {
        round_trip(Output { kind: Some(kind) }).await;
    }
    for code in [RefusalCode::TransferExpired, RefusalCode::NoSpace, RefusalCode::ReceiveOff] {
        assert_eq!(RefusalCode::try_from(code as i32).unwrap(), code);
    }
}

#[test]
fn fr_x9d_only_a_transfer_write_takes_file_chunks() {
    let chunk = Input { kind: Some(input::Kind::FileChunk(FileChunk { offset: 0, data: vec![1] })) };
    let cancel = Input { kind: Some(input::Kind::Cancel(Cancel {})) };
    for kind in works() {
        let write = matches!(kind, work::Kind::TransferWrite(_));
        assert_eq!(input_for(&kind, &chunk).is_ok(), write, "{}", work_name(&kind));
        assert_eq!(input_for(&kind, &cancel).is_ok(), write, "{}", work_name(&kind));
        assert_eq!(carries_chunks(&kind), write, "{}", work_name(&kind));
        let work = Work { kind: Some(kind.clone()), encoding: Encoding::Zstd as i32, ..Work::default() };
        let expected = if write { Compression::ZstdChunks } else { Compression::ZstdStream };
        assert_eq!(compression(&work, &kind).unwrap(), expected, "{}", work_name(&kind));
        assert!(work_name(&kind).starts_with("transfer_"));
    }
}

/// A receiver that answers a transfer write with its row and keeps the bytes it was sent.
struct Receiver(Arc<Mutex<Vec<u8>>>);

impl WorkHandler for Receiver {
    fn handle(&self, work: Work, mut inputs: Inputs, mut outputs: Outputs) -> BoxFuture<'static, ()> {
        let received = self.0.clone();
        Box::pin(async move {
            let answer = match work.kind {
                Some(work::Kind::Describe(_)) => {
                    output::Kind::Description(NodeDescription { versions: vec![VERSION.into()], ..Default::default() })
                }
                Some(work::Kind::TransferResumeOffset(_)) => output::Kind::TransferOffset(TransferOffset { offset: 0 }),
                Some(work::Kind::TransferWrite(write)) => {
                    let mut data = Vec::new();
                    while (data.len() as u64) < write.size {
                        let Some(Ok(Input { kind: Some(input::Kind::FileChunk(chunk)) })) = inputs.recv().await else {
                            panic!("expected a file chunk");
                        };
                        data.extend(chunk.data);
                    }
                    *received.lock().unwrap() = data;
                    output::Kind::TransferRow(row())
                }
                other => panic!("unexpected work {other:?}"),
            };
            let _ = outputs.send(&Output { kind: Some(answer) }).await;
        })
    }
}

#[tokio::test]
async fn fr_x9g_a_file_transfer_opens_a_bulk_stream() {
    let net = MemNetwork::new();
    let (server, node) = (Network::in_memory(&net), Network::in_memory(&net));
    node.gate().allow(server.peer_id());
    let mut listener = node.listen(SERVICE).unwrap();
    let received = Arc::new(Mutex::new(Vec::new()));
    let handler: Arc<dyn WorkHandler> = Arc::new(Receiver(received.clone()));
    tokio::spawn(async move {
        while let Some(connection) = listener.accept().await {
            while let Ok(stream) = connection.accept_bi().await {
                tokio::spawn(serve_stream(handler.clone(), stream));
            }
        }
    });

    let client = server.work(node.local_addr());
    assert_eq!(client.transfer_resume_offset("tr-1", 0).await.unwrap(), 0);
    assert_eq!(net.bulk_streams_opened(), 0, "a question about a transfer is interactive");
    let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    assert_eq!(client.transfer_write("tr-1", 0, 0, &data).await.unwrap(), row());
    assert_eq!(net.bulk_streams_opened(), 1);
    assert_eq!(*received.lock().unwrap(), data);
}
