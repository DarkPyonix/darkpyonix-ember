//! Sandboxed work (SPEC `FR-X9l`): the work wire's `Sandbox` and `EnvPolicy` as the platform's
//! values, the command an `ExecStart` with a sandbox runs (wrapped by this OS's enforcer), and
//! the scope checks of file work whose `WorkContext` names a sandbox.
//!
//! A scope narrows the node's path policy, never widens it: a path the scope allows still goes
//! through [`crate::policy::PathPolicy`] when the operation runs.

use std::path::{Path, PathBuf};

use ember_network::work as wire;
use ember_network::work::{output, sandbox_path, work, RefusalCode};
use ember_platform::sandbox::{self as platform, Access, EnvPolicy, Inherit, Scope, Target};

use crate::policy::PathPolicy;

/// The wire's sandbox as the platform's, or the refusal of a malformed one.
pub(super) fn sandbox(wire: &wire::Sandbox) -> Result<platform::Sandbox, Box<wire::Output>> {
    let bad = |message: String| Box::new(wire::refused(RefusalCode::BadRequest, message));
    let mut paths = Vec::with_capacity(wire.paths.len());
    for entry in &wire.paths {
        let access = match wire::SandboxAccess::try_from(entry.access) {
            Ok(wire::SandboxAccess::Read) => Access::Read,
            Ok(wire::SandboxAccess::Write) => Access::Write,
            Ok(wire::SandboxAccess::Deny) => Access::Deny,
            _ => return Err(bad(format!("a sandbox path with no known access ({})", entry.access))),
        };
        let target = match &entry.target {
            // `/` stands for every root, also on Windows where it is not an absolute path.
            Some(sandbox_path::Target::Path(path)) if path == "/" || Path::new(path).is_absolute() => {
                Target::Path(PathBuf::from(path))
            }
            Some(sandbox_path::Target::Path(path)) => return Err(bad(format!("a sandbox path that is not absolute: {path}"))),
            Some(sandbox_path::Target::Special(special)) => match wire::SpecialPath::try_from(*special) {
                Ok(wire::SpecialPath::Tmpdir) => Target::Tmpdir,
                Ok(wire::SpecialPath::SlashTmp) => Target::SlashTmp,
                Ok(wire::SpecialPath::Minimal) => Target::Minimal,
                _ => return Err(bad(format!("an unknown special sandbox path ({special})"))),
            },
            None => return Err(bad("a sandbox path with no target".into())),
        };
        paths.push(platform::SandboxPath { target, access });
    }
    Ok(platform::Sandbox {
        read_all: wire.read_all,
        paths,
        network: wire.network,
        deny_read_globs: wire.deny_read_globs.clone(),
    })
}

/// The wire's environment policy as the platform's.
pub(super) fn env_policy(wire: &wire::EnvPolicy) -> Result<EnvPolicy, Box<wire::Output>> {
    let inherit = match wire::EnvInherit::try_from(wire.inherit) {
        Ok(wire::EnvInherit::All) => Inherit::All,
        Ok(wire::EnvInherit::Core) => Inherit::Core,
        Ok(wire::EnvInherit::None) => Inherit::None,
        _ => return Err(Box::new(wire::refused(RefusalCode::BadRequest, format!("an unknown env inherit ({})", wire.inherit)))),
    };
    Ok(EnvPolicy {
        inherit,
        ignore_default_excludes: wire.ignore_default_excludes,
        exclude: wire.exclude.clone(),
        include_only: wire.include_only.clone(),
        set: wire.set.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
    })
}

/// Prepares the command of an `ExecStart`: its environment built by `policy` from this node's
/// (with the start's own variables on top), then wrapped by this OS's enforcer when the start
/// names a sandbox. An enforcer that cannot enforce the sandbox refuses with
/// `SANDBOX_UNAVAILABLE`, and nothing runs.
pub(super) fn prepare(
    command: &mut ember_platform::types::CommandSpec,
    run: &ember_platform::sandbox::RunContext<'_>,
    sandbox: Option<&wire::Sandbox>,
    policy: Option<&wire::EnvPolicy>,
) -> Result<(), Box<wire::Output>> {
    if let Some(policy) = policy {
        let mut env = env_policy(policy)?.apply(std::env::vars(), ember_platform::os::CURRENT);
        env.extend(std::mem::take(&mut command.env));
        command.env = env;
        command.env_clear = true;
    }
    if let Some(sandbox) = sandbox {
        let sandbox = self::sandbox(sandbox)?;
        platform::enforcer()
            .wrap_run(&sandbox, command, run)
            .map_err(|unavailable| Box::new(wire::refused(RefusalCode::SandboxUnavailable, unavailable.reason)))?;
    }
    Ok(())
}

