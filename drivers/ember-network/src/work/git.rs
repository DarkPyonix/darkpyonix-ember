//! Git work payloads and the public API's lossless value conversion.

use prost::Message;
use serde_json::{Map, Number, Value};

use super::client::WorkError;
use super::{git_reply, git_value, Empty, GitFailureCode, GitList, GitObject, GitReply, GitValue};

pub use super::GitOperation;

pub const MAX_REQUEST: usize = 8 * 1024 * 1024;
pub const MAX_REPLY: usize = 64 * 1024 * 1024;

pub const OPERATIONS: &[(&str, GitOperation)] = &[
    ("status", GitOperation::Status),
    ("toplevel", GitOperation::Toplevel),
    ("diff", GitOperation::Diff),
    ("stage", GitOperation::Stage),
    ("unstage", GitOperation::Unstage),
    ("apply", GitOperation::Apply),
    ("commit", GitOperation::Commit),
    ("checkout", GitOperation::Checkout),
    ("branch", GitOperation::Branch),
    ("fetch", GitOperation::Fetch),
    ("pull", GitOperation::Pull),
    ("push", GitOperation::Push),
    ("conflicts", GitOperation::Conflicts),
    ("log", GitOperation::Log),
    ("branches", GitOperation::Branches),
    ("prs", GitOperation::Prs),
    ("pr", GitOperation::Pr),
    ("pr/review", GitOperation::PrReview),
    ("pr/merge", GitOperation::PrMerge),
    ("pr/create", GitOperation::PrCreate),
    ("commit/show", GitOperation::CommitShow),
    ("revert", GitOperation::Revert),
    ("cherry-pick", GitOperation::CherryPick),
    ("merge", GitOperation::Merge),
    ("merge/abort", GitOperation::MergeAbort),
    ("merge/commit", GitOperation::MergeCommit),
    ("stash/list", GitOperation::StashList),
    ("stash/push", GitOperation::StashPush),
    ("stash/apply", GitOperation::StashApply),
    ("stash/pop", GitOperation::StashPop),
    ("stash/drop", GitOperation::StashDrop),
    ("conflict", GitOperation::Conflict),
    ("resolve", GitOperation::Resolve),
    ("blame", GitOperation::Blame),
    ("github", GitOperation::Github),
    ("head", GitOperation::Head),
    ("numstat", GitOperation::Numstat),
];

impl GitOperation {
    pub fn from_path(path: &str) -> Option<Self> {
        OPERATIONS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, op)| *op)
    }

    pub fn path(self) -> Option<&'static str> {
        OPERATIONS
            .iter()
            .find(|(_, op)| *op == self)
            .map(|(name, _)| *name)
    }
}

pub struct Request {
    pub operation: GitOperation,
    pub repo: String,
    pub arguments: GitObject,
}

impl Request {
    pub fn new(operation: GitOperation, repo: String, arguments: Value) -> Result<Self, WorkError> {
        let Value::Object(arguments) = arguments else {
            return Err(WorkError::Protocol(
                "Git arguments must be an object".into(),
            ));
        };
        Ok(Self {
            operation,
            repo,
            arguments: from_object(arguments),
        })
    }
}

pub fn from_json(value: Value) -> GitValue {
    use git_value::Kind;
    let kind = match value {
        Value::Null => Kind::Null(Empty {}),
        Value::Bool(value) => Kind::Boolean(value),
        Value::Number(value) => {
            if let Some(n) = value.as_u64() {
                Kind::Unsigned(n)
            } else if let Some(n) = value.as_i64() {
                Kind::Signed(n)
            } else {
                Kind::Real(
                    value
                        .as_f64()
                        .expect("a JSON number fits a protobuf numeric field"),
                )
            }
        }
        Value::String(value) => Kind::Text(value),
        Value::Array(values) => Kind::List(GitList {
            values: values.into_iter().map(from_json).collect(),
        }),
        Value::Object(value) => Kind::Object(from_object(value)),
    };
    GitValue { kind: Some(kind) }
}

