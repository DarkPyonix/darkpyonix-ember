//! The messages every format encodes: what the node protocol carries most (an exec request,
//! terminal output, progress, a file chunk, and a structured list), as plain Rust values.

use std::sync::Arc;

/// A byte payload. Shared, so handing it to a format's own type does not copy it.
#[derive(Clone, Debug, PartialEq)]
pub struct Bytes(pub Arc<Vec<u8>>);

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ExecStart {
    pub argv: Vec<String>,
    pub cwd: String,
    pub env: Vec<(String, String)>,
    pub pty: Option<(u16, u16)>,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TermChunk {
    pub term: String,
    pub seq: u64,
    pub data: Bytes,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Progress {
    pub work: u64,
    pub done: u64,
    pub total: u64,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FileChunk {
    pub path: String,
    pub offset: u64,
    pub data: Bytes,
    pub last: bool,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TermInfo {
    pub id: String,
    pub title: String,
    pub argv: Vec<String>,
    pub cwd: String,
    pub pid: Option<u32>,
    pub state: u8,
    pub created_ms: u64,
    pub last_activity_ms: u64,
    pub tags: Vec<(String, String)>,
    pub has_screen: bool,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TermList {
    pub terms: Vec<TermInfo>,
}

/// One message of the benchmark.
#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Exec(ExecStart),
    Term(TermChunk),
    Progress(Progress),
    File(FileChunk),
    List(TermList),
}

/// What reading a decoded message costs: every field touched, byte payloads by length only.
pub trait Sum {
    fn sum(&self) -> u64;
}

fn s(text: &str) -> u64 {
    text.len() as u64
}

impl Sum for ExecStart {
    fn sum(&self) -> u64 {
        self.argv.iter().map(|a| s(a)).sum::<u64>()
            + s(&self.cwd)
            + self.env.iter().map(|(k, v)| s(k) + s(v)).sum::<u64>()
            + self.pty.map_or(0, |(r, c)| u64::from(r) + u64::from(c))
    }
}
impl Sum for TermChunk {
    fn sum(&self) -> u64 {
        s(&self.term) + self.seq + self.data.0.len() as u64
    }
}
impl Sum for Progress {
    fn sum(&self) -> u64 {
        self.work + self.done + self.total + s(&self.message)
    }
}
impl Sum for FileChunk {
    fn sum(&self) -> u64 {
        s(&self.path) + self.offset + self.data.0.len() as u64 + u64::from(self.last)
    }
}
impl Sum for TermInfo {
    fn sum(&self) -> u64 {
        s(&self.id)
            + s(&self.title)
            + self.argv.iter().map(|a| s(a)).sum::<u64>()
            + s(&self.cwd)
            + u64::from(self.pid.unwrap_or(0))
            + u64::from(self.state)
            + self.created_ms
            + self.last_activity_ms
            + self.tags.iter().map(|(k, v)| s(k) + s(v)).sum::<u64>()
            + u64::from(self.has_screen)
    }
}
impl Sum for TermList {
    fn sum(&self) -> u64 {
        self.terms.iter().map(Sum::sum).sum()
    }
}
impl Sum for Msg {
    fn sum(&self) -> u64 {
        match self {
            Msg::Exec(m) => m.sum(),
            Msg::Term(m) => m.sum(),
            Msg::Progress(m) => m.sum(),
            Msg::File(m) => m.sum(),
            Msg::List(m) => m.sum(),
        }
    }
}

/// Terminal output: printable text with colour escapes, as a shell running a build writes it.
fn terminal_bytes(len: usize) -> Vec<u8> {
    let line = b"\x1b[32m   Compiling\x1b[0m ember-network v0.1.0 (/work/drivers/ember-network)\r\n";
    line.iter().copied().cycle().take(len).collect()
}

/// File content that does not compress: a fixed xorshift stream.
fn file_bytes(len: usize) -> Vec<u8> {
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

fn info(i: usize) -> TermInfo {
    TermInfo {
        id: format!("t{i:04}"),
        title: format!("cargo test -p ember-node ({i})"),
        argv: vec!["/bin/zsh".into(), "-l".into()],
        cwd: "/Users/someone/work/darkpyonix-ember".into(),
        pid: Some(40_000 + i as u32),
        state: 1,
        created_ms: 1_795_000_000_000 + i as u64,
        last_activity_ms: 1_795_000_100_000 + i as u64,
        tags: vec![("vscode.pid".into(), "12345".into()), ("origin".into(), "agent".into())],
        has_screen: true,
    }
}

/// The benchmark's cases: a name and a message.
pub fn cases() -> Vec<(&'static str, Msg)> {
    vec![
        (
            "exec request",
            Msg::Exec(ExecStart {
                argv: vec!["cargo".into(), "test".into(), "--locked".into(), "-p".into(), "ember-node".into()],
                cwd: "/Users/someone/work/darkpyonix-ember/ember-units/ember-node/node".into(),
                env: (0..10).map(|i| (format!("VAR_{i}"), format!("value number {i}"))).collect(),
                pty: Some((40, 120)),
            }),
        ),
        ("terminal 4 KiB", Msg::Term(TermChunk { term: "t0001".into(), seq: 1234, data: Bytes(Arc::new(terminal_bytes(4096))) })),
        ("terminal 64 KiB", Msg::Term(TermChunk { term: "t0001".into(), seq: 1235, data: Bytes(Arc::new(terminal_bytes(65536))) })),
        (
            "progress",
            Msg::Progress(Progress { work: 77, done: 3_145_728, total: 10_485_760, message: "Receiving objects: 30%".into() }),
        ),
        (
            "file 1 MiB",
            Msg::File(FileChunk {
                path: "/Users/someone/work/app/assets/video.mp4".into(),
                offset: 4 << 20,
                data: Bytes(Arc::new(file_bytes(1 << 20))),
                last: false,
            }),
        ),
        ("terminal list (20)", Msg::List(TermList { terms: (0..20).map(info).collect() })),
    ]
}
