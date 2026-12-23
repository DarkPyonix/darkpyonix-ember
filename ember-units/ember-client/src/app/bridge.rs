//! Client state → UI reactivity.
//!
//! The UI never copies the client's [`State`](crate::core::State) into signals. Screens read
//! it directly with `Client::read` while rendering, and subscribe to a few **revision
//! signals** that say *which part* changed. Those are sync signals (`use_signal_sync`), written
//! from tokio worker threads; a write marks the reading scopes dirty and dioxus-compose's host
//! requests a frame (the same mechanism the chat sample uses for its streamed reply).
//!
//! - [`Client::subscribe`] drives targeted invalidation from each [`Changes`]: the launcher
//!   (projects, session records/status, computers, connection) and transcripts are separate,
//!   so a streaming reply does not redraw the project grid.
//! - [`Client::watch_revision`] is the catch-all: it never lags, so whenever the broadcast
//!   receiver reports `Lagged` (changes were dropped), the next revision redraws everything.
//!   It also covers the window between `Client::start` (before the window opened) and the
//!   first subscription here.
//!
//! The same tasks refresh what the client crate does not sync yet (accounts, agents, computer
//! reachability) and deliver queued messages at turn boundaries. Session metadata, accounts
//! per session and project assignments arrive with the client's own sync (records and push).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::sync::{broadcast::error::RecvError, Notify};

use crate::core::state::Input;
use crate::core::{Changes, LauncherStatus};

use crate::app::model::merge_computers;
use crate::app::services::{services, Services};

/// How often accounts, agents and computer reachability are refreshed.
pub const REFRESH_EVERY: Duration = Duration::from_secs(30);

static BRIDGE_STARTED: OnceLock<()> = OnceLock::new();

/// Start the runtime bridge tasks once for [`crate::app::ui::coexist::SharedLive`] (#220).
pub fn start_shared() {
    if BRIDGE_STARTED.set(()).is_err() {
        return;
    }
    let s = services();
    let refresh = Arc::new(Notify::new());
    s.spawn(changes_task(s, refresh.clone()));
    s.spawn(refresh_task(s, refresh));
}

fn bump_all(s: &'static Services) {
    s.ui.live.bump_all();
}

async fn changes_task(s: &'static Services, refresh: Arc<Notify>) {
    let mut changes = s.client.subscribe();
    let mut revision = s.client.watch_revision();
    // Anything that changed before this subscription existed.
    bump_all(s);
    let mut lagged = false;
    let mut prints = Fingerprints::default();
    loop {
        tokio::select! {
            r = changes.recv() => match r {
                Ok(ch) => on_changes(s, &ch, &mut prints),
                Err(RecvError::Lagged(n)) => {
                    tracing::debug!("ui bridge lagged by {n} changes; redrawing everything");
                    lagged = true;
                    bump_all(s);
                }
                Err(RecvError::Closed) => return,
            },
            r = revision.changed() => {
                if r.is_err() {
                    return;
                }
                if lagged {
                    // Changes were dropped: the revision is the only reliable signal now.
                    lagged = false;
                    bump_all(s);
                    refresh.notify_one();
                    let open: Vec<String> = s.client.read(|st| st.open_sessions().cloned().collect());
                    for id in open {
                        s.drive_outbox(&id);
                    }
                }
            }
        }
    }
}

/// What the launcher shows of each session, coarsely. Every streamed delta changes a
/// session's `last_seq` and `updated_at`, which would redraw the launcher and the navigation
/// many times a second; they only need to redraw when this changes.
#[derive(Default)]
struct Fingerprints(HashMap<String, Fingerprint>);

/// Status, title, project, pinned, archived, coarse activity time.
type Fingerprint = (LauncherStatus, String, String, bool, bool, i64);

/// Activity time granularity for the launcher (ordering and "5m ago").
const LAUNCHER_TIME_STEP_MS: i64 = 30_000;

impl Fingerprints {
    /// Whether any of `ids` looks different to the launcher now.
    fn changed<'a>(&mut self, s: &Services, ids: impl IntoIterator<Item = &'a String>) -> bool {
        let mut changed = false;
        s.client.read(|st| {
            for id in ids {
                let print = st.session(id).map(|v| {
                    let r = v.record;
                    (v.status, r.title.clone(), r.project.clone(), r.pinned, r.archived, r.updated_at / LAUNCHER_TIME_STEP_MS)
                });
                match print {
                    Some(p) => {
                        if self.0.get(id) != Some(&p) {
                            self.0.insert(id.clone(), p);
                            changed = true;
                        }
                    }
                    None => changed |= self.0.remove(id).is_some(),
                }
            }
        });
        changed
    }
}