fn from_object(value: Map<String, Value>) -> GitObject {
    GitObject {
        fields: value.into_iter().map(|(k, v)| (k, from_json(v))).collect(),
    }
}

pub fn into_object(value: GitObject) -> Result<Map<String, Value>, WorkError> {
    value
        .fields
        .into_iter()
        .map(|(k, v)| Ok((k, into_json(v)?)))
        .collect()
}

fn into_json(value: GitValue) -> Result<Value, WorkError> {
    use git_value::Kind;
    let kind = value
        .kind
        .ok_or_else(|| WorkError::Protocol("an empty Git value".into()))?;
    Ok(match kind {
        Kind::Null(_) => Value::Null,
        Kind::Boolean(value) => Value::Bool(value),
        Kind::Signed(value) => Value::from(value),
        Kind::Unsigned(value) => Value::from(value),
        Kind::Real(value) => Value::Number(
            Number::from_f64(value)
                .ok_or_else(|| WorkError::Protocol("a non-finite Git number".into()))?,
        ),
        Kind::Text(value) => Value::String(value),
        Kind::List(list) => Value::Array(
            list.values
                .into_iter()
                .map(into_json)
                .collect::<Result<_, _>>()?,
        ),
        Kind::Object(value) => Value::Object(into_object(value)?),
    })
}

pub fn response(reply: GitReply) -> Result<(u16, Value), WorkError> {
    match reply.result {
        Some(git_reply::Result::Value(value)) => Ok((200, into_json(value)?)),
        Some(git_reply::Result::Done(_)) => Ok((204, Value::Null)),
        Some(git_reply::Result::Failure(failure)) => {
            let (status, code) = match GitFailureCode::try_from(failure.code) {
                Ok(GitFailureCode::ForbiddenPath) => (403, "forbidden_path"),
                Ok(GitFailureCode::NotARepo) => (404, "not_a_repo"),
                Ok(GitFailureCode::NotFound) => (404, "not_found"),
                Ok(GitFailureCode::BadRequest) => (400, "bad_request"),
                Ok(GitFailureCode::Conflict) => (409, "conflict"),
                Ok(GitFailureCode::Internal) => (500, "internal"),
                Ok(GitFailureCode::Timeout) => (504, "timeout"),
                Ok(GitFailureCode::TooLarge) => (413, "too_large"),
                Ok(GitFailureCode::InvalidArguments) => (422, "invalid_arguments"),
                _ => return Err(WorkError::Protocol("an unknown Git failure code".into())),
            };
            Ok((
                status,
                serde_json::json!({ "code": code, "error": failure.message }),
            ))
        }
        None => Err(WorkError::Protocol("an empty Git reply".into())),
    }
}

/// Encoded protobuf payloads always end with a last chunk, including empty messages.
pub fn payload_chunks(bytes: &[u8]) -> impl Iterator<Item = super::GitChunk> + '_ {
    let total = bytes.len().div_ceil(super::MAX_CHUNK).max(1);
    (0..total).map(move |i| super::GitChunk {
        data: bytes[i * super::MAX_CHUNK..bytes.len().min((i + 1) * super::MAX_CHUNK)].to_vec(),
        last: i + 1 == total,
    })
}

pub fn append_chunk(
    bytes: &mut Vec<u8>,
    chunk: super::GitChunk,
    limit: usize,
) -> Result<bool, WorkError> {
    if chunk.data.len() > super::MAX_CHUNK
        || bytes.len() + chunk.data.len() > limit
        || (!chunk.last && chunk.data.is_empty())
    {
        return Err(WorkError::Protocol(
            "invalid Git payload chunk or size".into(),
        ));
    }
    bytes.extend(chunk.data);
    Ok(chunk.last)
}

pub fn encode_reply(reply: GitReply) -> Vec<u8> {
    reply.encode_to_vec()
}

pub fn decode_arguments(payload: &[u8]) -> Result<GitObject, prost::DecodeError> {
    GitObject::decode(payload)
}
