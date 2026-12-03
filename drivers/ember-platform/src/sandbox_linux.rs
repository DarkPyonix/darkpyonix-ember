//! The Linux sandbox enforcer: runs a command under bubblewrap (`bwrap`).
//!
//! The bind and mask layout follows codex-rs `linux-sandbox/src/bwrap.rs` at tag rust-v0.167.0
//! (<https://github.com/openai/codex>, Copyright 2025 OpenAI, Apache License 2.0), so a command
//! Codex sends to a node sees the filesystem Codex's own Linux sandbox would give it:
//!
//! 1. `--ro-bind / /` when the whole filesystem is readable, else `--tmpfs /` with a read-only
//!    bind of each readable entry (and of the platform defaults for `Minimal`); `--dev /dev`.
//! 2. Then, from the shallowest path to the deepest: `--bind` for each writable entry, a
//!    read-only bind for each readable entry inside a writable one, and a mask for each denied
//!    path (a directory gets an unreadable tmpfs that is then made read-only; a file gets a
//!    read-only bind of `/dev/null`). Deny globs are expanded on the node into denied paths.
//! 3. `--new-session --die-with-parent`, new user, PID and IPC namespaces, `--unshare-net`
//!    unless the network is allowed, a fresh `/proc`, and `--cap-drop ALL`.
//!
//! Where codex-rs would create a mount target on the node's disk (a protected path inside a
//! writable entry that does not exist yet) or would have to trust a symlink the command can
//! change, this enforcer refuses instead, because it never runs a command with weaker
//! restrictions than asked.
//!
//! [`bwrap_args`] builds the argument list and [`Bubblewrap`] is the [`SandboxEnforcer`] that
//! finds `bwrap` (`EMBER_NODE_BWRAP`, else `PATH`), checks once that it can create the
//! namespaces, and rewrites the command.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use crate::sandbox::{Access, Mechanism, Sandbox, SandboxEnforcer, Target, Unavailable};
use crate::types::{CommandSpec, Program};

/// The environment variable that names the `bwrap` program, before `PATH` is searched.
pub const BWRAP_ENV: &str = "EMBER_NODE_BWRAP";

/// Read-only system paths a `Minimal` read entry adds (codex-rs `LINUX_PLATFORM_DEFAULT_READ_ROOTS`).
pub const PLATFORM_DEFAULT_READ_ROOTS: &[&str] =
    &["/bin", "/sbin", "/usr", "/etc", "/lib", "/lib64", "/nix/store", "/run/current-system/sw"];

/// More deny-glob matches than this is refused (codex-rs `MAX_UNREADABLE_GLOB_MATCHES`).
pub const MAX_GLOB_MATCHES: usize = 8192;

/// More patterns than this after brace expansion is refused.
const MAX_BRACE_EXPANSIONS: usize = 1024;

/// WSL's Windows interop sockets, hidden from a restricted command.
pub const WSL_INTEROP_DIR: &str = "/run/WSL";
/// WSLg's second view of the root filesystem, hidden from a restricted command.
pub const WSLG_DISTRO_ROOT: &str = "/mnt/wslg/distro";

fn refuse(reason: impl Into<String>) -> Unavailable {
    Unavailable { reason: reason.into() }
}

/// What the node knows about its own machine when it builds a sandbox.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Host {
    /// The node's `$TMPDIR` (the `Tmpdir` special path), when set to an absolute path.
    pub tmpdir: Option<PathBuf>,
    /// `/run/WSL` exists (WSL's interop sockets).
    pub wsl_interop: bool,
    /// `/mnt/wslg/distro` is a second view of `/`.
    pub wslg_duplicate_root: bool,
}

impl Host {
    /// This machine.
    pub fn probe() -> Host {
        Host {
            tmpdir: std::env::var_os("TMPDIR").map(PathBuf::from).filter(|p| p.is_absolute()),
            wsl_interop: Path::new(WSL_INTEROP_DIR).is_dir(),
            wslg_duplicate_root: is_duplicate_root(Path::new(WSLG_DISTRO_ROOT)),
        }
    }
}

/// `path` is the root directory seen through another mount. An error other than "not there"
/// counts as yes, so the view is hidden rather than left open.
fn is_duplicate_root(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match std::fs::symlink_metadata(path) {
        Ok(meta) => match std::fs::metadata("/") {
            Ok(root) => meta.is_dir() && (meta.dev(), meta.ino()) == (root.dev(), root.ino()),
            Err(_) => true,
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) => false,
        Err(_) => true,
    }
}