/// Whether the channels and the routines screens read again after `ch` (PR-1, #1049): a channel
/// message or a schedule push, or a resync or a connection change (push lagged, or it
/// reconnected), when either may have been missed. These screens hold what they read themselves, so the push is their signal in
/// place of a timer.
fn pushed_reads(ch: &Changes) -> (bool, bool) {
    let missed = ch.resync_all || ch.connection;
    (!ch.channels.is_empty() || missed, ch.schedules || missed)
}

fn on_changes(s: &'static Services, ch: &Changes, prints: &mut Fingerprints) {
    let sessions_changed = prints.changed(s, &ch.sessions);
    // A project change without session changes is the project list itself (a project created
    // or its assignment changed, FR-L4); with session changes the fingerprints decide.
    let projects_changed = ch.projects && ch.sessions.is_empty();
    if sessions_changed || projects_changed || ch.computers || ch.connection {
        crate::app::ui::coexist::SharedLive::bump(&s.ui.live.launcher);
    }
    if !ch.transcripts.is_empty() {
        crate::app::ui::coexist::SharedLive::bump(&s.ui.live.transcripts);
    }
    if !ch.teams.is_empty() {
        crate::app::ui::coexist::SharedLive::bump(&s.ui.live.teams);
    }
    let (channels, schedules) = pushed_reads(ch);
    if channels {
        crate::app::ui::coexist::SharedLive::bump(&s.ui.live.channels);
    }
    if schedules {
        crate::app::ui::coexist::SharedLive::bump(&s.ui.live.schedules);
    }
    if !ch.transfers.is_empty() || ch.resync_all || ch.connection {
        // The files screen reads its snapshot now instead of at its next beat (FR-L27.8).
        crate::app::ui::files_service::poke();
    }
    // Turn boundaries show up as session status changes.
    for id in &ch.sessions {
        s.drive_outbox(id);
    }
}

async fn refresh_task(s: &'static Services, refresh: Arc<Notify>) {
    let mut first = true;
    let mut full = true;
    loop {
        refresh_once(s, first, full).await;
        first = false;
        full = tokio::select! {
            _ = tokio::time::sleep(REFRESH_EVERY) => true,
            _ = refresh.notified() => {
                // Coalesce bursts (a session list reload notifies many times).
                tokio::time::sleep(Duration::from_millis(300)).await;
                false
            }
        };
    }
}

/// `full`: probe computers and re-read accounts and agents; otherwise (after the bridge
/// lagged) only reload the projects and their assignments, which push keeps current
/// otherwise.
async fn refresh_once(s: &'static Services, first: bool, full: bool) {
    if full {
        refresh_slow(s, first).await;
    } else if s.demo.is_some() {
        // Demo only (#199): nothing to reload.
    } else if let Err(e) = s.client.load_projects().await {
        tracing::debug!("projects refresh failed: {e}");
    }
}

// ---------------------------------------------------------------------------------------------
// Token usage (FR-U7, #332)
// ---------------------------------------------------------------------------------------------

use std::sync::Mutex;

use crate::app::ui::usage::Load;
use crate::core::api::UsagePeriod;

/// Projects whose day tile was asked for; the slow timer refreshes them.
static WATCHED_PROJECTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Ask for the 14-day summary now (a screen opened). Cheap to call once per mount; the slow
/// timer keeps it current after that.
pub fn request_usage_summary() {
    let Some(s) = crate::app::services::try_services() else {
        return;
    };
    s.spawn(async move { fetch_usage_summary(s).await });
}

use crate::app::ui::github_card::{should_fetch_github, GITHUB_MIN_GAP};
static GITHUB_LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
#[cfg(test)]
static GITHUB_REQUEST_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub fn github_request_count() -> usize {
    GITHUB_REQUEST_COUNT.load(std::sync::atomic::Ordering::SeqCst)
}

