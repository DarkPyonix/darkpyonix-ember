//! Terminal work (SPEC `FR-X9b`): the persistent sessions of the node (`FR-P*`), one call per
//! kind, and a live handle for an attach.

use std::sync::Arc;
use std::time::Duration;

use super::{done, unexpected, Receiving, Result, Sending, WorkClient, WorkError};
use crate::transport::Connection;
use crate::work::{self as wire, input, node_event, output, term_event, term_input, work, RefusalCode};

/// How long a client waits before it follows a terminal again after its node could not be
/// reached.
const FOLLOW_RETRY: Duration = Duration::from_secs(10);

impl WorkClient {
    /// Starts a session, or returns the running one whose key `create.key` names.
    ///
    /// With a process hook, the terminal goes out with the `server_clis` the hook offers
    /// for its session (`create.session`, else the session this client serves) or, with none, its
    /// project; the hook hears that it ended when the node reports the terminal's exit. A running
    /// session returned for its key started no process, so the hook hears that at once.
    pub async fn term_create(&self, mut create: wire::TermCreate) -> Result<wire::TermCreated> {
        let context = self.context();
        let session = create.session.clone().filter(|session| !session.is_empty()).unwrap_or_else(|| self.session.clone());
        let (project, cwd) = (create.project.clone(), create.cwd.clone());
        let ending = self.offer_process(&context, &session, project.as_deref(), &cwd, &mut create.server_clis);
        let created = match self.start_in(context, work::Kind::TermCreate(create)).await?.read().await? {
            output::Kind::TermCreated(created) => created,
            other => return Err(unexpected("a created terminal", other)),
        };
        if let (true, true, Some(term)) = (ending.is_armed(), created.created, created.term.as_ref()) {
            let (client, id) = (self.clone(), term.id.clone());
            tokio::spawn(async move {
                client.term_ended(&id).await;
                drop(ending);
            });
        }
        Ok(created)
    }

    /// Returns once the node's terminal `id` is no longer running: its exit is in the node's
    /// event log, or the node lists it as finished or no longer knows it. A node that
    /// cannot be reached is followed again after [`FOLLOW_RETRY`]; one that refuses this server
    /// ends the wait, as nothing more can be learnt from it.
    async fn term_ended(&self, id: &str) {
        loop {
            if let Ok(mut events) = self.node_events(None, 0).await {
                // Asked after subscribing, so an exit before the subscription is not missed.
                if self.term_finished(id).await {
                    return;
                }
                loop {
                    match events.next().await {
                        Ok(Some(wire::NodeEvent { kind: Some(node_event::Kind::TermFinished(info)), .. })) if info.id == id => {
                            return
                        }
                        Ok(Some(_)) => continue,
                        Ok(None) | Err(_) => break,
                    }
                }
            }
            if self.term_finished(id).await {
                return;
            }
            tokio::time::sleep(FOLLOW_RETRY).await;
        }
    }

    /// Whether the node says terminal `id` is not running (or that it does not know it), or
    /// refuses this server.
    async fn term_finished(&self, id: &str) -> bool {
        match self.term_get(id).await {
            Ok(info) => info.state != wire::TermState::Running as i32,
            Err(WorkError::Unauthorized) => true,
            Err(error) => error.code() == Some(RefusalCode::NotFound),
        }
    }

    /// The sessions `list` selects, oldest first.
    pub async fn term_list(&self, list: wire::TermList) -> Result<Vec<wire::TermInfo>> {
        match self.unary(work::Kind::TermList(list)).await? {
            output::Kind::TermList(list) => Ok(list.terms),
            other => Err(unexpected("a terminal list", other)),
        }
    }

    /// One session.
    pub async fn term_get(&self, id: impl Into<String>) -> Result<wire::TermInfo> {
        match self.unary(work::Kind::TermGet(wire::TermGet { id: id.into() })).await? {
            output::Kind::Term(info) => Ok(info),
            other => Err(unexpected("a terminal", other)),
        }
    }

    /// The session's current screen, without attaching.
    pub async fn term_snapshot(&self, id: impl Into<String>) -> Result<wire::TermSnapshot> {
        match self.unary(work::Kind::TermSnapshot(wire::TermSnapshotGet { id: id.into() })).await? {
            output::Kind::TermSnapshot(snapshot) => Ok(snapshot),
            other => Err(unexpected("a terminal snapshot", other)),
        }
    }

    /// Takes (`take`) or releases control for the attached client `client`.
    pub async fn term_control(&self, id: impl Into<String>, client: u64, take: bool) -> Result<()> {
        done(self.unary(work::Kind::TermControl(wire::TermControl { id: id.into(), client, take })).await?)
    }

    /// Signals the session; `None` is SIGHUP, escalating to SIGKILL after a grace period.
    pub async fn term_kill(&self, id: impl Into<String>, signal: Option<i32>) -> Result<()> {
        let kill = wire::TermKill { id: id.into(), signal: signal.unwrap_or(0) };
        done(self.unary(work::Kind::TermKill(kill)).await?)
    }

