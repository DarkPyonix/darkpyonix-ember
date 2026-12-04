//! Everything below the UI that the app owns: the tokio runtime, the [`Client`] (whose
//! [`crate::core::api::Api`] makes every server call), and the message outbox. Built once in
//! [`crate::app::launch`] before the window opens, then reachable from any component through
//! [`services`].
//!
//! Threads (dioxus-compose PR-3): the VirtualDom runs on the renderer's UI thread, which must
//! never do I/O. All network and file work runs on this runtime's worker threads. Results come
//! back to the UI in one of two ways, both the patterns dioxus-compose's samples use:
//!
//! - **Sync signals** (`use_signal_sync`) written from a worker: the write marks the reading
//!   scopes dirty and the host requests a frame (the chat sample's streaming reply). The
//!   [`crate::app::bridge`] does this for client state changes.
//! - **A UI task awaiting the worker** ([`run`]): `dioxus_core::spawn` on the UI thread awaits
//!   the tokio `JoinHandle` and applies the result there (the notepad sample's file worker).
//!   Used for user actions whose answer the UI shows (create session, open IDE, …).

use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};

use dioxus_compose::prelude::*;
use tokio::runtime::Runtime;

use crate::core::Client;

use crate::app::config::AppConfig;
use crate::app::model::Outbox;

pub struct Services {
    pub config: AppConfig,
    pub rt: Runtime,
    pub client: Client,
    /// Demo only (#199): `Some` when the app serves itself (no server). The one place the
    /// app decides between the demo source and the server.
    pub demo: Option<crate::app::demo::DemoSource>,
    pub outbox: Arc<Mutex<Outbox>>,
    /// Prefs as read from disk at start-up; the UI owns them from then on.
    pub initial_prefs: crate::app::prefs::Prefs,
    /// Shared UI and live state for `compose-rust` composables (#220).
    pub ui: crate::app::ui::coexist::SharedUi,
}

static SERVICES: OnceLock<Services> = OnceLock::new();

/// Install the services. Called once, before the window opens.
pub fn install(s: Services) -> &'static Services {
    if SERVICES.set(s).is_err() {
        panic!("ember-app services installed twice");
    }
    services()
}

pub fn services() -> &'static Services {
    SERVICES.get().expect("ember-app services are installed before the UI starts")
}

/// Returns `Some` when [`install`] has run, or `None` in isolated unit tests.
pub fn try_services() -> Option<&'static Services> {
    SERVICES.get()
}

impl Services {
    /// Fire-and-forget work on the runtime.
    pub fn spawn<F>(&self, f: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.rt.spawn(f);
    }

    /// Run `f` inside the runtime's context: needed by client calls that `tokio::spawn`
    /// internally (`Client::open_session` starts its lease renewal task).
    pub fn enter<R>(&self, f: impl FnOnce() -> R) -> R {
        let _guard = self.rt.enter();
        f()
    }

    /// Open a conversation in the client (load transcript, mark seen, renew lease).
    pub fn open_session(&self, id: &str) {
        if let Some(d) = &self.demo {
            d.open(&self.client, id);
            return;
        }
        self.enter(|| self.client.open_session(id));
    }

    pub fn close_session(&self, id: &str) {
        if self.demo.is_some() {
            self.client.apply(crate::core::Input::Closed(id.to_string()));
            return;
        }
        self.enter(|| self.client.close_session(id));
    }

    /// Send whatever the outbox releases for `id` now (FR-L6). Safe to call from any thread
    /// and as often as wanted: the outbox decides whether anything goes out.
    pub fn drive_outbox(&'static self, id: &str) {
        let (busy, last_seq) = self.client.read(|s| match s.session(id) {
            Some(v) => (crate::app::model::is_busy(v.status), v.record.last_seq),
            None => (false, 0),
        });
        let next = self.outbox.lock().unwrap().next(id, busy, last_seq);
        if next.is_some() {
            self.bump_outbox();
        }
        if let Some(text) = next {
            let sid = id.to_string();
            self.spawn(async move {
                let s = services();
                if let Some(d) = &s.demo {
                    d.send_message(&s.client, &sid, &text);
                    return;
                }
                if let Err(e) = s.client.send_message(&sid, &text).await {
                    tracing::warn!(session = %sid, "send failed: {e}");
                    s.outbox.lock().unwrap().failed(&sid, text, e.to_string());
                    s.bump_outbox();
                }
            });
        }
    }
}

impl Services {
    /// The admitted devices with their scope (FR-N8, #817): the server, or the demo list.
    pub async fn devices(&self) -> Result<Vec<crate::core::api::DeviceRecord>, crate::core::api::ApiError> {
        if self.demo.is_some() {
            return Ok(crate::app::ui::device_scope::demo_devices());
        }
        self.client.api().devices().await
    }

