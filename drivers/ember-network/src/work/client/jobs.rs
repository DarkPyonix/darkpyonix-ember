//! Job and event work (SPEC `FR-X9m`): the node's background jobs and its event log.

use super::{done, unexpected, Result, WorkClient, WorkStream};
use crate::work::{self as wire, input, output, work};

impl WorkClient {
    /// Starts a background job on the node. The job belongs to the node and keeps running when
    /// this call's stream ends.
    pub async fn job_start(&self, start: wire::JobStart) -> Result<wire::JobInfo> {
        match self.unary(work::Kind::JobStart(start)).await? {
            output::Kind::Job(job) => Ok(job),
            other => Err(unexpected("a job", other)),
        }
    }

    /// The node's jobs, oldest first.
    pub async fn jobs(&self) -> Result<Vec<wire::JobInfo>> {
        match self.unary(work::Kind::JobList(wire::Empty {})).await? {
            output::Kind::JobList(list) => Ok(list.jobs),
            other => Err(unexpected("a job list", other)),
        }
    }

    /// One job, with at most `tail` bytes of its output tail (the whole kept tail for `None`).
    pub async fn job(&self, id: impl Into<String>, tail: Option<u64>) -> Result<wire::JobDetail> {
        match self.unary(work::Kind::JobGet(wire::JobGet { id: id.into(), tail })).await? {
            output::Kind::JobDetail(detail) => Ok(detail),
            other => Err(unexpected("a job detail", other)),
        }
    }

    /// Signals a job's process group; 0 is SIGTERM.
    pub async fn job_kill(&self, id: impl Into<String>, signal: i32) -> Result<()> {
        done(self.unary(work::Kind::JobKill(wire::JobKill { id: id.into(), signal })).await?)
    }

    /// Forgets a finished job.
    pub async fn job_remove(&self, id: impl Into<String>) -> Result<()> {
        done(self.unary(work::Kind::JobRemove(wire::JobRemove { id: id.into() })).await?)
    }

    /// Follows the node's event log from the events with a `seq` greater than `after` (0 for
    /// every event the node still holds). `boot_id` names the node run `after` counts in; when the
    /// node runs under another one, it restarted and the stream starts at its first held event.
    /// The subscription ends on [`NodeEventStream::cancel`] or when the stream is dropped.
    pub async fn node_events(&self, boot_id: Option<&str>, after: u64) -> Result<NodeEventStream> {
        let request = wire::NodeEvents { after, boot_id: boot_id.map(str::to_owned) };
        let stream = self.start(work::Kind::NodeEvents(request)).await?;
        Ok(NodeEventStream { stream })
    }
}

/// The node's event log as it grows ([`WorkClient::node_events`]). Dropping it ends the
/// subscription.
pub struct NodeEventStream {
    stream: WorkStream,
}

impl NodeEventStream {
    /// The next event. `None` when the node ended the stream: this subscriber fell behind the
    /// node's history, and subscribes again from the last `seq` it received. Not cancel safe: a
    /// stream whose `next` was dropped mid-frame is only good for [`NodeEventStream::cancel`].
    pub async fn next(&mut self) -> Result<Option<wire::NodeEvent>> {
        match self.stream.receiving.next().await? {
            None => Ok(None),
            Some(output::Kind::NodeEvent(event)) => Ok(Some(event)),
            Some(other) => Err(unexpected("a node event", other)),
        }
    }

    /// Ends the subscription on the node.
    pub async fn cancel(mut self) -> Result<()> {
        self.stream.sending.send(wire::Input { kind: Some(input::Kind::Cancel(wire::Cancel {})) }).await
    }
}
