//! The node's side of the core darkpyonix terminal keepers (SPEC FR-P9; core SPEC FR-M11,
//! PROTOCOL §7).
//!
//! A keeper is one process per terminal, started by `darkpyonix term new` and found with
//! `darkpyonix term list --json` (multicast discovery in the core package). The node attaches to
//! it over its socket (POSIX) or named pipe (Windows) with length-prefixed frames: `u32` big-endian
//! length (type byte included), one type byte, then the body.
//!
//! Each attached keeper has one thread running a small current-thread runtime that reads frames
//! into a callback and writes what the session queues, so a slow keeper never blocks the session.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use ember_platform::types::PtySize;
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

pub const PROTO: u64 = 1;
const MAX_FRAME: usize = (1 << 20) + 16;

pub const HELLO: u8 = 0x01;
pub const INPUT: u8 = 0x02;
pub const RESIZE: u8 = 0x03;
pub const KILL: u8 = 0x04;
pub const REMOVE: u8 = 0x06;
pub const ATTACHED: u8 = 0x81;
pub const SNAPSHOT: u8 = 0x82;
pub const OUTPUT: u8 = 0x83;
pub const EXIT: u8 = 0x85;
pub const ERROR: u8 = 0x86;

/// The tag prefix of the node's own metadata on a keeper.
pub const TAG_ORIGIN: &str = "ember.origin";
pub const TAG_KEY: &str = "ember.key";
pub const TAG_TITLE: &str = "ember.title";
pub const TAG_SESSION: &str = "ember.session";
pub const TAG_PREFIX: &str = "ember.tag.";

/// How long `darkpyonix term new` and `term list` may take.
const CLI_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a keeper may take to end after its `REMOVE`.
const REMOVE_TIMEOUT: Duration = Duration::from_secs(5);

/// A keeper's announce (core PROTOCOL §7.1), the fields the node reads.
#[derive(Debug, Clone, Deserialize)]
pub struct Announce {
    pub term_id: String,
    pub control: String,
    pub state: String,
    #[serde(default)]
    pub child_pid: Option<u32>,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub tags: BTreeMap<String, String>,
    #[serde(default)]
    pub size: Option<KeeperSize>,
    #[serde(default)]
    pub exit: Option<KeeperExit>,
    #[serde(default)]
    pub started_at: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct KeeperSize {
    pub rows: u16,
    pub cols: u16,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KeeperExit {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub signal: Option<i32>,
    /// When the child ended (`2026-12-03T04:05:06Z`).
    #[serde(default)]
    pub at: Option<String>,
}

/// What a new keeper runs and carries.
pub struct NewKeeper<'a> {
    /// The program, or `None` for the user's login shell. The core picks that shell itself and
    /// brings it back after a reboot; a terminal with a named program is not run again (FR-P8).
    pub argv: Option<&'a [String]>,
    pub cwd: &'a std::path::Path,
    pub size: PtySize,
    pub project: Option<&'a str>,
    pub tags: &'a BTreeMap<String, String>,
    pub env: &'a BTreeMap<String, String>,
}

/// Whether `name` is one of the node's secrets, which no terminal inherits (FR-P9): the node
/// token and every name holding `TOKEN`, `SECRET` or `PASSWORD` or ending in `_KEY`.
pub fn is_secret(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper == "EMBER_NODE_TOKEN"
        || upper.contains("TOKEN")
        || upper.contains("SECRET")
        || upper.contains("PASSWORD")
        || upper.ends_with("_KEY")
}

/// The DarkPyonix CLI's `term` commands.
#[derive(Debug, Clone)]
pub struct Cli {
    pub bin: PathBuf,
}

impl Cli {
    pub fn new(bin: impl Into<PathBuf>) -> Self {
        Cli { bin: bin.into() }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.arg("term").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(is_secret) {
                cmd.env_remove(&name);
            }
        }
        cmd
    }

