//! Per-session shim (SPEC FR-S8, INTENT D17): agents outlive the ember server.
//!
//! Each session's agent runs under an `ember-shim` process (the containerd-shim pattern). The
//! shim owns the agent's stdio, buffers its stdout, and listens on a Unix socket in the shim
//! directory. The server connects, reads output, and acknowledges offsets. If the server dies or
//! is replaced, the shim keeps the agent running; the next server scans the directory and
//! reattaches, replaying everything after the last acknowledged offset.
//!
//! Files in the shim directory, per session `<id>`:
//!
//! The shim's control socket is not in the shim directory: it is
//! `shim-<12 hex of the shim directory and id>.sock` in the per-user unix socket directory
//! ([`socket_path`], SPEC FR-D3a), whose path is short whatever the shim directory or `TMPDIR` is.
//! - `<id>.json`: [`ShimMeta`], written by the shim.
//! - `<id>.log`: the agent's stderr, line by line through the upstream redaction (mode 0600, #544),
//!   kept after the shim ends and removed by [`sweep_old_logs`] after [`LOG_RETENTION`].
//! - `<id>.spec.json`: [`ShimSpec`], mode 0600, deleted by the shim once read (it can hold
//!   secrets in `env`, which is why it is not passed on the command line).
//!
//! Wire protocol (all on the one socket):
//! - client to shim: `ATTACH <offset>\n` first, then `IN <len>\n<bytes>`, `ACK <offset>\n`,
//!   `KILL\n`, `CLOSE\n` (close the agent's stdin).
//! - shim to client: `O <start> <len>\n<bytes>` (stdout bytes at absolute offset `start`) and
//!   `X <reason>\n` (the agent ended; reason is `exit:<code>`, `signal:<n>` or `memory-limit`).
//!
//! Start-up: the shim writes [`READY_LINE`] on its stdout once its socket listens, and
//! [`spawn_shim`] waits for that line (#924).
//!
//! A new `ATTACH` supersedes the previous connection. The buffer is bounded
//! ([`BUFFER_CAP`]); bytes older than the cap and not acknowledged are dropped, and the frame
//! start offset tells the client about the gap.

use std::collections::HashMap;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(unix)]
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(unix)]
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
#[cfg(unix)]
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::{unix::OwnedWriteHalf, UnixListener, UnixStream};
use tokio::sync::mpsc;
#[cfg(unix)]
use tokio::sync::{oneshot, watch, Mutex, Notify};

/// How long the agent stderr log of an ended shim is kept (#544): [`spawn_shim`] removes older ones.
pub const LOG_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The longest stderr line written to the log in one piece; a longer one is split there.
#[cfg(unix)]
const LOG_LINE_MAX: usize = 64 * 1024;

/// Most unacknowledged stdout bytes a shim keeps.
pub const BUFFER_CAP: usize = 64 * 1024 * 1024;

/// The line a shim writes on its stdout once its socket listens (#924). [`spawn_shim`] waits for
/// it instead of trying to connect for a fixed time.
pub const READY_LINE: &str = "ember-shim ready";

/// The start of the line a shim writes on its stdout instead of [`READY_LINE`] when it fails
/// before it is ready; [`spawn_shim`] puts the rest in its error.
pub const SHIM_ERROR_PREFIX: &str = "ember-shim: ";

/// How long [`spawn_shim`] waits for [`READY_LINE`] before it kills the shim. Only a hung shim
/// reaches it: a slow one is waited for, and one that ends first is reported at once.
pub const READY_LIMIT: Duration = Duration::from_secs(60);

/// After the agent's process group is gone, how long the shim waits for the end of its stdout
/// before it reports the exit anyway (a process outside the group may still hold the pipe).
#[cfg(unix)]
const STDOUT_END_LIMIT: Duration = Duration::from_secs(5);

