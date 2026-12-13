//! The framing policy of the work wire: negotiated compression and chunk size (SPEC `FR-X9f`).

use std::io::Write;

use prost::Message as _;

use ember_network::work::*;

fn attach() -> work::Kind {
    work::Kind::TermAttach(TermAttach { id: "t1".into(), device: "laptop".into(), ..TermAttach::default() })
}

fn exec() -> work::Kind {
    work::Kind::Exec(ExecStart { program: Some(exec_start::Program::Shell("cargo test".into())), ..ExecStart::default() })
}

fn output(offset: u64, data: &[u8]) -> Output {
    Output {
        kind: Some(output::Kind::TermEvent(TermEvent {
            kind: Some(term_event::Kind::Output(TermOutput { offset, data: data.to_vec() })),
        })),
    }
}

fn code(refusal: Output) -> RefusalCode {
    let Some(output::Kind::Refused(refused)) = refusal.kind else { panic!("not a refusal: {refusal:?}") };
    refused.code()
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[(self.next() % items.len() as u64) as usize]
    }
}

/// Terminal output the way a session produces it: one frame per typed key's echo, then a
/// build log in reads of at most 4 KiB, then a prompt, forty times.
fn terminal_session() -> Vec<Vec<u8>> {
    const CRATES: &[&str] = &["serde", "tokio", "prost", "letify-link", "ember-network", "ember-node", "rustls", "bytes"];
    const WORDS: &[&str] = &["fn", "let", "impl", "match", "Some", "None", "node", "work", "stream", "frame"];
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut reads = Vec::new();
    for _ in 0..40 {
        let command = format!("cargo {} -p {}", rng.pick(WORDS), rng.pick(CRATES));
        reads.extend(command.bytes().map(|b| vec![b]));
        reads.push(b"\r\n".to_vec());
        let mut log = Vec::new();
        for _ in 0..(20 + rng.next() % 80) {
            let line = format!(
                "\x1b[1m\x1b[32m   Compiling\x1b[0m {} v0.{}.{}\r\n",
                rng.pick(CRATES),
                rng.next() % 30,
                rng.next() % 20
            );
            log.extend_from_slice(line.as_bytes());
        }
        reads.extend(log.chunks(4096).map(<[u8]>::to_vec));
        reads.push(b"someone@mac darkpyonix-ember % ".to_vec());
    }
    reads
}

#[test]
fn fr_x9f_a_work_without_an_encoding_gets_plain_frames() {
    let work = Work { kind: Some(exec()), ..Work::default() };
    assert_eq!(compression(&work, work_kind(&work).unwrap()).unwrap(), Compression::None);
}

#[test]
fn fr_x9f_an_encoding_this_node_lacks_is_refused() {
    let work = Work { kind: Some(exec()), encoding: 99, ..Work::default() };
    let refusal = compression(&work, work_kind(&work).unwrap()).expect_err("encoding 99 does not exist");
    assert_eq!(code(*refusal), RefusalCode::UnsupportedEncoding);
}

#[test]
fn fr_x9f_kinds_of_small_messages_use_one_zstd_stream() {
    for kind in [exec(), attach()] {
        let work = Work { kind: Some(kind), encoding: Encoding::Zstd as i32, ..Work::default() };
        assert_eq!(compression(&work, work_kind(&work).unwrap()).unwrap(), Compression::ZstdStream);
    }
    assert!(ENCODINGS.contains(&Encoding::Zstd), "a node lists the encodings it supports");
}

#[tokio::test]
async fn fr_x9f_frames_round_trip_in_every_compression() {
    let reads = terminal_session();
    for mode in [Compression::None, Compression::ZstdStream, Compression::ZstdChunks] {
        let mut writer = FrameWriter::new(mode).unwrap();
        let mut wire = Vec::new();
        let mut offset = 0;
        for data in &reads {
            writer.write(&mut wire, &output(offset, data)).await.unwrap();
            offset += data.len() as u64;
        }
        let mut reader = FrameReader::new(mode).unwrap();
        let mut stream = wire.as_slice();
        let mut offset = 0;
        for data in &reads {
            let back: Output = reader.read(&mut stream).await.unwrap().expect("a frame");
            assert_eq!(back, output(offset, data), "{mode:?}");
            offset += data.len() as u64;
        }
        assert!(reader.read::<_, Output>(&mut stream).await.unwrap().is_none(), "{mode:?}: a clean end");
    }
}