    fn run(&self, mut cmd: Command) -> anyhow::Result<String> {
        let child = cmd.spawn().map_err(|e| anyhow::anyhow!("cannot run {}: {e}", self.bin.display()))?;
        let (tx, rx) = std::sync::mpsc::channel();
        let pid = child.id();
        std::thread::spawn(move || {
            let _ = tx.send(child.wait_with_output());
        });
        let out = match rx.recv_timeout(CLI_TIMEOUT) {
            Ok(out) => out?,
            Err(_) => {
                ember_platform::exec::kill_group(pid, ember_platform::exec::SIGKILL);
                anyhow::bail!("darkpyonix term did not answer in {} s", CLI_TIMEOUT.as_secs());
            }
        };
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            anyhow::bail!("darkpyonix term failed: {}", err.trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// `darkpyonix term new`: start a keeper and return its first announce.
    pub fn create(&self, k: &NewKeeper<'_>) -> anyhow::Result<Announce> {
        let mut cmd = self.command();
        cmd.arg("new").arg("--cwd").arg(k.cwd).arg("--size").arg(format!("{}x{}", k.size.rows, k.size.cols));
        if let Some(p) = k.project {
            cmd.arg("--project").arg(p);
        }
        for (name, value) in k.tags {
            cmd.arg("--tag").arg(format!("{name}={value}"));
        }
        for (name, value) in k.env {
            if !is_secret(name) {
                cmd.arg("--env").arg(format!("{name}={value}"));
            }
        }
        if let Some(argv) = k.argv {
            cmd.arg("--").args(argv);
        }
        let out = self.run(cmd)?;
        let line = out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default();
        Ok(serde_json::from_str(line)?)
    }

    /// `darkpyonix term list --json`: every keeper that answers discovery.
    pub fn list(&self) -> anyhow::Result<Vec<Announce>> {
        let mut cmd = self.command();
        cmd.arg("list").arg("--json");
        let out = self.run(cmd)?;
        let line = out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("[]");
        Ok(serde_json::from_str(line)?)
    }
}

/// `2026-12-03T04:05:06Z` as milliseconds since the epoch (the keeper's `started_at`).
pub fn parse_utc_ms(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // Days from the civil date (Howard Hinnant's algorithm).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = if y2 >= 0 { y2 } else { y2 - 399 } / 400;
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hh * 3600 + mm * 60 + ss;
    u64::try_from(secs).ok().map(|s| s * 1000)
}

/// A frame from the keeper, as the session needs it.
#[derive(Debug)]
pub enum Frame {
    /// Output bytes (live output, or the ring replayed as the snapshot on attach).
    Output(Vec<u8>),
    /// The child ended.
    Exit { code: Option<i32>, signal: Option<i32> },
    /// The connection ended (the keeper went away).
    Closed,
}

fn frame(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + body.len());
    out.extend_from_slice(&((body.len() + 1) as u32).to_be_bytes());
    out.push(kind);
    out.extend_from_slice(body);
    out
}

fn jframe(kind: u8, body: serde_json::Value) -> Vec<u8> {
    frame(kind, body.to_string().as_bytes())
}

/// The writing side of one keeper connection. Sends never block; dropping it closes the
/// connection.
#[derive(Clone)]
pub struct Link {
    tx: mpsc::UnboundedSender<Vec<u8>>,
}

impl Link {
    pub fn input(&self, data: &[u8]) {
        let _ = self.tx.send(frame(INPUT, data));
    }

    pub fn resize(&self, size: PtySize) {
        let _ = self.tx.send(jframe(RESIZE, json!({"rows": size.rows, "cols": size.cols})));
    }

    /// The keeper's KILL: the given signal, or its default (SIGHUP, then SIGKILL after 3 s;
    /// Windows ends the job).
    pub fn kill(&self, signal: Option<i32>) {
        let body = match signal {
            Some(s) => json!({"signal": s}),
            None => json!({}),
        };
        let _ = self.tx.send(jframe(KILL, body));
    }
}

/// Attach to the keeper at `control`. `on_frame` gets every frame on the connection's own thread,
/// ending with [`Frame::Closed`]. Returns once the keeper has answered `ATTACHED`.
pub fn attach(control: &str, name: &str, on_frame: impl FnMut(Frame) + Send + 'static) -> io::Result<Link> {
    let (tx, rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<io::Result<()>>();
    let control = control.to_string();
    std::thread::Builder::new().name(format!("term-{name}-k")).spawn(move || {
        let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => rt,
            Err(e) => {
                let _ = ready_tx.send(Err(e));
                return;
            }
        };
        rt.block_on(serve(control, rx, ready_tx, on_frame));
    })?;
    match ready_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(())) => Ok(Link { tx }),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "the keeper did not answer")),
    }
}

