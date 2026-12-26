use ember_network::work::{
    git, git_reply, Done, GitFailure, GitFailureCode, GitObject, GitOperation, GitReply, GitStart,
};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;

use self::ops::{
    git_commit, git_merge,
    git_stash::{self, GitStashIndexRequest, GitStashOperation, GitStashPushRequest},
};
use crate::api::Node;
use crate::policy::PolicyError;
use crate::git::{self as ops, *};
use crate::git_conflict::{self, GitConflictRequest, GitResolveRequest};

pub(super) async fn dispatch(node: &Node, start: GitStart, args: GitObject) -> GitReply {
    let result = run(node, start, args)
        .await
        .unwrap_or_else(git_reply::Result::Failure);
    GitReply {
        result: Some(result),
    }
}

fn failure(code: GitFailureCode, message: impl Into<String>) -> GitFailure {
    GitFailure {
        code: code as i32,
        message: message.into(),
    }
}

/// A path the policy refused: outside the roots is `FORBIDDEN_PATH`, a missing path `NOT_FOUND`,
/// a malformed one (relative, a NUL byte, a trailing slash after a file, too long, a loop) the
/// caller's `BAD_REQUEST`, anything else `INTERNAL`.
fn policy_failure(e: PolicyError) -> GitFailure {
    use GitFailureCode as Code;
    let code = match &e {
        PolicyError::NotAbsolute(_) => Code::BadRequest,
        PolicyError::Outside(_) => Code::ForbiddenPath,
        PolicyError::Io(_, io) if io.kind() == std::io::ErrorKind::NotFound => Code::NotFound,
        PolicyError::Io(_, io) if io.kind() == std::io::ErrorKind::InvalidInput => Code::BadRequest,
        // Linux canonicalize answers ENOTDIR for a trailing slash after a file (macOS drops the
        // slash); like ENAMETOOLONG and ELOOP it is the caller's path, not the node's fault.
        PolicyError::Io(_, io)
            if matches!(ember_platform::fs::io_errno(io), Some("ENOTDIR" | "EINVAL" | "ENAMETOOLONG" | "ELOOP")) =>
        {
            Code::BadRequest
        }
        PolicyError::Io(..) => Code::Internal,
    };
    failure(code, e.to_string())
}

impl From<GitError> for GitFailure {
    fn from(error: GitError) -> Self {
        use GitFailureCode as Code;
        match error {
            GitError::Policy(e) => policy_failure(e),
            GitError::NotARepo(m) => failure(Code::NotARepo, m),
            GitError::NotFound(m) => failure(Code::NotFound, m),
            GitError::Bad(m) => failure(Code::BadRequest, m),
            GitError::Conflict(m) => failure(Code::Conflict, m),
            GitError::Internal(m) => failure(Code::Internal, m),
            GitError::Timeout(m) => failure(Code::Timeout, m),
            GitError::TooLarge(m) => failure(Code::TooLarge, m),
        }
    }
}

fn arguments<T: DeserializeOwned>(body: Value) -> Result<T, GitFailure> {
    serde_json::from_value(body)
        .map_err(|e| failure(GitFailureCode::InvalidArguments, e.to_string()))
}

fn value<T: Serialize>(data: T) -> Result<git_reply::Result, GitFailure> {
    let value =
        serde_json::to_value(data).map_err(|e| failure(GitFailureCode::Internal, e.to_string()))?;
    Ok(git_reply::Result::Value(git::from_json(value)))
}

