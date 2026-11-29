//! Wire bytes of realistic traffic per format, with our framing, letify-link's records and
//! TCP/IP, and what compression and coalescing change. Prints one tab separated ROW per
//! measurement; the analysis turns them into tables.
//!
//! Wire model (one direction, acknowledgements going back not counted):
//! - our frame: varint length + body (#1175);
//! - letify-link 3.0.7: one data frame per stream write, at most 48 KiB of payload each, every
//!   data frame sealed into its own record: 13 bytes frame header + 12 bytes record header +
//!   16 bytes Noise tag = 41 bytes (frame.rs HDR, RECORD_HDR, TAG);
//! - TCP over IPv4 with timestamps: 52 bytes per segment of at most 1448 bytes. Records
//!   produced at the same instant share segments; records produced at different instants go
//!   in their own segments (Nagle is off on letify's sockets).

mod formats;
mod traces;

use std::io::Write;
use std::time::Instant;

use formats::Format;
use traces::{Event, Msg, TermOutput, Trace};

const LETIFY_CHUNK: usize = 48 * 1024;
const LETIFY_OVERHEAD: usize = 13 + 12 + 16;
const MSS: usize = 1448;
const TCP_IP: usize = 52;

fn varint_len(mut v: usize) -> usize {
    let mut n = 1;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

#[derive(Default, Clone, Copy)]
struct Wire {
    messages: usize,
    useful: usize,
    body: usize,
    framed: usize,
    letify: usize,
    tcp: usize,
}

impl Wire {
    fn total(&self) -> usize {
        self.framed + self.letify + self.tcp
    }
}

/// Counts the wire bytes of bodies sent at the given instants.
fn wire(bodies: &[(u64, Vec<u8>)], useful: usize) -> Wire {
    let mut w = Wire { messages: bodies.len(), useful, ..Wire::default() };
    let mut group_at = None;
    let mut group_bytes = 0usize;
    let mut flush = |w: &mut Wire, bytes: &mut usize| {
        if *bytes > 0 {
            w.tcp += bytes.div_ceil(MSS) * TCP_IP;
            *bytes = 0;
        }
    };
    for (at, body) in bodies {
        let framed = varint_len(body.len()) + body.len();
        let records = framed.div_ceil(LETIFY_CHUNK).max(1);
        w.body += body.len();
        w.framed += framed;
        w.letify += records * LETIFY_OVERHEAD;
        if group_at != Some(*at) {
            flush(&mut w, &mut group_bytes);
            group_at = Some(*at);
        }
        group_bytes += framed + records * LETIFY_OVERHEAD;
    }
    flush(&mut w, &mut group_bytes);
    w
}

fn row(section: &str, trace: &str, format: &str, variant: &str, w: Wire, comp_ns: u128, decomp_ns: u128) {
    println!(
        "ROW\t{section}\t{trace}\t{format}\t{variant}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{comp_ns}\t{decomp_ns}",
        w.messages,
        w.useful,
        w.body,
        w.framed,
        w.letify,
        w.tcp,
        w.total()
    );
}

fn encode_all(format: &dyn Format, events: &[Event]) -> Vec<(u64, Vec<u8>)> {
    events.iter().map(|e| (e.at_us, format.encode(&e.msg))).collect()
}

fn useful(events: &[Event]) -> usize {
    events.iter().map(|e| e.msg.useful()).sum()
}

/// Per frame compression with a fallback: a body that does not shrink goes raw. One flag byte
/// says which.
fn per_frame(bodies: &[(u64, Vec<u8>)], compress: impl Fn(&[u8]) -> Vec<u8>, decompress: impl Fn(&[u8], usize) -> Vec<u8>) -> (Vec<(u64, Vec<u8>)>, u128, u128) {
    let start = Instant::now();
    let packed: Vec<(u64, Vec<u8>, bool)> = bodies
        .iter()
        .map(|(at, b)| {
            let c = compress(b);
            if c.len() < b.len() {
                let mut v = Vec::with_capacity(c.len() + 1);
                v.push(1);
                v.extend_from_slice(&c);
                (*at, v, true)
            } else {
                let mut v = Vec::with_capacity(b.len() + 1);
                v.push(0);
                v.extend_from_slice(b);
                (*at, v, false)
            }
        })
        .collect();
    let comp = start.elapsed().as_nanos();
    let start = Instant::now();
    for ((_, v, compressed), (_, original)) in packed.iter().zip(bodies) {
        if *compressed {
            let out = decompress(&v[1..], original.len());
            assert_eq!(out.len(), original.len());
        }
    }
    let decomp = start.elapsed().as_nanos();
    (packed.into_iter().map(|(at, v, _)| (at, v)).collect(), comp, decomp)
}

/// One zstd stream for the whole work stream: the context carries over, and each frame is
/// flushed so the peer can read it at once.
fn zstd_stream(bodies: &[(u64, Vec<u8>)], level: i32) -> (Vec<(u64, Vec<u8>)>, u128, u128) {
    let start = Instant::now();
    let mut enc = zstd::stream::write::Encoder::new(Vec::new(), level).unwrap();
    let mut out = Vec::with_capacity(bodies.len());
    for (at, b) in bodies {
        enc.write_all(b).unwrap();
        enc.flush().unwrap();
        let produced = std::mem::take(enc.get_mut());
        out.push((*at, produced));
    }
    let comp = start.elapsed().as_nanos();
    let start = Instant::now();
    let mut dec = zstd::stream::write::Decoder::new(Vec::new()).unwrap();
    for ((_, chunk), (_, original)) in out.iter().zip(bodies) {
        dec.write_all(chunk).unwrap();
        dec.flush().unwrap();
        let got = std::mem::take(dec.get_mut());
        assert_eq!(got.len(), original.len());
    }
    let decomp = start.elapsed().as_nanos();
    (out, comp, decomp)
}

fn kind_of(trace: &Trace) -> &'static str {
    match trace.events.first().map(|e| &e.msg) {
        Some(Msg::Term(_)) => "term",
        Some(Msg::Progress(_)) => "progress",
        Some(Msg::File(_)) => "file",
        Some(Msg::Dir(_)) => "dir",
        None => "",
    }
}