/// End the finished keeper at `control` with its `REMOVE`, and return once it has gone. A keeper
/// that is no longer there is `Ok`. The address is the one the node attached to: `darkpyonix term
/// rm` would look for the keeper by multicast first, and one that is slow to answer is not found.
pub fn remove(control: &str) -> io::Result<()> {
    let control = control.to_string();
    // Its own thread, because the caller may be inside a runtime.
    let ended = std::thread::Builder::new().name("term-remove".into()).spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        rt.block_on(async {
            tokio::time::timeout(REMOVE_TIMEOUT, end(&control))
                .await
                .unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, "the keeper did not end")))
        })
    })?;
    ended.join().unwrap_or_else(|_| Err(io::Error::other("the removal panicked")))
}

async fn end(control: &str) -> io::Result<()> {
    let mut stream = match connect(control).await {
        Ok(s) => s,
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut request = jframe(HELLO, json!({"proto": PROTO}));
    request.extend(jframe(REMOVE, json!({})));
    // A keeper that is already ending may refuse the write; the read then says it has gone.
    let _ = stream.write_all(&request).await;
    loop {
        match read_frame(&mut stream).await {
            Ok(Some((ERROR, body))) => return Err(io::Error::other(String::from_utf8_lossy(&body).into_owned())),
            Ok(Some(_)) => {}
            Err(e) if e.kind() == io::ErrorKind::InvalidData => return Err(e),
            Ok(None) | Err(_) => return Ok(()),
        }
    }
}

async fn serve(
    control: String,
    rx: mpsc::UnboundedReceiver<Vec<u8>>,
    ready: std::sync::mpsc::Sender<io::Result<()>>,
    mut on_frame: impl FnMut(Frame),
) {
    let stream = match connect(&control).await {
        Ok(s) => s,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let (mut r, mut w) = tokio::io::split(stream);
    if let Err(e) = w.write_all(&jframe(HELLO, json!({"proto": PROTO}))).await {
        let _ = ready.send(Err(e));
        return;
    }
    match read_frame(&mut r).await {
        Ok(Some((ATTACHED, _))) => {
            let _ = ready.send(Ok(()));
        }
        Ok(Some((ERROR, body))) => {
            let _ = ready.send(Err(io::Error::other(String::from_utf8_lossy(&body).into_owned())));
            return;
        }
        Ok(_) => {
            let _ = ready.send(Err(io::Error::new(io::ErrorKind::InvalidData, "expected ATTACHED")));
            return;
        }
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    }
    let writer = tokio::spawn(async move {
        let mut rx = rx;
        while let Some(bytes) = rx.recv().await {
            if w.write_all(&bytes).await.is_err() {
                break;
            }
        }
        let _ = w.shutdown().await;
    });
    loop {
        match read_frame(&mut r).await {
            Ok(Some((OUTPUT, body))) if body.len() >= 8 => on_frame(Frame::Output(body[8..].to_vec())),
            Ok(Some((SNAPSHOT, body))) if body.len() >= 4 => {
                let head = u32::from_be_bytes([body[0], body[1], body[2], body[3]]) as usize;
                if let Some(data) = body.get(4 + head..) {
                    on_frame(Frame::Output(data.to_vec()));
                }
            }
            Ok(Some((EXIT, body))) => {
                let v: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
                let num = |k: &str| v.get(k).and_then(|x| x.as_i64()).map(|x| x as i32);
                on_frame(Frame::Exit { code: num("code"), signal: num("signal") });
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    writer.abort();
    on_frame(Frame::Closed);
}

async fn read_frame<R: tokio::io::AsyncRead + Unpin>(r: &mut R) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let n = u32::from_be_bytes(len) as usize;
    if n == 0 || n > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("frame length {n}")));
    }
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf).await?;
    let kind = buf[0];
    buf.remove(0);
    Ok(Some((kind, buf)))
}

