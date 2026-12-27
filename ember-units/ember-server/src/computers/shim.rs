//! `ember-exec`: the shell shim that runs Claude Code's Bash tool on an ember node
//! (`docs/design/INTERCEPTION.md`, option (a); binary in `src/bin/ember-exec.rs`).
//!
//! Claude Code (2.1.288, read from the binary) builds each Bash command as
//!
//! ```text
//! source <snapshot> 2>/dev/null || true && … && eval '<command>' && pwd -P >| <cwd-file>
//! ```
//!
//! and, when `CLAUDE_CODE_SHELL_PREFIX` is set, runs `$SHELL -c -l "<prefix> '<that string>'"`
//! (the prefix is shell-quoted; a prefix containing ` -` is split so its trailing flags stay
//! flags). So `ember-exec` receives the whole string as its **last argument**, with Claude's
//! tracked working directory as its own cwd. The same prefix also wraps hook commands and stdio
//! MCP server launches; those do not end in the cwd-file step.
//!
//! For a Bash-tool command the shim:
//! 1. replaces the trailing `pwd -P >| <cwd-file>` with a marker line on stderr,
//! 2. runs the string on the node as `<remote shell> -l -c <string>` in the same absolute
//!    directory, forwarding stdin and streaming stdout/stderr back. The exec goes over the work
//!    wire through the server's bridge (`FR-X9i`, [`super::bridge`]): the shim connects to the
//!    bridge's socket, sends its secret, then work frames,
//! 3. strips the marker from stderr and writes the node's final `pwd -P` to the **local**
//!    cwd-file, so Claude's cwd tracking follows `cd` on the node,
//! 4. exits with the command's code (128 + signal when it was killed).
//!
//! SIGINT/SIGTERM/SIGHUP to the shim are forwarded to the remote process group; if the shim is
//! killed outright, its stream is lost without a cancel, so the node keeps the command detached
//! for the grace period of `FR-X9c` and then kills it (`FR-X1`).
//!
//! Anything else (hooks, MCP launches) runs **locally** by default (`EMBER_EXEC_NON_TOOL=local`),
//! because those refer to this server's files; `remote` sends them to the node too.
//!
//! The server's shell snapshot path does not exist on the node; its `source` fails quietly
//! (`|| true`), so the node's own login environment applies (FR-X2).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::node_path::{Kind as NodeKind, NodePath};
use ember_network::transport::{RecvHalf, SendHalf};
use ember_network::work::client::{OpenStream, WorkClient, WorkError};
use ember_network::work::{exec_event, exec_start, Argv, ExecStart};

/// The server bridge's address: its socket path, or its pipe name on Windows (FR-X9i).
pub const ENV_BRIDGE: &str = "EMBER_EXEC_BRIDGE";
/// The secret this launch presents to the bridge (FR-X9i). Set after the agent environment is
/// scrubbed (FR-A11), which removes it from anything the server inherited.
pub const ENV_SECRET: &str = "EMBER_EXEC_SECRET";
/// Shell that runs the command on the node (default `bash`); set from the node's environment description.
pub const ENV_REMOTE_SHELL: &str = "EMBER_EXEC_REMOTE_SHELL";
/// `local` (default) or `remote`: where non-Bash-tool invocations (hooks, MCP launches) run.
pub const ENV_NON_TOOL: &str = "EMBER_EXEC_NON_TOOL";
/// Comma-separated variable names copied from the shim's environment to the remote command.
pub const ENV_FORWARD: &str = "EMBER_EXEC_FORWARD_ENV";
/// The project mounts placed in a directory of their own on this server (ProjFS on a Windows
/// server, FR-X8), one `<placed root>\t<node root>` per line. The shim sends the node's path as
/// the command's directory and shows Claude Code the placed path again ([`remote_cwd`],
/// [`local_cwd`]). Absent when every mount is at the node's path.
pub const ENV_MOUNT_ROOTS: &str = "EMBER_MOUNT_ROOTS";
/// Variables forwarded by default: what Claude Code sets for its tools, nothing server-specific.
pub const DEFAULT_FORWARD: &[&str] = &["CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "GIT_EDITOR", "COLUMNS", "LINES"];

const MARK_START: &[u8] = b"\x1eEMBER_CWD:";
const MARK_END: &[u8] = b"\x1e\n";
const CWD_STEP: &str = " && pwd -P >| ";

/// Parsed command line: options, then the command string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    /// Force where this invocation runs, overriding the classification.
    pub force: Option<Where>,
    pub command: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Where {
    Local,
    Remote,
}

/// `ember-exec [--local|--remote] [--] <command string>` (arguments after `argv[0]`).
pub fn parse_args(args: &[String]) -> Result<Invocation, String> {
    let Some((command, opts)) = args.split_last() else {
        return Err("usage: ember-exec [--local|--remote] <command string>".into());
    };
    let mut force = None;
    for opt in opts {
        match opt.as_str() {
            "--local" => force = Some(Where::Local),
            "--remote" => force = Some(Where::Remote),
            "--" => {}
            other => return Err(format!("unknown option {other:?}")),
        }
    }
    Ok(Invocation { force, command: command.clone() })
}

/// What kind of invocation a command string is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// A Bash-tool command: everything before the cwd step, and the local cwd-file path.
    BashTool { body: String, cwd_file: PathBuf },
    /// A hook command, an MCP launch, or anything else.
    Other,
}