/// The bubblewrap arguments (everything between `bwrap` and `--`) that confine a command
/// started in `cwd` to `sandbox`, or `None` when the sandbox restricts nothing (the whole
/// filesystem writable and the network allowed, which codex-rs also runs unwrapped).
pub fn bwrap_args(sandbox: &Sandbox, cwd: &Path, host: &Host) -> Result<Option<Vec<String>>, Unavailable> {
    let entries = resolve_entries(sandbox, host)?;
    let globs = expand_deny_globs(&sandbox.deny_read_globs, cwd)?;
    let root = Path::new("/");

    let full_write = entries.get(root) == Some(&Access::Write) && entries.iter().all(|(p, a)| p == root || *a == Access::Write);
    if full_write && sandbox.deny_read_globs.is_empty() {
        if sandbox.network {
            return Ok(None);
        }
        return Ok(Some(full_filesystem_args(sandbox.network)));
    }

    for path in entries.keys().map(PathBuf::as_path).chain([cwd]) {
        if host.wslg_duplicate_root && path.starts_with(WSLG_DISTRO_ROOT) {
            return Err(refuse(format!(
                "the sandbox cannot use paths under {WSLG_DISTRO_ROOT} ({}); use the same path under /",
                path.display()
            )));
        }
    }

    // Writable entries that exist, bound at their real location (codex-rs skips missing ones).
    let mut writable: Vec<PathBuf> = Vec::new();
    for (path, access) in &entries {
        if *access == Access::Write && path.exists() {
            writable.push(canonical_if_symlinked(path).unwrap_or_else(|| path.clone()));
        }
    }
    writable.sort();
    writable.dedup();
    // Every path the command can write through: the logical entries and their real targets.
    let mut write_paths: Vec<PathBuf> = writable.clone();
    write_paths.extend(entries.iter().filter(|(p, a)| **a == Access::Write && p.exists()).map(|(p, _)| p.clone()));
    let under_write = |p: &Path| write_paths.iter().any(|w| p.starts_with(w));

    // Denied paths: the entries and the glob matches, at their real location when they exist.
    let mut denied: BTreeSet<PathBuf> = BTreeSet::new();
    for path in entries.iter().filter(|(_, a)| **a == Access::Deny).map(|(p, _)| p).chain(globs.iter()) {
        if let Some(link) = writable_symlink_component(path, &write_paths) {
            return Err(refuse(format!(
                "cannot deny {} because it crosses {}, a symlink the command can change",
                path.display(),
                link.display()
            )));
        }
        if std::fs::symlink_metadata(path).is_err() {
            match first_missing_component(path) {
                Some(missing) if under_write(&missing) => {
                    return Err(refuse(format!(
                        "cannot deny {} inside a writable path before it exists without creating {} on this computer",
                        path.display(),
                        missing.display()
                    )))
                }
                _ => continue,
            }
        }
        if let Some(real) = canonical_if_symlinked(path) {
            denied.insert(real);
        }
        denied.insert(path.clone());
    }
    let is_denied = |p: &Path| denied.iter().any(|d| p.starts_with(d));

    // Readable entries inside a writable one are bound read-only again after it.
    let mut carveouts: Vec<PathBuf> = Vec::new();
    for (path, access) in &entries {
        if *access != Access::Read || is_denied(path) || !write_paths.iter().any(|w| path.starts_with(w) && path != w) {
            continue;
        }
        if let Some(link) = writable_symlink_component(path, &write_paths) {
            return Err(refuse(format!(
                "cannot keep {} read-only because it crosses {}, a symlink the command can change",
                path.display(),
                link.display()
            )));
        }
        if !path.exists() {
            return Err(refuse(format!(
                "cannot keep {} read-only inside a writable path before it exists without creating it on this computer",
                path.display()
            )));
        }
        carveouts.push(path.clone());
    }

    let readable: BTreeSet<PathBuf> =
        entries.iter().filter(|(p, a)| **a != Access::Deny && p.exists()).map(|(p, _)| p.clone()).collect();
    let read_all = sandbox.read_all || readable.contains(root);
    let visible = |p: &Path| read_all || readable.iter().chain(&writable).any(|r| p.starts_with(r));

    let mut args: Vec<String> = vec!["--new-session".into(), "--die-with-parent".into()];
    if read_all {
        push(&mut args, ["--ro-bind", "/", "/", "--dev", "/dev"]);
    } else {
        push(&mut args, ["--tmpfs", "/", "--dev", "/dev"]);
        for path in &readable {
            let mount = if under_write(path) { canonical_if_symlinked(path).unwrap_or_else(|| path.clone()) } else { path.clone() };
            let m = text(&mount)?;
            push(&mut args, ["--ro-bind", m, m]);
        }
    }

    // Writable binds, read-only carveouts and masks, shallowest first; on one depth a bind
    // comes before a carveout and a carveout before a mask.
    enum Op {
        Write,
        Carveout,
        Deny,
    }
    let mut ops: Vec<(usize, u8, PathBuf, Op)> = Vec::new();
    for w in &writable {
        ops.push((depth(w), 0, w.clone(), Op::Write));
    }
    for c in &carveouts {
        ops.push((depth(c), 1, c.clone(), Op::Carveout));
    }
    for d in &denied {
        if visible(d) || writable.iter().any(|w| w.starts_with(d)) {
            ops.push((depth(d), 2, d.clone(), Op::Deny));
        }
    }
    ops.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    for (_, _, path, op) in ops {
        let p = text(&path)?;
        match op {
            Op::Write => {
                push(&mut args, ["--bind", p, p]);
                if path == root {
                    // The root bind shadows the device tree: recreate the standard devices.
                    push(&mut args, ["--dev", "/dev", "--bind-try", "/dev/shm", "/dev/shm"]);
                }
            }
            Op::Carveout => push(&mut args, ["--ro-bind", p, p]),
            Op::Deny => mask(&mut args, &path, &writable)?,
        }
    }

    if host.wsl_interop {
        push(&mut args, ["--tmpfs", WSL_INTEROP_DIR]);
    }
    if host.wslg_duplicate_root && visible(Path::new(WSLG_DISTRO_ROOT)) && !is_denied(Path::new(WSLG_DISTRO_ROOT)) {
        push(&mut args, ["--perms", "000", "--tmpfs", WSLG_DISTRO_ROOT, "--remount-ro", WSLG_DISTRO_ROOT]);
    }

    push(&mut args, ["--unshare-user", "--unshare-pid", "--unshare-ipc"]);
    if !sandbox.network {
        args.push("--unshare-net".into());
    }
    push(&mut args, ["--proc", "/proc"]);
    if let Ok(real_cwd) = cwd.canonicalize() {
        if real_cwd != cwd {
            args.push("--chdir".into());
            args.push(text(&real_cwd)?.to_string());
        }
    }
    push(&mut args, ["--cap-drop", "ALL"]);
    Ok(Some(args))
}