#[cfg(unix)]
async fn connect(control: &str) -> io::Result<tokio::net::UnixStream> {
    tokio::net::UnixStream::connect(control).await
}

#[cfg(windows)]
async fn connect(control: &str) -> io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    use std::os::windows::io::AsRawHandle;
    use tokio::net::windows::named_pipe::ClientOptions;
    const ERROR_PIPE_BUSY: i32 = 231;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let pipe = loop {
        match ClientOptions::new().open(control) {
            Ok(p) => break p,
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && std::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => return Err(e),
        }
    };
    // The pipe's DACL lets only this user in; this checks the other way, that the process
    // serving the name is this user's keeper and not one that took the name first.
    if !win::server_is_this_user(pipe.as_raw_handle())? {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{control} is served by another user")));
    }
    Ok(pipe)
}

#[cfg(windows)]
mod win {
    use std::io;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{EqualSid, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: an open handle owned by this value, closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// A TOKEN_USER, 8-byte aligned.
    struct User(Vec<u64>);

    fn user_of(process: HANDLE) -> io::Result<User> {
        let mut token: HANDLE = null_mut();
        // SAFETY: `token` is written on success only.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = Handle(token);
        let mut len = 0u32;
        // SAFETY: a size query with no buffer.
        unsafe { GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut len) };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        // SAFETY: the buffer holds at least `len` bytes.
        if unsafe { GetTokenInformation(token.0, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(User(buf))
    }

    impl User {
        fn sid(&self) -> windows_sys::Win32::Security::PSID {
            // SAFETY: the buffer holds a TOKEN_USER written by GetTokenInformation.
            unsafe { (*(self.0.as_ptr() as *const TOKEN_USER)).User.Sid }
        }
    }

    pub fn server_is_this_user(pipe: std::os::windows::io::RawHandle) -> io::Result<bool> {
        let mut pid = 0u32;
        // SAFETY: `pipe` is a connected client handle that outlives this call.
        if unsafe { GetNamedPipeServerProcessId(pipe as HANDLE, &mut pid) } == 0 || pid == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: null on failure, an owned handle on success.
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        let h = Handle(h);
        let theirs = user_of(h.0)?;
        // SAFETY: the pseudo handle of this process needs no closing.
        let mine = user_of(unsafe { GetCurrentProcess() })?;
        // SAFETY: both SIDs live as long as their buffers.
        Ok(unsafe { EqualSid(mine.sid(), theirs.sid()) } != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_p9_node_secrets_never_reach_a_terminal() {
        for name in ["EMBER_NODE_TOKEN", "GITHUB_TOKEN", "AWS_SECRET_ACCESS_KEY", "DB_PASSWORD", "OPENAI_API_KEY"] {
            assert!(is_secret(name), "{name}");
        }
        for name in ["PATH", "HOME", "LANG", "TERM", "KEYBOARD"] {
            assert!(!is_secret(name), "{name}");
        }
    }

    #[test]
    fn fr_p9_started_at_reads_as_epoch_milliseconds() {
        assert_eq!(parse_utc_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_utc_ms("2026-12-03T04:05:06Z"), Some(1_796_270_706_000));
        assert_eq!(parse_utc_ms("2000-02-29T12:00:00Z"), Some(951_825_600_000));
        assert_eq!(parse_utc_ms("not a time"), None);
    }

    #[test]
    fn fr_p9_frames_are_length_prefixed_with_the_type_byte() {
        assert_eq!(frame(INPUT, b"ls\r"), vec![0, 0, 0, 4, INPUT, b'l', b's', b'\r']);
        let resize = jframe(RESIZE, json!({"rows": 30, "cols": 100}));
        assert_eq!(&resize[4..5], &[RESIZE]);
        assert_eq!(u32::from_be_bytes([resize[0], resize[1], resize[2], resize[3]]) as usize, resize.len() - 4);
    }
}
