//! Running a command confined by a sandbox, and the file scope of sandboxed work (SPEC
//! `FR-X9l`).
//!
//! A [`Sandbox`] says what a command (or a file operation) may touch: readable and writable
//! paths, denied paths and glob patterns, and whether the network is allowed. The node turns the
//! work wire's `Sandbox` into this value and asks [`enforcer`] to rewrite the command so that the
//! OS enforces it. Each OS has its own [`SandboxEnforcer`] here, because OS code lives in the
//! platform driver (`FR-D3`); an enforcer must never run a command with weaker restrictions than
//! asked, and answers [`Unavailable`] with the reason when it cannot enforce one.
//!
//! [`Sandbox::scope`] resolves the sandbox on this computer (canonical paths, the special paths)
//! for the checks of file work; [`EnvPolicy`] builds a command's environment with Codex's rules.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::os::Os;
use crate::types::CommandSpec;

pub mod seatbelt;

/// How a sandbox entry may be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    /// Neither read nor write; wins over a read or write entry that contains it.
    Deny,
}

/// What a sandbox entry names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// An absolute path on this computer; `/` stands for every root (each drive root on
    /// Windows).
    Path(PathBuf),
    /// This computer's temporary directory (`$TMPDIR`, or the OS's).
    Tmpdir,
    /// `/tmp` on Unix; nothing elsewhere.
    SlashTmp,
    /// The OS's read-only platform defaults a command needs to start. An enforcer adds them; the
    /// file scope does not (no project file is among them).
    Minimal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxPath {
    pub target: Target,
    pub access: Access,
}

/// What a sandboxed command or a scoped file operation may touch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sandbox {
    /// The whole filesystem is readable.
    pub read_all: bool,
    pub paths: Vec<SandboxPath>,
    /// Network access is allowed.
    pub network: bool,
    /// Git-style glob patterns of paths that must not be read.
    pub deny_read_globs: Vec<String>,
}

/// The OS mechanism an enforcer used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mechanism {
    MacosSeatbelt,
    LinuxBubblewrap,
    WindowsRestrictedToken,
}

/// Why a sandbox cannot be enforced here; the command does not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable {
    pub reason: String,
}

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

/// An OS's way of confining a command.
pub trait SandboxEnforcer: Send + Sync {
    /// Rewrites `command` (its program, environment or both) so that, started as usual with
    /// [`crate::exec::spawn_pipes`] or [`crate::exec::spawn_pty`], it runs confined by
    /// `sandbox`, and returns the mechanism used. Never weaker than asked: a sandbox this
    /// enforcer cannot express exactly is [`Unavailable`] with the reason, and `command` is left
    /// as it was.
    fn wrap(&self, sandbox: &Sandbox, command: &mut CommandSpec) -> Result<Mechanism, Unavailable>;

    /// [`SandboxEnforcer::wrap`] for one run described by `run`: whether it has a PTY and where
    /// the node keeps its state. An enforcer that needs either overrides this; the default
    /// ignores `run`.
    fn wrap_run(
        &self,
        sandbox: &Sandbox,
        command: &mut CommandSpec,
        run: &RunContext<'_>,
    ) -> Result<Mechanism, Unavailable> {
        let _ = run;
        self.wrap(sandbox, command)
    }
}

/// What an enforcer may need to know about one run besides its sandbox and command.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunContext<'a> {
    /// The command runs under a PTY, which it must keep as its controlling terminal.
    pub terminal: bool,
    /// The node's state directory (its home override), where an enforcer keeps its own files.
    pub state_dir: Option<&'a Path>,
}

/// The hidden subcommand of ember-node and ember-server that supervises a sandboxed command
/// whose sandbox needed placeholders (on Windows every sandboxed command: it starts the command
/// with the restricted token), and removes the placeholders after it exits ([`supervisor_main`]).
pub const SUPERVISOR_SUBCOMMAND: &str = "__sandbox-run";