/// How long a shim stays after an agent it was asked to `KILL` ended, when nobody acknowledges
/// the end. The one who killed it does not need the output kept for a later server, so the shim
/// does not linger the hour of [`linger_secs`]; this is only room to read the `X` line. Without it
/// a client that stopped waiting for the end (the stdout limit and its own wait racing under load)
/// left the shim running for an hour (#923, `fr_s8_acp_mid_turn_output_drained_and_persisted_after_server_crash`).
pub const KILLED_LINGER: Duration = Duration::from_secs(10);

/// What to run, written by the server and read by the shim.
#[derive(Clone, Serialize, Deserialize)]
pub struct ShimSpec {
    pub session: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    /// Resident memory (agent and its descendants) above which the shim kills this session.
    pub mem_limit_bytes: Option<u64>,
    /// How often the memory limit is checked (default 1000 ms).
    pub mem_poll_ms: Option<u64>,
    /// How long the shim waits for the final acknowledgement after the agent ends
    /// (default 3600 s).
    pub linger_secs: Option<u64>,
}

impl std::fmt::Debug for ShimSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShimSpec")
            .field("session", &self.session)
            .field("program", &self.program)
            .field("args", &self.args)
            .field("cwd", &self.cwd)
            .field("env_keys", &self.env.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>())
            .field("mem_limit_bytes", &self.mem_limit_bytes)
            .field("mem_poll_ms", &self.mem_poll_ms)
            .field("linger_secs", &self.linger_secs)
            .finish()
    }
}

/// An entry of an agent's `env` list that is not a variable: the child starts with an empty
/// environment (`env_clear`) and only the other entries (an allow-list, FR-A10) are set. It rides
/// in `env` so that a [`ShimSpec`] needs no new field and the shim applies it the same way.
pub const ENV_CLEAR: &str = "EMBER_ENV_CLEAR";

/// Set `env` on `cmd`: honours [`ENV_CLEAR`], otherwise the entries are added on top of the
/// inherited environment with every Ember secret removed first (FR-A11,
/// [`crate::sandbox::scrub_env`]). An entry of `env` itself is set after the scrub and survives.
pub fn apply_env(cmd: &mut tokio::process::Command, env: &[(String, String)]) {
    if env.iter().any(|(k, _)| k == ENV_CLEAR) {
        cmd.env_clear();
    } else {
        crate::sandbox::scrub_env(cmd);
    }
    cmd.envs(env.iter().filter(|(k, _)| k != ENV_CLEAR).map(|(k, v)| (k, v)));
}

/// Post-exit linger: the spec's value, else `EMBER_SHIM_LINGER_SECS`, else 3600 s (FR-S8).
pub fn linger_secs(spec: Option<u64>, env: Option<&str>) -> u64 {
    spec.or_else(|| env.and_then(|v| v.trim().parse().ok())).unwrap_or(3600)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShimMeta {
    pub session: String,
    pub shim_pid: u32,
    pub agent_pid: u32,
}

/// The control socket of session `id`'s shim under the shim directory `dir`: a short name from the
/// canonical `dir` and `id` in the per-user socket directory (SPEC FR-D3a), so two servers with
/// their own shim directories never share a socket. `sockets` replaces the per-user socket
/// directory (tests give their own; [`spawn_shim`] passes it to the shim as `EMBER_SOCKET_DIR`).
/// Fails with the driver's error naming the path and the limit when it would not fit `sun_path`.
#[cfg(unix)]
pub fn socket_path(
    dir: &Path,
    sockets: Option<&Path>,
    id: &str,
) -> Result<PathBuf, ember_platform::socket::SocketPathError> {
    use std::os::unix::ffi::OsStrExt;
    let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mut key = canonical.as_os_str().as_bytes().to_vec();
    key.push(0);
    key.extend_from_slice(id.as_bytes());
    ember_platform::socket::socket_path_or_default(sockets, &ember_platform::socket::short_name("shim", &key))
}
fn meta_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json"))
}
fn spec_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.spec.json"))
}
fn log_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.log"))
}

/// Makes the shim directory (and missing parents) private to this user (#544): created with mode
/// 0700, and an existing one with group or other bits is tightened to 0700. The directory holds
/// the control sockets, the spec files (which can carry secrets) and the stderr logs.
pub fn private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let md = std::fs::symlink_metadata(dir)?;
        if md.file_type().is_symlink() || !md.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("shim dir {} is not a directory", dir.display()),
            ));
        }
        if md.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// Removes `<id>.log` files in `dir` older than `max_age` whose shim is gone (no `<id>.json`),
