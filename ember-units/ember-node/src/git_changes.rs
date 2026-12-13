//! A session folder's commit and its changes since a given commit (SPEC FR-L18.14).
//!
//! `head` answers the commit checked out in the folder, which the server stores as the session's
//! start commit. `numstat` lists the work tree's changes against that commit (staged, unstaged
//! and the agent's own commits) with line counts, untracked files included.
use std::collections::HashSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::git_commit::{check_sha, parse_name_status, parse_numstat, GitCommitFileStatus};
use super::{open, run, run_ok, GitError, GitRepoRequest};
use crate::policy::PathPolicy;

/// An untracked file larger than this is listed without counts, like a binary file.
pub const MAX_COUNTED_BYTES: u64 = 4 * 1024 * 1024;
/// Bytes read to tell a binary file (a NUL byte) from text, as git does.
const BINARY_PROBE: usize = 8000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GitHead {
    /// The full commit id, `None` in a repository with no commit yet.
    pub sha: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GitNumstatRequest {
    pub repo: String,
    pub base: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GitChangeStatus { Added, Modified, Deleted, Renamed, Untracked, Conflicted }

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GitChange {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: GitChangeStatus,
    /// Absent for a binary file (numstat `-`) or an untracked file too large to count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additions: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GitNumstat {
    pub base: String,
    pub files: Vec<GitChange>,
    pub additions: u64,
    pub deletions: u64,
}

pub async fn head(policy: &PathPolicy, r: &GitRepoRequest) -> Result<GitHead, GitError> {
    let dir = open(policy, &r.repo).await?;
    let o = run(&dir, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"], None).await?;
    let sha = o.stdout.trim();
    Ok(GitHead { sha: (o.code == 0 && sha.len() >= 40).then(|| sha.to_owned()) })
}

pub async fn numstat(policy: &PathPolicy, r: &GitNumstatRequest) -> Result<GitNumstat, GitError> {
    let dir = open(policy, &r.repo).await?;
    let base = check_sha(&r.base)?;
    let spec = format!("{base}^{{commit}}");
    let found = run(&dir, &["rev-parse", "--verify", "--quiet", &spec], None).await?;
    let base = found.stdout.trim().to_owned();
    if found.code != 0 || base.len() < 40 {
        return Err(GitError::NotFound("세션 시작 시점의 커밋을 찾을 수 없습니다.".into()));
    }
    let names = run_ok(&dir, &["diff", "--name-status", "-M", "-z", &base, "--"], None).await?;
    let stats = run_ok(&dir, &["diff", "--numstat", "-M", "-z", &base, "--"], None).await?;
    let unmerged = run_ok(&dir, &["diff", "--name-only", "--diff-filter=U", "-z"], None).await?;
    let untracked = run_ok(&dir, &["ls-files", "--others", "--exclude-standard", "-z"], None).await?;
    let conflicted: HashSet<&str> = unmerged.stdout.split('\0').filter(|p| !p.is_empty()).collect();
    let stats = parse_numstat(&stats.stdout)?;
    let mut files: Vec<GitChange> = parse_name_status(&names.stdout)?
        .into_iter()
        .map(|n| {
            let stat = stats.iter().find(|s| s.path == n.path);
            let counted = stat.filter(|s| !s.binary);
            let status = if conflicted.contains(n.path.as_str()) {
                GitChangeStatus::Conflicted
            } else {
                match n.status {
                    GitCommitFileStatus::Added | GitCommitFileStatus::Copied => GitChangeStatus::Added,
                    GitCommitFileStatus::Deleted => GitChangeStatus::Deleted,
                    GitCommitFileStatus::Renamed => GitChangeStatus::Renamed,
                    GitCommitFileStatus::Modified | GitCommitFileStatus::TypeChanged => GitChangeStatus::Modified,
                }
            };
            GitChange {
                additions: counted.map(|s| s.additions),
                deletions: counted.map(|s| s.deletions),
                path: n.path,
                old_path: n.old_path,
                status,
            }
        })
        .collect();
    for path in untracked.stdout.split('\0').filter(|p| !p.is_empty()) {
        let additions = count_lines(&dir.join(path));
        files.push(GitChange {
            path: path.to_owned(),
            old_path: None,
            status: GitChangeStatus::Untracked,
            additions,
            deletions: additions.map(|_| 0),
        });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let additions = files.iter().filter_map(|f| f.additions).sum();
    let deletions = files.iter().filter_map(|f| f.deletions).sum();
    Ok(GitNumstat { base, files, additions, deletions })
}

/// The lines of an untracked text file, as numstat would count them; `None` for a binary file,
/// one larger than [`MAX_COUNTED_BYTES`] or one that cannot be read.
fn count_lines(path: &Path) -> Option<u64> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_COUNTED_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    lines_of(&bytes)
}

/// Lines of `bytes` (a last line without a newline counts); `None` when it holds a NUL byte in
/// its first [`BINARY_PROBE`] bytes.
pub fn lines_of(bytes: &[u8]) -> Option<u64> {
    if bytes[..bytes.len().min(BINARY_PROBE)].contains(&0) {
        return None;
    }
    let newlines = bytes.iter().filter(|b| **b == b'\n').count() as u64;
    Some(newlines + u64::from(bytes.last().is_some_and(|b| *b != b'\n')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_g4_numstat_counts_untracked_lines_like_git() {
        assert_eq!(lines_of(b""), Some(0));
        assert_eq!(lines_of(b"a\nb\n"), Some(2));
        assert_eq!(lines_of(b"a\nb"), Some(2));
        assert_eq!(lines_of(b"a\0b\n"), None);
    }
}