/// The whole filesystem writable, only the network removed (codex-rs
/// `create_bwrap_flags_full_filesystem`).
fn full_filesystem_args(network: bool) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    push(
        &mut args,
        ["--new-session", "--die-with-parent", "--bind", "/", "/", "--dev", "/dev", "--bind-try", "/dev/shm", "/dev/shm"],
    );
    push(&mut args, ["--unshare-user", "--unshare-ipc", "--unshare-pid"]);
    if !network {
        args.push("--unshare-net".into());
    }
    push(&mut args, ["--proc", "/proc", "--cap-drop", "ALL"]);
    args
}

/// Hide `path`: a directory behind an empty tmpfs, made read-only (traversable only when a
/// writable path below it is bound again), a file behind `/dev/null`.
fn mask(args: &mut Vec<String>, path: &Path, writable: &[PathBuf]) -> Result<(), Unavailable> {
    let p = text(path)?;
    if !path.is_dir() {
        push(args, ["--ro-bind", "/dev/null", p]);
        return Ok(());
    }
    let mut below: Vec<&PathBuf> = writable.iter().filter(|w| w.as_path() != path && w.starts_with(path)).collect();
    below.sort_by_key(|w| depth(w));
    push(args, ["--perms", if below.is_empty() { "000" } else { "111" }, "--tmpfs", p]);
    // The mount points of the writable paths below, made before the tmpfs turns read-only.
    let mut made: BTreeSet<PathBuf> = BTreeSet::new();
    for w in below {
        let dir = if w.is_dir() { w.as_path() } else { w.parent().unwrap_or(w.as_path()) };
        let mut chain: Vec<&Path> = dir.ancestors().take_while(|a| *a != path).collect();
        chain.reverse();
        for d in chain {
            if made.insert(d.to_path_buf()) {
                args.push("--dir".into());
                args.push(text(d)?.to_string());
            }
        }
    }
    push(args, ["--remount-ro", p]);
    Ok(())
}

/// The sandbox's entries as absolute paths on this computer, one access per path: the most
/// restrictive of the entries naming it (deny, then read, then write).
fn resolve_entries(sandbox: &Sandbox, host: &Host) -> Result<BTreeMap<PathBuf, Access>, Unavailable> {
    let rank = |a: Access| match a {
        Access::Write => 0,
        Access::Read => 1,
        Access::Deny => 2,
    };
    let mut out: BTreeMap<PathBuf, Access> = BTreeMap::new();
    let mut add = |path: PathBuf, access: Access| {
        let slot = out.entry(path).or_insert(access);
        if rank(access) > rank(*slot) {
            *slot = access;
        }
    };
    for entry in &sandbox.paths {
        match &entry.target {
            Target::Path(p) => {
                if !p.is_absolute() {
                    return Err(refuse(format!("sandbox path {} is not absolute", p.display())));
                }
                add(normalize(p), entry.access);
            }
            Target::Tmpdir => {
                if let Some(t) = &host.tmpdir {
                    add(normalize(t), entry.access);
                }
            }
            Target::SlashTmp => add(PathBuf::from("/tmp"), entry.access),
            Target::Minimal => {
                if entry.access != Access::Read {
                    return Err(refuse("the platform defaults (minimal) can only be readable"));
                }
                for root in PLATFORM_DEFAULT_READ_ROOTS {
                    if Path::new(root).exists() {
                        add(PathBuf::from(root), Access::Read);
                    }
                }
            }
        }
    }
    Ok(out)
}

/// `path` with `.` and `..` removed, without touching the disk.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn depth(path: &Path) -> usize {
    path.components().count()
}

fn push<const N: usize>(args: &mut Vec<String>, items: [&str; N]) {
    args.extend(items.iter().map(|s| s.to_string()));
}

/// The path as an argument; a path that is not UTF-8 cannot be passed and is refused.
fn text(path: &Path) -> Result<&str, Unavailable> {
    path.to_str().ok_or_else(|| refuse(format!("sandbox path {} is not UTF-8", path.display())))
}

/// The real path when some component of `path` is a symlink (codex-rs
/// `canonical_target_if_symlinked_path`).
fn canonical_if_symlinked(path: &Path) -> Option<PathBuf> {
    let mut current = PathBuf::new();
    for c in path.components() {
        current.push(c.as_os_str());
        if matches!(c, Component::RootDir) {
            continue;
        }
        let meta = std::fs::symlink_metadata(&current).ok()?;
        if meta.file_type().is_symlink() {
            let real = std::fs::canonicalize(path).ok()?;
            return (real != path).then_some(real);
        }
    }
    None
}

