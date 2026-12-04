//! macOS Seatbelt enforcement of an exec's sandbox: the command runs under
//! `/usr/bin/sandbox-exec -p <profile> -D<KEY>=<path>... -- <argv>`.
//!
//! The profile is built the way codex-rs builds it at tag rust-v0.167.0
//! (`codex-rs/sandboxing/src/seatbelt.rs`, Apache-2.0, Copyright 2025 OpenAI): Codex's
//! deny-by-default base policy, `file-read*` and `file-write*` rules over `subpath` params,
//! read-only and denied paths carved out of writable roots with `require-not`, anchored regexes
//! for denied globs, the network policy only when the network is allowed, the read-only platform
//! defaults for `MINIMAL`. The `.sbpl` files under `seatbelt/` are Codex's, unmodified apart from
//! a header naming their source.
//!
//! Differences from Codex, all stricter, never weaker:
//! - every `DENY` path is also denied by rules placed after every allow, so a deny wins over a
//!   platform default or a nested `READ`/`WRITE` entry below it (Seatbelt applies the last
//!   matching rule);
//! - `MINIMAL` grants the read-only platform defaults only, not Codex's implicit writes to
//!   `/private/tmp` and `/private/var/tmp`;
//! - one path named with two accesses takes the strictest (`DENY`, then `READ`, then `WRITE`);
//! - Codex's own daemon-socket protection and managed network proxy rules are not carried: the
//!   node runs no Codex daemon and the server refuses managed-network requests.
//!
//! Anything the profile cannot express exactly is an [`Unavailable`] with the reason, and nothing runs.
//!
//! The profile text is plain string building, so it is the same (and tested) on every OS; only
//! [`resolve`] reads the filesystem, and only macOS has `sandbox-exec`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Component, Path, PathBuf};

use super::{Access, Mechanism, Sandbox, SandboxEnforcer, Target, Unavailable};
use crate::types::{CommandSpec, Program};

/// The `sandbox-exec` the enforcer runs: only `/usr/bin`, never one found on `PATH`.
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

const BASE_POLICY: &str = include_str!("seatbelt/base_policy.sbpl");
const NETWORK_POLICY: &str = include_str!("seatbelt/network_policy.sbpl");
// System libcurl needs this service for TLS (codex-rs `MACOS_SEATBELT_TLS_TRUST_POLICY`).
const TLS_TRUST_POLICY: &str =
    "(allow mach-lookup (global-name \"com.apple.TrustEvaluationAgent\"))\n";
const PREFERENCES_POLICY: &str = include_str!("seatbelt/preferences_policy.sbpl");
const PLATFORM_DEFAULTS: &str = include_str!("seatbelt/read_only_platform_defaults.sbpl");

/// The macOS enforcer: the command runs under `sandbox-exec` with the profile of its sandbox.
pub struct Seatbelt;

impl SandboxEnforcer for Seatbelt {
    fn wrap(&self, sandbox: &Sandbox, command: &mut CommandSpec) -> Result<Mechanism, Unavailable> {
        let argv = crate::exec::argv(&command.program).map_err(|e| refuse(e.to_string()))?;
        let tmpdir = super::temp_dir();
        let resolved = resolve(sandbox, &command.cwd, Some(tmpdir.as_path()))?;
        let profile = profile(&resolved)?;
        command.program = Program::Argv(profile.command_argv(argv));
        Ok(Mechanism::MacosSeatbelt)
    }
}

/// How strict an access is: one path named twice keeps the strictest.
fn strictness(access: Access) -> u8 {
    match access {
        Access::Write => 0,
        Access::Read => 1,
        Access::Deny => 2,
    }
}

fn refuse(reason: String) -> Unavailable {
    Unavailable { reason }
}

/// A request with every path resolved on the node: absolute, without `..`, with the symlinks
/// Seatbelt sees through already followed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resolved {
    pub read_all: bool,
    /// Include the read-only platform defaults.
    pub minimal: bool,
    pub network: bool,
    /// At most one access per path, sorted by path.
    pub paths: Vec<ResolvedPath>,
    /// Absolute glob patterns, each with its canonical-prefix variant when that differs.
    pub deny_globs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPath {
    pub path: PathBuf,
    pub access: Access,
    /// An existing non-directory: a writable one is matched as a `literal`, not a `subpath`.
    pub file: bool,
}

/// A Seatbelt profile and the path parameters it names (`(param "KEY")`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub text: String,
    pub params: Vec<(String, String)>,
}

impl Profile {
    /// The argv that runs `command` under this profile.
    pub fn command_argv(&self, command: Vec<String>) -> Vec<String> {
        let mut argv = vec![
            SANDBOX_EXEC.to_string(),
            "-p".to_string(),
            self.text.clone(),
        ];
        argv.extend(
            self.params
                .iter()
                .map(|(key, value)| format!("-D{key}={value}")),
        );
        argv.push("--".to_string());
        argv.extend(command);
        argv
    }
}