    /// Forgets a finished session; a running one is refused with `Conflict`.
    pub async fn term_remove(&self, id: impl Into<String>) -> Result<()> {
        done(self.unary(work::Kind::TermRemove(wire::TermRemove { id: id.into() })).await?)
    }

    /// Attaches to a session and returns the live attachment once the node reports it attached.
    /// An attach the node does not make (an unknown session, a refused hello) is
    /// [`WorkError::NotStarted`] with the node's message. Dropping the attachment detaches; it
    /// never ends the session.
    pub async fn term_attach(&self, attach: wire::TermAttach) -> Result<TermAttachment> {
        let mut stream = self.start(work::Kind::TermAttach(attach)).await?;
        let attached = match stream.read().await? {
            output::Kind::TermEvent(wire::TermEvent { kind: Some(term_event::Kind::Attached(attached)) }) => attached,
            output::Kind::TermEvent(wire::TermEvent { kind: Some(term_event::Kind::Error(message)) }) => {
                return Err(WorkError::NotStarted(message))
            }
            other => return Err(unexpected("the terminal to attach", other)),
        };
        let super::WorkStream { conn, sending, receiving } = stream;
        let sender = TermSender { inner: Arc::new(tokio::sync::Mutex::new(sending)), _conn: conn.clone() };
        let events = TermEvents { receiving, done: false, _conn: conn };
        Ok(TermAttachment { attached, sender, events })
    }
}

/// A live attach to a session ([`WorkClient::term_attach`]). Use [`TermAttachment::into_split`]
/// to send and receive from separate tasks.
pub struct TermAttachment {
    attached: wire::TermAttached,
    sender: TermSender,
    events: TermEvents,
}

impl TermAttachment {
    /// The node's first event: this client's id, the session as of the attach and the epoch its
    /// output offsets count in.
    pub fn attached(&self) -> &wire::TermAttached {
        &self.attached
    }

    /// This client's id within the session.
    pub fn client(&self) -> u64 {
        self.attached.client
    }

    /// The input half.
    pub fn sender(&self) -> &TermSender {
        &self.sender
    }

    /// The next event; see [`TermEvents::recv`].
    pub async fn recv(&mut self) -> Result<Option<term_event::Kind>> {
        self.events.recv().await
    }

    pub fn into_split(self) -> (wire::TermAttached, TermSender, TermEvents) {
        (self.attached, self.sender, self.events)
    }
}

/// The input half of an attach. Cheap to clone; clones send on the same stream, one frame at a
/// time.
#[derive(Clone)]
pub struct TermSender {
    inner: Arc<tokio::sync::Mutex<Sending>>,
    _conn: Option<Connection>,
}

impl TermSender {
    /// Sends one terminal input.
    pub async fn send(&self, kind: term_input::Kind) -> Result<()> {
        let input = wire::Input { kind: Some(input::Kind::Term(wire::TermInput { kind: Some(kind) })) };
        self.inner.lock().await.send(input).await
    }

    /// Types `data` into the session, cut into chunks of [`wire::MAX_CHUNK`] on a framed stream.
    pub async fn input(&self, data: &[u8]) -> Result<()> {
        if matches!(&*self.inner.lock().await, Sending::InProcess(_)) {
            // In process nothing is framed, so the bytes go as one value.
            return self.send(term_input::Kind::Input(data.to_vec())).await;
        }
        for chunk in wire::chunks(data) {
            self.send(term_input::Kind::Input(chunk.to_vec())).await?;
        }
        Ok(())
    }

    /// Detaches; the session keeps running.
    pub async fn detach(&self) -> Result<()> {
        self.send(term_input::Kind::Detach(wire::Empty {})).await
    }
}

/// The event half of an attach.
pub struct TermEvents {
    receiving: Receiving,
    done: bool,
    _conn: Option<Connection>,
}

impl TermEvents {
    /// The next event, in the order the node sent it; the exit or an error is last. `None` after
    /// the last event, or when the node ended the stream (after a detach). A refusal is an error.
    pub async fn recv(&mut self) -> Result<Option<term_event::Kind>> {
        if self.done {
            return Ok(None);
        }
        let kind = match self.receiving.next().await {
            Ok(Some(output::Kind::TermEvent(wire::TermEvent { kind: Some(kind) }))) => kind,
            Ok(Some(other)) => {
                self.done = true;
                return Err(unexpected("a terminal event", other));
            }
            Ok(None) => {
                self.done = true;
                return Ok(None);
            }
            Err(error) => {
                self.done = true;
                return Err(error);
            }
        };
        if matches!(kind, term_event::Kind::Exit(_) | term_event::Kind::Error(_)) {
            self.done = true;
        }
        Ok(Some(kind))
    }
}
