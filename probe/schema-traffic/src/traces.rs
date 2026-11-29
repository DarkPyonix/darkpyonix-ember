//! Synthetic but realistic traffic, the same on every run (a fixed xorshift seed).
//!
//! - A terminal session: typing with echoes, command output in PTY-read sized chunks, a build
//!   log burst and full-screen redraws, each chunk with the time it was produced.
//! - A progress stream: git-clone style progress lines.
//! - File transfers: 16 MiB of incompressible bytes and of source text, at several chunk sizes.
//! - Directory listings: 2000 entries, as one message and in batches of 100.

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct TermOutput {
    pub term: String,
    pub seq: u64,
    #[serde(with = "serde_bytes")]
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Progress {
    pub work: u64,
    pub done: u64,
    pub total: u64,
    pub message: String,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct FileChunk {
    pub transfer: u64,
    pub offset: u64,
    #[serde(with = "serde_bytes")]
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct DirEntry {
    pub name: String,
    pub kind: u8,
    pub size: u64,
    pub mtime_ms: u64,
    pub mode: u32,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct DirListing {
    pub path: String,
    pub entries: Vec<DirEntry>,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Term(TermOutput),
    Progress(Progress),
    File(FileChunk),
    Dir(DirListing),
}

impl Msg {
    /// The bytes the user wanted moved: terminal and file payload, the text of a progress
    /// line, and each listing entry's name with 8 bytes each for its numbers.
    pub fn useful(&self) -> usize {
        match self {
            Msg::Term(m) => m.data.len(),
            Msg::Progress(m) => m.message.len() + 16,
            Msg::File(m) => m.data.len(),
            Msg::Dir(m) => m.entries.iter().map(|e| e.name.len() + 8 * 3 + 1).sum(),
        }
    }
}

/// One message and when it was produced, in microseconds from the start of the trace.
#[derive(Clone, Debug)]
pub struct Event {
    pub at_us: u64,
    pub msg: Msg,
}

pub struct Trace {
    pub name: String,
    pub events: Vec<Event>,
}

pub struct Rng(u64);
impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

const CRATES: &[&str] = &[
    "serde", "tokio", "prost", "letify-link", "ember-network", "ember-node", "hyper", "axum", "futures",
    "alacritty_terminal", "portable-pty", "sysinfo", "rustls", "ring", "bytes", "tracing", "regex",
];
const WORDS: &[&str] = &[
    "fn", "let", "mut", "self", "impl", "pub", "struct", "match", "Some", "None", "Ok", "Err", "return",
    "async", "await", "use", "crate", "String", "Vec", "Option", "Result", "node", "work", "stream", "frame",
];

fn build_line(r: &mut Rng) -> String {
    let c = r.pick(CRATES);
    match r.below(4) {
        0 => format!("\x1b[1m\x1b[32m   Compiling\x1b[0m {c} v0.{}.{}\r\n", r.below(30), r.below(20)),
        1 => format!("\x1b[1m\x1b[32m    Checking\x1b[0m {c} v1.{}.{}\r\n", r.below(30), r.below(20)),
        2 => format!("test {}::tests::fr_x9a_{}_{} ... \x1b[32mok\x1b[0m\r\n", c.replace('-', "_"), r.pick(WORDS), r.below(100)),
        _ => format!("\x1b[1m\x1b[33mwarning\x1b[0m: unused variable: `{}`\r\n  --> src/{}.rs:{}:{}\r\n", r.pick(WORDS), r.pick(WORDS), r.below(900), r.below(80)),
    }
}

fn ls_line(r: &mut Rng) -> String {
    format!(
        "-rw-r--r--  1 someone  staff  {:>7} Nov {:>2} {:02}:{:02} {}_{}.rs\r\n",
        r.below(90_000),
        1 + r.below(28),
        r.below(24),
        r.below(60),
        r.pick(WORDS),
        r.below(1000)
    )
}

fn redraw(r: &mut Rng, rows: usize) -> String {
    let mut s = String::from("\x1b[?25l\x1b[H");
    for row in 0..rows {
        s.push_str(&format!("\x1b[{};1H\x1b[K", row + 1));
        for _ in 0..8 {
            s.push_str(r.pick(WORDS));
            s.push(' ');
        }
    }
    s.push_str("\x1b[24;1H\x1b[7m-- INSERT --\x1b[0m\x1b[?25h");
    s
}

/// A terminal session of about four minutes. Chunks are cut the way PTY reads return them:
/// whatever the program wrote since the last read, at most 4 KiB.
pub fn terminal(seed: u64) -> Trace {
    let mut r = Rng::new(seed);
    let mut events = Vec::new();
    let mut t = 0u64;
    let mut seq = 0u64;
    let mut push = |events: &mut Vec<Event>, t: u64, data: Vec<u8>, seq: &mut u64| {
        *seq += 1;
        events.push(Event { at_us: t, msg: Msg::Term(TermOutput { term: "t0001".into(), seq: *seq, data }) });
    };
    for _round in 0..40 {
        // Typing a command: one echo per key, 60-250 ms apart.
        let command = format!("{} {} {}", r.pick(WORDS), r.pick(CRATES), r.pick(WORDS));
        for ch in command.bytes() {
            t += 60_000 + r.below(190_000);
            push(&mut events, t, vec![ch], &mut seq);
        }
        t += 150_000;
        push(&mut events, t, b"\r\n".to_vec(), &mut seq);
        // Its output: one of a short listing, a build burst or a full-screen program.
        match r.below(3) {
            0 => {
                let mut pending = String::new();
                for _ in 0..(5 + r.below(40)) {
                    pending.push_str(&ls_line(&mut r));
                }
                t += 2_000;
                for chunk in pending.as_bytes().chunks(4096) {
                    push(&mut events, t, chunk.to_vec(), &mut seq);
                    t += 50;
                }
            }
            1 => {
                // A build: lines arrive 0.2-20 ms apart; a read takes what is there.
                let lines = 50 + r.below(300);
                let mut buf = Vec::new();
                for _ in 0..lines {
                    buf.extend_from_slice(build_line(&mut r).as_bytes());
                    let gap = 200 + r.below(20_000);
                    t += gap;
                    if gap > 2_000 || buf.len() >= 4096 {
                        for chunk in buf.chunks(4096) {
                            push(&mut events, t, chunk.to_vec(), &mut seq);
                        }
                        buf.clear();
                    }
                }
                if !buf.is_empty() {
                    push(&mut events, t, buf, &mut seq);
                }
            }
            _ => {
                // A full-screen program: a redraw, then small updates while the user types.
                t += 5_000;
                for chunk in redraw(&mut r, 24).as_bytes().chunks(4096) {
                    push(&mut events, t, chunk.to_vec(), &mut seq);
                }
                for _ in 0..(10 + r.below(30)) {
                    t += 80_000 + r.below(200_000);
                    let update = format!("\x1b[{};{}H{}\x1b[K", 1 + r.below(23), 1 + r.below(70), r.pick(WORDS));
                    push(&mut events, t, update.into_bytes(), &mut seq);
                }
            }
        }
        t += 300_000 + r.below(2_000_000);
        push(&mut events, t, b"someone@mac darkpyonix-ember % ".to_vec(), &mut seq);
    }
    Trace { name: "terminal session".into(), events }
}

pub fn progress(seed: u64) -> Trace {
    let mut r = Rng::new(seed);
    let total = 48_213u64;
    let mut events = Vec::new();
    let mut done = 0;
    let mut t = 0;
    while done < total {
        done = (done + 1 + r.below(120)).min(total);
        t += 40_000 + r.below(20_000);
        let pct = done * 100 / total;
        let message = format!(
            "Receiving objects: {pct:>3}% ({done}/{total}), {}.{:02} MiB | {}.{:02} MiB/s",
            done / 600,
            r.below(100),
            2 + r.below(8),
            r.below(100)
        );
        events.push(Event { at_us: t, msg: Msg::Progress(Progress { work: 77, done, total, message }) });
    }
    Trace { name: "progress stream".into(), events }
}

fn source_text(r: &mut Rng, len: usize) -> Vec<u8> {
    let mut s = String::with_capacity(len + 200);
    while s.len() < len {
        let indent = "    ".repeat(r.below(4) as usize);
        s.push_str(&indent);
        for _ in 0..(3 + r.below(8)) {
            s.push_str(r.pick(WORDS));
            s.push(if r.below(5) == 0 { '(' } else { ' ' });
        }
        s.push_str(if r.below(3) == 0 { "{\n" } else { ";\n" });
    }
    s.truncate(len);
    s.into_bytes()
}

fn random_bytes(r: &mut Rng, len: usize) -> Vec<u8> {
    (0..len).map(|_| r.next() as u8).collect()
}

/// 16 MiB sent in `chunk` byte pieces, back to back.
pub fn file(seed: u64, chunk: usize, text: bool) -> Trace {
    let mut r = Rng::new(seed);
    let len = 16 << 20;
    let body = if text { source_text(&mut r, len) } else { random_bytes(&mut r, len) };
    let events = body
        .chunks(chunk)
        .enumerate()
        .map(|(i, data)| Event {
            at_us: 0,
            msg: Msg::File(FileChunk { transfer: 9, offset: (i * chunk) as u64, data: data.to_vec() }),
        })
        .collect();
    let kind = if text { "source text" } else { "incompressible" };
    Trace { name: format!("file 16 MiB {kind}, {} KiB chunks", chunk >> 10), events }
}

pub fn listing(seed: u64, batch: usize) -> Trace {
    let mut r = Rng::new(seed);
    let entries: Vec<DirEntry> = (0..2000)
        .map(|_| DirEntry {
            name: format!("{}_{}_{}.{}", r.pick(WORDS), r.pick(CRATES).replace('-', "_"), r.below(1000), *r.pick(&["rs", "toml", "md", "json", "ts"])),
            kind: if r.below(8) == 0 { 2 } else { 1 },
            size: r.below(200_000),
            mtime_ms: 1_795_000_000_000 + r.below(10_000_000_000),
            mode: *r.pick(&[0o100644u32, 0o100755, 0o040755]),
        })
        .collect();
    let events = entries
        .chunks(batch)
        .map(|part| Event {
            at_us: 0,
            msg: Msg::Dir(DirListing { path: "/Users/someone/work/darkpyonix-ember/ember-units/ember-node/node/src".into(), entries: part.to_vec() }),
        })
        .collect();
    Trace { name: format!("directory listing 2000 entries, {batch} per message"), events }
}

pub fn all() -> Vec<Trace> {
    vec![
        terminal(1),
        progress(2),
        file(3, 16 << 10, false),
        file(3, 64 << 10, false),
        file(3, 256 << 10, false),
        file(3, 1 << 20, false),
        file(4, 64 << 10, true),
        listing(5, 2000),
        listing(5, 100),
    ]
}

/// Traces of the same kinds with other seeds, for training compression dictionaries without
/// training on the data measured.
pub fn training() -> Vec<Trace> {
    vec![terminal(11), progress(12), listing(15, 100)]
}