/// Resolve a request's paths on this node. `tmpdir` is the node's `TMPDIR`; a special path that
/// does not exist here (no `TMPDIR`, no `/tmp`) names nothing and is left out, as Codex leaves it.
pub fn resolve(
    request: &Sandbox,
    cwd: &Path,
    tmpdir: Option<&Path>,
) -> Result<Resolved, Unavailable> {
    let mut minimal = false;
    let mut accesses: BTreeMap<PathBuf, (Access, bool)> = BTreeMap::new();
    let mut write_roots = Vec::new();
    for entry in &request.paths {
        let raw = match &entry.target {
            Target::Minimal => {
                // Codex includes the defaults for a readable `:minimal`; a denied one adds nothing.
                if entry.access != Access::Deny {
                    minimal = true;
                }
                continue;
            }
            Target::Tmpdir => match tmpdir {
                Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
                _ => continue,
            },
            Target::SlashTmp => {
                let tmp = Path::new("/tmp");
                if !tmp.is_dir() {
                    continue;
                }
                tmp.to_path_buf()
            }
            Target::Path(path) => path.clone(),
        };
        let raw = checked_absolute(&raw)?;
        match entry.access {
            Access::Write => {
                if let Some(link) = nested_symlink_component(&raw) {
                    return Err(refuse(format!(
                        "writable path {} goes through the symlink {}; Seatbelt matches the target, \
                         so the node cannot grant exactly this path",
                        raw.display(),
                        link.display()
                    )));
                }
                let logical = normalize_top_level_alias(&raw);
                let file = std::fs::symlink_metadata(&logical)
                    .map(|m| !m.is_dir())
                    .unwrap_or(false);
                write_roots.push(logical.clone());
                put(&mut accesses, logical, Access::Write, file);
            }
            Access::Read => put(
                &mut accesses,
                canonicalize_existing_prefix(&raw),
                Access::Read,
                false,
            ),
            Access::Deny => {
                // Deny both spellings, so neither the logical path nor its target is reachable.
                put(
                    &mut accesses,
                    normalize_top_level_alias(&raw),
                    Access::Deny,
                    false,
                );
                put(
                    &mut accesses,
                    canonicalize_existing_prefix(&raw),
                    Access::Deny,
                    false,
                );
            }
        }
    }

    // A writable worktree or submodule has a `.git` file pointing at its real git folder, which
    // lies elsewhere; keep that folder read-only too, unless the sandbox names it (codex-rs
    // rust-v0.167.0 `protocol/src/permissions.rs`: the resolved gitdirs that `seatbelt.rs` carves
    // out of broader grants, `resolve_gitdir_from_file`).
    for root in &write_roots {
        if let Some(gitdir) = gitdir_of(&root.join(".git")) {
            if !accesses.contains_key(&gitdir) {
                put(&mut accesses, gitdir, Access::Read, false);
            }
        }
    }

    let mut deny_globs = BTreeSet::new();
    for pattern in &request.deny_read_globs {
        if pattern.is_empty() {
            return Err(refuse("an empty deny glob cannot be enforced".to_string()));
        }
        let absolute = if Path::new(pattern).is_absolute() {
            pattern.clone()
        } else {
            let base = cwd.to_str().ok_or_else(|| {
                refuse(format!("working directory {} is not UTF-8", cwd.display()))
            })?;
            format!("{}/{}", base.trim_end_matches('/'), pattern)
        };
        if let Some(canonical) = canonicalize_glob_static_prefix(&absolute) {
            deny_globs.insert(canonical);
        }
        deny_globs.insert(absolute);
    }

    Ok(Resolved {
        read_all: request.read_all,
        minimal,
        network: request.network,
        paths: accesses
            .into_iter()
            .map(|(path, (access, file))| ResolvedPath { path, access, file })
            .collect(),
        deny_globs: deny_globs.into_iter().collect(),
    })
}

/// Records `access` for `path`; a path named twice keeps the strictest access.
fn put(
    accesses: &mut BTreeMap<PathBuf, (Access, bool)>,
    path: PathBuf,
    access: Access,
    file: bool,
) {
    let slot = accesses.entry(path).or_insert((access, file));
    if strictness(access) > strictness(slot.0) {
        *slot = (access, file);
    }
}

/// The git folder a `.git` pointer file names (`gitdir: <path>`, relative to the file's folder),
/// canonicalised; `None` when `dot_git` is not a file, does not hold a pointer, or the folder does
/// not exist (codex-rs `is_git_pointer_file` and `resolve_gitdir_from_file`).
fn gitdir_of(dot_git: &Path) -> Option<PathBuf> {
    if !dot_git.is_file() {
        return None;
    }
    let contents = std::fs::read_to_string(dot_git).ok()?;
    let (prefix, raw) = contents.trim().split_once(':')?;
    if prefix.trim() != "gitdir" {
        return None;
    }
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let gitdir = dot_git.parent()?.join(raw);
    std::fs::canonicalize(gitdir).ok()
}

fn checked_absolute(path: &Path) -> Result<PathBuf, Unavailable> {
    if !path.is_absolute() {
        return Err(refuse(format!(
            "sandbox path {} is not absolute",
            path.display()
        )));
    }
    if path.to_str().is_none() {
        return Err(refuse(format!(
            "sandbox path {} is not UTF-8",
            path.display()
        )));
    }
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(refuse(format!(
            "sandbox path {} contains `..`",
            path.display()
        )));
    }
    // `components` drops `.` and repeated separators.
    Ok(path.components().collect())
}

/// The first symlink below the top level on the way to `path` (codex-rs
/// `nested_symlink_component`): top-level aliases such as `/tmp -> private/tmp` are fine.
fn nested_symlink_component(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|ancestor| {
            std::fs::symlink_metadata(ancestor)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
                && ancestor.parent().and_then(Path::parent).is_some()
        })
        .map(Path::to_path_buf)
}

/// `/tmp/x` as `/private/tmp/x` when `/tmp` is a top-level symlink, as Seatbelt sees it.
fn normalize_top_level_alias(path: &Path) -> PathBuf {
    let mut components = path.components();
    let (Some(Component::RootDir), Some(Component::Normal(first))) =
        (components.next(), components.next())
    else {
        return path.to_path_buf();
    };
    let top = Path::new("/").join(first);
    let is_link = std::fs::symlink_metadata(&top)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    if !is_link {
        return path.to_path_buf();
    }
    match std::fs::canonicalize(&top) {
        Ok(target) => target.join(components.as_path()),
        Err(_) => path.to_path_buf(),
    }
}