/// and returns how many it removed (#544). A live shim's log is kept whatever its age.
pub fn sweep_old_logs(dir: &Path, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let now = std::time::SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "log") {
            continue;
        }
        let Some(id) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else { continue };
        if meta_path(dir, &id).exists() {
            continue;
        }
        let Ok(md) = std::fs::symlink_metadata(&path) else { continue };
        let old = md.modified().ok().and_then(|m| now.duration_since(m).ok()).is_some_and(|age| age > max_age);
        if md.file_type().is_file() && old && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Opens the stderr log for appending, mode 0600 (also when it already existed).
#[cfg(unix)]
fn open_log(dir: &Path, id: &str) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::PermissionsExt;
    let path = log_path(dir, id);
    let file = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(&path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

/// Copies the agent's stderr to the log one line at a time through
/// [`crate::agents::acp::redact_upstream_uncapped`] (#544). A line longer than [`LOG_LINE_MAX`]
/// is split. Ends at the agent's end of stderr.
#[cfg(unix)]
async fn copy_stderr_redacted(stderr: tokio::process::ChildStderr, mut log: std::fs::File) {
    use std::io::Write;
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    loop {
        line.clear();
        let mut limited = (&mut reader).take(LOG_LINE_MAX as u64);
        match limited.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let text = crate::agents::acp::redact_upstream_uncapped(&String::from_utf8_lossy(&line));
                let _ = log.write_all(text.as_bytes());
                let _ = log.write_all(b"\n");
            }
        }
    }
}

fn cleanup(dir: &Path, sockets: Option<&Path>, id: &str) {
    #[cfg(unix)]
    if let Ok(sock) = socket_path(dir, sockets, id) {
        let _ = std::fs::remove_file(sock);
    }
    for p in [meta_path(dir, id), spec_path(dir, id)] {
        let _ = std::fs::remove_file(p);
    }
}

// ---------------------------------------------------------------------------------------------
// Shim side
// ---------------------------------------------------------------------------------------------

#[cfg(unix)]
struct Inner {
    /// Absolute offset of `data[0]`.
    base: u64,
    data: Vec<u8>,
    exit: Option<String>,
    memory_killed: bool,
}

#[cfg(unix)]
struct Shared {
    inner: StdMutex<Inner>,
    tx: watch::Sender<u64>,
    stdin: Mutex<Option<tokio::process::ChildStdin>>,
    kill: Notify,
    generation: AtomicU64,
}

#[cfg(unix)]
impl Shared {
    fn bump(&self) {
        self.tx.send_modify(|v| *v += 1);
    }
}