/// `<program> __sandbox-run ...`: runs the sandboxed command and returns its exit code.
pub fn supervisor_main(args: &[String]) -> i32 {
    #[cfg(windows)]
    let code = windows::supervise_main(args);
    #[cfg(unix)]
    let code = crate::sandbox_linux::supervise_main(args);
    #[cfg(not(any(windows, unix)))]
    let code = {
        let _ = args;
        eprintln!("{SUPERVISOR_SUBCOMMAND}: no sandbox supervisor on this OS");
        2
    };
    code
}

/// The Windows enforcer: codex-rs's restricted-token backend.
#[cfg(windows)]
pub mod windows;

/// The enforcer of this computer's OS.
pub fn enforcer() -> &'static dyn SandboxEnforcer {
    #[cfg(windows)]
    let enforcer: &'static dyn SandboxEnforcer = &windows::RESTRICTED_TOKEN;
    #[cfg(target_os = "linux")]
    let enforcer: &'static dyn SandboxEnforcer = &crate::sandbox_linux::BUBBLEWRAP;
    #[cfg(not(any(windows, target_os = "linux")))]
    let enforcer: &'static dyn SandboxEnforcer = match crate::os::CURRENT {
        Os::MacOs => &seatbelt::Seatbelt,
        _ => &NotBuilt(crate::os::CURRENT),
    };
    enforcer
}

/// The enforcer of an OS whose enforcer is not built: every sandbox is [`Unavailable`].
pub struct NotBuilt(pub Os);

impl SandboxEnforcer for NotBuilt {
    fn wrap(&self, _: &Sandbox, _: &mut CommandSpec) -> Result<Mechanism, Unavailable> {
        Err(Unavailable {
            reason: format!(
                "this node has no sandbox enforcer for {:?} (SPEC FR-X9l), so the sandboxed command does not run",
                self.0
            ),
        })
    }
}

// ---------------------------------------------------------------------------------------------
// File scope

/// A [`Sandbox`] resolved on this computer, for checking the paths of file work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub read_all: bool,
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    pub deny: Vec<PathBuf>,
    pub deny_globs: Vec<String>,
}

impl Sandbox {
    /// The paths of this sandbox on this computer: each path canonicalised when it exists, the
    /// special paths resolved, [`Target::Minimal`] left out.
    pub fn scope(&self) -> Scope {
        let mut scope = Scope {
            read_all: self.read_all,
            read: Vec::new(),
            write: Vec::new(),
            deny: Vec::new(),
            deny_globs: self.deny_read_globs.clone(),
        };
        for entry in &self.paths {
            let path = match &entry.target {
                Target::Path(p) => p.clone(),
                Target::Tmpdir => temp_dir(),
                Target::SlashTmp if crate::os::CURRENT != Os::Windows => PathBuf::from("/tmp"),
                Target::SlashTmp | Target::Minimal => continue,
            };
            let path = if is_every_root(&path) {
                path
            } else {
                std::fs::canonicalize(&path).unwrap_or(path)
            };
            match entry.access {
                Access::Read => scope.read.push(path),
                Access::Write => scope.write.push(path),
                Access::Deny => scope.deny.push(path),
            }
        }
        scope
    }
}

