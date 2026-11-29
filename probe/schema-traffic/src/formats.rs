//! Each candidate format's encoding of the traffic messages. Only encoding: this probe counts
//! bytes on the wire and what compressing them costs.

use crate::traces::*;

pub trait Format {
    fn name(&self) -> &'static str;
    /// Whether field names or numbers travel with the values (the format survives a peer with
    /// another version of the schema by itself).
    fn tagged(&self) -> bool;
    fn encode(&self, msg: &Msg) -> Vec<u8>;
}

pub fn all() -> Vec<Box<dyn Format>> {
    vec![
        Box::new(pb::Prost),
        Box::new(cp::Capnp),
        Box::new(fb::Flat),
        Box::new(Postcard),
        Box::new(RmpCompact),
        Box::new(RmpNamed),
        Box::new(Cbor),
        Box::new(Json),
        Box::new(Hand),
    ]
}

macro_rules! each {
    ($msg:expr, |$m:ident| $body:expr) => {
        match $msg {
            Msg::Term($m) => $body,
            Msg::Progress($m) => $body,
            Msg::File($m) => $body,
            Msg::Dir($m) => $body,
        }
    };
}

pub struct Postcard;
impl Format for Postcard {
    fn name(&self) -> &'static str {
        "postcard"
    }
    fn tagged(&self) -> bool {
        false
    }
    fn encode(&self, msg: &Msg) -> Vec<u8> {
        each!(msg, |m| postcard::to_stdvec(m).unwrap())
    }
}

pub struct RmpCompact;
impl Format for RmpCompact {
    fn name(&self) -> &'static str {
        "MessagePack (arrays)"
    }
    fn tagged(&self) -> bool {
        false
    }
    fn encode(&self, msg: &Msg) -> Vec<u8> {
        each!(msg, |m| rmp_serde::to_vec(m).unwrap())
    }
}

pub struct RmpNamed;
impl Format for RmpNamed {
    fn name(&self) -> &'static str {
        "MessagePack (named maps)"
    }
    fn tagged(&self) -> bool {
        true
    }
    fn encode(&self, msg: &Msg) -> Vec<u8> {
        each!(msg, |m| rmp_serde::to_vec_named(m).unwrap())
    }
}

pub struct Cbor;
impl Format for Cbor {
    fn name(&self) -> &'static str {
        "CBOR (named maps)"
    }
    fn tagged(&self) -> bool {
        true
    }
    fn encode(&self, msg: &Msg) -> Vec<u8> {
        let mut out = Vec::new();
        each!(msg, |m| ciborium::into_writer(m, &mut out).unwrap());
        out
    }
}

/// JSON as the node's HTTP API sends it today: field names, bytes in base64.
pub struct Json;
impl Format for Json {
    fn name(&self) -> &'static str {
        "JSON (base64 bytes)"
    }
    fn tagged(&self) -> bool {
        true
    }
    fn encode(&self, msg: &Msg) -> Vec<u8> {
        use base64::Engine;
        let b64 = |d: &[u8]| base64::engine::general_purpose::STANDARD.encode(d);
        let v = match msg {
            Msg::Term(m) => serde_json::json!({"term": m.term, "seq": m.seq, "data": b64(&m.data)}),
            Msg::Progress(m) => serde_json::json!({"work": m.work, "done": m.done, "total": m.total, "message": m.message}),
            Msg::File(m) => serde_json::json!({"transfer": m.transfer, "offset": m.offset, "data": b64(&m.data)}),
            Msg::Dir(m) => serde_json::to_value(m).unwrap(),
        };
        serde_json::to_vec(&v).unwrap()
    }
}

/// Our own fixed layout (what a compose-rust style generator emits): varint lengths and
/// numbers, no field tags.
pub struct Hand;
fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}
fn bytes(out: &mut Vec<u8>, b: &[u8]) {
    varint(out, b.len() as u64);
    out.extend_from_slice(b);
}
impl Format for Hand {
    fn name(&self) -> &'static str {
        "own layout"
    }
    fn tagged(&self) -> bool {
        false
    }
    fn encode(&self, msg: &Msg) -> Vec<u8> {
        let mut o = Vec::new();
        match msg {
            Msg::Term(m) => {
                bytes(&mut o, m.term.as_bytes());
                varint(&mut o, m.seq);
                bytes(&mut o, &m.data);
            }
            Msg::Progress(m) => {
                varint(&mut o, m.work);
                varint(&mut o, m.done);
                varint(&mut o, m.total);
                bytes(&mut o, m.message.as_bytes());
            }
            Msg::File(m) => {
                varint(&mut o, m.transfer);
                varint(&mut o, m.offset);
                bytes(&mut o, &m.data);
            }
            Msg::Dir(m) => {
                bytes(&mut o, m.path.as_bytes());
                varint(&mut o, m.entries.len() as u64);
                for e in &m.entries {
                    bytes(&mut o, e.name.as_bytes());
                    o.push(e.kind);
                    varint(&mut o, e.size);
                    varint(&mut o, e.mtime_ms);
                    varint(&mut o, e.mode.into());
                }
            }
        }
        o
    }
}

mod pb {
    use super::*;
    use prost::Message;

    pub mod gen {
        include!(concat!(env!("OUT_DIR"), "/traffic.rs"));
    }