    /// Sets a device's scope (FR-N8, #817): on the server, or in the demo list.
    pub async fn set_device_scope(
        &self,
        peer_id: &str,
        scope: crate::core::api::DeviceScope,
    ) -> Result<crate::core::api::DeviceRecord, crate::core::api::ApiError> {
        if self.demo.is_some() {
            return crate::app::ui::device_scope::demo_set_scope(peer_id, scope)
                .ok_or_else(|| crate::core::api::ApiError::Decode(format!("unknown device {peer_id}")));
        }
        self.client.api().set_device_scope(peer_id, scope).await
    }

    /// What the server says this app is (`Api::whoami`, FR-N8a), asked once and cached. The
    /// demo is the local door. `None` when the call failed: no self row then.
    pub async fn whoami(&self) -> Option<crate::core::api::Whoami> {
        static CACHE: tokio::sync::OnceCell<Option<crate::core::api::Whoami>> = tokio::sync::OnceCell::const_new();
        CACHE
            .get_or_init(|| async {
                if self.demo.is_some() {
                    return Some(crate::app::ui::device_scope::demo_whoami());
                }
                match self.client.api().whoami().await {
                    Ok(w) => Some(w),
                    Err(e) => {
                        tracing::warn!("whoami failed: {e}");
                        None
                    }
                }
            })
            .await
            .clone()
    }
}

impl Services {
    /// Answer an approval: on the server, or in the demo state (#199).
    pub async fn answer(
        &self,
        sid: &str,
        approval_id: &str,
        decision: crate::core::wire::ApprovalDecision,
    ) -> Result<(), String> {
        if let Some(d) = &self.demo {
            d.answer(&self.client, sid, approval_id, decision);
            return Ok(());
        }
        self.client.answer(sid, approval_id, decision).await.map_err(|e| e.to_string())
    }

    /// Answer or skip an agent's question (FR-T11): on the server, or in the demo state, which
    /// calls nothing. The error is the kind of failure only; the server's text never reaches
    /// the UI.
    pub async fn answer_question(
        &self,
        sid: &str,
        question_id: &str,
        reply: &crate::core::api::QuestionReply,
    ) -> Result<(), crate::core::api::QuestionCallError> {
        if let Some(d) = &self.demo {
            d.answer_question(&self.client, sid, question_id, reply);
            return Ok(());
        }
        self.client
            .answer_question(sid, question_id, reply)
            .await
            .map_err(|e| crate::core::api::QuestionCallError::from_error(&e))
    }

    /// Create a session: on the server, or in the demo state (#199).
    pub async fn create_session(&self, body: &crate::core::wire::NewSession) -> Result<crate::core::wire::SessionRecord, String> {
        if let Some(d) = &self.demo {
            return Ok(d.create_session(&self.client, body));
        }
        let rec = self.client.api().create_session(body).await.map_err(|e| e.to_string())?;
        self.client.apply(crate::core::Input::SessionLoaded(rec.clone()));
        Ok(rec)
    }

    /// 에이전트 만들기 on a 지식 conversation (FR-S19 (3)). The demo has no server to keep the
    /// agents, so it says so.
    pub async fn make_agent(&self, session: &str, name: &str, instructions: &str) -> Result<crate::core::api::KnowledgeAgent, String> {
        if self.demo.is_some() {
            return Err("데모에서는 에이전트를 만들 수 없습니다".to_string());
        }
        self.client.api().make_agent(session, name, instructions).await.map_err(|e| e.to_string())
    }

    /// The made agents of `project`, or of every project (FR-S19 (3)).
    pub async fn knowledge_agents(&self, project: Option<&str>) -> Result<Vec<crate::core::api::KnowledgeAgent>, String> {
        self.client.api().knowledge_agents(project).await.map_err(|e| e.to_string())
    }

    /// The agents made from a 지식 conversation (FR-S19 (3)).
    pub async fn conversation_agents(&self, session: &str) -> Result<Vec<crate::core::api::KnowledgeAgent>, String> {
        self.client.api().conversation_agents(session).await.map_err(|e| e.to_string())
    }

    /// Rename, pin or archive: on the server, or in the demo state (#199).
    pub async fn patch_session(&self, id: &str, patch: &crate::core::wire::SessionPatch) -> Result<(), String> {
        if let Some(d) = &self.demo {
            d.patch_session(&self.client, id, patch);
            return Ok(());
        }
        self.client.patch_session(id, patch).await.map(|_| ()).map_err(|e| e.to_string())
    }