/// The terminal chunks produced within `window_us` of the first of a group, sent as one.
fn coalesce(events: &[Event], window_us: u64) -> Vec<Event> {
    let mut out: Vec<Event> = Vec::new();
    for e in events {
        let Msg::Term(t) = &e.msg else { unreachable!() };
        if let Some(Event { at_us, msg: Msg::Term(last) }) = out.last_mut() {
            if e.at_us - *at_us <= window_us {
                last.data.extend_from_slice(&t.data);
                last.seq = t.seq;
                continue;
            }
        }
        out.push(Event { at_us: e.at_us, msg: Msg::Term(TermOutput { term: t.term.clone(), seq: t.seq, data: t.data.clone() }) });
    }
    // Sent when the window closes.
    for e in &mut out {
        e.at_us += window_us;
    }
    out
}

fn main() {
    println!("TRAFFIC os={} arch={}", std::env::consts::OS, std::env::consts::ARCH);
    let traces = traces::all();
    let training = traces::training();
    let formats = formats::all();

    // 1. Every format, no compression.
    for t in &traces {
        let u = useful(&t.events);
        for f in &formats {
            let bodies = encode_all(f.as_ref(), &t.events);
            row("plain", &t.name, f.name(), "none", wire(&bodies, u), 0, 0);
        }
    }

    // 2. Compression on top of each format.
    for t in &traces {
        let u = useful(&t.events);
        let kind = kind_of(t);
        let small = kind != "file";
        for f in &formats {
            let bodies = encode_all(f.as_ref(), &t.events);
            let (b, c, d) = per_frame(&bodies, lz4_flex::compress_prepend_size, |x, _| lz4_flex::decompress_size_prepended(x).unwrap());
            row("compressed", &t.name, f.name(), "lz4 per frame", wire(&b, u), c, d);
            for level in [1, 3] {
                let (b, c, d) = per_frame(&bodies, |x| zstd::bulk::compress(x, level).unwrap(), |x, n| zstd::bulk::decompress(x, n).unwrap());
                row("compressed", &t.name, f.name(), &format!("zstd-{level} per frame"), wire(&b, u), c, d);
            }
            if small {
                // A dictionary trained on other traffic of the same kind, in the same format.
                let samples: Vec<Vec<u8>> = training
                    .iter()
                    .filter(|tr| kind_of(tr) == kind)
                    .flat_map(|tr| tr.events.iter().map(|e| f.encode(&e.msg)))
                    .collect();
                if let Ok(dict) = zstd::dict::from_samples(&samples, 16 * 1024) {
                    let mut comp = zstd::bulk::Compressor::with_dictionary(3, &dict).unwrap();
                    let mut decomp = zstd::bulk::Decompressor::with_dictionary(&dict).unwrap();
                    let comp = std::cell::RefCell::new(&mut comp);
                    let decomp = std::cell::RefCell::new(&mut decomp);
                    let (b, c, d) = per_frame(
                        &bodies,
                        |x| comp.borrow_mut().compress(x).unwrap(),
                        |x, n| decomp.borrow_mut().decompress(x, n).unwrap(),
                    );
                    row("compressed", &t.name, f.name(), "zstd-3 per frame + 16 KiB dictionary", wire(&b, u), c, d);
                }
            }
            for level in [1, 3] {
                let (b, c, d) = zstd_stream(&bodies, level);
                row("compressed", &t.name, f.name(), &format!("zstd-{level} per stream"), wire(&b, u), c, d);
            }
        }
    }

    // 3. Coalescing terminal output: chunks within a window go as one message.
    let term = &traces[0];
    for window_ms in [0u64, 2, 5, 10, 20] {
        let events = coalesce(&term.events, window_ms * 1000);
        let u = useful(&events);
        for f in formats.iter().filter(|f| matches!(f.name(), "protobuf" | "postcard" | "own layout" | "JSON (base64 bytes)")) {
            let bodies = encode_all(f.as_ref(), &events);
            row("coalesced", &term.name, f.name(), &format!("{window_ms} ms, none"), wire(&bodies, u), 0, 0);
            let (b, c, d) = zstd_stream(&bodies, 3);
            row("coalesced", &term.name, f.name(), &format!("{window_ms} ms, zstd-3 per stream"), wire(&b, u), c, d);
        }
    }
}