/// Run a shim until its agent has ended and the last output was acknowledged. Called by the
/// `ember-shim` binary.
#[cfg(unix)]
pub async fn run_shim(dir: &Path, id: &str) -> anyhow::Result<()> {
    // The socket path first: one that does not fit fails before the agent starts (FR-D3a).
    // The socket directory is the one in this process's environment: [`spawn_shim`] sets
    // `EMBER_SOCKET_DIR` when the server was given its own.
    let sock = socket_path(dir, None, id)?;
    let spec: ShimSpec = serde_json::from_slice(&std::fs::read(spec_path(dir, id))?)?;
    let _ = std::fs::remove_file(spec_path(dir, id));
    private_dir(dir)?;
    let log = open_log(dir, id)?;

    let mut cmd = tokio::process::Command::new(&spec.program);
    apply_env(&mut cmd, &spec.env);
    cmd.args(&spec.args)
        .current_dir(&spec.cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|e| anyhow::anyhow!("failed to start {}: {e}", spec.program.display()))?;
    let agent_pid = child.id().unwrap_or(0);
    let stdout = child.stdout.take().expect("stdout is piped");
    let stdin = child.stdin.take();
    let stderr_copy = child.stderr.take().map(|stderr| tokio::spawn(copy_stderr_redacted(stderr, log)));

    let (tx, _rx) = watch::channel(0u64);
    let shared = Arc::new(Shared {
        inner: StdMutex::new(Inner { base: 0, data: Vec::new(), exit: None, memory_killed: false }),
        tx,
        stdin: Mutex::new(stdin),
        kill: Notify::new(),
        generation: AtomicU64::new(0),
    });

    let meta = ShimMeta { session: id.to_string(), shim_pid: std::process::id(), agent_pid };
    std::fs::write(meta_path(dir, id), serde_json::to_vec(&meta)?)?;
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock)?;
    signal_ready();

    // stdout reader
    let reader = {
        let shared = shared.clone();
        tokio::spawn(async move {
            let mut out = stdout;
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                match out.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        {
                            let mut g = shared.inner.lock().unwrap();
                            g.data.extend_from_slice(&buf[..n]);
                            if g.data.len() > BUFFER_CAP {
                                let drop_n = g.data.len() - BUFFER_CAP;
                                g.data.drain(..drop_n);
                                g.base += drop_n as u64;
                            }
                        }
                        shared.bump();
                    }
                }
            }
        })
    };

    // waiter: records the exit, honours KILL
    let linger = Duration::from_secs(linger_secs(spec.linger_secs, std::env::var("EMBER_SHIM_LINGER_SECS").ok().as_deref()));
    {
        let shared = shared.clone();
        let dir = dir.to_path_buf();
        let id = id.to_string();
        tokio::spawn(async move {
            let (status, killed) = tokio::select! {
                s = child.wait() => (s, false),
                _ = shared.kill.notified() => {
                    kill_group(agent_pid);
                    (child.wait().await, true)
                }
            };
            // The main process ended, on its own, by KILL or by the memory limit: end the rest of
            // its process group too, so a background job it started does not outlive the session,
            // and close its stdin (#923).
            kill_group(agent_pid);
            shared.stdin.lock().await.take();
            // Report the end only after the last byte of output is in the buffer: wait for the
            // stdout reader to reach the end of the pipe (which the group held) instead of a
            // fixed time, bounded for a process outside the group that still holds the pipe.
            // The same for stderr: the shim may exit as soon as the end is acknowledged, so the
            // log must be complete before the end is reported (#923).
            let ends = async {
                let _ = reader.await;
                if let Some(copy) = stderr_copy {
                    let _ = copy.await;
                }
            };
            let _ = tokio::time::timeout(STDOUT_END_LIMIT, ends).await;
            let reason = {
                let mut g = shared.inner.lock().unwrap();
                let r = if g.memory_killed {
                    "memory-limit".to_string()
                } else {
                    match status {
                        Ok(s) => match (s.code(), s.signal()) {
                            (Some(c), _) => format!("exit:{c}"),
                            (None, Some(sig)) => format!("signal:{sig}"),
                            _ => "exit:unknown".to_string(),
                        },
                        Err(e) => format!("error:{e}"),
                    }
                };
                g.exit = Some(r.clone());
                r
            };
            let _ = reason;
            shared.bump();
            // An end that was asked for (`KILL`) is not kept for a later server (#923).
            tokio::time::sleep(if killed { KILLED_LINGER.min(linger) } else { linger }).await;
            cleanup(&dir, None, &id);
            std::process::exit(0);
        });
    }

    // memory watcher
    if let Some(limit) = spec.mem_limit_bytes {
        let shared = shared.clone();
        let poll = Duration::from_millis(spec.mem_poll_ms.unwrap_or(1000));
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(poll).await;
                if shared.inner.lock().unwrap().exit.is_some() {
                    return;
                }
                if let Some(rss) = tree_rss_bytes(agent_pid).await {
                    if rss > limit {
                        shared.inner.lock().unwrap().memory_killed = true;
                        shared.kill.notify_one();
                        return;
                    }
                }
            }
        });
    }

    loop {
        let (stream, _) = listener.accept().await?;
        let shared = shared.clone();
        let gen = shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        shared.bump(); // wakes the superseded connection
        let dir = dir.to_path_buf();
        let id = id.to_string();
        tokio::spawn(async move {
            let _ = serve(stream, shared, gen, dir, id).await;
        });
    }
}