/// The first symlink along `path` that lies inside a writable path: the command could point it
/// elsewhere after the mounts are made (codex-rs `first_writable_symlink_component_in_path`).
fn writable_symlink_component(path: &Path, write_paths: &[PathBuf]) -> Option<PathBuf> {
    let mut current = PathBuf::new();
    for c in path.components() {
        current.push(c.as_os_str());
        if matches!(c, Component::RootDir) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&current) else { break };
        if meta.file_type().is_symlink() && write_paths.iter().any(|w| current.starts_with(w)) {
            return Some(current);
        }
    }
    None
}

/// The first component of `path` that does not exist.
fn first_missing_component(path: &Path) -> Option<PathBuf> {
    let mut current = PathBuf::new();
    for c in path.components() {
        current.push(c.as_os_str());
        if std::fs::symlink_metadata(&current).is_err() {
            return Some(current);
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Deny globs

/// The existing files and symlinks matching `patterns` (relative ones against `cwd`), each
/// symlink's target too. Each pattern is split at its first glob character; the directory before
/// it is walked without following symlinked directories, as codex-rs `glob_files` does with
/// `literal_separator`: `*`, `?` and `[...]` stay in one component, `**` spans components, and
/// `{a,b}` alternates. A pattern with no glob character is a plain path.
pub fn expand_deny_globs(patterns: &[String], cwd: &Path) -> Result<Vec<PathBuf>, Unavailable> {
    let mut by_root: BTreeMap<PathBuf, Vec<Glob>> = BTreeMap::new();
    let mut out: BTreeSet<PathBuf> = BTreeSet::new();
    for pattern in patterns {
        for alternative in expand_braces(pattern)? {
            let absolute = if Path::new(&alternative).is_absolute() {
                alternative.clone()
            } else {
                format!("{}/{}", cwd.to_string_lossy().trim_end_matches('/'), alternative)
            };
            let Some(first) = absolute.find(['*', '?', '[', ']']) else {
                out.insert(normalize(Path::new(&absolute)));
                continue;
            };
            let prefix = &absolute[..first];
            if prefix.is_empty() || prefix == "/" {
                return Err(refuse(format!(
                    "deny glob `{pattern}` cannot be expanded safely; use a pattern with a directory prefix below /"
                )));
            }
            let end = if prefix.ends_with('/') { prefix.len() - 1 } else { prefix.rfind('/').unwrap_or(0) };
            let search_root = if end == 0 { PathBuf::from("/") } else { PathBuf::from(&absolute[..end]) };
            let rest = &absolute[end + 1..];
            if rest.is_empty() {
                return Err(refuse(format!("deny glob `{pattern}` cannot be expanded safely")));
            }
            match std::fs::metadata(&search_root) {
                Ok(m) if m.is_dir() => by_root.entry(search_root).or_default().push(Glob::parse(rest)),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ENOTDIR) => {}
                Err(e) => {
                    return Err(refuse(format!(
                        "cannot inspect {} to expand deny glob `{pattern}`: {e}",
                        search_root.display()
                    )))
                }
            }
        }
    }
    for (root, globs) in by_root {
        let mut found = Vec::new();
        walk(&root, &root, &globs, &mut found)?;
        for path in found {
            if let Some(real) = canonical_if_symlinked(&path) {
                out.insert(real);
            }
            out.insert(path);
            if out.len() > MAX_GLOB_MATCHES {
                return Err(refuse(format!(
                    "deny globs under {} match more than {MAX_GLOB_MATCHES} paths",
                    root.display()
                )));
            }
        }
    }
    Ok(out.into_iter().collect())
}

fn walk(root: &Path, dir: &Path, globs: &[Glob], found: &mut Vec<PathBuf>) -> Result<(), Unavailable> {
    let fail = |e: io::Error| refuse(format!("cannot read {} to expand deny globs: {e}", dir.display()));
    for entry in std::fs::read_dir(dir).map_err(fail)? {
        let entry = entry.map_err(fail)?;
        let path = entry.path();
        let kind = entry.file_type().map_err(fail)?;
        if kind.is_file() || kind.is_symlink() {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
            if globs.iter().any(|g| g.matches(&parts)) {
                found.push(path.clone());
                if found.len() > MAX_GLOB_MATCHES {
                    return Err(refuse(format!(
                        "deny globs under {} match more than {MAX_GLOB_MATCHES} paths",
                        root.display()
                    )));
                }
            }
        }
        if kind.is_dir() {
            walk(root, &path, globs, found)?;
        }
    }
    Ok(())
}

/// `{a,b}` alternatives written out, nested ones too.
fn expand_braces(pattern: &str) -> Result<Vec<String>, Unavailable> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut open = None;
    let mut level = 0;
    let mut commas = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '{' => {
                if level == 0 {
                    open = Some(i);
                    commas.clear();
                }
                level += 1;
            }
            ',' if level == 1 => commas.push(i),
            '}' if level > 0 => {
                level -= 1;
                if level == 0 {
                    let start = open.unwrap_or(0);
                    let head: String = chars[..start].iter().collect();
                    let tail: String = chars[i + 1..].iter().collect();
                    let mut bounds = vec![start];
                    bounds.extend(&commas);
                    bounds.push(i);
                    let mut out = Vec::new();
                    for w in bounds.windows(2) {
                        let alt: String = chars[w[0] + 1..w[1]].iter().collect();
                        for rest in expand_braces(&format!("{head}{alt}{tail}"))? {
                            out.push(rest);
                            if out.len() > MAX_BRACE_EXPANSIONS {
                                return Err(refuse(format!("deny glob `{pattern}` has too many alternatives")));
                            }
                        }
                    }
                    return Ok(out);
                }
            }
            _ => {}
        }
        i += 1;
    }
    Ok(vec![pattern.to_string()])
}

