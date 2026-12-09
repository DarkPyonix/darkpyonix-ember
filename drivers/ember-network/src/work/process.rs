//! The server's hook on the work that starts a process on a node.
//!
//! A [`super::client::WorkClient`] that carries a [`ProcessHook`] offers it every `ExecStart` and
//! `TermCreate` it sends, with the work's fresh id and whom the work serves, and sends the work
//! with the [`ServerClis`] the hook answers. The hook is told once when that process has ended:
//! for an exec when its events end (the exit, an error, the end of the stream, or the handle
//! dropped), for a terminal when the node reports that it exited. The trait lives in the network
//! driver so the driver never names the server that implements it.

use std::sync::Arc;

use super::ServerClis;

/// The process work a [`ProcessHook`] is offered.
#[derive(Clone, Copy, Debug)]
pub struct ProcessWork<'a> {
    /// The fresh work id the work is sent with.
    pub work_id: &'a [u8],
    /// The Ember session the work serves; empty when it serves none.
    pub session: &'a str,
    /// The project a terminal of no session serves (`TermCreate.project`); `None` for an exec.
    pub project: Option<&'a str>,
    /// The terminal's folder (`TermCreate.cwd`), the project folder of a terminal of no session;
    /// empty for an exec.
    pub cwd: &'a str,
}

/// What the server adds to the work that starts a process, and hears when that process ends.
pub trait ProcessHook: Send + Sync {
    /// The `server_clis` to send with `work`, or `None` for none.
    fn offer(&self, work: &ProcessWork<'_>) -> Option<ServerClis>;
    /// The process of the work `work_id` has ended.
    fn ended(&self, work_id: &[u8]);
}

/// Tells a hook, once, that the process of one unit of work ended: when it is dropped.
pub struct ProcessEnd {
    hook: Option<Arc<dyn ProcessHook>>,
    work_id: Vec<u8>,
}

impl ProcessEnd {
    /// Tells `hook` about `work_id` when dropped.
    pub fn new(hook: Arc<dyn ProcessHook>, work_id: Vec<u8>) -> Self {
        Self { hook: Some(hook), work_id }
    }

    /// Tells no one.
    pub fn none() -> Self {
        Self { hook: None, work_id: Vec::new() }
    }

    /// Whether a hook is told when this is dropped.
    pub fn is_armed(&self) -> bool {
        self.hook.is_some()
    }
}

impl Drop for ProcessEnd {
    fn drop(&mut self) {
        if let Some(hook) = self.hook.take() {
            hook.ended(&self.work_id);
        }
    }
}

impl std::fmt::Debug for ProcessEnd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessEnd").field("armed", &self.is_armed()).finish()
    }
}
