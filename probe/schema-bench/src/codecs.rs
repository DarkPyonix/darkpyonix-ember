//! One codec per candidate format. `encode` starts from the plain Rust message (as the server
//! holds it) and appends the wire bytes to `out`; `decode` reads every field of the wire bytes
//! and returns their [`Sum`], so a zero-copy format pays for reading what it did not copy.

use crate::model::*;

pub trait Codec {
    fn name(&self) -> &'static str;
    fn encode(&self, msg: &Msg, out: &mut Vec<u8>);
    /// `frame` is the frame as the stream reader holds it; a format that can keep slices of it
    /// (prost's `Bytes` fields) does not copy the payload again.
    fn decode(&self, kind: &Msg, frame: &bytes::Bytes) -> u64;
}

pub fn all() -> Vec<Box<dyn Codec>> {
    #[allow(unused_mut)]
    let mut v: Vec<Box<dyn Codec>> = Vec::new();
    #[cfg(feature = "prost")]
    v.push(Box::new(pb::Prost));
    #[cfg(feature = "capnp")]
    v.push(Box::new(cp::Capnp));
    #[cfg(feature = "flatbuffers")]
    v.push(Box::new(fb::Flat::default()));
    #[cfg(feature = "postcard")]
    v.push(Box::new(sd::Postcard));
    #[cfg(feature = "bincode")]
    v.push(Box::new(sd::Bincode));
    #[cfg(feature = "rmp")]
    v.push(Box::new(sd::Rmp));
    #[cfg(feature = "cbor")]
    v.push(Box::new(sd::Cbor));
    #[cfg(feature = "json")]
    v.push(Box::new(sd::Json));
    #[cfg(feature = "hand")]
    v.push(Box::new(hand::Hand));
    v
}

// ---------------------------------------------------------------------------------------------
// serde formats

#[cfg(feature = "serde")]
mod bytes_serde {
    use super::Bytes;
    use base64::Engine;
    use serde::{de, Deserializer, Serializer};
    use std::sync::Arc;

    /// Raw bytes in a binary format; base64 in a text format, as the node's JSON does today.
    impl serde::Serialize for Bytes {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            if s.is_human_readable() {
                s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(self.0.as_slice()))
            } else {
                s.serialize_bytes(&self.0)
            }
        }
    }

    struct V;
    impl<'de> de::Visitor<'de> for V {
        type Value = Bytes;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("bytes")
        }
        fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Bytes, E> {
            Ok(Bytes(Arc::new(v.to_vec())))
        }
        fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<Bytes, E> {
            Ok(Bytes(Arc::new(v)))
        }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Bytes, E> {
            base64::engine::general_purpose::STANDARD.decode(v).map(|b| Bytes(Arc::new(b))).map_err(E::custom)
        }
        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Bytes, A::Error> {
            let mut out = Vec::new();
            while let Some(b) = seq.next_element::<u8>()? {
                out.push(b);
            }
            Ok(Bytes(Arc::new(out)))
        }
    }

    impl<'de> serde::Deserialize<'de> for Bytes {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Bytes, D::Error> {
            // `byte_buf`, not `bytes`: ciborium answers `deserialize_bytes` only for byte strings
            // that fit its 4 KiB scratch buffer and fails on longer ones.
            if d.is_human_readable() {
                d.deserialize_str(V)
            } else {
                d.deserialize_byte_buf(V)
            }
        }
    }
}

#[cfg(feature = "serde")]
mod sd {
    use super::*;