    pub struct Prost;
    impl Format for Prost {
        fn name(&self) -> &'static str {
            "protobuf"
        }
        fn tagged(&self) -> bool {
            true
        }
        fn encode(&self, msg: &Msg) -> Vec<u8> {
            match msg {
                Msg::Term(m) => gen::TermOutput { term: m.term.clone(), seq: m.seq, data: m.data.clone() }.encode_to_vec(),
                Msg::Progress(m) => {
                    gen::Progress { work: m.work, done: m.done, total: m.total, message: m.message.clone() }.encode_to_vec()
                }
                Msg::File(m) => gen::FileChunk { transfer: m.transfer, offset: m.offset, data: m.data.clone() }.encode_to_vec(),
                Msg::Dir(m) => gen::DirListing {
                    path: m.path.clone(),
                    entries: m
                        .entries
                        .iter()
                        .map(|e| gen::DirEntry {
                            name: e.name.clone(),
                            kind: e.kind.into(),
                            size: e.size,
                            mtime_ms: e.mtime_ms,
                            mode: e.mode,
                        })
                        .collect(),
                }
                .encode_to_vec(),
            }
        }
    }
}

mod cp {
    use super::*;
    use capnp::message::Builder;

    #[allow(clippy::all, dead_code, unused_parens)]
    pub mod traffic_capnp {
        include!(concat!(env!("OUT_DIR"), "/traffic_capnp.rs"));
    }
    use traffic_capnp::*;

    pub struct Capnp;
    impl Format for Capnp {
        fn name(&self) -> &'static str {
            "Cap'n Proto"
        }
        fn tagged(&self) -> bool {
            true
        }
        fn encode(&self, msg: &Msg) -> Vec<u8> {
            let mut message = Builder::new_default();
            match msg {
                Msg::Term(m) => {
                    let mut r = message.init_root::<term_output::Builder>();
                    r.set_term(m.term.as_str());
                    r.set_seq(m.seq);
                    r.set_data(&m.data);
                }
                Msg::Progress(m) => {
                    let mut r = message.init_root::<progress::Builder>();
                    r.set_work(m.work);
                    r.set_done(m.done);
                    r.set_total(m.total);
                    r.set_message(m.message.as_str());
                }
                Msg::File(m) => {
                    let mut r = message.init_root::<file_chunk::Builder>();
                    r.set_transfer(m.transfer);
                    r.set_offset(m.offset);
                    r.set_data(&m.data);
                }
                Msg::Dir(m) => {
                    let mut r = message.init_root::<dir_listing::Builder>();
                    r.set_path(m.path.as_str());
                    let mut list = r.init_entries(m.entries.len() as u32);
                    for (i, e) in m.entries.iter().enumerate() {
                        let mut b = list.reborrow().get(i as u32);
                        b.set_name(e.name.as_str());
                        b.set_kind(e.kind);
                        b.set_size(e.size);
                        b.set_mtime_ms(e.mtime_ms);
                        b.set_mode(e.mode);
                    }
                }
            }
            let mut out = Vec::new();
            capnp::serialize::write_message(&mut out, &message).unwrap();
            out
        }
    }
}

mod fb {
    use super::*;

    #[allow(clippy::all, dead_code, unused_imports, non_snake_case, mismatched_lifetime_syntaxes)]
    mod gen {
        include!(concat!(env!("OUT_DIR"), "/traffic_generated.rs"));
    }
    use gen::traffic as g;

    pub struct Flat;
    impl Format for Flat {
        fn name(&self) -> &'static str {
            "FlatBuffers"
        }
        fn tagged(&self) -> bool {
            true
        }
        fn encode(&self, msg: &Msg) -> Vec<u8> {
            let mut b = flatbuffers::FlatBufferBuilder::new();
            match msg {
                Msg::Term(m) => {
                    let term = b.create_string(&m.term);
                    let data = b.create_vector(m.data.as_slice());
                    let root = g::TermOutput::create(&mut b, &g::TermOutputArgs { term: Some(term), seq: m.seq, data: Some(data) });
                    b.finish(root, None);
                }
                Msg::Progress(m) => {
                    let message = b.create_string(&m.message);
                    let root = g::Progress::create(
                        &mut b,
                        &g::ProgressArgs { work: m.work, done: m.done, total: m.total, message: Some(message) },
                    );
                    b.finish(root, None);
                }
                Msg::File(m) => {
                    let data = b.create_vector(m.data.as_slice());
                    let root = g::FileChunk::create(&mut b, &g::FileChunkArgs { transfer: m.transfer, offset: m.offset, data: Some(data) });
                    b.finish(root, None);
                }
                Msg::Dir(m) => {
                    let path = b.create_string(&m.path);
                    let items: Vec<_> = m
                        .entries
                        .iter()
                        .map(|e| {
                            let name = b.create_string(&e.name);
                            g::DirEntry::create(
                                &mut b,
                                &g::DirEntryArgs { name: Some(name), kind: e.kind, size: e.size, mtime_ms: e.mtime_ms, mode: e.mode },
                            )
                        })
                        .collect();
                    let entries = b.create_vector(&items);
                    let root = g::DirListing::create(&mut b, &g::DirListingArgs { path: Some(path), entries: Some(entries) });
                    b.finish(root, None);
                }
            }
            b.finished_data().to_vec()
        }
    }
}