async fn run(
    node: &Node,
    start: GitStart,
    args: GitObject,
) -> Result<git_reply::Result, GitFailure> {
    let mut query = git::into_object(args)
        .map_err(|e| failure(GitFailureCode::InvalidArguments, e.to_string()))?;
    query.insert("repo".into(), Value::String(start.repo));
    let body = Value::Object(query);
    let invalid = || failure(GitFailureCode::BadRequest, "unknown Git operation");
    match GitOperation::try_from(start.operation).map_err(|_| invalid())? {
        GitOperation::Unspecified => Err(invalid()),
        GitOperation::Status => {
            let r: GitRepoRequest = arguments(body)?;
            value(ops::status(node.policy(), &r).await?)
        }
        GitOperation::Toplevel => {
            let r: GitRepoRequest = arguments(body)?;
            value(ops::toplevel(node.policy(), &r).await?)
        }
        GitOperation::Diff => {
            let r: GitDiffRequest = arguments(body)?;
            value(ops::diff(node.policy(), &r).await?)
        }
        GitOperation::Stage => {
            let r: GitPathsRequest = arguments(body)?;
            let _guard = node.write_lock().lock().await;
            ops::stage(node.policy(), &r).await?;
            Ok(git_reply::Result::Done(Done {}))
        }
        GitOperation::Unstage => {
            let r: GitPathsRequest = arguments(body)?;
            let _guard = node.write_lock().lock().await;
            ops::unstage(node.policy(), &r).await?;
            Ok(git_reply::Result::Done(Done {}))
        }
        GitOperation::Apply => {
            let r: GitApplyRequest = arguments(body)?;
            let _guard = node.write_lock().lock().await;
            ops::apply(node.policy(), &r).await?;
            Ok(git_reply::Result::Done(Done {}))
        }
        GitOperation::Commit => {
            let r: GitCommitRequest = arguments(body)?;
            let _guard = node.write_lock().lock().await;
            value(ops::commit(node.policy(), &r).await?)
        }
        GitOperation::Checkout => {
            let r: GitCheckoutRequest = arguments(body)?;
            let _guard = node.write_lock().lock().await;
            ops::checkout(node.policy(), &r).await?;
            Ok(git_reply::Result::Done(Done {}))
        }
        GitOperation::Branch => {
            let r: GitBranchRequest = arguments(body)?;
            let _guard = node.write_lock().lock().await;
            ops::branch(node.policy(), &r).await?;
            Ok(git_reply::Result::Done(Done {}))
        }
        GitOperation::Fetch => {
            let r: GitRemoteRequest = arguments(body)?;
            value(ops::fetch(node.policy(), &r).await?)
        }
        GitOperation::Pull => {
            let r: GitRemoteRequest = arguments(body)?;
            // The network fetch runs without the lock; only the local fast-forward takes it.
            let f = ops::pull_fetch(node.policy(), &r).await?;
            let _guard = node.write_lock().lock().await;
            let m = ops::pull_merge(
                node.policy(),
                &GitRepoRequest {
                    repo: r.repo.clone(),
                },
            )
            .await?;
            let output = [f.output, m.output]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            value(GitOutput { output })
        }
        GitOperation::Push => {
            let r: GitRemoteRequest = arguments(body)?;
            value(ops::push(node.policy(), &r).await?)
        }
        GitOperation::Conflicts => {
            let r: GitRepoRequest = arguments(body)?;
            value(ops::conflicts(node.policy(), &r).await?)
        }
        GitOperation::Log => {
            let r: git_log::GitLogRequest = arguments(body)?;
            value(git_log::log(node.policy(), &r).await?)
        }
        GitOperation::Branches => {
            let r: GitRepoRequest = arguments(body)?;
            value(git_branches::list(node.policy(), &r).await?)
        }
        GitOperation::Prs => {
            let r: git_prs::GitPrsRequest = arguments(body)?;
            value(git_prs::list(node.policy(), &r).await?)
        }
        GitOperation::Pr => {
            let r: git_prs::GitPrRef = arguments(body)?;
            value(git_prs::detail(node.policy(), &r).await?)
        }
        GitOperation::PrReview => {
            let r: git_prs::GitPrReviewRequest = arguments(body)?;
            value(git_prs::review(node.policy(), &r).await?)
        }
        GitOperation::PrMerge => {
            let r: git_prs::GitPrMergeRequest = arguments(body)?;
            value(git_prs::merge(node.policy(), &r).await?)
        }
        GitOperation::PrCreate => {
            let r: git_prs::GitPrCreateRequest = arguments(body)?;
            value(git_prs::create(node.policy(), &r).await?)
        }
        GitOperation::CommitShow => {
            let r: git_commit::GitCommitShowRequest = arguments(body)?;
            value(git_commit::show(node.policy(), &r).await?)
        }
        GitOperation::Revert => {
            let r: git_commit::GitCommitActionRequest = arguments(body)?;
            let _guard = node.write_lock().lock().await;
            value(git_commit::revert(node.policy(), &r).await?)
        }
        GitOperation::CherryPick => {
            let r: git_commit::GitCommitActionRequest = arguments(body)?;
            let _guard = node.write_lock().lock().await;
            value(git_commit::cherry_pick(node.policy(), &r).await?)
        }
        GitOperation::Merge => {
            let r: GitRepoRequest = arguments(body)?;
            value(git_merge::state(node.policy(), &r).await?)
        }
        GitOperation::MergeAbort => {
            let r: git_merge::GitMergeActionRequest = arguments(body)?;
            let _guard = node.write_lock().lock().await;
            value(git_merge::abort(node.policy(), &r).await?)
        }
        GitOperation::MergeCommit => {
            let r: git_merge::GitMergeActionRequest = arguments(body)?;
            let _guard = node.write_lock().lock().await;
            value(git_merge::commit(node.policy(), &r).await?)
        }
        GitOperation::StashList => {
            let r: GitRepoRequest = arguments(body)?;
            value(git_stash::list(node.policy(), &r).await?)
        }
        GitOperation::StashPush => {
            let r: GitStashPushRequest = arguments(body)?;
            let _guard = node.write_lock().lock().await;
            git_stash::push(node.policy(), &r).await?;
            Ok(git_reply::Result::Done(Done {}))
        }
        GitOperation::StashApply => {
            let r: GitStashIndexRequest = arguments(body)?;
            let _guard = node.write_lock().lock().await;
            git_stash::change(node.policy(), &r, GitStashOperation::Apply).await?;
            Ok(git_reply::Result::Done(Done {}))
        }
        GitOperation::StashPop => {
            let r: GitStashIndexRequest = arguments(body)?;
            let _guard = node.write_lock().lock().await;
            git_stash::change(node.policy(), &r, GitStashOperation::Pop).await?;
            Ok(git_reply::Result::Done(Done {}))
        }
        GitOperation::StashDrop => {
            let r: GitStashIndexRequest = arguments(body)?;
            let _guard = node.write_lock().lock().await;
            git_stash::change(node.policy(), &r, GitStashOperation::Drop).await?;
            Ok(git_reply::Result::Done(Done {}))
        }
        GitOperation::Conflict => {
            let r: GitConflictRequest = arguments(body)?;
            value(git_conflict::conflict(node.policy(), &r).await?)
        }
        GitOperation::Resolve => {
            let r: GitResolveRequest = arguments(body)?;
            let _guard = node.write_lock().lock().await;
            git_conflict::resolve(node.policy(), &r).await?;
            Ok(git_reply::Result::Done(Done {}))
        }
        GitOperation::Blame => {
            let r: git_blame::GitBlameRequest = arguments(body)?;
            value(git_blame::blame(node.policy(), &r).await?)
        }
        GitOperation::Head => {
            let r: GitRepoRequest = arguments(body)?;
            value(git_changes::head(node.policy(), &r).await?)
        }
        GitOperation::Numstat => {
            let r: git_changes::GitNumstatRequest = arguments(body)?;
            value(git_changes::numstat(node.policy(), &r).await?)
        }
        GitOperation::Github => {
            let r: git_github::GitGithubRequest = arguments(body)?;
            value(git_github::summarize(node.policy(), &r).await?)
        }
    }
}