    /// Runs `$body` with `$m` bound to the message inside `$msg`.
    macro_rules! each {
        ($msg:expr, |$m:ident| $body:expr) => {
            match $msg {
                Msg::Exec($m) => $body,
                Msg::Term($m) => $body,
                Msg::Progress($m) => $body,
                Msg::File($m) => $body,
                Msg::List($m) => $body,
            }
        };
    }
    #[cfg(feature = "postcard")]
    pub struct Postcard;
    #[cfg(feature = "postcard")]
    impl Codec for Postcard {
        fn name(&self) -> &'static str {
            "postcard"
        }
        fn encode(&self, msg: &Msg, out: &mut Vec<u8>) {
            each!(msg, |m| { *out = postcard::to_extend(m, std::mem::take(out)).unwrap() })
        }
        fn decode(&self, kind: &Msg, frame: &bytes::Bytes) -> u64 {
            let buf: &[u8] = frame;
            fn de<T: serde::de::DeserializeOwned>(buf: &[u8]) -> T {
                postcard::from_bytes(buf).unwrap()
            }
            match kind {
                Msg::Exec(_) => de::<ExecStart>(buf).sum(),
                Msg::Term(_) => de::<TermChunk>(buf).sum(),
                Msg::Progress(_) => de::<Progress>(buf).sum(),
                Msg::File(_) => de::<FileChunk>(buf).sum(),
                Msg::List(_) => de::<TermList>(buf).sum(),
            }
        }
    }

    #[cfg(feature = "bincode")]
    pub struct Bincode;
    #[cfg(feature = "bincode")]
    impl Codec for Bincode {
        fn name(&self) -> &'static str {
            "bincode 2"
        }
        fn encode(&self, msg: &Msg, out: &mut Vec<u8>) {
            each!(msg, |m| { bincode::serde::encode_into_std_write(m, out, bincode::config::standard()).unwrap(); })
        }
        fn decode(&self, kind: &Msg, frame: &bytes::Bytes) -> u64 {
            let buf: &[u8] = frame;
            fn de<T: serde::de::DeserializeOwned>(buf: &[u8]) -> T {
                bincode::serde::decode_from_slice(buf, bincode::config::standard()).unwrap().0
            }
            match kind {
                Msg::Exec(_) => de::<ExecStart>(buf).sum(),
                Msg::Term(_) => de::<TermChunk>(buf).sum(),
                Msg::Progress(_) => de::<Progress>(buf).sum(),
                Msg::File(_) => de::<FileChunk>(buf).sum(),
                Msg::List(_) => de::<TermList>(buf).sum(),
            }
        }
    }

    #[cfg(feature = "rmp")]
    pub struct Rmp;
    #[cfg(feature = "rmp")]
    impl Codec for Rmp {
        fn name(&self) -> &'static str {
            "MessagePack (rmp-serde)"
        }
        fn encode(&self, msg: &Msg, out: &mut Vec<u8>) {
            each!(msg, |m| { rmp_serde::encode::write(out, m).unwrap(); })
        }
        fn decode(&self, kind: &Msg, frame: &bytes::Bytes) -> u64 {
            let buf: &[u8] = frame;
            fn de<T: serde::de::DeserializeOwned>(buf: &[u8]) -> T {
                rmp_serde::from_slice(buf).unwrap()
            }
            match kind {
                Msg::Exec(_) => de::<ExecStart>(buf).sum(),
                Msg::Term(_) => de::<TermChunk>(buf).sum(),
                Msg::Progress(_) => de::<Progress>(buf).sum(),
                Msg::File(_) => de::<FileChunk>(buf).sum(),
                Msg::List(_) => de::<TermList>(buf).sum(),
            }
        }
    }

    #[cfg(feature = "cbor")]
    pub struct Cbor;
    #[cfg(feature = "cbor")]
    impl Codec for Cbor {
        fn name(&self) -> &'static str {
            "CBOR (ciborium)"
        }
        fn encode(&self, msg: &Msg, out: &mut Vec<u8>) {
            each!(msg, |m| { ciborium::into_writer(m, &mut *out).unwrap(); })
        }
        fn decode(&self, kind: &Msg, frame: &bytes::Bytes) -> u64 {
            let buf: &[u8] = frame;
            fn de<T: serde::de::DeserializeOwned>(buf: &[u8]) -> T {
                ciborium::from_reader(buf).unwrap()
            }
            match kind {
                Msg::Exec(_) => de::<ExecStart>(buf).sum(),
                Msg::Term(_) => de::<TermChunk>(buf).sum(),
                Msg::Progress(_) => de::<Progress>(buf).sum(),
                Msg::File(_) => de::<FileChunk>(buf).sum(),
                Msg::List(_) => de::<TermList>(buf).sum(),
            }
        }
    }

    #[cfg(feature = "json")]
    pub struct Json;
    #[cfg(feature = "json")]
    impl Codec for Json {
        fn name(&self) -> &'static str {
            "JSON (serde_json, base64 bytes)"
        }
        fn encode(&self, msg: &Msg, out: &mut Vec<u8>) {
            each!(msg, |m| { serde_json::to_writer(&mut *out, m).unwrap(); })
        }
        fn decode(&self, kind: &Msg, frame: &bytes::Bytes) -> u64 {
            let buf: &[u8] = frame;
            fn de<T: serde::de::DeserializeOwned>(buf: &[u8]) -> T {
                serde_json::from_slice(buf).unwrap()
            }
            match kind {
                Msg::Exec(_) => de::<ExecStart>(buf).sum(),
                Msg::Term(_) => de::<TermChunk>(buf).sum(),
                Msg::Progress(_) => de::<Progress>(buf).sum(),
                Msg::File(_) => de::<FileChunk>(buf).sum(),
                Msg::List(_) => de::<TermList>(buf).sum(),
            }
        }
    }

}