/// `$TMPDIR` when set, else the OS's temporary directory.
pub fn temp_dir() -> PathBuf {
    std::env::var_os("TMPDIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// `/` as a sandbox path: every root of this computer.
fn is_every_root(path: &Path) -> bool {
    path.as_os_str() == "/"
}

/// `path` is `root` or below it.
fn under(path: &Path, root: &Path) -> bool {
    is_every_root(root) || path.starts_with(root)
}

/// How specific `root` is: the number of its components (`/` the least).
fn depth(root: &Path) -> usize {
    if is_every_root(root) {
        0
    } else {
        root.components().count()
    }
}

impl Scope {
    /// `path` (resolved by the caller) may be read.
    pub fn can_read(&self, path: &Path) -> bool {
        !self.denied(path)
            && (self.read_all
                || self
                    .read
                    .iter()
                    .chain(&self.write)
                    .any(|root| under(path, root)))
    }

    /// `path` (resolved by the caller) may be changed: the most specific read or write entry
    /// that contains it is a write entry, so a read entry inside a writable root (Codex's
    /// protected `.git`, `.codex`, ...) keeps that part read-only.
    pub fn can_write(&self, path: &Path) -> bool {
        let closest = |roots: &[PathBuf]| {
            roots
                .iter()
                .filter(|root| under(path, root))
                .map(|root| depth(root))
                .max()
        };
        match (closest(&self.write), closest(&self.read)) {
            (Some(write), Some(read)) => write > read && !self.denied(path),
            (Some(_), None) => !self.denied(path),
            (None, _) => false,
        }
    }

    fn denied(&self, path: &Path) -> bool {
        self.deny.iter().any(|d| under(path, d))
            || self.deny_globs.iter().any(|g| glob_matches(g, path))
    }
}

/// A git-style glob against a path: `*` and `?` stay within one component, `**` crosses
/// components. A pattern that does not start with `/` matches at any depth, as `**/<pattern>`.
pub fn glob_matches(pattern: &str, path: &Path) -> bool {
    let text = path.to_string_lossy().replace('\\', "/");
    let pattern = pattern.replace('\\', "/");
    let pattern = if pattern.starts_with('/') {
        pattern
    } else {
        format!("**/{pattern}")
    };
    glob(pattern.as_bytes(), text.as_bytes())
}

fn glob(p: &[u8], t: &[u8]) -> bool {
    if p.is_empty() {
        return t.is_empty();
    }
    if p.starts_with(b"**") {
        let rest = p[2..].strip_prefix(b"/").unwrap_or(&p[2..]);
        // `**/` matches zero or more whole components.
        if glob(rest, t) {
            return true;
        }
        return (0..t.len()).any(|i| t[i] == b'/' && glob(rest, &t[i + 1..])) || (rest.is_empty());
    }
    match p[0] {
        b'*' => (0..=t.len())
            .take_while(|&i| i == 0 || t[i - 1] != b'/')
            .any(|i| glob(&p[1..], &t[i..])),
        b'?' => !t.is_empty() && t[0] != b'/' && glob(&p[1..], &t[1..]),
        c => !t.is_empty() && t[0] == c && glob(&p[1..], &t[1..]),
    }
}

// ---------------------------------------------------------------------------------------------
// Environment

/// Which of this computer's variables a command starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inherit {
    All,
    Core,
    None,
}

/// Codex's shell environment policy (codex-rs protocol `populate_env` at rust-v0.167.0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvPolicy {
    pub inherit: Inherit,
    pub ignore_default_excludes: bool,
    /// Case-insensitive patterns with `*` and `?`.
    pub exclude: Vec<String>,
    pub include_only: Vec<String>,
    pub set: BTreeMap<String, String>,
}

/// Codex's core variables on Unix.
const UNIX_CORE: &[&str] = &[
    "PATH", "SHELL", "TMPDIR", "TEMP", "TMP", "HOME", "LANG", "LC_ALL", "LC_CTYPE", "LOGNAME",
    "USER",
];
/// Codex's core variables on Windows.
const WINDOWS_CORE: &[&str] = &[
    "PATH",
    "PATHEXT",
    "SHELL",
    "COMSPEC",
    "SYSTEMROOT",
    "WINDIR",
    "SYSTEMDRIVE",
    "USERNAME",
    "USERDOMAIN",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "PROGRAMDATA",
    "LOCALAPPDATA",
    "APPDATA",
    "TEMP",
    "TMP",
    "TMPDIR",
    "POWERSHELL",
    "PWSH",
];
/// Variables a model-reachable command never inherits (Codex's `NON_INHERITABLE_ENV_VARS`).
const NON_INHERITABLE: &[&str] = &[
    "CODEX_EXEC_SERVER_NOISE_AUTH_TOKEN",
    "NODE_REPL_AUTH_TOKEN",
    "CODEX_GUARDIAN_DECISIONS_API_KEY",
    "OPENAI_FEDERATION_RULE_ID",
    "OPENAI_IDENTITY_TOKEN_FILE",
    "OPENAI_WORKLOAD_IDENTITY_CONTEXT",
];