/// Ask for the GitHub card now (the Tools screen opened or shown again, FR-L35, #621; the card
/// moved from Home to the Tools screen's GitHub row, FR-L38, #1181). Not in the demo, which
/// shows a sample.
pub fn request_github_summary() {
    #[cfg(test)]
    GITHUB_REQUEST_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let s = services();
    if s.demo.is_some() || crate::app::ui::github_card::github_sample_from_env().is_some() {
        return;
    }
    s.spawn(async move { fetch_github(services(), true).await });
}

/// Read `GET /api/integrations/github`. The timer passes `force = false` and is held to the
/// server cache time (90 s). When `force = true` (Tools opened or shown again), the fetch runs at once,
/// ignoring the cooldown. A failed call keeps the last answer.
async fn fetch_github(s: &'static Services, force: bool) {
    if s.demo.is_some() || crate::app::ui::github_card::github_sample_from_env().is_some() {
        return;
    }
    {
        let mut last = GITHUB_LAST.lock().unwrap_or_else(|e| e.into_inner());
        // The card is on the Tools screen (FR-L38), so the timer reads it only while Tools is shown.
        let shown = s.ui.menu.get_untracked() == crate::app::ui::shell::NavMenu::Tools;
        if !should_fetch_github(force, shown, last.map(|t| t.elapsed()), GITHUB_MIN_GAP, false) {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    let got = s.client.api().github_summary().await.map_err(|e| e.to_string());
    let old = s.ui.live.github.get_untracked();
    let new = crate::app::ui::github_card::GithubFetch::settle(&old, got.map(|g| crate::app::ui::github_card::github_state_from(&g)));
    if new != old {
        s.ui.live.github.set(new);
    }
}

/// Run the harness detection again (`POST /api/computers/local/harnesses/detect`, FR-A6.1) and
/// say how it ended in `agents_rescan` (FR-L21). Nothing is reported before the answer arrived.
/// The demo re-reads its canned list and marks the sentence 예시. The sentence returns to
/// the idle button label after a few seconds.
pub fn rescan_agents() {
    use crate::app::ui::agents::{self as ag, Rescan};
    let s = services();
    if matches!(s.ui.live.agents_rescan.get_untracked(), Rescan::Running) {
        return;
    }
    s.ui.live.agents_rescan.set(Rescan::Running);
    s.spawn(async move {
        let s = services();
        let before = s.ui.live.agents.get_untracked();
        let demo = s.demo.is_some();
        let got: Result<Vec<_>, ag::RescanFailure> = if demo {
            Ok(crate::app::demo::agents())
        } else {
            match s.client.api().detect_harnesses("local").await {
                Ok(v) => Ok(ag::detect_to_agents(&v)),
                Err(e) => {
                    tracing::debug!("harness detect failed: {e}");
                    Err(ag::rescan_failure(e.status(), e.code()))
                }
            }
        };
        let mut sentence = ag::rescan_sentence(&before, got.as_deref().map_err(|e| *e));
        if demo {
            sentence.push_str(" (예시)");
        }
        if let Ok(fresh) = got {
            let at = if demo { Some(crate::app::demo::now_ms().max(0) as u64) } else { ag::latest_detected_at(&fresh) };
            if at.is_some() {
                s.ui.live.agents_checked_ms.set(at);
            }
            s.ui.live.agents.set(ag::merge_detected(&before, &fresh));
        }
        s.ui.live.agents_rescan.set(Rescan::Done(sentence.clone()));
        tokio::time::sleep(Duration::from_secs(6)).await;
        if s.ui.live.agents_rescan.get_untracked() == Rescan::Done(sentence) {
            s.ui.live.agents_rescan.set(Rescan::Idle);
        }
    });
}

/// Ask for today's tokens of `project` (the Session status tile and its 팀원별 오늘 토큰 rows,
/// from `days[].by_session`). Only the first call per project starts a request; the slow
/// timer refreshes it.
pub fn request_project_day(project: &str) {
    {
        let mut w = WATCHED_PROJECTS.lock().unwrap();
        if w.iter().any(|p| p == project) {
            return;
        }
        w.push(project.to_string());
    }
    let project = project.to_string();
    services().spawn(async move { fetch_project_day(services(), &project).await });
}

/// What to show after a fetch: the new data, or the failure unless older data is held (a
/// refresh that fails keeps the last good figures and logs).
fn settle<T: Clone>(old: &Load<T>, got: Result<T, String>) -> Load<T> {
    match got {
        Ok(u) => Load::Ready(u),
        Err(e) if matches!(old, Load::Ready(_)) => {
            tracing::debug!("usage refresh failed: {e}");
            old.clone()
        }
        Err(e) => Load::Failed(e),
    }
}

/// Reads the owner's name (FR-L44.7): the demo source's on demo data, else the main server's.
/// A failed read keeps what is shown (nothing, before the first answer).
async fn fetch_owner_name(s: &'static Services) {
    let got = match &s.demo {
        Some(_) => Some(crate::app::demo::OWNER_NAME.to_string()),
        None => match s.client.api().owner_profile().await {
            Ok(p) => crate::app::account::owner_name(Some(&p)),
            Err(e) => {
                tracing::debug!("owner profile read failed: {e}");
                return;
            }
        },
    };
    if s.ui.live.owner_name.get_untracked() != got {
        s.ui.live.owner_name.set(got);
    }
}

/// What a 저장 of the owner's name came to (FR-L44.7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameSave {
    Saved,
    /// The call needs the owner key; the carried text is the error for [`crate::app::ui::cr::notice`].
    OwnerRequired(String),
    Refused,
    Failed,
}

/// Saves the owner's name on the main server and shows the saved name; `done` gets the outcome.
pub fn save_owner_name(name: String, done: impl FnOnce(NameSave) + Send + 'static) {
    let Some(s) = crate::app::services::try_services() else {
        return;
    };
    s.spawn(async move {
        let out = match s.client.api().set_owner_name(&name).await {
            Ok(p) => {
                s.ui.live.owner_name.set(crate::app::account::owner_name(Some(&p)));
                NameSave::Saved
            }
            Err(e) if e.is_owner_required() => NameSave::OwnerRequired(e.to_string()),
            Err(e) if e.is_invalid_name() => NameSave::Refused,
            Err(e) => {
                tracing::debug!("owner name save failed: {e}");
                NameSave::Failed
            }
        };
        done(out);
    });
}

async fn fetch_usage_summary(s: &'static Services) {
    let got = match &s.demo {
        Some(_) => Ok(crate::app::demo::usage_summary(crate::app::demo::now_ms())),
        None => s.client.api().usage_summary(&UsagePeriod::Days(14), None).await.map_err(|e| e.to_string()),
    };
    let old = s.ui.live.usage_summary.get_untracked();
    let new = settle(&old, got);
    if new != old {
        s.ui.live.usage_summary.set(new);
    }
}

/// Ask for each member's turns and tokens over the last 7 days in the device's zone now (Home's
/// dashboard opened: the 팀원별 효율 tile and the 성공률 KPI, FR-L23.2). The slow timer keeps it
/// current after that.
pub fn request_members_usage() {
    let Some(s) = crate::app::services::try_services() else {
        return;
    };
    s.spawn(async move { fetch_members_usage(s).await });
}

/// Read `GET /api/usage/members?days=7&tz=<device zone>`. The demo answers from
/// `demo::members_usage` over its own sessions, and the tile marks those figures 예시.
async fn fetch_members_usage(s: &'static Services) {
    use crate::app::ui::home::{local_time_zone, EFF_DAYS};
    let got = match &s.demo {
        Some(_) => {
            let sessions: Vec<(String, String)> = s.client.read(|st| {
                st.projects()
                    .into_iter()
                    .flat_map(|p| p.sessions)
                    .filter_map(|id| st.session(&id).filter(|v| !v.record.archived).map(|v| (id.clone(), v.record.agent.clone())))
                    .collect()
            });
            Ok(crate::app::demo::members_usage(crate::app::demo::now_ms(), &sessions))
        }
        None => s.client.api().usage_members(EFF_DAYS, &local_time_zone()).await.map_err(|e| e.to_string()),
    };
    let old = s.ui.live.members_usage.get_untracked();
    let new = settle(&old, got);
    if new != old {
        s.ui.live.members_usage.set(new);
    }
}

async fn fetch_project_day(s: &'static Services, project: &str) {
    let today = crate::app::ui::home::today_utc();
    let got = match &s.demo {
        Some(_) => {
            let sessions: Vec<(String, String)> = s.client.read(|st| {
                st.projects()
                    .into_iter()
                    .filter(|p| p.name == project)
                    .flat_map(|p| p.sessions)
                    .filter_map(|id| st.session(&id).map(|v| (id.clone(), v.record.agent.clone())))
                    .collect()
            });
            Ok(crate::app::demo::project_day(crate::app::demo::now_ms(), &sessions))
        }
        None => s
            .client
            .api()
            .usage_summary(&UsagePeriod::Day(today), Some(project))
            .await
            .map_err(|e| e.to_string()),
    };
    let old = s.ui.live.project_day.get_untracked().get(project).cloned().unwrap_or_default();
    let new = settle(&old, got);
    if new != old {
        s.ui.live.project_day.update(|m| {
            m.insert(project.to_string(), new);
        });
    }
}

async fn fetch_project_days(s: &'static Services) {
    let projects = WATCHED_PROJECTS.lock().unwrap().clone();
    for p in projects {
        fetch_project_day(s, &p).await;
    }
}

/// Sessions whose sub-agent tree is shown (FR-S16); the slow timer refreshes them.
static WATCHED_SUBAGENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// When a screen that shows computer load last asked for it (FR-X7a). The load is read only
/// while such a screen is shown: a request within the last minute keeps the slow timer reading.
static LOAD_ASKED: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// Ask for every computer's load now (Home's 컴퓨터 부하, the Session 컴퓨터 block).
pub fn request_computer_load() {
    let first = {
        let mut asked = LOAD_ASKED.lock().unwrap();
        let first = asked.is_none_or(|t| t.elapsed() > Duration::from_secs(60));
        *asked = Some(std::time::Instant::now());
        first
    };
    if first
        && let Some(s) = crate::app::services::try_services() {
            s.spawn(async move { fetch_computer_load(s).await });
        }
}

async fn fetch_computer_load(s: &'static Services) {
    let got = match &s.demo {
        Some(_) => Ok(crate::app::demo::computer_load(crate::app::demo::now_ms().max(0) as u64)),
        None => s.client.api().computer_load().await.map_err(|e| e.to_string()),
    };
    let old = s.ui.live.computer_load.get_untracked();
    let new = match got {
        Ok(l) => Load::Ready(l),
        Err(e) if matches!(old, Load::Ready(_)) => {
            tracing::debug!("computer load refresh failed: {e}");
            old.clone()
        }
        Err(e) => Load::Failed(e),
    };
    if new != old {
        s.ui.live.computer_load.set(new);
    }
}

/// Ask for a session's sub-agent threads (FR-S16). The first call per session starts a request;
/// the slow timer refreshes it.
pub fn request_subagents(session_id: &str) {
    {
        let mut w = WATCHED_SUBAGENTS.lock().unwrap();
        if w.iter().any(|p| p == session_id) {
            return;
        }
        w.push(session_id.to_string());
    }
    let id = session_id.to_string();
    if let Some(s) = crate::app::services::try_services() {
        s.spawn(async move { fetch_subagents(s, &id).await });
    }
}

async fn fetch_subagents(s: &'static Services, id: &str) {
    let got = match &s.demo {
        Some(_) => Ok(crate::app::demo::subagents(id)),
        None => s.client.api().subagents(id).await.map_err(|e| e.to_string()),
    };
    let old = s.ui.live.subagents.get_untracked().get(id).cloned().unwrap_or_default();
    let new = match got {
        Ok(v) => Load::Ready(v),
        Err(e) if matches!(old, Load::Ready(_)) => {
            tracing::debug!("sub-agent refresh failed: {e}");
            old.clone()
        }
        Err(e) => Load::Failed(e),
    };
    if new != old {
        s.ui.live.subagents.update(|m| {
            m.insert(id.to_string(), new);
        });
    }
}

/// Projects whose PR과 CI card was shown; the slow timer refreshes them (FR-L18.4).
static WATCHED_PR_PROJECTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Ask for a project's open pull requests now (the status view opened). Cheap to call on every
/// composition; the slow timer keeps it current after that.
pub fn request_project_prs(project: &str) {
    {
        let mut w = WATCHED_PR_PROJECTS.lock().unwrap_or_else(|e| e.into_inner());
        if w.iter().any(|p| p == project) {
            return;
        }
        w.push(project.to_string());
    }
    let project = project.to_string();
    services().spawn(async move { fetch_project_prs(services(), &project).await });
}

/// Read `git/prs` (open, FR-G8) for one project; the demo's git source answers in the demo.
async fn fetch_project_prs(s: &'static Services, project: &str) {
    use crate::app::ui::session::PrList;
    use crate::app::ui::vcs::{fetch_prs, PrFilter};
    let got = PrList::from_result(fetch_prs(project, PrFilter::Open).await);
    let old = s.ui.live.project_prs.get_untracked().get(project).cloned().unwrap_or_default();
    let new = old.settle(got);
    if new != old {
        s.ui.live.project_prs.update(|m| {
            m.insert(project.to_string(), new);
        });
    }
}

/// Projects whose timeline card was shown; the slow timer refreshes them (FR-L18.5).
static WATCHED_TIMELINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Ask for a project's agent communication timeline now (the status view opened). Cheap to call
/// on every composition; the slow timer keeps it current after that.
pub fn request_project_timeline(project: &str) {
    {
        let mut w = WATCHED_TIMELINES.lock().unwrap_or_else(|e| e.into_inner());
        if w.iter().any(|p| p == project) {
            return;
        }
        w.push(project.to_string());
    }
    let project = project.to_string();
    services().spawn(async move { fetch_project_timeline(services(), &project).await });
}

/// Read `GET /api/projects/{name}/timeline`; a failed refresh keeps a timeline already read.
async fn fetch_project_timeline(s: &'static Services, project: &str) {
    let got = s.client.api().project_timeline(project).await.map_err(|e| e.to_string());
    let old = s.ui.live.project_timeline.get_untracked().get(project).cloned().unwrap_or_default();
    let new = crate::app::ui::session::settle_timeline(&old, got);
    if new != old {
        s.ui.live.project_timeline.update(|m| {
            m.insert(project.to_string(), new);
        });
    }
}

async fn fetch_projects_timelines(s: &'static Services) {
    let projects = WATCHED_TIMELINES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for p in projects {
        fetch_project_timeline(s, &p).await;
    }
}

/// Every session's latest activity (FR-S17); the event pushes keep it after that.
async fn fetch_activities(s: &'static Services) {
    if s.demo.is_some() {
        return;
    }
    match s.client.api().session_activities().await {
        Ok(list) => {
            s.client.apply(Input::ActivitiesLoaded(list));
        }
        Err(e) => tracing::debug!("activity refresh failed: {e}"),
    }
}

/// Which computer each session runs on (FR-X7b), read with the computer list.
async fn fetch_placements(s: &'static Services) {
    if s.demo.is_some() {
        return;
    }
    match s.client.api().placements().await {
        Ok(p) => {
            s.client.apply(Input::PlacementsLoaded { default: p.default, sessions: p.sessions.into_iter().collect() });
        }
        Err(e) => tracing::debug!("placements refresh failed: {e}"),
    }
}

/// The slow timer's part for load and sub-agents: only what a shown screen asked for.
async fn refresh_watched_metrics(s: &'static Services) {
    let watching = LOAD_ASKED.lock().unwrap().is_some_and(|t| t.elapsed() <= Duration::from_secs(60));
    if watching {
        fetch_computer_load(s).await;
    }
    let ids = WATCHED_SUBAGENTS.lock().unwrap().clone();
    for id in ids {
        fetch_subagents(s, &id).await;
    }
}

async fn fetch_projects_prs(s: &'static Services) {
    let projects = WATCHED_PR_PROJECTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for p in projects {
        fetch_project_prs(s, &p).await;
    }
}

/// The 에이전트 data the server stores (FR-L20, FR-L20c to FR-L20e): the new-member defaults,
/// each harness's settings, the profiles and the pickers' model list. A part that fails keeps
/// what the screen had. Also called after the screen wrote a change.
pub async fn refresh_agent_settings(s: &'static Services) {
    if s.demo.is_some() {
        return;
    }
    let defaults = s.client.api().agent_defaults().await.ok();
    let settings = s.client.api().agent_settings().await.ok();
    let profiles = s.client.api().agent_profiles().await.ok();
    if let Some(ref d) = defaults
        && s.ui.live.agent_defaults.get_untracked() != *d {
            s.ui.live.agent_defaults.set(d.clone());
        }
    if defaults.is_some() || settings.is_some() || profiles.is_some() {
        crate::app::ui::cr::agents::sync_from_server(defaults.as_ref(), settings.as_ref(), profiles.as_deref());
    }
    match s.client.api().agent_models().await {
        Ok(list) => {
            for a in list.iter().filter(|a| a.error.is_some()) {
                tracing::debug!(agent = %a.agent, "model list unavailable: {:?}", a.error);
            }
            crate::app::ui::home::install_catalog(crate::app::ui::home::catalog_from_server(&list));
        }
        Err(e) => tracing::debug!("model list refresh failed: {e}"),
    }
}

async fn refresh_slow(s: &'static Services, first: bool) {
    // Demo only (#199): the same signals, filled from the demo source; no request is made.
    if s.demo.is_some() {
        let now = crate::app::demo::now_ms();
        let acc = crate::app::demo::accounts();
        let gpt = crate::app::demo::chatgpt_accounts(now);
        let usg = crate::app::demo::usage(now);
        let agt = crate::app::demo::agents();
        s.ui.live.accounts.set(acc);
        s.ui.live.chatgpt.set(gpt);
        s.ui.live.usage.set(usg);
        s.ui.live.agents.set(agt);
        crate::app::ui::home::install_catalog(crate::app::ui::home::catalog_from_server(&crate::app::demo::agent_models()));
        fetch_owner_name(s).await;
        fetch_usage_summary(s).await;
        fetch_members_usage(s).await;
        fetch_project_days(s).await;
        refresh_watched_metrics(s).await;
        fetch_projects_prs(s).await;
        return;
    }
    // Computers: list at once without probing so the list renders before reachability is
    // known (FR-L3), then probe and update in place.
    if first
        && let Ok(list) = s.client.api().computers(false).await {
            crate::app::ui::files_service::note_computers(&list);
            let merged = s.client.read(|st| merge_computers(st.computers(), &list));
            s.client.apply(Input::ComputersLoaded(merged));
        }
    // Every slow round: a switch or activity push missed while disconnected is caught here.
    fetch_owner_name(s).await;
    fetch_placements(s).await;
    fetch_activities(s).await;
    refresh_watched_metrics(s).await;
    match s.client.api().accounts().await {
        Ok(a) => {
            s.ui.live.accounts.set(a);
        }
        Err(e) => tracing::debug!("accounts refresh failed: {e}"),
    }
    let g = s.client.api().chatgpt_accounts().await.unwrap_or_default();
    s.ui.live.chatgpt.set(g);
    match s.client.api().usage(Some(14)).await {
        Ok(u) => {
            s.ui.live.usage.set(u);
        }
        Err(e) => tracing::debug!("usage refresh failed: {e}"),
    }
    fetch_usage_summary(s).await;
    fetch_members_usage(s).await;
    if !first {
        fetch_github(s, false).await;
    }
    fetch_project_days(s).await;
    fetch_projects_prs(s).await;
    fetch_projects_timelines(s).await;
    match s.client.agents().await {
        Ok(a) => {
            s.ui.live.agents_checked_ms
                .set(Some(crate::app::ui::agents::latest_detected_at(&a).unwrap_or_else(|| crate::app::demo::now_ms().max(0) as u64)));
            s.ui.live.agents.set(a);
        }
        Err(e) => tracing::debug!("agents refresh failed: {e}"),
    }
    refresh_agent_settings(s).await;
    move_device_styles(s).await;
    // Probing asks every node and can take a while; last.
    match s.client.api().computers(true).await {
        Ok(list) => {
            let merged = s.client.read(|st| merge_computers(st.computers(), &list));
            s.client.apply(Input::ComputersLoaded(merged));
        }
        Err(e) => tracing::debug!("computers refresh failed: {e}"),
    }
}

/// The one on-read migration of FR-L26.3 (removal date 2026-12-31): the team character styles and
/// per-member character overrides an older client kept in this device's prefs move to the
/// projects on the server. The plans read a freshly loaded project list, so an entry is never
/// dropped because the list was not loaded yet. The server wins. An upload the server refuses as
/// invalid (400) can never move and is dropped; any other failure stays for the next refresh.
async fn move_device_styles(s: &'static Services) {
    let prefs = s.ui.prefs.get_untracked();
    if prefs.character_styles.is_empty() && prefs.character_overrides.is_empty() {
        return;
    }
    let projects = match s.client.load_projects().await {
        Ok(list) => list,
        Err(e) => {
            tracing::debug!("projects for the character migration failed: {e}");
            return;
        }
    };
    let find = |name: &str| projects.iter().find(|p| p.name == name);
    let styles = prefs.style_migration(|name| find(name).map(|p| p.character_style.clone()));
    let overrides = prefs.overrides_migration(|name| find(name).map(|p| !p.character_overrides.is_empty()));

    let mut styles_done = styles.drop;
    for (project, style) in styles.upload {
        let patch = crate::core::wire::ProjectPatch { character_style: Some(style.id().to_string()), ..Default::default() };
        if moved(s.client.patch_project(&project, &patch).await) {
            styles_done.push(project);
        }
    }
    let mut overrides_done = overrides.drop;
    for (project, map) in overrides.upload {
        let patch = crate::core::wire::ProjectPatch {
            character_overrides: Some(map.into_iter().map(|(k, v)| (k, Some(v))).collect()),
            ..Default::default()
        };
        if moved(s.client.patch_project(&project, &patch).await) {
            overrides_done.push(project);
        }
    }
    if !styles_done.is_empty() || !overrides_done.is_empty() {
        s.ui.update_prefs(|p| {
            p.drop_device_styles(&styles_done);
            p.drop_device_overrides(&overrides_done);
        });
    }
}

/// Whether a migration upload is finished: accepted, or refused as invalid so it can never move.
fn moved<T>(r: Result<T, crate::core::api::ProjectPatchError>) -> bool {
    match r {
        Ok(_) => true,
        Err(e) if e.status() == Some(400) => {
            tracing::info!("the server refused a device character setting as invalid; it is dropped: {e}");
            true
        }
        Err(e) => {
            tracing::info!("moving a device character setting to the server failed: {e}");
            false
        }
    }
}

#[cfg(test)]
mod github_poll_tests {
    use super::*;
    use crate::app::ui::github_card::should_poll_github;

    #[test]
    fn fr_g13_github_poll_only_on_home() {
        let gap = Duration::from_secs(90);
        assert!(should_poll_github(true, None, gap, false));
        assert!(should_poll_github(true, Some(Duration::from_secs(100)), gap, false));
        assert!(!should_poll_github(false, Some(Duration::from_secs(100)), gap, false));
        assert!(!should_poll_github(true, Some(Duration::from_secs(100)), gap, true));
        assert!(!should_poll_github(true, Some(Duration::from_secs(10)), gap, false));
    }
}

#[cfg(test)]
mod push_read_tests {
    use super::*;

    /// A channel message or a schedule push makes its screen read again, and a resync makes
    /// both read again; other changes leave them alone (PR-1, #1049).
    #[test]
    fn pr_1_channel_and_schedule_pushes_drive_their_screens() {
        let mut ch = Changes::default();
        assert_eq!(pushed_reads(&ch), (false, false));
        ch.channels.insert("c1".into());
        assert_eq!(pushed_reads(&ch), (true, false));
        let ch = Changes { schedules: true, ..Default::default() };
        assert_eq!(pushed_reads(&ch), (false, true));
        let ch = Changes { resync_all: true, ..Default::default() };
        assert_eq!(pushed_reads(&ch), (true, true));
        let ch = Changes { connection: true, ..Default::default() };
        assert_eq!(pushed_reads(&ch), (true, true));
        let ch = Changes { projects: true, ..Default::default() };
        assert_eq!(pushed_reads(&ch), (false, false));
    }
}

#[cfg(test)]
mod device_move_tests {
    use super::moved;
    use crate::core::api::{ApiError, ProjectPatchError};

    /// FR-L26.3: an accepted upload or one refused as invalid is finished; a refusal for any other
    /// reason (owner key, server down) waits for the next refresh.
    #[test]
    fn fr_l26_3_invalid_upload_is_dropped_and_others_wait() {
        assert!(moved::<()>(Ok(())));
        let invalid = ProjectPatchError::Rejected { status: 400, code: Some("invalid_field".into()), message: "x".into() };
        assert!(moved::<()>(Err(invalid)));
        let owner = ProjectPatchError::Rejected { status: 403, code: Some("owner_required".into()), message: "x".into() };
        assert!(!moved::<()>(Err(owner)));
        assert!(!moved::<()>(Err(ProjectPatchError::Api(ApiError::Peer("down".into())))));
    }
}