/// One glob, as path components: `**` alone in a component spans components.
struct Glob(Vec<Part>);

enum Part {
    AnyDepth,
    Name(Vec<Tok>),
}

enum Tok {
    Lit(char),
    Star,
    One,
    Class { negated: bool, ranges: Vec<(char, char)> },
}

impl Glob {
    fn parse(pattern: &str) -> Glob {
        Glob(
            pattern
                .split('/')
                .filter(|s| !s.is_empty())
                .map(|s| if s == "**" { Part::AnyDepth } else { Part::Name(parse_name(s)) })
                .collect(),
        )
    }

    fn matches(&self, parts: &[String]) -> bool {
        fn go(pat: &[Part], parts: &[String]) -> bool {
            match pat.split_first() {
                None => parts.is_empty(),
                // A trailing `**` matches what is below, not the directory itself.
                Some((Part::AnyDepth, [])) => !parts.is_empty(),
                Some((Part::AnyDepth, rest)) => (0..=parts.len()).any(|k| go(rest, &parts[k..])),
                Some((Part::Name(toks), rest)) => {
                    !parts.is_empty() && {
                        let name: Vec<char> = parts[0].chars().collect();
                        name_matches(toks, &name) && go(rest, &parts[1..])
                    }
                }
            }
        }
        go(&self.0, parts)
    }
}

fn parse_name(s: &str) -> Vec<Tok> {
    let chars: Vec<char> = s.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' if i + 1 < chars.len() => {
                toks.push(Tok::Lit(chars[i + 1]));
                i += 2;
                continue;
            }
            '*' => {
                // `**` inside a component is two stars.
                toks.push(Tok::Star);
            }
            '?' => toks.push(Tok::One),
            '[' => {
                let mut j = i + 1;
                let negated = j < chars.len() && (chars[j] == '!' || chars[j] == '^');
                if negated {
                    j += 1;
                }
                let first = j;
                let mut ranges = Vec::new();
                let mut closed = false;
                while j < chars.len() {
                    if chars[j] == ']' && j > first {
                        closed = true;
                        break;
                    }
                    if j + 2 < chars.len() && chars[j + 1] == '-' && chars[j + 2] != ']' {
                        ranges.push((chars[j], chars[j + 2]));
                        j += 3;
                    } else {
                        ranges.push((chars[j], chars[j]));
                        j += 1;
                    }
                }
                if closed {
                    toks.push(Tok::Class { negated, ranges });
                    i = j + 1;
                    continue;
                }
                // An unclosed `[` is a literal (codex-rs `allow_unclosed_class`).
                toks.push(Tok::Lit('['));
            }
            c => toks.push(Tok::Lit(c)),
        }
        i += 1;
    }
    toks
}