/// What a file kind does with a path.
#[derive(Clone, Copy)]
enum Use {
    /// Reads through the path (it follows a final symlink).
    Read,
    /// Reads the path itself (it does not follow a final symlink).
    ReadLink,
    /// Changes what the path names, following a final symlink.
    Write,
    /// Changes the entry itself (it does not follow a final symlink).
    WriteEntry,
}

/// The paths `kind` reads or changes, and how; empty for a kind that is not file work.
fn paths(kind: &work::Kind) -> Vec<(&str, Use)> {
    match kind {
        work::Kind::FsStat(r) => vec![(&r.path, Use::Read)],
        work::Kind::FsLstat(r) => vec![(&r.path, Use::ReadLink)],
        work::Kind::FsList(r) => vec![(&r.path, Use::Read)],
        work::Kind::FsRead(r) => vec![(&r.path, Use::Read)],
        work::Kind::FsReadlink(r) => vec![(&r.path, Use::ReadLink)],
        work::Kind::FsGlob(r) => vec![(&r.root, Use::Read)],
        work::Kind::FsGrep(r) => vec![(&r.root, Use::Read)],
        work::Kind::FsWatch(r) => vec![(&r.path, Use::Read)],
        work::Kind::FsWrite(r) => vec![(&r.path, Use::Write)],
        work::Kind::FsPwrite(r) => vec![(&r.path, Use::Write)],
        work::Kind::FsMkdir(r) => vec![(&r.path, Use::WriteEntry)],
        work::Kind::FsRemove(r) => vec![(&r.path, Use::WriteEntry)],
        work::Kind::FsRename(r) => vec![(&r.from, Use::WriteEntry), (&r.to, Use::WriteEntry)],
        work::Kind::FsSymlink(r) => vec![(&r.path, Use::WriteEntry)],
        work::Kind::FsSetattr(r) => vec![(&r.path, Use::Write)],
        _ => Vec::new(),
    }
}

/// `path` as the operation will meet it on this node: symlinks resolved (all but a final one
/// for an entry use), a missing tail kept as written. `None` when the node's policy refuses it
/// anyway; the operation then answers that refusal itself.
fn resolve(policy: &PathPolicy, path: &str, follow: bool) -> Option<PathBuf> {
    let path = Path::new(path);
    if follow {
        return policy.resolve_for_write(path).ok();
    }
    let name = path.file_name()?;
    Some(policy.resolve_for_write(path.parent()?).ok()?.join(name))
}

/// The refusal of file work that reaches outside its scope, before it runs; `None` when every
/// path it names is in scope.
pub(super) fn check(scope: &Scope, policy: &PathPolicy, kind: &work::Kind) -> Option<wire::Output> {
    for (path, how) in paths(kind) {
        let (follow, write) = match how {
            Use::Read => (true, false),
            Use::ReadLink => (false, false),
            Use::Write => (true, true),
            Use::WriteEntry => (false, true),
        };
        let Some(resolved) = resolve(policy, path, follow) else { continue };
        let allowed = if write { scope.can_write(&resolved) } else { scope.can_read(&resolved) };
        if !allowed {
            let verb = if write { "change" } else { "read" };
            return Some(wire::refused_errno(
                RefusalCode::ForbiddenPath,
                format!("{path} is outside what the work's sandbox lets it {verb}"),
                Some("EACCES"),
            ));
        }
    }
    None
}

/// Leaves out of a listing, glob or grep answer what the scope does not let the work read.
pub(super) fn filter(scope: &Scope, mut answer: wire::Output) -> wire::Output {
    let readable = |path: &str| scope.can_read(Path::new(path));
    match answer.kind.as_mut() {
        Some(output::Kind::DirListing(listing)) => {
            let dir = PathBuf::from(&listing.path);
            listing.entries.retain(|e| readable(&dir.join(&e.name).to_string_lossy()));
        }
        Some(output::Kind::GlobMatches(found)) => found.paths.retain(|p| readable(p)),
        Some(output::Kind::GrepMatches(found)) => found.matches.retain(|m| readable(&m.path)),
        _ => {}
    }
    answer
}

/// The scope of `context`'s sandbox on this node, or the refusal of a malformed one.
pub(super) fn scope(context: Option<&wire::WorkContext>) -> Result<Option<Scope>, Box<wire::Output>> {
    match context.and_then(|c| c.scope.as_ref()) {
        Some(wire) => Ok(Some(sandbox(wire)?.scope())),
        None => Ok(None),
    }
}