impl EnvPolicy {
    /// The environment built from `vars` (this computer's) for `os`, in Codex's order: inherit,
    /// default excludes, `exclude`, `set`, `include_only`, then the non-inheritable variables
    /// removed.
    pub fn apply(
        &self,
        vars: impl IntoIterator<Item = (String, String)>,
        os: Os,
    ) -> BTreeMap<String, String> {
        let core = if os == Os::Windows {
            WINDOWS_CORE
        } else {
            UNIX_CORE
        };
        let mut env: BTreeMap<String, String> = match self.inherit {
            Inherit::All => vars.into_iter().collect(),
            Inherit::None => BTreeMap::new(),
            Inherit::Core => vars
                .into_iter()
                .filter(|(k, _)| core.iter().any(|c| c.eq_ignore_ascii_case(k)))
                .collect(),
        };
        let any = |name: &str, patterns: &[String]| patterns.iter().any(|p| env_pattern(p, name));
        if !self.ignore_default_excludes {
            let defaults = [
                "*KEY*".to_string(),
                "*SECRET*".to_string(),
                "*TOKEN*".to_string(),
            ];
            env.retain(|k, _| !any(k, &defaults));
        }
        if !self.exclude.is_empty() {
            env.retain(|k, _| !any(k, &self.exclude));
        }
        for (key, value) in &self.set {
            if os == Os::Windows {
                env.retain(|existing, _| !existing.eq_ignore_ascii_case(key));
            }
            env.insert(key.clone(), value.clone());
        }
        if !self.include_only.is_empty() {
            env.retain(|k, _| any(k, &self.include_only));
        }
        env.retain(|k, _| !NON_INHERITABLE.iter().any(|n| n.eq_ignore_ascii_case(k)));
        env
    }
}