    /// Update a project's settings: on the server, or in the demo state (FR-L26, FR-L22, #489).
    pub async fn patch_project(
        &self,
        name: &str,
        patch: &crate::core::wire::ProjectPatch,
    ) -> Result<crate::core::wire::Project, crate::core::api::ProjectPatchError> {
        if let Some(d) = &self.demo {
            return d.patch_project(&self.client, name, patch);
        }
        self.client.patch_project(name, patch).await
    }

    /// Switch approve-everything: on the server, or in the demo state (#199).
    pub async fn set_approve_all(&self, id: &str, enabled: bool) -> Result<(), String> {
        if self.demo.is_some() {
            self.client.apply(crate::core::Input::ApproveAllLoaded { session_id: id.to_string(), enabled });
            return Ok(());
        }
        self.client.set_approve_all(id, enabled).await.map_err(|e| e.to_string())
    }

    /// In the demo, say the action is not available and return true; the caller then returns
    /// without calling the server (#202).
    pub fn demo_blocked(&self) -> bool {
        match crate::app::demo::unavailable(self.demo.is_some()) {
            Some(m) => {
                show_message(m);
                true
            }
            None => false,
        }
    }

    /// Reset the demo state, outbox, and session pane prefs to the initial seed. Returns `true`
    /// when demo mode is active.
    pub fn reset_demo(&self) -> bool {
        let Some(d) = &self.demo else {
            return false;
        };
        d.reset(&self.client, crate::app::demo::now_ms());
        crate::app::ui::cr::routines::clear_local_store();
        self.ui.routine_form_dirty.set(false);
        self.ui.routine_pending_leave.set(None);
        *self.outbox.lock().unwrap() = Outbox::default();
        self.ui.update_prefs(|p| {
            p.panes.clear();
        });
        self.ui.live.bump_all();
        true
    }

    /// Tell the UI the outbox changed (queued-message indicator).
    pub fn bump_outbox(&self) {
        crate::app::ui::coexist::SharedLive::bump(&self.ui.live.outbox);
    }
}

/// Run `work` on the runtime, then `then` with its result on the tokio worker (#220).
/// `then` may write [`compose_rust::MutableState`]s or [`crate::app::ui::coexist::SharedUi`] fields,
/// which automatically request a frame.
pub fn run_shared<T, F>(work: F, then: impl FnOnce(T) + Send + 'static)
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
{
    services().rt.spawn(async move {
        then(work.await);
    });
}

/// Persist the latest prefs, serializing writes so an older snapshot cannot overwrite a newer one.
pub fn save_prefs(_prefs: crate::app::prefs::Prefs) {
    let _guard = prefs_write_lock();
    let s = services();
    if let Some(path) = s.config.prefs_path() {
        let prefs = s.ui.prefs.get_untracked();
        if let Err(e) = crate::app::prefs::save(&path, &prefs) {
            tracing::warn!("could not save prefs to {}: {e}", path.display());
        }
    }
}

pub(crate) fn prefs_write_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Services for unit tests that compose screens: demo data, no server contacted, data under
/// `.scratch/`. Installed once per test process; tests that change shared UI state take
/// [`test_guard`] first so they do not see each other's.
#[cfg(test)]
pub fn test_services() -> &'static Services {
    demo_services(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/test-data"))
}

/// Services that serve the demo data (#199) and contact no server, with `data` as the data
/// directory, for what composes screens without the app's launch: the screen previews (FR-L37)
/// and the unit tests. Installed once per process; a later call returns the installed services
/// whatever `data` it names. Built only for tests and the preview build
/// (`--cfg compose_rust_preview`), so the shipping app cannot reach it.
#[cfg(any(test, compose_rust_preview))]
pub fn demo_services(data: std::path::PathBuf) -> &'static Services {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let config = crate::app::config::AppConfig::from_values(
            Some("http://127.0.0.1:9".to_string()),
            Some(data.clone()),
            None,
        );
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let client = rt.block_on(crate::core::Client::new(config.client_config())).expect("client");
        let now = crate::app::demo::now_ms();
        let source = crate::app::demo::DemoSource::new(now, data);
        for input in source.inputs(now) {
            client.apply(input);
        }
        let initial_prefs = crate::app::prefs::Prefs::default();
        install(Services {
            config,
            rt,
            client,
            demo: Some(source),
            outbox: Arc::new(Mutex::new(crate::app::model::Outbox::default())),
            ui: crate::app::ui::coexist::SharedUi::new(initial_prefs.clone()),
            initial_prefs,
        });
    });
    services()
}

/// Serialises tests that touch the shared UI state and resets what they change.
#[cfg(test)]
pub fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let ui = &test_services().ui;
    ui.new_session.set(None);
    ui.notice.set(None);
    ui.editor_notices.set(Default::default());
    ui.editors.set(Vec::new());
    ui.route.set(crate::app::ui::Route::Projects);
    guard
}