/// Tell [`spawn_shim`] that the socket listens: [`READY_LINE`] on stdout, then stdout is pointed
/// at `/dev/null`, which also ends the server's pipe. Nothing else is written there, so a server
/// that has gone away cannot make a later write fail.
#[cfg(unix)]
fn signal_ready() {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(format!("{READY_LINE}\n").as_bytes());
        let _ = out.flush();
    }
    if let Ok(null) = std::fs::OpenOptions::new().write(true).open("/dev/null") {
        // SAFETY: dup2 onto the process's own stdout descriptor.
        unsafe {
            libc::dup2(null.as_raw_fd(), libc::STDOUT_FILENO);
        }
    }
}

#[cfg(not(unix))]
pub async fn run_shim(_dir: &Path, _id: &str) -> anyhow::Result<()> {
    anyhow::bail!("ember-shim is only supported on Unix")
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    if pid > 0 {
        // SAFETY: plain signal to the agent's own process group (it is its group leader).
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
}

#[cfg(unix)]
/// Resident memory of `root` and its descendants, from `ps` (works on macOS and Linux).
async fn tree_rss_bytes(root: u32) -> Option<u64> {
    let out = tokio::process::Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,rss="])
        .output()
        .await
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut rows: Vec<(u32, u32, u64)> = Vec::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        if let (Some(p), Some(pp), Some(r)) = (it.next(), it.next(), it.next()) {
            if let (Ok(p), Ok(pp), Ok(r)) = (p.parse(), pp.parse(), r.parse()) {
                rows.push((p, pp, r));
            }
        }
    }
    let mut in_tree: HashMap<u32, u64> = HashMap::new();
    let mut changed = true;
    while changed {
        changed = false;
        for &(p, pp, r) in &rows {
            if !in_tree.contains_key(&p) && (p == root || in_tree.contains_key(&pp)) {
                in_tree.insert(p, r);
                changed = true;
            }
        }
    }
    if in_tree.is_empty() {
        return None;
    }
    Some(in_tree.values().sum::<u64>() * 1024)
}

#[cfg(unix)]
async fn serve(
    stream: UnixStream,
    shared: Arc<Shared>,
    gen: u64,
    dir: PathBuf,
    id: String,
) -> anyhow::Result<()> {
    let (r, mut w) = stream.into_split();
    let mut r = BufReader::new(r);
    let mut line = String::new();
    r.read_line(&mut line).await?;
    let mut sent: u64 = line
        .trim()
        .strip_prefix("ATTACH ")
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| anyhow::anyhow!("bad attach line"))?;

    let (closed_tx, mut closed_rx) = oneshot::channel::<()>();
    {
        let shared = shared.clone();
        tokio::spawn(async move {
            let _ = read_commands(r, &shared, gen, &dir, &id).await;
            let _ = closed_tx.send(());
        });
    }

    let mut rx = shared.tx.subscribe();
    let mut exit_sent = false;
    loop {
        if shared.generation.load(Ordering::SeqCst) != gen {
            return Ok(());
        }
        rx.borrow_and_update();
        enum Next {
            Data(u64, Vec<u8>),
            Exit(String),
            Wait,
        }
        let next = {
            let g = shared.inner.lock().unwrap();
            let end = g.base + g.data.len() as u64;
            if sent < g.base {
                sent = g.base;
            }
            if sent < end {
                let s = (sent - g.base) as usize;
                let e = g.data.len().min(s + 65536);
                Next::Data(sent, g.data[s..e].to_vec())
            } else if let (Some(x), false) = (&g.exit, exit_sent) {
                Next::Exit(x.clone())
            } else {
                Next::Wait
            }
        };
        match next {
            Next::Data(start, d) => {
                w.write_all(format!("O {start} {}\n", d.len()).as_bytes()).await?;
                w.write_all(&d).await?;
                sent = start + d.len() as u64;
            }
            Next::Exit(x) => {
                w.write_all(format!("X {x}\n").as_bytes()).await?;
                exit_sent = true;
            }
            Next::Wait => {
                tokio::select! {
                    c = rx.changed() => { if c.is_err() { return Ok(()); } }
                    _ = &mut closed_rx => return Ok(()),
                }
            }
        }
    }
}