/// Recognise Claude Code's trailing `&& pwd -P >| <cwd-file>` step.
pub fn classify(command: &str) -> Kind {
    let Some(i) = command.rfind(CWD_STEP) else {
        return Kind::Other;
    };
    match unquote_word(&command[i + CWD_STEP.len()..]) {
        Some(path) if path.starts_with('/') => {
            Kind::BashTool { body: command[..i].to_string(), cwd_file: PathBuf::from(path) }
        }
        _ => Kind::Other,
    }
}

/// Undo one shell word as `shell-quote` writes it: bare, `'…'` (with `'\''` joins), or `"…"`
/// (with backslash escapes). `None` if the input is not exactly one word.
pub fn unquote_word(s: &str) -> Option<String> {
    let s = s.trim_end();
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    chars.peek()?;
    while let Some(c) = chars.next() {
        match c {
            '\'' => loop {
                match chars.next()? {
                    '\'' => break,
                    c => out.push(c),
                }
            },
            '"' => loop {
                match chars.next()? {
                    '"' => break,
                    '\\' => out.push(chars.next()?),
                    c => out.push(c),
                }
            },
            '\\' => out.push(chars.next()?),
            c if c.is_whitespace() || ";&|<>()$`".contains(c) => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

/// The string to run on the node: the body, then the node's cwd as a marker on stderr.
pub fn remote_command(body: &str) -> String {
    format!("{body} && {{ printf '\\036EMBER_CWD:%s\\036\\n' \"$(pwd -P)\" >&2; }}")
}

/// The command the agent asked for, from the string the shim runs on the node
/// ([`remote_command`] of a Bash-tool body that ends in `eval '<command>'`): the one shell word
/// after the first `eval ` that is followed by exactly one word. `None` for any other string.
pub fn user_command(remote: &str) -> Option<String> {
    let body = remote.strip_suffix(remote_command("").as_str())?;
    body.match_indices("eval ").find_map(|(i, word)| unquote_word(&body[i + word.len()..]))
}

/// Removes the cwd marker from a stderr stream, wherever chunk boundaries fall.
#[derive(Debug, Default)]
pub struct MarkerFilter {
    pending: Vec<u8>,
    cwd: Option<String>,
}

impl MarkerFilter {
    /// Feed a chunk; returns the bytes to pass through now.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<u8> {
        self.pending.extend_from_slice(chunk);
        let mut out = Vec::new();
        loop {
            match find(&self.pending, MARK_START) {
                Some(i) => {
                    out.extend_from_slice(&self.pending[..i]);
                    self.pending.drain(..i);
                    let body = MARK_START.len();
                    match find(&self.pending[body..], MARK_END) {
                        Some(j) => {
                            let cwd = &self.pending[body..body + j];
                            self.cwd = Some(String::from_utf8_lossy(cwd).into_owned());
                            self.pending.drain(..body + j + MARK_END.len());
                        }
                        None => break, // wait for the rest of the marker
                    }
                }
                None => {
                    // Keep back only a tail that could be the start of a marker.
                    let keep = partial_prefix(&self.pending, MARK_START);
                    let emit = self.pending.len() - keep;
                    out.extend(self.pending.drain(..emit));
                    break;
                }
            }
        }
        out
    }

    /// End of stream: whatever is still held back, and the cwd if a marker was seen.
    pub fn finish(mut self) -> (Vec<u8>, Option<String>) {
        (std::mem::take(&mut self.pending), self.cwd)
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Length of the longest suffix of `hay` that is a proper prefix of `needle`.
fn partial_prefix(hay: &[u8], needle: &[u8]) -> usize {
    (1..needle.len().min(hay.len() + 1)).rev().find(|&n| hay.ends_with(&needle[..n])).unwrap_or(0)
}

/// Exit status for the shim from the remote outcome.
pub fn exit_code(code: Option<i32>, signal: Option<i32>) -> i32 {
    match (code, signal) {
        (Some(c), _) => c,
        (None, Some(s)) => 128 + s,
        (None, None) => 1,
    }
}

/// Configuration from the environment.
#[derive(Clone)]
pub struct ShimEnv {
    pub bridge: Option<String>,
    pub secret: Option<String>,
    pub remote_shell: String,
    pub non_tool: Where,
    pub forward: BTreeMap<String, String>,
    /// `(placed root, node root)` of the session's placed mounts ([`ENV_MOUNT_ROOTS`]).
    pub mount_roots: Vec<(String, String)>,
}

/// [`ENV_MOUNT_ROOTS`] from placed mounts' `(placed root, node root)`. A path with a tab or a
/// newline, or not UTF-8, cannot be told apart in the line format, so it is an error.
pub fn encode_mount_roots(roots: &[(PathBuf, PathBuf)]) -> anyhow::Result<String> {
    let mut lines = Vec::new();
    for (placed, node) in roots {
        let (Some(p), Some(n)) = (placed.to_str(), node.to_str()) else {
            anyhow::bail!("a project mount path is not UTF-8: {}", placed.display());
        };
        anyhow::ensure!(
            !p.contains(['\t', '\n']) && !n.contains(['\t', '\n']),
            "a project mount path has a tab or a newline: {p}"
        );
        lines.push(format!("{p}\t{n}"));
    }
    Ok(lines.join("\n"))
}

fn parse_mount_roots(text: &str) -> Vec<(String, String)> {
    text.lines().filter_map(|l| l.split_once('\t')).map(|(p, n)| (p.to_string(), n.to_string())).collect()
}

/// `root` and the names below it, written by the rules of `root`'s computer.
fn join_native(root: &NodePath, names: &[String]) -> String {
    let base = root.to_native();
    if names.is_empty() {
        return base;
    }
    let sep = if root.kind() == NodeKind::Unix { "/" } else { "\\" };
    format!("{}{sep}{}", base.trim_end_matches(sep), names.join(sep))
}

/// The directory to run in on the node for the shim's own `cwd`. With placed mounts, `cwd` must
/// be inside one and becomes the node's path (the node root plus the names below the placed
/// root, joined by the node's rules); outside them it is refused, never sent as it is. With
/// none, it is the path as it is.
pub fn remote_cwd(roots: &[(String, String)], cwd: &Path) -> Result<String, String> {
    if roots.is_empty() {
        return Ok(cwd.display().to_string());
    }
    let shown = cwd.display().to_string();
    let here = cwd
        .to_str()
        .and_then(|c| NodePath::parse(c).ok())
        .ok_or_else(|| format!("the working directory {shown} is not a path inside a project mount"))?;
    for (placed, node) in roots {
        let (Ok(placed), Ok(node)) = (NodePath::parse(placed), NodePath::parse(node)) else { continue };
        if let Some(below) = here.strip_prefix(&placed) {
            return Ok(join_native(&node, &below));
        }
    }
    Err(format!("the working directory {shown} is outside the project mount, so it has no path on the computer"))
}

/// The inverse of [`remote_cwd`]: the placed path of the node's directory `node_cwd`, or `None`
/// when it is outside every mounted root.
pub fn local_cwd(roots: &[(String, String)], node_cwd: &str) -> Option<String> {
    if roots.is_empty() {
        return Some(node_cwd.to_string());
    }
    let there = NodePath::parse(node_cwd).ok()?;
    roots.iter().find_map(|(placed, node)| {
        let (placed, node) = (NodePath::parse(placed).ok()?, NodePath::parse(node).ok()?);
        there.strip_prefix(&node).map(|below| join_native(&placed, &below))
    })
}

impl std::fmt::Debug for ShimEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShimEnv")
            .field("bridge", &self.bridge)
            .field("secret", &self.secret.is_some())
            .field("remote_shell", &self.remote_shell)
            .field("non_tool", &self.non_tool)
            .field("forward_keys", &self.forward.keys().collect::<Vec<_>>())
            .field("mount_roots", &self.mount_roots)
            .finish()
    }
}

impl ShimEnv {
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> ShimEnv {
        let names: Vec<String> = match get(ENV_FORWARD) {
            Some(list) => list.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
            None => DEFAULT_FORWARD.iter().map(|s| s.to_string()).collect(),
        };
        ShimEnv {
            bridge: get(ENV_BRIDGE).filter(|s| !s.is_empty()),
            secret: get(ENV_SECRET).filter(|s| !s.is_empty()),
            remote_shell: get(ENV_REMOTE_SHELL).filter(|s| !s.is_empty()).unwrap_or_else(|| "bash".into()),
            non_tool: match get(ENV_NON_TOOL).as_deref() {
                Some("remote") => Where::Remote,
                _ => Where::Local,
            },
            forward: names.into_iter().filter_map(|n| get(&n).map(|v| (n, v))).collect(),
            mount_roots: get(ENV_MOUNT_ROOTS).map(|t| parse_mount_roots(&t)).unwrap_or_default(),
        }
    }

    pub fn from_env() -> ShimEnv {
        Self::from_vars(|k| std::env::var(k).ok())
    }
}

/// What the shim will do.
#[derive(Debug, Clone)]
pub enum Plan {
    /// Run the string with the local `$SHELL -c` (no node configured, or a non-tool invocation).
    Local { command: String },
    /// Run on the node; write the final cwd to `cwd_file` when there is one.
    Remote { start: Box<ExecStart>, cwd_file: Option<PathBuf> },
    /// Not run: the shim's directory has no path on the node (outside the project mount).
    Refused { message: String },
}

/// Decide where and how to run `inv`, with `cwd` as the remote working directory.
pub fn plan(inv: &Invocation, env: &ShimEnv, cwd: &Path) -> Plan {
    let kind = classify(&inv.command);
    let configured = env.bridge.is_some() && env.secret.is_some();
    let target = match inv.force {
        Some(w) => w,
        None if !configured => Where::Local,
        None => match kind {
            Kind::BashTool { .. } => Where::Remote,
            Kind::Other => env.non_tool,
        },
    };
    if target == Where::Local || !configured {
        return Plan::Local { command: inv.command.clone() };
    }
    let (command, cwd_file) = match kind {
        Kind::BashTool { body, cwd_file } => (remote_command(&body), Some(cwd_file)),
        Kind::Other => (inv.command.clone(), None),
    };
    let cwd = match remote_cwd(&env.mount_roots, cwd) {
        Ok(cwd) => cwd,
        Err(message) => return Plan::Refused { message },
    };
    Plan::Remote {
        start: Box::new(ExecStart {
            program: Some(exec_start::Program::Argv(Argv {
                args: vec![env.remote_shell.clone(), "-l".into(), "-c".into(), command],
            })),
            cwd,
            env: env.forward.clone().into_iter().collect(),
            env_clear: false,
            pty: None,
            server_clis: None,
            sandbox: None,
            env_policy: None,
        }),
        cwd_file,
    }
}

/// Opens each unit of work's stream on the bridge: a new connection to its socket (or pipe),
/// with the secret sent first (FR-X9i).
pub struct BridgeStreams {
    pub address: String,
    pub secret: String,
}

impl OpenStream for BridgeStreams {
    fn open(&self) -> futures::future::BoxFuture<'_, std::io::Result<(SendHalf, RecvHalf)>> {
        Box::pin(async move {
            use tokio::io::AsyncWriteExt;
            #[cfg(unix)]
            {
                let conn = tokio::net::UnixStream::connect(&self.address).await?;
                let (recv, mut send) = conn.into_split();
                send.write_all(self.secret.as_bytes()).await?;
                let (send, recv): (SendHalf, RecvHalf) = (Box::pin(send), Box::pin(recv));
                Ok((send, recv))
            }
            #[cfg(windows)]
            {
                use tokio::net::windows::named_pipe::ClientOptions;
                // ERROR_PIPE_BUSY: every instance is taken for a moment; try again.
                const PIPE_BUSY: i32 = 231;
                let mut tries = 0;
                let conn = loop {
                    match ClientOptions::new().open(&self.address) {
                        Ok(conn) => break conn,
                        Err(e) if e.raw_os_error() == Some(PIPE_BUSY) && tries < 50 => {
                            tries += 1;
                            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        }
                        Err(e) => return Err(e),
                    }
                };
                let (recv, mut send) = tokio::io::split(conn);
                send.write_all(self.secret.as_bytes()).await?;
                let (send, recv): (SendHalf, RecvHalf) = (Box::pin(send), Box::pin(recv));
                Ok((send, recv))
            }
            #[cfg(not(any(unix, windows)))]
            {
                Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    format!(
                        "the ember-exec bridge at {} needs a Unix domain socket or a Windows named pipe, and this platform has neither",
                        self.address
                    ),
                ))
            }
        })
    }
}