/// A case-insensitive pattern with `*` (any run) and `?` (one character).
pub fn env_pattern(pattern: &str, name: &str) -> bool {
    fn m(p: &[u8], t: &[u8]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some(b'*') => (0..=t.len()).any(|i| m(&p[1..], &t[i..])),
            Some(b'?') => !t.is_empty() && m(&p[1..], &t[1..]),
            Some(c) => !t.is_empty() && t[0].eq_ignore_ascii_case(c) && m(&p[1..], &t[1..]),
        }
    }
    m(pattern.as_bytes(), name.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Program;

    fn command() -> CommandSpec {
        CommandSpec {
            program: Program::Argv(vec!["ls".into()]),
            cwd: "/".into(),
            env: BTreeMap::new(),
            env_clear: false,
        }
    }

    #[test]
    fn fr_x9l_an_os_without_an_enforcer_refuses_and_leaves_the_command() {
        let mut cmd = command();
        let err = NotBuilt(Os::Linux)
            .wrap(&Sandbox::default(), &mut cmd)
            .unwrap_err();
        assert!(err.reason.contains("Linux"), "{err}");
        assert_eq!(cmd.program, Program::Argv(vec!["ls".into()]));
    }

    #[test]
    fn fr_x9l_scope_reads_writes_and_denies() {
        let sandbox = Sandbox {
            read_all: false,
            paths: vec![
                SandboxPath {
                    target: Target::Path("/nonexistent-ember/proj".into()),
                    access: Access::Write,
                },
                SandboxPath {
                    target: Target::Path("/nonexistent-ember/proj/secrets".into()),
                    access: Access::Deny,
                },
                SandboxPath {
                    target: Target::Path("/nonexistent-ember/docs".into()),
                    access: Access::Read,
                },
                SandboxPath {
                    target: Target::Minimal,
                    access: Access::Read,
                },
            ],
            network: false,
            deny_read_globs: vec!["**/.env".into()],
        };
        let scope = sandbox.scope();
        let p = |s: &str| PathBuf::from(s);
        assert!(scope.can_write(&p("/nonexistent-ember/proj/src/main.rs")));
        assert!(scope.can_read(&p("/nonexistent-ember/proj/src/main.rs")));
        assert!(!scope.can_read(&p("/nonexistent-ember/proj/secrets/key")));
        assert!(!scope.can_write(&p("/nonexistent-ember/proj/secrets/key")));
        assert!(!scope.can_read(&p("/nonexistent-ember/proj/.env")));
        assert!(scope.can_read(&p("/nonexistent-ember/docs/a.md")));
        assert!(!scope.can_write(&p("/nonexistent-ember/docs/a.md")));
        assert!(!scope.can_read(&p("/nonexistent-ember/other")));
        let all = Sandbox {
            read_all: true,
            ..Sandbox::default()
        }
        .scope();
        assert!(all.can_read(&p("/etc/hosts")));
        assert!(!all.can_write(&p("/etc/hosts")));
    }

    #[test]
    fn fr_x9l_a_read_entry_inside_a_writable_root_stays_read_only() {
        let entry = |path: &str, access| SandboxPath {
            target: Target::Path(path.into()),
            access,
        };
        let sandbox = Sandbox {
            paths: vec![
                entry("/nonexistent-ember/proj", Access::Write),
                entry("/nonexistent-ember/proj/.git", Access::Read),
                entry("/nonexistent-ember/proj/.git/hooks-ok", Access::Write),
            ],
            ..Sandbox::default()
        };
        let scope = sandbox.scope();
        let p = |s: &str| PathBuf::from(s);
        assert!(scope.can_write(&p("/nonexistent-ember/proj/src")));
        assert!(!scope.can_write(&p("/nonexistent-ember/proj/.git/config")));
        assert!(scope.can_read(&p("/nonexistent-ember/proj/.git/config")));
        assert!(scope.can_write(&p("/nonexistent-ember/proj/.git/hooks-ok/x")));
        // `/` is every root.
        let every = Sandbox {
            read_all: true,
            paths: vec![entry("/", Access::Write)],
            ..Sandbox::default()
        }
        .scope();
        assert!(every.can_write(&p("/nonexistent-ember/anything")));
    }

    #[test]
    fn fr_x9l_globs_follow_git_style() {
        let p = |s: &str| PathBuf::from(s);
        assert!(glob_matches("**/.env", &p("/a/b/.env")));
        assert!(glob_matches(".env", &p("/a/.env")));
        assert!(!glob_matches(".env", &p("/a/.envrc")));
        assert!(glob_matches("/a/*.key", &p("/a/x.key")));
        assert!(!glob_matches("/a/*.key", &p("/a/b/x.key")));
        assert!(glob_matches("/a/**/x.key", &p("/a/b/c/x.key")));
        assert!(glob_matches("/a/**", &p("/a/b/c")));
    }

    #[test]
    fn fr_x9l_env_policy_follows_codex_populate_env() {
        let vars = [
            ("PATH", "/bin"),
            ("HOME", "/h"),
            ("AWS_SECRET", "s"),
            ("GH_TOKEN", "t"),
            ("EDITOR", "vi"),
            ("NODE_REPL_AUTH_TOKEN", "x"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let core = EnvPolicy {
            inherit: Inherit::Core,
            ignore_default_excludes: false,
            exclude: vec![],
            include_only: vec![],
            set: BTreeMap::from([("CI".to_string(), "1".to_string())]),
        };
        let env = core.apply(vars.clone(), Os::Linux);
        assert_eq!(
            env.keys().map(String::as_str).collect::<Vec<_>>(),
            ["CI", "HOME", "PATH"]
        );

        let all = EnvPolicy {
            inherit: Inherit::All,
            exclude: vec!["ed*".into()],
            set: BTreeMap::new(),
            ..core.clone()
        };
        let env = all.apply(vars.clone(), Os::Linux);
        assert_eq!(
            env.keys().map(String::as_str).collect::<Vec<_>>(),
            ["HOME", "PATH"]
        );

        let open = EnvPolicy {
            inherit: Inherit::All,
            ignore_default_excludes: true,
            include_only: vec!["*TOKEN".into()],
            set: BTreeMap::new(),
            ..core
        };
        let env = open.apply(vars, Os::Linux);
        // NODE_REPL_AUTH_TOKEN is never inherited.
        assert_eq!(
            env.keys().map(String::as_str).collect::<Vec<_>>(),
            ["GH_TOKEN"]
        );
    }
}