#[test]
fn fr_x9f_a_zstd_stream_shrinks_a_terminal_session() {
    let reads = terminal_session();
    let mut plain = FrameWriter::new(Compression::None).unwrap();
    let mut packed = FrameWriter::new(Compression::ZstdStream).unwrap();
    let (mut plain_bytes, mut packed_bytes, mut offset) = (0usize, 0usize, 0u64);
    for data in &reads {
        let message = output(offset, data);
        plain_bytes += plain.frame(&message).unwrap().len();
        packed_bytes += packed.frame(&message).unwrap().len();
        offset += data.len() as u64;
    }
    let ratio = packed_bytes as f64 / plain_bytes as f64;
    println!("terminal session: {} frames, plain {plain_bytes} bytes, zstd stream {packed_bytes} bytes, ratio {ratio:.3}", reads.len());
    assert!(ratio <= 0.80, "a zstd stream puts {ratio:.3} of the plain bytes in frames");
}

#[test]
fn fr_x9f_an_incompressible_chunk_goes_raw_and_a_compressible_one_shrinks() {
    let mut rng = Rng(42);
    let noise: Vec<u8> = (0..MAX_CHUNK).map(|_| rng.next() as u8).collect();
    let text: Vec<u8> = "    let frame = writer.frame(&message)?;\n".bytes().cycle().take(MAX_CHUNK).collect();
    let mut writer = FrameWriter::new(Compression::ZstdChunks).unwrap();
    let mut reader = FrameReader::new(Compression::ZstdChunks).unwrap();
    for (data, compressible) in [(noise, false), (text, true)] {
        let message = output(0, &data);
        let frame = writer.frame(&message).unwrap();
        let length = prost::encoding::decode_varint(&mut frame.as_slice()).unwrap() as usize;
        let body = frame[frame.len() - length..].to_vec();
        assert_eq!(body[0], u8::from(compressible), "the flag byte");
        if compressible {
            assert!(body.len() < data.len() / 4, "text shrinks: {} of {}", body.len(), data.len());
        } else {
            assert_eq!(body.len(), message.encoded_len() + 1, "noise goes raw behind its flag");
        }
        let plain = reader.decode(body).unwrap();
        assert_eq!(<Output as prost::Message>::decode(plain.as_slice()).unwrap(), message);
    }
}

#[test]
fn fr_x9f_a_frame_that_decompresses_past_the_limit_is_a_bad_frame() {
    let zeros = vec![0u8; MAX_FRAME * 2];

    let mut body = vec![1u8];
    body.extend(zstd::bulk::compress(&zeros, 3).unwrap());
    let error = FrameReader::new(Compression::ZstdChunks).unwrap().decode(body).expect_err("past the limit");
    assert!(matches!(error, FrameError::Compression(_)), "{error:?}");
    assert_eq!(code(error.refusal()), RefusalCode::BadFrame);

    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 3).unwrap();
    encoder.write_all(&zeros).unwrap();
    encoder.flush().unwrap();
    let body = std::mem::take(encoder.get_mut());
    let error = FrameReader::new(Compression::ZstdStream).unwrap().decode(body).expect_err("past the limit");
    assert!(matches!(error, FrameError::Compression(_)), "{error:?}");

    let error = FrameReader::new(Compression::ZstdChunks).unwrap().decode(vec![7, 1, 2]).expect_err("a bad flag");
    assert!(matches!(error, FrameError::Compression(_)), "{error:?}");
}

#[test]
fn fr_x9f_a_chunk_fits_one_letify_data_frame() {
    const LETIFY_CHUNK: usize = 48 * 1024;
    let message = output(u64::MAX, &vec![0x5a; MAX_CHUNK]);
    let plain = FrameWriter::new(Compression::None).unwrap().frame(&message).unwrap();
    assert!(plain.len() <= LETIFY_CHUNK, "a plain frame of one chunk is {} bytes", plain.len());
    let flagged = FrameWriter::new(Compression::ZstdChunks).unwrap().frame(&message).unwrap();
    assert!(flagged.len() <= LETIFY_CHUNK, "a flagged frame of one chunk is {} bytes", flagged.len());
}