/// The canonical path of the longest existing ancestor, followed by the missing rest.
fn canonicalize_existing_prefix(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut current = path;
    loop {
        if let Ok(canonical) = std::fs::canonicalize(current) {
            return missing
                .iter()
                .rev()
                .fold(canonical, |acc, name| acc.join(name));
        }
        match (current.parent(), current.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_os_string());
                current = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The glob with its static directory prefix canonicalized, when that changes it (codex-rs
/// `canonicalize_glob_static_prefix_for_sandbox`).
fn canonicalize_glob_static_prefix(pattern: &str) -> Option<String> {
    let first_glob = pattern
        .char_indices()
        .find_map(|(i, c)| "*?[]{\\".contains(c).then_some(i));
    let Some(first_glob) = first_glob else {
        let canonical = canonicalize_existing_prefix(Path::new(pattern));
        let canonical = canonical.to_str()?.to_string();
        return (canonical != pattern).then_some(canonical);
    };
    let static_prefix = &pattern[..first_glob];
    let prefix_end = if static_prefix.ends_with('/') {
        static_prefix.len() - 1
    } else {
        static_prefix.rfind('/').unwrap_or(0)
    };
    if prefix_end == 0 {
        return None;
    }
    let root = std::fs::canonicalize(&pattern[..prefix_end]).ok()?;
    let normalized = format!("{}{}", root.to_str()?, &pattern[prefix_end..]);
    (normalized != pattern).then_some(normalized)
}

fn path_str(path: &Path) -> Result<String, Unavailable> {
    path.to_str()
        .map(str::to_string)
        .ok_or_else(|| refuse(format!("sandbox path {} is not UTF-8", path.display())))
}

/// Strictly below `root`.
fn beneath(path: &Path, root: &Path) -> bool {
    path != root && path.starts_with(root)
}

/// Build the Seatbelt profile for a resolved sandbox.
pub fn profile(resolved: &Resolved) -> Result<Profile, Unavailable> {
    let mut params: Vec<(String, String)> = Vec::new();
    let of = |access: Access| resolved.paths.iter().filter(move |p| p.access == access);
    let denied: Vec<&ResolvedPath> = of(Access::Deny).collect();
    let writable: Vec<&ResolvedPath> = of(Access::Write).collect();
    let read_only: Vec<&ResolvedPath> = of(Access::Read).collect();
    let root_writable = writable.iter().any(|w| w.path == Path::new("/"));
    let full_disk_write = root_writable
        && denied.is_empty()
        && read_only.is_empty()
        && resolved.deny_globs.is_empty();

    // Reads.
    let read_policy = if resolved.read_all {
        if denied.is_empty() {
            "; allow read-only file operations\n(allow file-read*)".to_string()
        } else {
            let excluded: Vec<&Path> = denied.iter().map(|d| d.path.as_path()).collect();
            let rule = access_rule(
                "file-read*",
                "READABLE_ROOT",
                &[(Path::new("/"), false, excluded)],
                &mut params,
            )?;
            format!("; allow read-only file operations\n{rule}")
        }
    } else {
        let roots: Vec<(&Path, bool, Vec<&Path>)> = resolved
            .paths
            .iter()
            .filter(|p| p.access != Access::Deny)
            .map(|root| {
                let excluded = denied
                    .iter()
                    .map(|d| d.path.as_path())
                    .filter(|d| beneath(d, &root.path))
                    .collect();
                (root.path.as_path(), false, excluded)
            })
            .collect();
        if roots.is_empty() {
            String::new()
        } else {
            format!(
                "; allow read-only file operations\n{}",
                access_rule("file-read*", "READABLE_ROOT", &roots, &mut params)?
            )
        }
    };

    // Writes: each writable root minus the read-only and denied paths below it.
    let mut protected_ancestors: BTreeSet<PathBuf> = BTreeSet::new();
    let write_policy = if full_disk_write {
        // codex-rs: "Allegedly, this is more permissive than `(allow file-write*)`."
        r#"(allow file-write* (regex #"^/"))"#.to_string()
    } else if writable.is_empty() {
        String::new()
    } else {
        let roots: Vec<(&Path, bool, Vec<&Path>)> = writable
            .iter()
            .map(|root| {
                let excluded: Vec<&Path> = resolved
                    .paths
                    .iter()
                    .filter(|p| p.access != Access::Write && beneath(&p.path, &root.path))
                    .map(|p| p.path.as_path())
                    .collect();
                // Renaming a writable ancestor would carry a carve-out past its rule.
                for path in &excluded {
                    for ancestor in path.ancestors().skip(1) {
                        if !ancestor.starts_with(&root.path) {
                            break;
                        }
                        protected_ancestors.insert(ancestor.to_path_buf());
                    }
                }
                (root.path.as_path(), root.file, excluded)
            })
            .collect();
        let mut rule = access_rule("file-write*", "WRITABLE_ROOT", &roots, &mut params)?;
        // A sandboxed process must not replace a writable root's directory itself.
        for (index, root) in writable.iter().enumerate() {
            if root.path != Path::new("/") {
                rule.push_str(&format!(
                    "\n(deny file-write-unlink (require-all (literal (param \"WRITABLE_ROOT_{index}\")) (vnode-type DIRECTORY)))"
                ));
            }
        }
        rule
    };

    let network_policy = if resolved.network {
        format!(
            "(allow network-outbound)\n(allow network-inbound)\n{NETWORK_POLICY}{TLS_TRUST_POLICY}"
        )
    } else {
        String::new()
    };

    let mut sections = vec![
        BASE_POLICY.to_string(),
        read_policy,
        write_policy,
        network_policy,
    ];
    if resolved.read_all {
        sections.push(PREFERENCES_POLICY.to_string());
    }
    if resolved.minimal && !resolved.read_all {
        sections.push(PLATFORM_DEFAULTS.to_string());
        sections.push("(allow file-read* (subpath \"/Applications\"))".to_string());
    }
    sections.push("(deny mach-lookup (xpc-service-name-prefix \"\"))".to_string());

    // Everything below comes after every allow, so it wins.
    for (index, denied) in denied.iter().enumerate() {
        let key = format!("DENIED_ROOT_{index}");
        params.push((key.clone(), path_str(&denied.path)?));
        sections.push(format!(
            "(deny file-read* file-write* (literal (param \"{key}\")) (subpath (param \"{key}\")))"
        ));
    }
    sections.push(glob_deny_policy(&resolved.deny_globs)?);
    for (index, ancestor) in protected_ancestors.iter().enumerate() {
        let key = format!("PROTECTED_ANCESTOR_{index}");
        params.push((key.clone(), path_str(ancestor)?));
        sections.push(format!(
            "(deny file-write-unlink (require-all (vnode-type DIRECTORY) (literal (param \"{key}\"))))"
        ));
    }
    // These fcntls change files through read-only descriptors, past file-write*.
    // F_MAKECOMPRESSED = 80, F_TRANSFEREXTENTS = 110.
    if !full_disk_write {
        sections.push("(deny system-fcntl (fcntl-command 80 110))".to_string());
    }

    let text = sections
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Ok(Profile { text, params })
}

/// One `(allow <action> ...)` over `roots`, each `(root, literal, excluded)`, with its params
/// (codex-rs `build_seatbelt_access_policy`).
fn access_rule(
    action: &str,
    prefix: &str,
    roots: &[(&Path, bool, Vec<&Path>)],
    params: &mut Vec<(String, String)>,
) -> Result<String, Unavailable> {
    let mut components = Vec::new();
    for (index, (root, literal, excluded)) in roots.iter().enumerate() {
        let key = format!("{prefix}_{index}");
        params.push((key.clone(), path_str(root)?));
        let filter = if *literal {
            format!("(literal (param \"{key}\"))")
        } else {
            format!("(subpath (param \"{key}\"))")
        };
        if excluded.is_empty() {
            components.push(filter);
            continue;
        }
        let mut parts = vec![filter];
        for (excluded_index, path) in excluded.iter().enumerate() {
            let excluded_key = format!("{key}_EXCLUDED_{excluded_index}");
            params.push((excluded_key.clone(), path_str(path)?));
            // The literal also closes the first creation of the excluded path itself.
            parts.push(format!(
                "(require-not (literal (param \"{excluded_key}\")))"
            ));
            parts.push(format!(
                "(require-not (subpath (param \"{excluded_key}\")))"
            ));
        }
        components.push(format!("(require-all {} )", parts.join(" ")));
    }
    Ok(format!("(allow {action}\n{}\n)", components.join(" ")))
}

/// Read and write denies for each glob, plus denied renames of the directories that could carry
/// a match out of the glob's reach (codex-rs `build_seatbelt_unreadable_glob_policy`).
fn glob_deny_policy(globs: &[String]) -> Result<String, Unavailable> {
    let mut rules = Vec::new();
    for pattern in globs {
        if pattern.chars().any(|c| c == '"' || c.is_control()) {
            return Err(refuse(format!(
                "deny glob {pattern:?} holds a quote or a control character, which a Seatbelt regex cannot carry"
            )));
        }
        let global_literal_basename = pattern.strip_prefix("/**/").map_or(false, |name| {
            !matches!(name, "" | "." | "..") && !name.chars().any(|c| "/*?[]{}\\".contains(c))
        });
        let mut regex = glob_regex(pattern, true).ok_or_else(|| {
            refuse(format!(
                "deny glob {pattern:?} cannot be turned into a Seatbelt regex"
            ))
        })?;
        if global_literal_basename {
            // Also protect what is below a matching directory.
            regex.pop();
            regex.push_str("(/.*)?$");
        }
        rules.push(format!(r#"(deny file-read* (regex #"{regex}"))"#));
        rules.push(format!(r#"(deny file-write* (regex #"{regex}"))"#));
        if global_literal_basename {
            continue;
        }
        for ancestor in Path::new(pattern).ancestors().skip(1) {
            let Some(regex) = ancestor.to_str().and_then(|a| glob_regex(a, false)) else {
                continue;
            };
            rules.push(format!(
                r#"(deny file-write-unlink (require-all (vnode-type DIRECTORY) (regex #"{regex}")))"#
            ));
        }
    }
    Ok(rules.join("\n"))
}

/// The regex escape of codex-rs (`regex_lite::escape`).
fn escape(c: char, out: &mut String) {
    if "\\.+*?()|[]{}^$#&-~".contains(c) {
        out.push('\\');
    }
    out.push(c);
}

/// A git-style glob as an anchored Seatbelt regex (codex-rs `seatbelt_regex_for_glob`): `*` and
/// `?` stay within one component, `**/` takes zero or more components, closed classes stay
/// classes, braces become alternations, a backslash escapes. A pattern without a glob also
/// matches what is below it when `subtree`.
fn glob_regex(pattern: &str, subtree: bool) -> Option<String> {
    if pattern.is_empty() {
        return None;
    }
    let mut regex = String::from("^");
    let mut chars: VecDeque<char> = pattern.chars().collect();
    let mut saw_glob = false;
    let mut alternate_depth = 0usize;
    while let Some(c) = chars.pop_front() {
        match c {
            '*' => {
                saw_glob = true;
                if chars.front() == Some(&'*') {
                    chars.pop_front();
                    if chars.front() == Some(&'/') {
                        chars.pop_front();
                        regex.push_str("(.*/)?");
                    } else {
                        regex.push_str(".*");
                    }
                } else {
                    regex.push_str("[^/]*");
                }
            }
            '?' => {
                saw_glob = true;
                regex.push_str("[^/]");
            }
            '\\' => match chars.pop_front() {
                Some(escaped) => escape(escaped, &mut regex),
                None => regex.push_str("\\\\"),
            },
            '{' => {
                saw_glob = true;
                alternate_depth += 1;
                regex.push('(');
            }
            '}' if alternate_depth > 0 => {
                alternate_depth -= 1;
                regex.push(')');
            }
            ',' if alternate_depth > 0 => regex.push('|'),
            '[' => {
                saw_glob = true;
                let mut class = Vec::new();
                let mut closed = false;
                while let Some(class_char) = chars.pop_front() {
                    if class_char == ']' {
                        closed = true;
                        break;
                    }
                    class.push(class_char);
                }
                if !closed {
                    regex.push_str("\\[");
                    for class_char in class.into_iter().rev() {
                        chars.push_front(class_char);
                    }
                    continue;
                }
                regex.push('[');
                let mut class_chars = class.into_iter();
                if let Some(first) = class_chars.next() {
                    match first {
                        '!' => regex.push('^'),
                        '^' => regex.push_str("\\^"),
                        _ => regex.push(first),
                    }
                }
                for class_char in class_chars {
                    match class_char {
                        '\\' => regex.push_str("\\\\"),
                        _ => regex.push(class_char),
                    }
                }
                regex.push(']');
            }
            ']' => {
                saw_glob = true;
                regex.push_str("\\]");
            }
            _ => escape(c, &mut regex),
        }
    }
    // An ancestor can end inside a brace group (`/repo/{private/nested,other}` gives
    // `/repo/{private`); close it so the prefix stays protected.
    for _ in 0..alternate_depth {
        regex.push(')');
    }
    if !saw_glob && subtree {
        regex.push_str("(/.*)?");
    }
    regex.push('$');
    Some(regex)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::SandboxPath;

    fn path(p: &str, access: Access) -> ResolvedPath {
        ResolvedPath {
            path: PathBuf::from(p),
            access,
            file: false,
        }
    }

    fn param<'a>(profile: &'a Profile, key: &str) -> Option<&'a str> {
        profile
            .params
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// The profile text after Codex's base policy: the rules this module adds.
    fn added(profile: &Profile) -> &str {
        profile
            .text
            .strip_prefix(BASE_POLICY)
            .expect("the profile starts with Codex's base policy")
    }

    #[test]
    fn fr_x9l_macos_profile_starts_from_codex_deny_default_base() {
        let p = profile(&Resolved::default()).unwrap();
        assert!(p.text.starts_with(BASE_POLICY));
        assert!(BASE_POLICY.contains("(deny default)"));
        assert!(
            BASE_POLICY.contains("rust-v0.167.0"),
            "the copied policy names its source"
        );
        assert!(p
            .text
            .contains("(deny mach-lookup (xpc-service-name-prefix \"\"))"));
        assert!(p
            .text
            .contains("(deny system-fcntl (fcntl-command 80 110))"));
    }

    #[test]
    fn fr_x9l_macos_writes_are_allowed_only_under_write_entries() {
        let r = Resolved {
            read_all: true,
            paths: vec![path("/work", Access::Write)],
            ..Resolved::default()
        };
        let p = profile(&r).unwrap();
        let rules = added(&p);
        assert_eq!(rules.matches("(allow file-write*").count(), 1, "{rules}");
        assert!(
            rules.contains("(allow file-write*\n(subpath (param \"WRITABLE_ROOT_0\"))\n)"),
            "{rules}"
        );
        assert!(!rules.contains(r#"(regex #"^/")"#));
        assert_eq!(param(&p, "WRITABLE_ROOT_0"), Some("/work"));
        assert!(rules.contains(
            "(deny file-write-unlink (require-all (literal (param \"WRITABLE_ROOT_0\")) (vnode-type DIRECTORY)))"
        ));
        // read_all reads everything.
        assert!(rules.contains("(allow file-read*)"));
    }

    #[test]
    fn fr_x9l_macos_no_write_entry_means_no_write_allow() {
        let r = Resolved {
            read_all: true,
            ..Resolved::default()
        };
        let p = profile(&r).unwrap();
        assert!(!added(&p).contains("(allow file-write*"));
    }

    #[test]
    fn fr_x9l_macos_writable_file_is_a_literal() {
        let r = Resolved {
            paths: vec![ResolvedPath {
                path: PathBuf::from("/work/a.txt"),
                access: Access::Write,
                file: true,
            }],
            ..Resolved::default()
        };
        let p = profile(&r).unwrap();
        assert!(added(&p).contains("(allow file-write*\n(literal (param \"WRITABLE_ROOT_0\"))\n)"));
    }

    #[test]
    fn fr_x9l_macos_root_write_without_carve_outs_is_full_disk_write() {
        let r = Resolved {
            read_all: true,
            paths: vec![path("/", Access::Write)],
            ..Resolved::default()
        };
        let p = profile(&r).unwrap();
        let rules = added(&p);
        assert!(rules.contains(r#"(allow file-write* (regex #"^/"))"#));
        assert!(!rules.contains("fcntl-command"));
    }

    #[test]
    fn fr_x9l_macos_read_entry_inside_write_entry_stays_read_only() {
        let r = Resolved {
            read_all: true,
            paths: vec![
                path("/work", Access::Write),
                path("/work/.git", Access::Read),
            ],
            ..Resolved::default()
        };
        let p = profile(&r).unwrap();
        let rules = added(&p);
        assert!(
            rules.contains(
                "(require-all (subpath (param \"WRITABLE_ROOT_0\")) \
             (require-not (literal (param \"WRITABLE_ROOT_0_EXCLUDED_0\"))) \
             (require-not (subpath (param \"WRITABLE_ROOT_0_EXCLUDED_0\"))) )"
            ),
            "{rules}"
        );
        assert_eq!(param(&p, "WRITABLE_ROOT_0_EXCLUDED_0"), Some("/work/.git"));
        // Renaming /work would move .git past its carve-out.
        assert_eq!(param(&p, "PROTECTED_ANCESTOR_0"), Some("/work"));
        assert!(rules.contains(
            "(deny file-write-unlink (require-all (vnode-type DIRECTORY) (literal (param \"PROTECTED_ANCESTOR_0\"))))"
        ));
    }

    #[test]
    fn fr_x9l_macos_deny_entry_wins_after_every_allow() {
        let r = Resolved {
            read_all: false,
            minimal: true,
            network: true,
            paths: vec![
                path("/work", Access::Write),
                path("/work/secret", Access::Deny),
                path("/work/secret/inner", Access::Write),
            ],
            ..Resolved::default()
        };
        let p = profile(&r).unwrap();
        let rules = added(&p);
        let deny = rules
            .find("(deny file-read* file-write* (literal (param \"DENIED_ROOT_0\")) (subpath (param \"DENIED_ROOT_0\")))")
            .expect("the denied path has its own deny rule");
        let last_allow = rules.rfind("(allow ").unwrap();
        assert!(
            deny > last_allow,
            "the deny comes after every allow, platform defaults included"
        );
        assert_eq!(param(&p, "DENIED_ROOT_0"), Some("/work/secret"));
        // The writable and readable roots also carve the denied path out.
        assert_eq!(
            param(&p, "WRITABLE_ROOT_0_EXCLUDED_0"),
            Some("/work/secret")
        );
        assert_eq!(
            param(&p, "READABLE_ROOT_0_EXCLUDED_0"),
            Some("/work/secret")
        );
    }

    #[test]
    fn fr_x9l_macos_deny_entry_is_carved_out_of_read_all() {
        let r = Resolved {
            read_all: true,
            paths: vec![path("/home/u/.ssh", Access::Deny)],
            ..Resolved::default()
        };
        let p = profile(&r).unwrap();
        let rules = added(&p);
        assert!(!rules.contains("(allow file-read*)"));
        assert_eq!(param(&p, "READABLE_ROOT_0"), Some("/"));
        assert_eq!(
            param(&p, "READABLE_ROOT_0_EXCLUDED_0"),
            Some("/home/u/.ssh")
        );
        assert_eq!(param(&p, "DENIED_ROOT_0"), Some("/home/u/.ssh"));
    }

    #[test]
    fn fr_x9l_macos_network_off_allows_no_network() {
        let r = Resolved {
            read_all: true,
            network: false,
            ..Resolved::default()
        };
        let p = profile(&r).unwrap();
        let rules = added(&p);
        assert!(!rules.contains("(allow network"), "{rules}");
        assert!(!rules.contains("system-socket"));
        assert!(!rules.contains("com.apple.SystemConfiguration.DNSConfiguration"));
    }

    #[test]
    fn fr_x9l_macos_network_on_allows_network() {
        let r = Resolved {
            read_all: true,
            network: true,
            ..Resolved::default()
        };
        let p = profile(&r).unwrap();
        let rules = added(&p);
        assert!(rules.contains("(allow network-outbound)\n(allow network-inbound)\n"));
        assert!(rules.contains(NETWORK_POLICY));
        assert!(rules.contains(TLS_TRUST_POLICY));
    }

    #[test]
    fn fr_x9l_macos_minimal_adds_read_only_platform_defaults() {
        let with = profile(&Resolved {
            minimal: true,
            ..Resolved::default()
        })
        .unwrap();
        assert!(added(&with).contains(PLATFORM_DEFAULTS));
        assert!(added(&with).contains("(allow file-read* (subpath \"/Applications\"))"));
        let without = profile(&Resolved::default()).unwrap();
        assert!(!added(&without).contains("(subpath \"/usr/lib\")"));
        // Under read_all the defaults add nothing, so Codex leaves them out.
        let read_all = profile(&Resolved {
            minimal: true,
            read_all: true,
            ..Resolved::default()
        })
        .unwrap();
        assert!(!added(&read_all).contains(PLATFORM_DEFAULTS));
        assert!(added(&read_all).contains(PREFERENCES_POLICY));
    }

    #[test]
    fn fr_x9l_macos_deny_glob_becomes_anchored_read_and_write_denies() {
        let r = Resolved {
            read_all: true,
            deny_globs: vec!["/work/**/*.env".into()],
            ..Resolved::default()
        };
        let rules = profile(&r).unwrap().text;
        assert!(
            rules.contains(r#"(deny file-read* (regex #"^/work/(.*/)?[^/]*\.env$"))"#),
            "{rules}"
        );
        assert!(rules.contains(r#"(deny file-write* (regex #"^/work/(.*/)?[^/]*\.env$"))"#));
        assert!(rules.contains(
            r#"(deny file-write-unlink (require-all (vnode-type DIRECTORY) (regex #"^/work$")))"#
        ));
        let deny = rules.find(r#"(deny file-read* (regex"#).unwrap();
        assert!(deny > rules.rfind("(allow ").unwrap());
    }

    #[test]
    fn fr_x9l_macos_global_basename_glob_covers_descendants() {
        let r = Resolved {
            read_all: true,
            deny_globs: vec!["/**/.env".into()],
            ..Resolved::default()
        };
        let rules = profile(&r).unwrap().text;
        assert!(
            rules.contains(r#"(deny file-read* (regex #"^/(.*/)?\.env(/.*)?$"))"#),
            "{rules}"
        );
        assert!(
            !rules.contains("(deny file-write-unlink (require-all (vnode-type DIRECTORY) (regex")
        );
    }

    #[test]
    fn fr_x9l_macos_glob_regex_matches_codex() {
        // The expectations of codex-rs seatbelt_tests.rs at rust-v0.167.0.
        assert_eq!(
            glob_regex("/tmp/repo/**/*.env", true).as_deref(),
            Some(r"^/tmp/repo/(.*/)?[^/]*\.env$")
        );
        assert_eq!(
            glob_regex("/tmp/repo/*/file[0-9]?.txt", true).as_deref(),
            Some(r"^/tmp/repo/[^/]*/file[0-9][^/]\.txt$")
        );
        assert_eq!(
            glob_regex("/tmp/repo/{.env,secrets.yml}", true).as_deref(),
            Some(r"^/tmp/repo/(\.env|secrets\.yml)$")
        );
        assert_eq!(
            glob_regex("/tmp/repo/{private", false).as_deref(),
            Some(r"^/tmp/repo/(private)$")
        );
        assert_eq!(
            glob_regex(r"/tmp/repo/config\?.env", true).as_deref(),
            Some(r"^/tmp/repo/config\?\.env(/.*)?$")
        );
        assert_eq!(
            glob_regex("/tmp/repo/[*.env", true).as_deref(),
            Some(r"^/tmp/repo/\[[^/]*\.env$")
        );
        assert_eq!(glob_regex("", true), None);
    }

    #[test]
    fn fr_x9l_macos_glob_a_regex_cannot_carry_is_refused() {
        for bad in ["/work/\"*.env", "/work/a\nb"] {
            let r = Resolved {
                deny_globs: vec![bad.to_string()],
                ..Resolved::default()
            };
            assert!(profile(&r).is_err(), "{bad:?} must be refused, not dropped");
        }
    }

    #[test]
    fn fr_x9l_macos_relative_or_dotdot_path_is_refused() {
        let cwd = Path::new("/");
        for p in ["work", "/work/../etc"] {
            let request = Sandbox {
                paths: vec![SandboxPath {
                    target: Target::Path(PathBuf::from(p)),
                    access: Access::Write,
                }],
                ..Sandbox::default()
            };
            assert!(resolve(&request, cwd, None).is_err(), "{p}");
        }
    }

    #[test]
    fn fr_x9l_macos_same_path_takes_the_strictest_access() {
        let dir = crate::test_support::ScratchSocketDir::new();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let entry = |access| SandboxPath {
            target: Target::Path(root.join("x")),
            access,
        };
        let request = Sandbox {
            paths: vec![entry(Access::Write), entry(Access::Read)],
            ..Sandbox::default()
        };
        let resolved = resolve(&request, &root, None).unwrap();
        assert_eq!(
            resolved.paths,
            vec![ResolvedPath {
                path: root.join("x"),
                access: Access::Read,
                file: false
            }]
        );
        let request = Sandbox {
            paths: vec![entry(Access::Read), entry(Access::Deny)],
            ..Sandbox::default()
        };
        let resolved = resolve(&request, &root, None).unwrap();
        assert!(resolved.paths.iter().all(|p| p.access == Access::Deny));
    }

    #[test]
    fn fr_x9l_macos_special_paths_resolve_on_the_node() {
        let dir = crate::test_support::ScratchSocketDir::new();
        let tmpdir = std::fs::canonicalize(dir.path()).unwrap();
        let request = Sandbox {
            paths: vec![
                SandboxPath {
                    target: Target::Tmpdir,
                    access: Access::Write,
                },
                SandboxPath {
                    target: Target::Minimal,
                    access: Access::Read,
                },
            ],
            ..Sandbox::default()
        };
        let resolved = resolve(&request, Path::new("/"), Some(tmpdir.as_path())).unwrap();
        assert!(resolved.minimal);
        assert_eq!(
            resolved.paths,
            vec![ResolvedPath {
                path: tmpdir.clone(),
                access: Access::Write,
                file: false
            }]
        );
        // Without a TMPDIR the entry names nothing.
        let resolved = resolve(&request, Path::new("/"), None).unwrap();
        assert!(resolved.paths.is_empty());
    }

    #[test]
    fn fr_x9l_macos_relative_glob_is_taken_against_the_cwd() {
        let request = Sandbox {
            deny_read_globs: vec!["**/*.pem".into()],
            ..Sandbox::default()
        };
        let resolved = resolve(&request, Path::new("/no-such-dir-ember"), None).unwrap();
        assert_eq!(
            resolved.deny_globs,
            vec!["/no-such-dir-ember/**/*.pem".to_string()]
        );
    }

    #[test]
    fn fr_x9l_macos_git_file_points_to_a_read_only_gitdir() {
        let dir = crate::test_support::ScratchSocketDir::new();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let gitdir = root.join("main/.git/worktrees/wt");
        std::fs::create_dir_all(&gitdir).unwrap();
        let worktree = root.join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        // Relative, as `git worktree add` may write it, and with a trailing newline.
        std::fs::write(worktree.join(".git"), "gitdir: ../main/.git/worktrees/wt\n").unwrap();
        let sandbox = Sandbox {
            read_all: true,
            paths: vec![
                SandboxPath {
                    target: Target::Path(worktree.clone()),
                    access: Access::Write,
                },
                SandboxPath {
                    target: Target::Path(worktree.join(".git")),
                    access: Access::Read,
                },
            ],
            ..Sandbox::default()
        };
        let resolved = resolve(&sandbox, &worktree, None).unwrap();
        assert!(
            resolved.paths.contains(&ResolvedPath {
                path: gitdir.clone(),
                access: Access::Read,
                file: false
            }),
            "{:?}",
            resolved.paths
        );
        // Inside another writable root (the main checkout), the gitdir is carved out of it.
        let sandbox = Sandbox {
            paths: vec![
                SandboxPath {
                    target: Target::Path(root.join("main")),
                    access: Access::Write,
                },
                SandboxPath {
                    target: Target::Path(worktree.clone()),
                    access: Access::Write,
                },
            ],
            ..Sandbox::default()
        };
        let resolved = resolve(&sandbox, &worktree, None).unwrap();
        let p = profile(&resolved).unwrap();
        let gitdir = gitdir.to_str().unwrap();
        assert!(
            p.params.iter().any(|(k, v)| k.starts_with("WRITABLE_ROOT_")
                && k.contains("_EXCLUDED_")
                && v == gitdir),
            "{:?}",
            p.params
        );
        // A sandbox that names the gitdir itself keeps its own access.
        let sandbox = Sandbox {
            paths: vec![
                SandboxPath {
                    target: Target::Path(worktree.clone()),
                    access: Access::Write,
                },
                SandboxPath {
                    target: Target::Path(PathBuf::from(gitdir)),
                    access: Access::Write,
                },
            ],
            ..Sandbox::default()
        };
        let resolved = resolve(&sandbox, &worktree, None).unwrap();
        assert!(resolved.paths.iter().all(|p| p.access == Access::Write));
        // A `.git` folder or a file without a pointer adds nothing.
        std::fs::write(worktree.join(".git"), "not a pointer").unwrap();
        let sandbox = Sandbox {
            paths: vec![SandboxPath {
                target: Target::Path(worktree.clone()),
                access: Access::Write,
            }],
            ..Sandbox::default()
        };
        assert_eq!(resolve(&sandbox, &worktree, None).unwrap().paths.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn fr_x9l_macos_writable_path_through_a_symlink_is_refused() {
        let dir = crate::test_support::ScratchSocketDir::new();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir(root.join("real")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        let request = Sandbox {
            paths: vec![SandboxPath {
                target: Target::Path(root.join("link")),
                access: Access::Write,
            }],
            ..Sandbox::default()
        };
        let refusal = resolve(&request, &root, None).unwrap_err();
        assert!(refusal.reason.contains("symlink"), "{refusal}");
    }

    #[test]
    fn fr_x9l_macos_argv_runs_usr_bin_sandbox_exec_with_params() {
        let r = Resolved {
            read_all: true,
            paths: vec![path("/work", Access::Write)],
            ..Resolved::default()
        };
        let p = profile(&r).unwrap();
        let argv = p.command_argv(vec!["/bin/echo".into(), "hi".into()]);
        assert_eq!(argv[0], "/usr/bin/sandbox-exec");
        assert_eq!(argv[1], "-p");
        assert_eq!(argv[2], p.text);
        assert_eq!(argv[3], "-DWRITABLE_ROOT_0=/work");
        assert_eq!(
            &argv[argv.len() - 3..],
            &["--".to_string(), "/bin/echo".into(), "hi".into()]
        );
    }

    #[test]
    fn fr_x9l_macos_seatbelt_wraps_the_command_in_sandbox_exec() {
        let mut command = CommandSpec {
            program: Program::Shell("echo hi".into()),
            cwd: "/".into(),
            env: BTreeMap::new(),
            env_clear: false,
        };
        let sandbox = Sandbox {
            read_all: true,
            ..Sandbox::default()
        };
        assert_eq!(
            Seatbelt.wrap(&sandbox, &mut command),
            Ok(Mechanism::MacosSeatbelt)
        );
        let Program::Argv(argv) = &command.program else {
            panic!("the command is an argv now")
        };
        assert_eq!(argv[0], SANDBOX_EXEC);
        assert!(argv[2].contains("(deny default)"));
        let shell = crate::exec::argv(&Program::Shell("echo hi".into())).unwrap();
        let tail = &argv[argv.len() - shell.len() - 1..];
        assert_eq!(tail[0], "--");
        assert_eq!(&tail[1..], &shell[..]);
    }

    #[test]
    fn fr_x9l_macos_seatbelt_refusal_leaves_the_command() {
        let mut command = CommandSpec {
            program: Program::Argv(vec!["/bin/ls".into()]),
            cwd: "/".into(),
            env: BTreeMap::new(),
            env_clear: false,
        };
        let sandbox = Sandbox {
            deny_read_globs: vec!["/a/\"b".into()],
            ..Sandbox::default()
        };
        assert!(Seatbelt.wrap(&sandbox, &mut command).is_err());
        assert_eq!(command.program, Program::Argv(vec!["/bin/ls".into()]));
    }

    /// Runs the real `sandbox-exec`: macOS only.
    #[cfg(target_os = "macos")]
    mod sandbox_exec {
        use super::super::*;
        use crate::sandbox::SandboxPath;
        use std::process::Command;

        fn run(request: &Sandbox, cwd: &Path, script: &str) -> std::process::Output {
            let resolved = resolve(request, cwd, None).unwrap();
            let argv = profile(&resolved).unwrap().command_argv(vec![
                "/bin/sh".into(),
                "-c".into(),
                script.into(),
            ]);
            Command::new(&argv[0])
                .args(&argv[1..])
                .current_dir(cwd)
                .output()
                .unwrap()
        }

        #[test]
        fn fr_x9l_macos_enforcer_of_this_os_is_seatbelt() {
            let mut command = crate::types::CommandSpec {
                program: crate::types::Program::Argv(vec!["/usr/bin/true".into()]),
                cwd: "/".into(),
                env: Default::default(),
                env_clear: false,
            };
            let sandbox = Sandbox {
                read_all: true,
                ..Sandbox::default()
            };
            assert_eq!(
                crate::sandbox::enforcer().wrap(&sandbox, &mut command),
                Ok(Mechanism::MacosSeatbelt)
            );
        }

        #[test]
        fn fr_x9l_macos_sandbox_exec_allows_asked_writes_and_denies_the_rest() {
            let dir = crate::test_support::ScratchSocketDir::new();
            let root = std::fs::canonicalize(dir.path()).unwrap();
            let work = root.join("work");
            std::fs::create_dir_all(work.join("secret")).unwrap();
            std::fs::write(work.join("secret").join("key"), "k").unwrap();
            std::fs::create_dir_all(work.join("ro")).unwrap();
            std::fs::write(work.join("ro").join("f"), "r").unwrap();
            let request = Sandbox {
                read_all: true,
                paths: vec![
                    SandboxPath {
                        target: Target::Path(work.clone()),
                        access: Access::Write,
                    },
                    SandboxPath {
                        target: Target::Path(work.join("ro")),
                        access: Access::Read,
                    },
                    SandboxPath {
                        target: Target::Path(work.join("secret")),
                        access: Access::Deny,
                    },
                ],
                network: false,
                deny_read_globs: vec![format!("{}/**/*.env", work.display())],
            };

            let ok = run(&request, &work, "echo ok > allowed.txt");
            assert!(
                ok.status.success(),
                "allowed write failed: {}",
                String::from_utf8_lossy(&ok.stderr)
            );
            assert_eq!(
                std::fs::read_to_string(work.join("allowed.txt")).unwrap(),
                "ok\n"
            );

            let outside = run(
                &request,
                &work,
                &format!("echo x > {}", root.join("outside.txt").display()),
            );
            assert!(!outside.status.success());
            assert!(
                !root.join("outside.txt").exists(),
                "a write outside the writable root went through"
            );

            let read_only = run(&request, &work, "echo x > ro/new.txt");
            assert!(!read_only.status.success());
            assert!(!work.join("ro/new.txt").exists());
            assert!(run(&request, &work, "cat ro/f").status.success());

            let secret = run(&request, &work, "cat secret/key");
            assert!(!secret.status.success(), "a denied path was readable");

            let glob = run(&request, &work, "echo x > a.env");
            assert!(!glob.status.success());
            assert!(!work.join("a.env").exists(), "a denied glob was writable");
        }

        #[test]
        fn fr_x9l_macos_sandbox_exec_denies_network_unless_asked() {
            let dir = crate::test_support::ScratchSocketDir::new();
            let root = std::fs::canonicalize(dir.path()).unwrap();
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let script = format!("/usr/bin/nc -z 127.0.0.1 {port}");
            let off = Sandbox {
                read_all: true,
                network: false,
                ..Sandbox::default()
            };
            assert!(
                !run(&off, &root, &script).status.success(),
                "a connection went out with the network off"
            );
            let on = Sandbox {
                read_all: true,
                network: true,
                ..Sandbox::default()
            };
            let out = run(&on, &root, &script);
            assert!(
                out.status.success(),
                "network on: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}