/// Run a [`Plan::Remote`]: stream the command on the node and return the shim's exit code.
pub async fn run_remote(env: &ShimEnv, start: ExecStart, cwd_file: Option<PathBuf>) -> i32 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let streams = BridgeStreams {
        address: env.bridge.clone().unwrap_or_default(),
        secret: env.secret.clone().unwrap_or_default(),
    };
    let client = WorkClient::over_streams(streams);
    let exec = match client.exec(start).await {
        Ok(exec) => exec,
        Err(WorkError::NotStarted(message)) => {
            eprintln!("ember-exec: could not run the command on the node: {message}");
            return 255;
        }
        Err(e) => {
            eprintln!("ember-exec: could not run the command on the node: {e}");
            return 255;
        }
    };
    let (tx, mut rx) = exec.into_split();

    // stdin → node, then close it.
    let stdin_task = {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut stdin = tokio::io::stdin();
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                match stdin.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.stdin(&buf[..n]).await.is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = tx.close_stdin().await;
        })
    };
    // Signals → the remote process group.
    let signal_task = {
        let tx = tx.clone();
        #[cfg(unix)]
        let task = tokio::spawn(async move {
            use tokio::signal::unix::{signal, SignalKind};
            let (Ok(mut int), Ok(mut term), Ok(mut hup)) = (
                signal(SignalKind::interrupt()),
                signal(SignalKind::terminate()),
                signal(SignalKind::hangup()),
            ) else {
                return;
            };
            loop {
                let sig = tokio::select! {
                    _ = int.recv() => libc::SIGINT,
                    _ = term.recv() => libc::SIGTERM,
                    _ = hup.recv() => libc::SIGHUP,
                };
                let _ = tx.signal(sig).await;
            }
        });
        #[cfg(not(unix))]
        let task = tokio::spawn(async move {
            while tokio::signal::ctrl_c().await.is_ok() {
                let _ = tx.signal(ember_platform::exec::SIGINT).await;
            }
        });
        task
    };

    let mut stdout = tokio::io::stdout();
    let mut stderr = tokio::io::stderr();
    let mut filter = MarkerFilter::default();
    let code = loop {
        match rx.recv().await {
            Ok(Some(exec_event::Kind::Stdout(out))) => {
                let _ = stdout.write_all(&out.data).await;
                let _ = stdout.flush().await;
            }
            Ok(Some(exec_event::Kind::Stderr(out))) => {
                let pass = filter.feed(&out.data);
                if !pass.is_empty() {
                    let _ = stderr.write_all(&pass).await;
                    let _ = stderr.flush().await;
                }
            }
            Ok(Some(exec_event::Kind::Exit(status))) => break exit_code(status.code, status.signal),
            Ok(Some(exec_event::Kind::Error(message))) => {
                eprintln!("ember-exec: {message}");
                break 255;
            }
            Ok(Some(exec_event::Kind::Started(_))) => {}
            Ok(None) => {
                eprintln!("ember-exec: the connection to the node closed before the command exited");
                break 255;
            }
            Err(e) => {
                eprintln!("ember-exec: {e}");
                break 255;
            }
        }
    };
    stdin_task.abort();
    signal_task.abort();
    let (rest, cwd) = filter.finish();
    if !rest.is_empty() {
        let _ = stderr.write_all(&rest).await;
        let _ = stderr.flush().await;
    }
    if let (Some(path), Some(cwd)) = (cwd_file, cwd) {
        // Claude Code tracks the directory as this server sees it: the placed path (FR-X8).
        let Some(cwd) = local_cwd(&env.mount_roots, &cwd) else {
            eprintln!("ember-exec: {cwd} on the computer is outside the project mount; the working directory stays");
            return code;
        };
        if let Err(e) = std::fs::write(&path, format!("{cwd}\n")) {
            eprintln!("ember-exec: could not record the working directory in {}: {e}", path.display());
        }
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FR-S13: the bridge secret and forwarded values never reach a log through `{:?}`.
    #[test]
    fn fr_s13_debug_never_prints_shim_env_secret() {
        let secret = "shim-secret-0123456789";
        let mut forward = BTreeMap::new();
        forward.insert("GH_TOKEN".to_string(), "ghp_FORWARDED".to_string());
        let e = ShimEnv {
            bridge: Some("127.0.0.1:9000".into()),
            secret: Some(secret.into()),
            remote_shell: "/bin/sh".into(),
            non_tool: Where::Local,
            forward,
            mount_roots: Vec::new(),
        };
        let text = format!("{e:?}");
        assert!(!text.contains(secret), "{text}");
        assert!(!text.contains("ghp_FORWARDED"), "{text}");
        assert!(text.contains("GH_TOKEN"), "{text}");
    }

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    const CLAUDE_CMD: &str = "source /Users/me/.claude/shell-snapshots/snapshot-zsh-1.sh 2>/dev/null || true && { shopt -u extglob || setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL; } >/dev/null 2>&1 || true && eval 'cd src && ls' && pwd -P >| /var/folders/x/T/claude-ab12-cwd";

    #[test]
    fn last_argument_is_the_command_and_options_come_first() {
        assert_eq!(
            parse_args(&args(&["echo hi"])).unwrap(),
            Invocation { force: None, command: "echo hi".into() }
        );
        assert_eq!(parse_args(&args(&["--remote", "--", "x"])).unwrap().force, Some(Where::Remote));
        assert_eq!(parse_args(&args(&["--local", "x"])).unwrap().force, Some(Where::Local));
        assert!(parse_args(&[]).is_err());
        assert!(parse_args(&args(&["--bogus", "x"])).is_err());
        // A command that itself starts with dashes is still the command.
        assert_eq!(parse_args(&args(&["--version"])).unwrap().command, "--version");
    }

    #[test]
    fn classifies_bash_tool_commands_by_the_cwd_step() {
        match classify(CLAUDE_CMD) {
            Kind::BashTool { body, cwd_file } => {
                assert!(body.ends_with("eval 'cd src && ls'"), "{body}");
                assert_eq!(cwd_file, PathBuf::from("/var/folders/x/T/claude-ab12-cwd"));
            }
            other => panic!("{other:?}"),
        }
        // Quoted paths (shell-quote style).
        let quoted = "eval 'x' && pwd -P >| '/tmp/my dir/claude-1-cwd'";
        assert!(matches!(classify(quoted), Kind::BashTool { cwd_file, .. } if cwd_file == Path::new("/tmp/my dir/claude-1-cwd")));
        let dq = "eval 'x' && pwd -P >| \"/tmp/a\\\"b\"";
        assert!(matches!(classify(dq), Kind::BashTool { cwd_file, .. } if cwd_file == Path::new("/tmp/a\"b")));
        // Hooks and MCP launches.
        assert_eq!(classify("'/usr/local/bin/my-mcp' '--stdio'"), Kind::Other);
        assert_eq!(classify("echo done && pwd -P >| /tmp/x; rm -rf /"), Kind::Other);
        assert_eq!(classify("pwd -P >| relative"), Kind::Other);
    }

    #[test]
    fn fr_l18_11_the_user_command_comes_back_from_the_shims_string() {
        let Kind::BashTool { body, .. } = classify(CLAUDE_CMD) else { panic!("a Bash-tool command") };
        assert_eq!(user_command(&remote_command(&body)).as_deref(), Some("cd src && ls"));
        let quoted = remote_command("source s || true && eval 'echo '\\''hi'\\'' && eval x'");
        assert_eq!(user_command(&quoted).as_deref(), Some("echo 'hi' && eval x"));
        assert_eq!(user_command("ls -la"), None, "not the shim's string");
        assert_eq!(user_command(&remote_command("make")), None, "no eval word");
    }

    #[test]
    fn remote_command_reports_cwd_on_stderr() {
        let cmd = remote_command("eval 'cd /tmp'");
        assert_eq!(cmd, "eval 'cd /tmp' && { printf '\\036EMBER_CWD:%s\\036\\n' \"$(pwd -P)\" >&2; }");
    }

    #[test]
    fn marker_is_stripped_across_chunk_boundaries() {
        let stream = b"warn: x\n\x1eEMBER_CWD:/home/pi/proj/src\x1e\n";
        for split in 0..stream.len() {
            let mut f = MarkerFilter::default();
            let mut out = f.feed(&stream[..split]);
            out.extend(f.feed(&stream[split..]));
            let (rest, cwd) = f.finish();
            out.extend(rest);
            assert_eq!(out, b"warn: x\n", "split at {split}");
            assert_eq!(cwd.as_deref(), Some("/home/pi/proj/src"), "split at {split}");
        }
        // Output that only looks like the start of a marker is passed through at the end.
        let mut f = MarkerFilter::default();
        let mut out = f.feed(b"abc\x1eEMB");
        let (rest, cwd) = f.finish();
        out.extend(rest);
        assert_eq!(out, b"abc\x1eEMB");
        assert_eq!(cwd, None);
    }

    #[test]
    fn exit_codes() {
        assert_eq!(exit_code(Some(3), None), 3);
        assert_eq!(exit_code(None, Some(9)), 137);
        assert_eq!(exit_code(None, None), 1);
    }

    fn env_with_node() -> ShimEnv {
        ShimEnv::from_vars(|k| match k {
            ENV_BRIDGE => Some("/run/ember/exec/bridge-1.sock".into()),
            ENV_SECRET => Some("s".repeat(64)),
            ENV_REMOTE_SHELL => Some("/bin/zsh".into()),
            "CLAUDECODE" => Some("1".into()),
            "PATH" => Some("/server/only".into()),
            _ => None,
        })
    }

    #[test]
    fn plan_sends_bash_tool_commands_to_the_node() {
        let env = env_with_node();
        let inv = parse_args(&args(&[CLAUDE_CMD])).unwrap();
        match plan(&inv, &env, Path::new("/home/pi/proj")) {
            Plan::Remote { start, cwd_file } => {
                assert_eq!(cwd_file, Some(PathBuf::from("/var/folders/x/T/claude-ab12-cwd")));
                assert_eq!(start.cwd, "/home/pi/proj");
                let Some(exec_start::Program::Argv(Argv { args: argv })) = &start.program else { panic!() };
                assert_eq!(&argv[..3], ["/bin/zsh", "-l", "-c"]);
                assert!(argv[3].contains("eval 'cd src && ls' && { printf"), "{}", argv[3]);
                assert!(!argv[3].contains("claude-ab12-cwd"));
                // Only allow-listed variables travel; the server's PATH does not.
                assert_eq!(start.env.get("CLAUDECODE").map(String::as_str), Some("1"));
                assert!(!start.env.contains_key("PATH"));
                assert!(start.pty.is_none());
            }
            other => panic!("{other:?}"),
        }
    }

    fn roots(placed: &str, node: &str) -> Vec<(String, String)> {
        vec![(placed.into(), node.into())]
    }

    #[test]
    fn fr_x8_a_placed_subdirectory_becomes_the_node_path() {
        let r = roots(r"C:\ember\mounts\ab12\proj", "/Users/a/proj");
        assert_eq!(remote_cwd(&r, Path::new(r"C:\ember\mounts\ab12\proj\src\x")).unwrap(), "/Users/a/proj/src/x");
        // A Windows node is joined by its own rules.
        let w = roots(r"C:\ember\mounts\ab12\proj", r"D:\work\proj");
        assert_eq!(remote_cwd(&w, Path::new(r"C:\ember\mounts\ab12\proj\src")).unwrap(), r"D:\work\proj\src");
    }

    #[test]
    fn fr_x8_the_placed_root_itself_is_the_node_root() {
        let r = roots(r"C:\ember\mounts\ab12\proj", "/Users/a/proj");
        assert_eq!(remote_cwd(&r, Path::new(r"C:\ember\mounts\ab12\proj")).unwrap(), "/Users/a/proj");
        let top = roots(r"C:\ember\mounts\ab12\proj", "/");
        assert_eq!(remote_cwd(&top, Path::new(r"C:\ember\mounts\ab12\proj\etc")).unwrap(), "/etc");
        assert_eq!(remote_cwd(&top, Path::new(r"C:\ember\mounts\ab12\proj")).unwrap(), "/");
    }

    #[test]
    fn fr_x8_a_directory_outside_the_placed_root_is_refused() {
        let r = roots(r"C:\ember\mounts\ab12\proj", "/Users/a/proj");
        for out in [r"C:\Users\me", r"C:\ember\mounts\ab12\proj2", r"C:\ember\mounts\ab12", "/Users/a/proj", "rel"] {
            let e = remote_cwd(&r, Path::new(out)).unwrap_err();
            assert!(e.contains(out), "{e}");
        }
        // And the plan refuses it, instead of sending the path raw.
        let mut env = env_with_node();
        env.mount_roots = r;
        let inv = parse_args(&args(&[CLAUDE_CMD])).unwrap();
        assert!(matches!(plan(&inv, &env, Path::new(r"C:\Users\me")), Plan::Refused { .. }));
        assert!(matches!(plan(&inv, &env, Path::new(r"C:\ember\mounts\ab12\proj")), Plan::Remote { .. }));
    }

    #[test]
    fn fr_x8_a_placed_windows_path_matches_without_case() {
        let r = roots(r"C:\Ember\Mounts\AB12\Proj", "/Users/a/Proj");
        assert_eq!(remote_cwd(&r, Path::new(r"c:\ember\mounts\ab12\proj\Src")).unwrap(), "/Users/a/Proj/Src");
        assert_eq!(remote_cwd(&r, Path::new(r"\\?\C:\EMBER\mounts\ab12\PROJ")).unwrap(), "/Users/a/Proj");
    }

    #[test]
    fn fr_x8_the_node_directory_is_shown_as_the_placed_path_again() {
        let r = roots(r"C:\ember\mounts\ab12\proj", "/Users/a/proj");
        assert_eq!(local_cwd(&r, "/Users/a/proj/src").unwrap(), r"C:\ember\mounts\ab12\proj\src");
        assert_eq!(local_cwd(&r, "/Users/a/proj").unwrap(), r"C:\ember\mounts\ab12\proj");
        assert_eq!(local_cwd(&r, "/tmp"), None);
        assert_eq!(local_cwd(&[], "/tmp").unwrap(), "/tmp");
    }

    #[test]
    fn fr_x8_mount_roots_travel_in_the_environment() {
        let text = encode_mount_roots(&[(r"C:\m\1\proj".into(), "/Users/a/proj".into())]).unwrap();
        assert_eq!(text, "C:\\m\\1\\proj\t/Users/a/proj");
        let env = ShimEnv::from_vars(|k| (k == ENV_MOUNT_ROOTS).then(|| text.clone()));
        assert_eq!(env.mount_roots, roots(r"C:\m\1\proj", "/Users/a/proj"));
        assert!(encode_mount_roots(&[("a\tb".into(), "/x".into())]).is_err());
    }

    #[test]
    fn plan_keeps_hooks_local_unless_asked() {
        let env = env_with_node();
        let hook = parse_args(&args(&["'/Users/me/bin/hook.sh'"])).unwrap();
        assert!(matches!(plan(&hook, &env, Path::new("/x")), Plan::Local { .. }));
        let forced = parse_args(&args(&["--remote", "'/Users/me/bin/hook.sh'"])).unwrap();
        assert!(matches!(plan(&forced, &env, Path::new("/x")), Plan::Remote { cwd_file: None, .. }));
        let mut remote_all = env.clone();
        remote_all.non_tool = Where::Remote;
        assert!(matches!(plan(&hook, &remote_all, Path::new("/x")), Plan::Remote { .. }));
        // No node configured: everything is local, even a forced remote.
        let none = ShimEnv::from_vars(|_| None);
        assert_eq!(none.remote_shell, "bash");
        let inv = parse_args(&args(&[CLAUDE_CMD])).unwrap();
        assert!(matches!(plan(&inv, &none, Path::new("/x")), Plan::Local { .. }));
        assert!(matches!(plan(&forced, &none, Path::new("/x")), Plan::Local { .. }));
    }
}
