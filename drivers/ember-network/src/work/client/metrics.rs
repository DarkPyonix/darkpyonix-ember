//! Metrics work (SPEC `FR-X7`): one sample of the node's computer.

use super::{unexpected, Result, WorkClient};
use crate::node_proto::MetricsSample;
use crate::work::{self as wire, output, work};

impl WorkClient {
    /// One sample of the node's computer with at most `top` processes (the node's default for
    /// `None`; the node lists at most 200). `sessions` is empty: the node does not know them.
    pub async fn metrics(&self, top: Option<u32>) -> Result<MetricsSample> {
        match self.unary(work::Kind::Metrics(wire::MetricsGet { top })).await? {
            output::Kind::Metrics(sample) => Ok(wire::metrics::decode(sample)),
            other => Err(unexpected("a metrics sample", other)),
        }
    }
}