#[cfg(unix)]
async fn read_commands(
    mut r: BufReader<tokio::net::unix::OwnedReadHalf>,
    shared: &Arc<Shared>,
    gen: u64,
    dir: &Path,
    id: &str,
) -> anyhow::Result<()> {
    let mut line = String::new();
    loop {
        line.clear();
        if r.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        if shared.generation.load(Ordering::SeqCst) != gen {
            return Ok(());
        }
        let l = line.trim();
        if let Some(n) = l.strip_prefix("IN ") {
            let n: usize = n.parse()?;
            let mut buf = vec![0u8; n];
            r.read_exact(&mut buf).await?;
            if let Some(stdin) = shared.stdin.lock().await.as_mut() {
                stdin.write_all(&buf).await?;
                stdin.flush().await?;
            }
        } else if let Some(n) = l.strip_prefix("ACK ") {
            let n: u64 = n.parse()?;
            let done = {
                let mut g = shared.inner.lock().unwrap();
                let end = g.base + g.data.len() as u64;
                let upto = n.min(end);
                if upto > g.base {
                    let k = (upto - g.base) as usize;
                    g.data.drain(..k);
                    g.base = upto;
                }
                g.exit.is_some() && n >= end
            };
            if done {
                cleanup(dir, None, id);
                std::process::exit(0);
            }
        } else if l == "KILL" {
            shared.kill.notify_one();
        } else if l == "CLOSE" {
            // End of the agent's input stream, like closing its stdin when it is a child.
            shared.stdin.lock().await.take();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Server side
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShimEvent {
    /// Agent stdout at absolute offset `start`. Pass `start + data.len()` to
    /// [`ShimClient::ack`] once it is persisted.
    Output { start: u64, data: Vec<u8> },
    /// The agent ended: `exit:<code>`, `signal:<n>` or `memory-limit`.
    Exited(String),
}

/// A server's connection to one shim. Dropping it detaches; the agent keeps running.
#[cfg(unix)]
pub struct ShimClient {
    pub session: String,
    pub events: mpsc::Receiver<ShimEvent>,
    writer: Arc<Mutex<OwnedWriteHalf>>,
}

#[cfg(unix)]
impl ShimClient {
    pub async fn send_stdin(&self, bytes: &[u8]) -> anyhow::Result<()> {
        let mut w = self.writer.lock().await;
        w.write_all(format!("IN {}\n", bytes.len()).as_bytes()).await?;
        w.write_all(bytes).await?;
        Ok(())
    }

    /// Tell the shim everything before `offset` is stored, so it may drop it.
    pub async fn ack(&self, offset: u64) -> anyhow::Result<()> {
        self.writer.lock().await.write_all(format!("ACK {offset}\n").as_bytes()).await?;
        Ok(())
    }

    /// Close the agent's stdin (it ends its input stream; the agent usually exits).
    pub async fn close_stdin(&self) -> anyhow::Result<()> {
        self.writer.lock().await.write_all(b"CLOSE\n").await?;
        Ok(())
    }

    /// Kill the agent's process group (the session ends).
    pub async fn kill(&self) -> anyhow::Result<()> {
        self.writer.lock().await.write_all(b"KILL\n").await?;
        Ok(())
    }
}

#[cfg(not(unix))]
pub struct ShimClient {
    pub session: String,
    pub events: mpsc::Receiver<ShimEvent>,
}

#[cfg(not(unix))]
impl ShimClient {
    pub async fn send_stdin(&self, _bytes: &[u8]) -> anyhow::Result<()> {
        anyhow::bail!("ember-shim is only supported on Unix")
    }

    /// Tell the shim everything before `offset` is stored, so it may drop it.
    pub async fn ack(&self, _offset: u64) -> anyhow::Result<()> {
        anyhow::bail!("ember-shim is only supported on Unix")
    }

    /// Close the agent's stdin (it ends its input stream; the agent usually exits).
    pub async fn close_stdin(&self) -> anyhow::Result<()> {
        anyhow::bail!("ember-shim is only supported on Unix")
    }

    /// Kill the agent's process group (the session ends).
    pub async fn kill(&self) -> anyhow::Result<()> {
        anyhow::bail!("ember-shim is only supported on Unix")
    }
}

/// Connect to a running shim and replay output from `from_offset`.
#[cfg(unix)]
pub async fn attach(dir: &Path, sockets: Option<&Path>, id: &str, from_offset: u64) -> anyhow::Result<ShimClient> {
    let stream = UnixStream::connect(socket_path(dir, sockets, id)?).await?;
    let (r, mut w) = stream.into_split();
    w.write_all(format!("ATTACH {from_offset}\n").as_bytes()).await?;
    let (tx, rx) = mpsc::channel(256);
    tokio::spawn(async move {
        let mut r = BufReader::new(r);
        let mut line = String::new();
        loop {
            line.clear();
            match r.read_line(&mut line).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            let l = line.trim();
            if let Some(rest) = l.strip_prefix("O ") {
                let mut it = rest.split(' ');
                let (Some(s), Some(n)) = (it.next(), it.next()) else { return };
                let (Ok(start), Ok(n)) = (s.parse::<u64>(), n.parse::<usize>()) else { return };
                let mut data = vec![0u8; n];
                if r.read_exact(&mut data).await.is_err() {
                    return;
                }
                if tx.send(ShimEvent::Output { start, data }).await.is_err() {
                    return;
                }
            } else if let Some(x) = l.strip_prefix("X ") {
                if tx.send(ShimEvent::Exited(x.to_string())).await.is_err() {
                    return;
                }
            }
        }
    });
    Ok(ShimClient { session: id.to_string(), events: rx, writer: Arc::new(Mutex::new(w)) })
}

#[cfg(not(unix))]
pub async fn attach(_dir: &Path, _sockets: Option<&Path>, _id: &str, _from_offset: u64) -> anyhow::Result<ShimClient> {
    anyhow::bail!("ember-shim is only supported on Unix")
}

/// Start a shim (detached from this process, in its own session) and attach to it.
#[cfg(unix)]
pub async fn spawn_shim(
    shim_bin: &Path,
    dir: &Path,
    sockets: Option<&Path>,
    spec: &ShimSpec,
) -> anyhow::Result<ShimClient> {
    private_dir(dir)?;
    sweep_old_logs(dir, LOG_RETENTION);
    let id = spec.session.clone();
    // A socket path that does not fit fails the start here with the driver's error naming the
    // path and the limit, not later as a shim that ends before it is ready (FR-D3a).
    socket_path(dir, sockets, &id)?;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(spec_path(dir, &id))?;
    std::io::Write::write_all(&mut f, &serde_json::to_vec(spec)?)?;
    drop(f);
    let mut cmd = std::process::Command::new(shim_bin);
    cmd.arg("--dir")
        .arg(dir)
        .arg("--id")
        .arg(&id)
        .stdin(std::process::Stdio::null())
        // The shim writes READY_LINE here once its socket listens (#924).
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    if let Some(sockets) = sockets {
        // The shim binds in the directory this server was given, never in the default.
        cmd.env(ember_platform::socket::DIR_ENV, sockets);
    }
    // SAFETY: setsid is async-signal-safe and runs between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| anyhow::anyhow!("failed to start {}: {e}", shim_bin.display()))?;
    let shim_pid = child.id();
    let stdout = child.stdout.take();
    // Reap the shim if it ends while this server is still alive.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    // Wait for the shim to say its socket listens, not for a fixed time (#924): a slow start
    // under load is waited for, and a shim that ends first closes the pipe, which is an error at
    // once. Only a shim that hangs reaches READY_LIMIT.
    let ready = tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        match stdout {
            Some(out) => std::io::BufRead::read_line(&mut std::io::BufReader::new(out), &mut line).map(|_| line),
            None => Ok(line),
        }
    });
    let log = log_path(dir, &id);
    match tokio::time::timeout(READY_LIMIT, ready).await {
        Ok(Ok(Ok(line))) if line.trim_end() == READY_LINE => {}
        // The shim reports a start-up error on stdout as `ember-shim: <error>`.
        Ok(Ok(Ok(line))) if line.starts_with(SHIM_ERROR_PREFIX) => {
            anyhow::bail!("shim for session {id} failed to start: {}", line[SHIM_ERROR_PREFIX.len()..].trim())
        }
        Ok(Ok(Ok(_))) | Ok(Ok(Err(_))) | Ok(Err(_)) => {
            anyhow::bail!("shim for session {id} ended before it was ready (see {})", log.display())
        }
        Err(_) => {
            // SAFETY: plain signal to the shim this call started.
            unsafe {
                libc::kill(shim_pid as libc::pid_t, libc::SIGKILL);
            }
            anyhow::bail!(
                "shim for session {id} was not ready within {} s and was stopped (see {})",
                READY_LIMIT.as_secs(),
                log.display()
            )
        }
    }
    attach(dir, sockets, &id, 0).await
}

#[cfg(not(unix))]
pub async fn spawn_shim(
    _shim_bin: &Path,
    _dir: &Path,
    _sockets: Option<&Path>,
    _spec: &ShimSpec,
) -> anyhow::Result<ShimClient> {
    anyhow::bail!("ember-shim is only supported on Unix")
}

/// Sessions that have shim metadata in `dir`.
pub fn scan(dir: &Path) -> Vec<ShimMeta> {
    read_metadata(dir).unwrap_or_default()
}

fn read_metadata(dir: &Path) -> std::io::Result<Vec<ShimMeta>> {
    let rd = std::fs::read_dir(dir)?;
    let mut out = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.ends_with(".json") && !name.ends_with(".spec.json") {
            if let Ok(bytes) = std::fs::read(e.path()) {
                if let Ok(m) = serde_json::from_slice::<ShimMeta>(&bytes) {
                    out.push(m);
                }
            }
        }
    }
    Ok(out)
}

