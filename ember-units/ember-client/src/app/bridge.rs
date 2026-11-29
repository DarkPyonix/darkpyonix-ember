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
use crate::core::api::{UsagePeriod, UsageSummary};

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

use crate::app::ui::github_card::{should_fetch_github, should_poll_github, GITHUB_MIN_GAP};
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

/// Ask for today's tokens of `project` (the Session status tile). Only the first call per
/// project starts a request; the slow timer refreshes it.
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
fn settle(old: &Load<UsageSummary>, got: Result<UsageSummary, String>) -> Load<UsageSummary> {
    match got {
        Ok(u) => Load::Ready(u),
        Err(e) if matches!(old, Load::Ready(_)) => {
            tracing::debug!("usage refresh failed: {e}");
            old.clone()
        }
        Err(e) => Load::Failed(e),
    }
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
    fetch_members_day(s).await;
}

/// Today's tokens and turns per session over every project (Home 팀원별 효율, FR-U7). Demo
/// mode reports usage for its own sessions.
async fn fetch_members_day(s: &'static Services) {
    let today = crate::app::ui::home::today_utc();
    let got = match &s.demo {
        Some(d) => {
            let now = crate::app::demo::now_ms();
            let mut u = crate::app::demo::usage_summary(now);
            u.days.retain(|row| row.day == today);
            u.to = today;
            u.by_session = Some(d.usage_by_session(now));
            Ok(u)
        }
        None => s.client.api().usage_summary(&UsagePeriod::Day(today), None).await.map_err(|e| e.to_string()),
    };
    let old = s.ui.live.members_day.get_untracked();
    let new = settle(&old, got);
    if new != old {
        s.ui.live.members_day.set(new);
    }
}

async fn fetch_project_day(s: &'static Services, project: &str) {
    let today = crate::app::ui::home::today_utc();
    let got = match &s.demo {
        Some(_) => {
            let mut u = crate::app::demo::usage_summary(crate::app::demo::now_ms());
            u.days.retain(|d| d.day == today);
            Ok(u)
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

/// The 에이전트 data the server stores (FR-L20, FR-L20c to FR-L20e): the new-member defaults,
/// each harness's settings, the profiles and the pickers' model list. A part that fails keeps
/// what the screen had. Also called after the screen wrote a change.
pub async fn refresh_agent_settings(s: &'static Services) {
    if s.demo.is_some() {
        return;
    }
    let defaults = s.server.agent_defaults().await.ok();
    let settings = s.server.agent_settings().await.ok();
    let profiles = s.server.agent_profiles().await.ok();
    if let Some(ref d) = defaults {
        if s.ui.live.agent_defaults.get_untracked() != *d {
            s.ui.live.agent_defaults.set(d.clone());
        }
    }
    if defaults.is_some() || settings.is_some() || profiles.is_some() {
        crate::app::ui::cr::agents::sync_from_server(defaults.as_ref(), settings.as_ref(), profiles.as_deref());
    }
    match s.server.agent_models().await {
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
        fetch_usage_summary(s).await;
        fetch_project_days(s).await;
        return;
    }
    // Computers: list at once without probing so the list renders before reachability is
    // known (FR-L3), then probe and update in place.
    if first {
        if let Ok(list) = s.server.computers(false).await {
            crate::app::ui::files_service::note_computers(&list);
            let merged = s.client.read(|st| merge_computers(st.computers(), &list));
            s.client.apply(Input::ComputersLoaded(merged));
        }
    }
    match s.server.accounts().await {
        Ok(a) => {
            s.ui.live.accounts.set(a);
        }
        Err(e) => tracing::debug!("accounts refresh failed: {e}"),
    }
    let g = s.server.chatgpt_accounts().await.unwrap_or_default();
    s.ui.live.chatgpt.set(g);
    match s.client.api().usage(Some(14)).await {
        Ok(u) => {
            s.ui.live.usage.set(u);
        }
        Err(e) => tracing::debug!("usage refresh failed: {e}"),
    }
    fetch_usage_summary(s).await;
    if !first {
        fetch_github(s, false).await;
    }
    fetch_project_days(s).await;
    match s.client.agents().await {
        Ok(a) => {
            s.ui.live.agents_checked_ms
                .set(Some(crate::app::ui::agents::latest_detected_at(&a).unwrap_or_else(|| crate::app::demo::now_ms().max(0) as u64)));
            s.ui.live.agents.set(a);
        }
        Err(e) => tracing::debug!("agents refresh failed: {e}"),
    }
    refresh_agent_settings(s).await;
    // Probing asks every node and can take a while; last.
    match s.server.computers(true).await {
        Ok(list) => {
            crate::app::ui::files_service::note_computers(&list);
            let merged = s.client.read(|st| merge_computers(st.computers(), &list));
            s.client.apply(Input::ComputersLoaded(merged));
        }
        Err(e) => tracing::debug!("computers refresh failed: {e}"),
    }
}

#[cfg(test)]
mod github_poll_tests {
    use super::*;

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