// ---------------------------------------------------------------------------------------------
// protobuf (prost, bytes fields as `bytes::Bytes`, so decoding a payload does not copy it)

#[cfg(feature = "prost")]
mod pb {
    use super::*;
    use prost::Message;

    pub mod gen {
        include!(concat!(env!("OUT_DIR"), "/bench.rs"));
    }

    fn env(v: &[(String, String)]) -> Vec<gen::Env> {
        v.iter().map(|(k, val)| gen::Env { key: k.clone(), value: val.clone() }).collect()
    }
    fn payload(b: &Bytes) -> bytes::Bytes {
        bytes::Bytes::from_owner(SharedVec(b.0.clone()))
    }
    struct SharedVec(std::sync::Arc<Vec<u8>>);
    impl AsRef<[u8]> for SharedVec {
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }
    fn envsum(v: &[gen::Env]) -> u64 {
        v.iter().map(|e| (e.key.len() + e.value.len()) as u64).sum()
    }

    pub struct Prost;
    impl Codec for Prost {
        fn name(&self) -> &'static str {
            "protobuf (prost)"
        }
        fn encode(&self, msg: &Msg, out: &mut Vec<u8>) {
            match msg {
                Msg::Exec(m) => gen::ExecStart {
                    argv: m.argv.clone(),
                    cwd: m.cwd.clone(),
                    env: env(&m.env),
                    pty: m.pty.map(|(r, c)| gen::PtySize { rows: r.into(), cols: c.into() }),
                }
                .encode(out),
                Msg::Term(m) => gen::TermChunk { term: m.term.clone(), seq: m.seq, data: payload(&m.data) }.encode(out),
                Msg::Progress(m) => {
                    gen::Progress { work: m.work, done: m.done, total: m.total, message: m.message.clone() }.encode(out)
                }
                Msg::File(m) => gen::FileChunk { path: m.path.clone(), offset: m.offset, data: payload(&m.data), last: m.last }
                    .encode(out),
                Msg::List(m) => gen::TermList {
                    terms: m
                        .terms
                        .iter()
                        .map(|t| gen::TermInfo {
                            id: t.id.clone(),
                            title: t.title.clone(),
                            argv: t.argv.clone(),
                            cwd: t.cwd.clone(),
                            pid: t.pid,
                            state: t.state.into(),
                            created_ms: t.created_ms,
                            last_activity_ms: t.last_activity_ms,
                            tags: env(&t.tags),
                            has_screen: t.has_screen,
                        })
                        .collect(),
                }
                .encode(out),
            }
            .unwrap()
        }
        fn decode(&self, kind: &Msg, frame: &bytes::Bytes) -> u64 {
            let buf: &[u8] = frame;
            // Payloads become slices of the frame: no copy.
            let buf = frame.clone();
            match kind {
                Msg::Exec(_) => {
                    let m = gen::ExecStart::decode(buf).unwrap();
                    m.argv.iter().map(|a| a.len() as u64).sum::<u64>()
                        + m.cwd.len() as u64
                        + envsum(&m.env)
                        + m.pty.map_or(0, |p| u64::from(p.rows + p.cols))
                }
                Msg::Term(_) => {
                    let m = gen::TermChunk::decode(buf).unwrap();
                    m.term.len() as u64 + m.seq + m.data.len() as u64
                }
                Msg::Progress(_) => {
                    let m = gen::Progress::decode(buf).unwrap();
                    m.work + m.done + m.total + m.message.len() as u64
                }
                Msg::File(_) => {
                    let m = gen::FileChunk::decode(buf).unwrap();
                    m.path.len() as u64 + m.offset + m.data.len() as u64 + u64::from(m.last)
                }
                Msg::List(_) => {
                    let m = gen::TermList::decode(buf).unwrap();
                    m.terms
                        .iter()
                        .map(|t| {
                            (t.id.len() + t.title.len() + t.cwd.len()) as u64
                                + t.argv.iter().map(|a| a.len() as u64).sum::<u64>()
                                + u64::from(t.pid.unwrap_or(0))
                                + u64::from(t.state)
                                + t.created_ms
                                + t.last_activity_ms
                                + envsum(&t.tags)
                                + u64::from(t.has_screen)
                        })
                        .sum()
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Cap'n Proto (no packing; decode reads in place from the flat buffer)

#[cfg(feature = "capnp")]
mod cp {
    use super::*;
    use capnp::message::{Builder, ReaderOptions};
    use capnp::serialize;

    #[allow(clippy::all, dead_code, unused_parens)]
    pub mod bench_capnp {
        include!(concat!(env!("OUT_DIR"), "/bench_capnp.rs"));
    }
    use bench_capnp::*;

    fn text(t: capnp::Result<capnp::text::Reader>) -> u64 {
        t.unwrap().len() as u64
    }

    fn set_env(mut list: capnp::struct_list::Builder<env::Owned>, v: &[(String, String)]) {
        for (i, (k, val)) in v.iter().enumerate() {
            let mut e = list.reborrow().get(i as u32);
            e.set_key(k.as_str());
            e.set_value(val.as_str());
        }
    }
    fn sum_env(list: capnp::struct_list::Reader<env::Owned>) -> u64 {
        list.iter().map(|e| text(e.get_key()) + text(e.get_value())).sum()
    }
    fn sum_texts(list: capnp::text_list::Reader) -> u64 {
        list.iter().map(|t| t.unwrap().len() as u64).sum()
    }

    pub struct Capnp;
    impl Codec for Capnp {
        fn name(&self) -> &'static str {
            "Cap'n Proto"
        }
        fn encode(&self, msg: &Msg, out: &mut Vec<u8>) {
            let mut message = Builder::new_default();
            match msg {
                Msg::Exec(m) => {
                    let mut r = message.init_root::<exec_start::Builder>();
                    let mut argv = r.reborrow().init_argv(m.argv.len() as u32);
                    for (i, a) in m.argv.iter().enumerate() {
                        argv.set(i as u32, a.as_str());
                    }
                    r.set_cwd(m.cwd.as_str());
                    set_env(r.reborrow().init_env(m.env.len() as u32), &m.env);
                    if let Some((rows, cols)) = m.pty {
                        r.set_has_pty(true);
                        r.set_rows(rows);
                        r.set_cols(cols);
                    }
                }
                Msg::Term(m) => {
                    let mut r = message.init_root::<term_chunk::Builder>();
                    r.set_term(m.term.as_str());
                    r.set_seq(m.seq);
                    r.set_data(&m.data.0);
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
                    r.set_path(m.path.as_str());
                    r.set_offset(m.offset);
                    r.set_data(&m.data.0);
                    r.set_last(m.last);
                }
                Msg::List(m) => {
                    let r = message.init_root::<term_list::Builder>();
                    let mut terms = r.init_terms(m.terms.len() as u32);
                    for (i, t) in m.terms.iter().enumerate() {
                        let mut b = terms.reborrow().get(i as u32);
                        b.set_id(t.id.as_str());
                        b.set_title(t.title.as_str());
                        let mut argv = b.reborrow().init_argv(t.argv.len() as u32);
                        for (j, a) in t.argv.iter().enumerate() {
                            argv.set(j as u32, a.as_str());
                        }
                        b.set_cwd(t.cwd.as_str());
                        if let Some(pid) = t.pid {
                            b.set_has_pid(true);
                            b.set_pid(pid);
                        }
                        b.set_state(t.state);
                        b.set_created_ms(t.created_ms);
                        b.set_last_activity_ms(t.last_activity_ms);
                        set_env(b.reborrow().init_tags(t.tags.len() as u32), &t.tags);
                        b.set_has_screen(t.has_screen);
                    }
                }
            }
            serialize::write_message(&mut *out, &message).unwrap();
        }
        fn decode(&self, kind: &Msg, frame: &bytes::Bytes) -> u64 {
            let buf: &[u8] = frame;
            let mut slice = buf;
            let options = ReaderOptions { traversal_limit_in_words: None, nesting_limit: 64 };
            let message = serialize::read_message_from_flat_slice(&mut slice, options).unwrap();
            match kind {
                Msg::Exec(_) => {
                    let r = message.get_root::<exec_start::Reader>().unwrap();
                    let pty = if r.get_has_pty() { u64::from(r.get_rows()) + u64::from(r.get_cols()) } else { 0 };
                    sum_texts(r.get_argv().unwrap()) + text(r.get_cwd()) + sum_env(r.get_env().unwrap()) + pty
                }
                Msg::Term(_) => {
                    let r = message.get_root::<term_chunk::Reader>().unwrap();
                    text(r.get_term()) + r.get_seq() + r.get_data().unwrap().len() as u64
                }
                Msg::Progress(_) => {
                    let r = message.get_root::<progress::Reader>().unwrap();
                    r.get_work() + r.get_done() + r.get_total() + text(r.get_message())
                }
                Msg::File(_) => {
                    let r = message.get_root::<file_chunk::Reader>().unwrap();
                    text(r.get_path()) + r.get_offset() + r.get_data().unwrap().len() as u64 + u64::from(r.get_last())
                }
                Msg::List(_) => {
                    let r = message.get_root::<term_list::Reader>().unwrap();
                    r.get_terms()
                        .unwrap()
                        .iter()
                        .map(|t| {
                            text(t.get_id())
                                + text(t.get_title())
                                + sum_texts(t.get_argv().unwrap())
                                + text(t.get_cwd())
                                + if t.get_has_pid() { u64::from(t.get_pid()) } else { 0 }
                                + u64::from(t.get_state())
                                + t.get_created_ms()
                                + t.get_last_activity_ms()
                                + sum_env(t.get_tags().unwrap())
                                + u64::from(t.get_has_screen())
                        })
                        .sum()
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// FlatBuffers (official crate and flatc; decode verifies the buffer, as untrusted input needs)

#[cfg(feature = "flatbuffers")]
mod fb {
    use super::*;
    use std::cell::RefCell;

    #[allow(clippy::all, dead_code, unused_imports, non_snake_case, mismatched_lifetime_syntaxes)]
    mod gen {
        include!(concat!(env!("OUT_DIR"), "/bench_generated.rs"));
    }
    use gen::bench as g;

    #[derive(Default)]
    pub struct Flat {
        builder: RefCell<flatbuffers::FlatBufferBuilder<'static>>,
    }

    type B<'a> = flatbuffers::FlatBufferBuilder<'a>;

    fn envs<'a>(b: &mut B<'a>, v: &[(String, String)]) -> flatbuffers::WIPOffset<flatbuffers::Vector<'a, flatbuffers::ForwardsUOffset<g::Env<'a>>>> {
        let items: Vec<_> = v
            .iter()
            .map(|(k, val)| {
                let key = b.create_string(k);
                let value = b.create_string(val);
                g::Env::create(b, &g::EnvArgs { key: Some(key), value: Some(value) })
            })
            .collect();
        b.create_vector(&items)
    }
    fn strings<'a>(b: &mut B<'a>, v: &[String]) -> flatbuffers::WIPOffset<flatbuffers::Vector<'a, flatbuffers::ForwardsUOffset<&'a str>>> {
        let items: Vec<_> = v.iter().map(|s| b.create_string(s)).collect();
        b.create_vector(&items)
    }
    fn os(s: Option<&str>) -> u64 {
        s.map_or(0, |s| s.len() as u64)
    }
    fn sum_env(v: Option<flatbuffers::Vector<flatbuffers::ForwardsUOffset<g::Env>>>) -> u64 {
        v.map_or(0, |v| v.iter().map(|e| os(e.key()) + os(e.value())).sum())
    }
    fn sum_strings(v: Option<flatbuffers::Vector<flatbuffers::ForwardsUOffset<&str>>>) -> u64 {
        v.map_or(0, |v| v.iter().map(|s| s.len() as u64).sum())
    }

    impl Codec for Flat {
        fn name(&self) -> &'static str {
            "FlatBuffers"
        }
        fn encode(&self, msg: &Msg, out: &mut Vec<u8>) {
            let mut b = self.builder.borrow_mut();
            b.reset();
            match msg {
                Msg::Exec(m) => {
                    let argv = strings(&mut b, &m.argv);
                    let cwd = b.create_string(&m.cwd);
                    let env = envs(&mut b, &m.env);
                    let (rows, cols) = m.pty.unwrap_or((0, 0));
                    let root = g::ExecStart::create(
                        &mut b,
                        &g::ExecStartArgs { argv: Some(argv), cwd: Some(cwd), env: Some(env), has_pty: m.pty.is_some(), rows, cols },
                    );
                    b.finish(root, None);
                }
                Msg::Term(m) => {
                    let term = b.create_string(&m.term);
                    let data = b.create_vector(m.data.0.as_slice());
                    let root = g::TermChunk::create(&mut b, &g::TermChunkArgs { term: Some(term), seq: m.seq, data: Some(data) });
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
                    let path = b.create_string(&m.path);
                    let data = b.create_vector(m.data.0.as_slice());
                    let root = g::FileChunk::create(
                        &mut b,
                        &g::FileChunkArgs { path: Some(path), offset: m.offset, data: Some(data), last: m.last },
                    );
                    b.finish(root, None);
                }
                Msg::List(m) => {
                    let items: Vec<_> = m
                        .terms
                        .iter()
                        .map(|t| {
                            let id = b.create_string(&t.id);
                            let title = b.create_string(&t.title);
                            let argv = strings(&mut b, &t.argv);
                            let cwd = b.create_string(&t.cwd);
                            let tags = envs(&mut b, &t.tags);
                            g::TermInfo::create(
                                &mut b,
                                &g::TermInfoArgs {
                                    id: Some(id),
                                    title: Some(title),
                                    argv: Some(argv),
                                    cwd: Some(cwd),
                                    pid: t.pid,
                                    state: t.state,
                                    created_ms: t.created_ms,
                                    last_activity_ms: t.last_activity_ms,
                                    tags: Some(tags),
                                    has_screen: t.has_screen,
                                },
                            )
                        })
                        .collect();
                    let terms = b.create_vector(&items);
                    let root = g::TermList::create(&mut b, &g::TermListArgs { terms: Some(terms) });
                    b.finish(root, None);
                }
            }
            out.extend_from_slice(b.finished_data());
        }
        fn decode(&self, kind: &Msg, frame: &bytes::Bytes) -> u64 {
            let buf: &[u8] = frame;
            match kind {
                Msg::Exec(_) => {
                    let r = flatbuffers::root::<g::ExecStart>(buf).unwrap();
                    let pty = if r.has_pty() { u64::from(r.rows()) + u64::from(r.cols()) } else { 0 };
                    sum_strings(r.argv()) + os(r.cwd()) + sum_env(r.env()) + pty
                }
                Msg::Term(_) => {
                    let r = flatbuffers::root::<g::TermChunk>(buf).unwrap();
                    os(r.term()) + r.seq() + r.data().map_or(0, |d| d.len() as u64)
                }
                Msg::Progress(_) => {
                    let r = flatbuffers::root::<g::Progress>(buf).unwrap();
                    r.work() + r.done() + r.total() + os(r.message())
                }
                Msg::File(_) => {
                    let r = flatbuffers::root::<g::FileChunk>(buf).unwrap();
                    os(r.path()) + r.offset() + r.data().map_or(0, |d| d.len() as u64) + u64::from(r.last())
                }
                Msg::List(_) => {
                    let r = flatbuffers::root::<g::TermList>(buf).unwrap();
                    r.terms().map_or(0, |terms| {
                        terms
                            .iter()
                            .map(|t| {
                                os(t.id())
                                    + os(t.title())
                                    + sum_strings(t.argv())
                                    + os(t.cwd())
                                    + u64::from(t.pid().unwrap_or(0))
                                    + u64::from(t.state())
                                    + t.created_ms()
                                    + t.last_activity_ms()
                                    + sum_env(t.tags())
                                    + u64::from(t.has_screen())
                            })
                            .sum()
                    })
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Hand-written fixed layout: a stand-in for our own schema plus codegen (what compose-rust's
// generator emits): varint lengths, raw bytes, no field tags.

#[cfg(feature = "hand")]
mod hand {
    use super::*;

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
    fn strs(out: &mut Vec<u8>, v: &[String]) {
        varint(out, v.len() as u64);
        for s in v {
            bytes(out, s.as_bytes());
        }
    }
    fn pairs(out: &mut Vec<u8>, v: &[(String, String)]) {
        varint(out, v.len() as u64);
        for (k, val) in v {
            bytes(out, k.as_bytes());
            bytes(out, val.as_bytes());
        }
    }

    struct R<'a>(&'a [u8]);
    impl<'a> R<'a> {
        fn varint(&mut self) -> u64 {
            let mut v = 0u64;
            let mut shift = 0;
            loop {
                let b = self.0[0];
                self.0 = &self.0[1..];
                v |= u64::from(b & 0x7f) << shift;
                if b & 0x80 == 0 {
                    return v;
                }
                shift += 7;
            }
        }
        fn bytes(&mut self) -> &'a [u8] {
            let n = self.varint() as usize;
            let (head, tail) = self.0.split_at(n);
            self.0 = tail;
            head
        }
        fn string(&mut self) -> String {
            String::from_utf8(self.bytes().to_vec()).unwrap()
        }
        fn strs(&mut self) -> Vec<String> {
            (0..self.varint()).map(|_| self.string()).collect()
        }
        fn pairs(&mut self) -> Vec<(String, String)> {
            (0..self.varint()).map(|_| (self.string(), self.string())).collect()
        }
        fn payload(&mut self) -> Bytes {
            Bytes(std::sync::Arc::new(self.bytes().to_vec()))
        }
    }

    pub struct Hand;
    impl Codec for Hand {
        fn name(&self) -> &'static str {
            "own layout (hand-written)"
        }
        fn encode(&self, msg: &Msg, out: &mut Vec<u8>) {
            match msg {
                Msg::Exec(m) => {
                    strs(out, &m.argv);
                    bytes(out, m.cwd.as_bytes());
                    pairs(out, &m.env);
                    let (r, c) = m.pty.unwrap_or((0, 0));
                    out.push(u8::from(m.pty.is_some()));
                    varint(out, r.into());
                    varint(out, c.into());
                }
                Msg::Term(m) => {
                    bytes(out, m.term.as_bytes());
                    varint(out, m.seq);
                    bytes(out, &m.data.0);
                }
                Msg::Progress(m) => {
                    varint(out, m.work);
                    varint(out, m.done);
                    varint(out, m.total);
                    bytes(out, m.message.as_bytes());
                }
                Msg::File(m) => {
                    bytes(out, m.path.as_bytes());
                    varint(out, m.offset);
                    bytes(out, &m.data.0);
                    out.push(u8::from(m.last));
                }
                Msg::List(m) => {
                    varint(out, m.terms.len() as u64);
                    for t in &m.terms {
                        bytes(out, t.id.as_bytes());
                        bytes(out, t.title.as_bytes());
                        strs(out, &t.argv);
                        bytes(out, t.cwd.as_bytes());
                        varint(out, t.pid.map_or(0, |p| u64::from(p) + 1));
                        out.push(t.state);
                        varint(out, t.created_ms);
                        varint(out, t.last_activity_ms);
                        pairs(out, &t.tags);
                        out.push(u8::from(t.has_screen));
                    }
                }
            }
        }
        fn decode(&self, kind: &Msg, frame: &bytes::Bytes) -> u64 {
            let buf: &[u8] = frame;
            let mut r = R(buf);
            match kind {
                Msg::Exec(_) => {
                    let argv = r.strs();
                    let cwd = r.string();
                    let env = r.pairs();
                    let has = r.0[0] == 1;
                    r.0 = &r.0[1..];
                    let (rows, cols) = (r.varint() as u16, r.varint() as u16);
                    ExecStart { argv, cwd, env, pty: has.then_some((rows, cols)) }.sum()
                }
                Msg::Term(_) => TermChunk { term: r.string(), seq: r.varint(), data: r.payload() }.sum(),
                Msg::Progress(_) => Progress { work: r.varint(), done: r.varint(), total: r.varint(), message: r.string() }.sum(),
                Msg::File(_) => {
                    let path = r.string();
                    let offset = r.varint();
                    let data = r.payload();
                    let last = r.0[0] == 1;
                    FileChunk { path, offset, data, last }.sum()
                }
                Msg::List(_) => {
                    let n = r.varint();
                    let terms = (0..n)
                        .map(|_| {
                            let id = r.string();
                            let title = r.string();
                            let argv = r.strs();
                            let cwd = r.string();
                            let pid = r.varint();
                            let state = r.0[0];
                            r.0 = &r.0[1..];
                            let created_ms = r.varint();
                            let last_activity_ms = r.varint();
                            let tags = r.pairs();
                            let has_screen = r.0[0] == 1;
                            r.0 = &r.0[1..];
                            TermInfo {
                                id,
                                title,
                                argv,
                                cwd,
                                pid: (pid > 0).then(|| (pid - 1) as u32),
                                state,
                                created_ms,
                                last_activity_ms,
                                tags,
                                has_screen,
                            }
                        })
                        .collect();
                    TermList { terms }.sum()
                }
            }
        }
    }
}
