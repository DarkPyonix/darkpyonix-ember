//! Look up a registered tool in the environment of the terminal running node work.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResolutionSource {
    Override,
    Path,
}

#[derive(Debug, Eq, PartialEq)]
pub struct ResolvedCli {
    pub path: PathBuf,
    pub source: ResolutionSource,
}

#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub enum CliLookupError {
    #[error("a registered CLI command must be an executable name")]
    InvalidCommand,
    #[error("a registered CLI override must name a node environment variable")]
    InvalidOverrideVariable,
    #[error("{command} is not installed in the node terminal environment")]
    NotFound { command: String },
}

/// Resolve a command name from the server's registry. Only the receiving node's terminal
/// environment supplies the override value and search path.
pub fn resolve_registered_cli(
    command: &str,
    override_variable: Option<&str>,
) -> Result<ResolvedCli, CliLookupError> {
    if override_variable.is_some_and(|key| key.is_empty() || key.contains(['=', '\0'])) {
        return Err(CliLookupError::InvalidOverrideVariable);
    }
    let configured = override_variable.and_then(|key| std::env::var_os(key));
    let path = std::env::var_os("PATH");
    resolve(command, configured.as_deref(), path.as_deref())
}

fn resolve(
    command: &str,
    configured: Option<&OsStr>,
    path: Option<&OsStr>,
) -> Result<ResolvedCli, CliLookupError> {
    if !bare_name(Path::new(command)) {
        return Err(CliLookupError::InvalidCommand);
    }

    if let Some(override_path) = configured.and_then(|value| {
        let candidate = Path::new(value);
        if candidate.is_absolute() {
            executable_candidate(candidate)
        } else if bare_name(candidate) {
            find_on_path(candidate, path?).and_then(|candidate| std::path::absolute(candidate).ok())
        } else {
            None
        }
    }) {
        return Ok(ResolvedCli {
            path: override_path,
            source: ResolutionSource::Override,
        });
    }

    path.and_then(|path| find_on_path(Path::new(command), path))
        .and_then(|candidate| std::path::absolute(candidate).ok())
        .map(|path| ResolvedCli {
            path,
            source: ResolutionSource::Path,
        })
        .ok_or_else(|| CliLookupError::NotFound {
            command: command.into(),
        })
}

fn bare_name(path: &Path) -> bool {
    let mut parts = path.components();
    matches!(parts.next(), Some(Component::Normal(name)) if name == path.as_os_str())
        && parts.next().is_none()
}

pub(crate) fn find_on_path(name: &Path, path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path).find_map(|directory| executable_candidate(&directory.join(name)))
}

fn executable_candidate(candidate: &Path) -> Option<PathBuf> {
    if is_executable(candidate) {
        return Some(candidate.to_path_buf());
    }
    #[cfg(windows)]
    for suffix in [".exe", ".cmd", ".bat", ".com"] {
        let mut with_suffix = candidate.as_os_str().to_os_string();
        with_suffix.push(suffix);
        if is_executable(Path::new(&with_suffix)) {
            return Some(with_suffix.into());
        }
    }
    None
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

#[cfg(test)]
mod tests;