fn name_matches(toks: &[Tok], name: &[char]) -> bool {
    match toks.split_first() {
        None => name.is_empty(),
        Some((Tok::Star, rest)) => (0..=name.len()).any(|k| name_matches(rest, &name[k..])),
        Some((tok, rest)) => {
            let Some((&c, tail)) = name.split_first() else { return false };
            let ok = match tok {
                Tok::Lit(l) => *l == c,
                Tok::One => true,
                Tok::Class { negated, ranges } => ranges.iter().any(|(a, b)| *a <= c && c <= *b) != *negated,
                Tok::Star => unreachable!(),
            };
            ok && name_matches(rest, tail)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The enforcer

/// The Linux [`SandboxEnforcer`]: bubblewrap, found and checked once.
pub struct Bubblewrap {
    found: OnceLock<Result<PathBuf, String>>,
}

/// The enforcer [`crate::sandbox::enforcer`] answers on Linux.
pub static BUBBLEWRAP: Bubblewrap = Bubblewrap::new();

impl Bubblewrap {
    pub const fn new() -> Bubblewrap {
        Bubblewrap { found: OnceLock::new() }
    }

    /// The checked `bwrap` program, or why there is none.
    pub fn program(&self) -> Result<&Path, Unavailable> {
        self.found
            .get_or_init(|| {
                let bwrap = find(std::env::var_os(BWRAP_ENV), std::env::var_os("PATH")).map_err(|e| e.reason)?;
                check(&bwrap).map_err(|e| e.reason)?;
                Ok(bwrap)
            })
            .as_deref()
            .map_err(|reason| refuse(reason.clone()))
    }
}

impl Default for Bubblewrap {
    fn default() -> Self {
        Bubblewrap::new()
    }
}

impl SandboxEnforcer for Bubblewrap {
    fn wrap(&self, sandbox: &Sandbox, command: &mut CommandSpec) -> Result<Mechanism, Unavailable> {
        let argv = match &command.program {
            Program::Argv(v) if v.is_empty() => return Err(refuse("the sandboxed command is empty")),
            Program::Argv(v) => v.clone(),
            Program::Shell(s) => vec!["/bin/sh".into(), "-c".into(), s.clone()],
        };
        let Some(args) = bwrap_args(sandbox, &command.cwd, &Host::probe())? else {
            return Ok(Mechanism::LinuxBubblewrap);
        };
        let bwrap = self.program()?;
        command.program = Program::Argv(wrap_argv(text(bwrap)?, args, argv));
        Ok(Mechanism::LinuxBubblewrap)
    }
}

/// `bwrap <args> -- <argv>`.
pub fn wrap_argv(bwrap: &str, args: Vec<String>, argv: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len() + argv.len() + 2);
    out.push(bwrap.to_string());
    out.extend(args);
    out.push("--".into());
    out.extend(argv);
    out
}

/// The `bwrap` program: `EMBER_NODE_BWRAP` when set, else the first `bwrap` on `PATH`.
pub fn find(env_override: Option<OsString>, path: Option<OsString>) -> Result<PathBuf, Unavailable> {
    if let Some(named) = env_override.filter(|v| !v.is_empty()) {
        let named = PathBuf::from(named);
        return if named.is_file() {
            Ok(named)
        } else {
            Err(refuse(format!("{BWRAP_ENV} names {}, which is not a file, so sandboxed commands do not run", named.display())))
        };
    }
    std::env::split_paths(&path.unwrap_or_default()).map(|d| d.join("bwrap")).find(|p| p.is_file()).ok_or_else(|| {
        refuse(
            "bubblewrap (bwrap) is not installed on this node, so sandboxed commands do not run; \
             install it with install-bwrap.sh from the node archive or the distribution's bubblewrap package",
        )
    })
}

/// Run `true` under the namespaces every sandbox uses, so a kernel without unprivileged user
/// namespaces is reported before any work.
pub fn check(bwrap: &Path) -> Result<(), Unavailable> {
    let truth = ["/usr/bin/true", "/bin/true"].into_iter().find(|p| Path::new(p).is_file()).unwrap_or("true");
    let out = std::process::Command::new(bwrap)
        .args(["--unshare-user", "--unshare-pid", "--unshare-ipc", "--unshare-net", "--ro-bind", "/", "/"])
        .args(["--dev", "/dev", "--proc", "/proc", "--die-with-parent", "--", truth])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| refuse(format!("cannot run {}: {e}", bwrap.display())))?;
    if out.status.success() {
        return Ok(());
    }
    Err(refuse(format!(
        "{} cannot create a sandbox here ({}), so sandboxed commands do not run; the kernel must allow unprivileged \
         user namespaces (on Ubuntu, kernel.apparmor_restrict_unprivileged_userns=0 or an AppArmor profile for bwrap)",
        bwrap.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::SandboxPath;

    /// A fresh directory in the repository's `.scratch/`, by its real path.
    fn scratch() -> (tempfile::TempDir, PathBuf) {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/sandbox-linux");
        std::fs::create_dir_all(&base).unwrap();
        let dir = tempfile::Builder::new().prefix("x9l").tempdir_in(&base).unwrap();
        let real = dir.path().canonicalize().unwrap();
        (dir, real)
    }

    fn entry(path: &Path, access: Access) -> SandboxPath {
        SandboxPath { target: Target::Path(path.to_path_buf()), access }
    }

    fn s(p: &Path) -> String {
        p.to_str().unwrap().to_string()
    }

    /// Index of the window `w` in `args`.
    fn find_seq(args: &[String], w: &[&str]) -> Option<usize> {
        args.windows(w.len()).position(|x| x.iter().zip(w).all(|(a, b)| a == b))
    }

    fn build(sandbox: &Sandbox, cwd: &Path) -> Vec<String> {
        bwrap_args(sandbox, cwd, &Host::default()).unwrap().expect("wrapped")
    }

    #[test]
    fn fr_x9l_linux_write_only_where_asked() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        std::fs::create_dir(&proj).unwrap();
        let sandbox = Sandbox { read_all: true, paths: vec![entry(&proj, Access::Write)], network: true, deny_read_globs: vec![] };
        let args = build(&sandbox, &proj);
        assert_eq!(&args[..2], ["--new-session", "--die-with-parent"]);
        assert!(find_seq(&args, &["--ro-bind", "/", "/", "--dev", "/dev"]).is_some(), "{args:?}");
        let p = s(&proj);
        assert!(find_seq(&args, &["--bind", &p, &p]).is_some(), "{args:?}");
        assert_eq!(args.iter().filter(|a| *a == "--bind").count(), 1, "one writable bind only: {args:?}");
        for flag in ["--unshare-user", "--unshare-pid", "--unshare-ipc", "--cap-drop"] {
            assert!(args.iter().any(|a| a == flag), "{flag} missing: {args:?}");
        }
        assert!(!args.iter().any(|a| a == "--unshare-net"));
    }

    #[test]
    fn fr_x9l_linux_network_off_unshares_the_network() {
        let (_d, root) = scratch();
        let sandbox = Sandbox { read_all: true, paths: vec![], network: false, deny_read_globs: vec![] };
        let args = build(&sandbox, &root);
        assert!(args.iter().any(|a| a == "--unshare-net"), "{args:?}");
        assert!(!args.iter().any(|a| a == "--bind"), "nothing writable: {args:?}");
    }

    #[test]
    fn fr_x9l_linux_full_access_runs_unwrapped_and_full_write_without_network_is_wrapped() {
        let (_d, root) = scratch();
        let open = Sandbox { read_all: true, paths: vec![entry(Path::new("/"), Access::Write)], network: true, deny_read_globs: vec![] };
        assert_eq!(bwrap_args(&open, &root, &Host::default()).unwrap(), None);
        let offline = Sandbox { network: false, ..open };
        let args = build(&offline, &root);
        assert!(find_seq(&args, &["--bind", "/", "/"]).is_some(), "{args:?}");
        assert!(args.iter().any(|a| a == "--unshare-net"), "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_denied_directory_and_file_are_masked_after_the_binds() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        let secrets = proj.join("secrets");
        std::fs::create_dir_all(&secrets).unwrap();
        let key = proj.join("key.pem");
        std::fs::write(&key, "k").unwrap();
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![entry(&proj, Access::Write), entry(&secrets, Access::Deny), entry(&key, Access::Deny)],
            network: true,
            deny_read_globs: vec![],
        };
        let args = build(&sandbox, &proj);
        let (p, sec, k) = (s(&proj), s(&secrets), s(&key));
        let bind = find_seq(&args, &["--bind", &p, &p]).unwrap();
        let dir_mask = find_seq(&args, &["--perms", "000", "--tmpfs", &sec, "--remount-ro", &sec]).expect("dir masked");
        let file_mask = find_seq(&args, &["--ro-bind", "/dev/null", &k]).expect("file masked");
        assert!(bind < dir_mask && bind < file_mask, "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_a_denied_parent_of_a_writable_path_stays_traversable_only() {
        let (_d, root) = scratch();
        let home = root.join("home");
        let out = home.join("a/out");
        std::fs::create_dir_all(&out).unwrap();
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![entry(&home, Access::Deny), entry(&out, Access::Write)],
            network: true,
            deny_read_globs: vec![],
        };
        let args = build(&sandbox, &root);
        let (h, a, o) = (s(&home), s(&home.join("a")), s(&out));
        let mask = find_seq(&args, &["--perms", "111", "--tmpfs", &h, "--dir", &a, "--dir", &o, "--remount-ro", &h]).expect("masked");
        let bind = find_seq(&args, &["--bind", &o, &o]).expect("bound");
        assert!(mask < bind, "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_read_entry_inside_a_writable_one_is_bound_read_only_after_it() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        let git = proj.join(".git");
        std::fs::create_dir_all(&git).unwrap();
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![entry(&proj, Access::Write), entry(&git, Access::Read)],
            network: true,
            deny_read_globs: vec![],
        };
        let args = build(&sandbox, &proj);
        let (p, g) = (s(&proj), s(&git));
        assert!(find_seq(&args, &["--bind", &p, &p]).unwrap() < find_seq(&args, &["--ro-bind", &g, &g]).unwrap(), "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_the_most_restrictive_entry_on_a_path_wins() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        std::fs::create_dir(&proj).unwrap();
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![entry(&proj, Access::Write), entry(&proj, Access::Deny)],
            network: true,
            deny_read_globs: vec![],
        };
        let args = build(&sandbox, &root);
        assert!(!args.iter().any(|a| a == "--bind"), "{args:?}");
        assert!(find_seq(&args, &["--tmpfs", &s(&proj)]).is_some(), "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_restricted_read_starts_from_an_empty_root() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        std::fs::create_dir(&proj).unwrap();
        let sandbox = Sandbox {
            read_all: false,
            paths: vec![SandboxPath { target: Target::Minimal, access: Access::Read }, entry(&proj, Access::Write)],
            network: true,
            deny_read_globs: vec![],
        };
        let args = build(&sandbox, &proj);
        assert_eq!(&args[2..6], ["--tmpfs", "/", "--dev", "/dev"]);
        assert!(find_seq(&args, &["--ro-bind", "/", "/"]).is_none(), "{args:?}");
        assert!(find_seq(&args, &["--ro-bind", "/usr", "/usr"]).is_some(), "{args:?}");
        let p = s(&proj);
        assert!(find_seq(&args, &["--bind", &p, &p]).is_some(), "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_deny_globs_are_expanded_and_masked() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        std::fs::create_dir_all(proj.join("a/b")).unwrap();
        for f in [".env", "a/.env", "a/b/.env", "a/x.txt", "a/b/id.key"] {
            std::fs::write(proj.join(f), "s").unwrap();
        }
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![entry(&proj, Access::Write)],
            network: true,
            deny_read_globs: vec![format!("{}/**/.env", s(&proj)), "a/**/*.{key,pem}".into()],
        };
        let args = build(&sandbox, &proj);
        for f in [".env", "a/.env", "a/b/.env", "a/b/id.key"] {
            let m = s(&proj.join(f));
            assert!(find_seq(&args, &["--ro-bind", "/dev/null", &m]).is_some(), "{f} not masked: {args:?}");
        }
        assert!(!args.iter().any(|a| a.ends_with("x.txt")), "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_glob_matching_follows_codex() {
        let m = |p: &str, path: &str| {
            let parts: Vec<String> = path.split('/').map(String::from).collect();
            Glob::parse(p).matches(&parts)
        };
        assert!(m("**/.env", ".env"));
        assert!(m("**/.env", "a/b/.env"));
        assert!(!m("*.env", "a/x.env"), "* stays in one component");
        assert!(m("*.env", "x.env"));
        assert!(m("a/**", "a/b/c"));
        assert!(!m("a/**", "a"));
        assert!(m("id_[a-z]sa", "id_rsa"));
        assert!(!m("id_[!r]sa", "id_rsa"));
        assert!(m("x[1", "x[1"), "an unclosed class is literal");
        assert!(m("?.key", "a.key") && !m("?.key", "ab.key"));
        assert_eq!(expand_braces("a/{b,c{d,e}}/f").unwrap(), ["a/b/f", "a/cd/f", "a/ce/f"]);
    }

    #[test]
    fn fr_x9l_linux_refuses_what_it_cannot_enforce() {
        let (_d, root) = scratch();
        let proj = root.join("proj");
        std::fs::create_dir(&proj).unwrap();
        let base = Sandbox { read_all: true, paths: vec![entry(&proj, Access::Write)], network: true, deny_read_globs: vec![] };
        let err = |sandbox: Sandbox| bwrap_args(&sandbox, &proj, &Host::default()).unwrap_err().reason;

        let relative = Sandbox { paths: vec![entry(Path::new("rel"), Access::Write)], ..base.clone() };
        assert!(err(relative).contains("not absolute"));

        let minimal_write = Sandbox { paths: vec![SandboxPath { target: Target::Minimal, access: Access::Write }], ..base.clone() };
        assert!(err(minimal_write).contains("minimal"));

        let root_glob = Sandbox { deny_read_globs: vec!["/*.env".into()], ..base.clone() };
        assert!(err(root_glob).contains("directory prefix"));

        let mut missing = base.clone();
        missing.paths.push(entry(&proj.join(".codex"), Access::Read));
        assert!(err(missing).contains("before it exists"));

        let mut missing_deny = base.clone();
        missing_deny.paths.push(entry(&proj.join("later/secret"), Access::Deny));
        assert!(err(missing_deny).contains("before it exists"));

        let link = proj.join("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        let mut through_link = base.clone();
        through_link.paths.push(entry(&link.join("proj"), Access::Deny));
        assert!(err(through_link).contains("symlink"));
    }

    #[test]
    fn fr_x9l_linux_a_missing_denied_path_outside_writable_paths_needs_no_mask() {
        let (_d, root) = scratch();
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![entry(&root.join("nothing/here"), Access::Deny)],
            network: true,
            deny_read_globs: vec![],
        };
        let args = build(&sandbox, &root);
        assert!(!args.iter().any(|a| a.contains("nothing")), "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_wsl_views_are_hidden() {
        let (_d, root) = scratch();
        let sandbox = Sandbox { read_all: true, paths: vec![], network: true, deny_read_globs: vec![] };
        let host = Host { tmpdir: None, wsl_interop: true, wslg_duplicate_root: true };
        let args = bwrap_args(&sandbox, &root, &host).unwrap().unwrap();
        assert!(find_seq(&args, &["--tmpfs", WSL_INTEROP_DIR]).is_some(), "{args:?}");
        assert!(find_seq(&args, &["--perms", "000", "--tmpfs", WSLG_DISTRO_ROOT]).is_some(), "{args:?}");
        let inside = bwrap_args(&sandbox, Path::new("/mnt/wslg/distro/home"), &host).unwrap_err();
        assert!(inside.reason.contains(WSLG_DISTRO_ROOT));
    }

    #[test]
    fn fr_x9l_linux_special_paths_resolve_on_the_node() {
        let (_d, root) = scratch();
        let tmp = root.join("tmp");
        std::fs::create_dir(&tmp).unwrap();
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![SandboxPath { target: Target::Tmpdir, access: Access::Write }],
            network: true,
            deny_read_globs: vec![],
        };
        let host = Host { tmpdir: Some(tmp.clone()), ..Host::default() };
        let args = bwrap_args(&sandbox, &root, &host).unwrap().unwrap();
        let t = s(&tmp);
        assert!(find_seq(&args, &["--bind", &t, &t]).is_some(), "{args:?}");
    }

    #[test]
    fn fr_x9l_linux_missing_bwrap_is_refused_with_the_reason() {
        let none = find(None, Some(OsString::from("/nonexistent-ember-bin"))).unwrap_err();
        assert!(none.reason.contains("bubblewrap") && none.reason.contains("install-bwrap.sh"), "{none}");
        let named = find(Some(OsString::from("/nonexistent-ember-bin/bwrap")), None).unwrap_err();
        assert!(named.reason.contains(BWRAP_ENV), "{named}");
    }

    #[test]
    fn fr_x9l_linux_wrap_puts_the_command_after_the_separator() {
        let argv = wrap_argv("/usr/bin/bwrap", vec!["--unshare-net".into()], vec!["ls".into(), "-l".into()]);
        assert_eq!(argv, ["/usr/bin/bwrap", "--unshare-net", "--", "ls", "-l"]);
    }
}