/// Counts live shim processes without opening their control sockets or cleaning up metadata.
pub fn count_running(dir: &Path) -> std::io::Result<usize> {
    let running: std::collections::HashSet<_> = read_metadata(dir)?
        .into_iter()
        .map(|meta| meta.shim_pid)
        .filter(|&pid| pid > 0 && i32::try_from(pid).is_ok() && pid_alive(pid))
        .collect();
    Ok(running.len())
}

pub enum Reattach {
    /// The shim is alive; output continues from the requested offset.
    Live(ShimClient),
    /// No live shim: resume the session through the agent's native resume (FR-S2).
    Resume,
}

/// Reattach to a session's shim, or say it must be resumed natively. Stale files of a dead shim
/// are removed.
pub async fn attach_or_resume(dir: &Path, sockets: Option<&Path>, id: &str, from_offset: u64) -> Reattach {
    match attach(dir, sockets, id, from_offset).await {
        Ok(c) => Reattach::Live(c),
        Err(_) => {
            cleanup(dir, sockets, id);
            Reattach::Resume
        }
    }
}

/// Server startup: reattach every shim found under `dir`. `offsets` maps session id to the last
/// acknowledged offset (missing means 0).
pub async fn reattach_all(dir: &Path, sockets: Option<&Path>, offsets: &HashMap<String, u64>) -> Vec<(String, Reattach)> {
    let mut out = Vec::new();
    for m in scan(dir) {
        let from = offsets.get(&m.session).copied().unwrap_or(0);
        let r = attach_or_resume(dir, sockets, &m.session, from).await;
        out.push((m.session, r));
    }
    out
}

/// Whether a process id is alive (used by tests and diagnostics).
#[cfg(unix)]
pub fn pid_alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks existence.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

#[cfg(not(unix))]
pub fn pid_alive(_pid: u32) -> bool {
    false
}
