//! compose-rust version of the Routines screen (#220 phase 7; FR-L25, `docs/DESIGN.md` section
//! 6.5): a dashboard on top (KPIs, success ring, weekday bars), routines grouped by project
//! below it, a detail panel, and the routine create/edit form.
//!
//! Pure decisions (cron parser, civil calendar, grouping, validation, schedule API mapping)
//! stay in [`crate::app::ui::routines`] and are re-exported. Only the drawing and orchestration
//! are rewritten here with compose-rust primitives (`MutableState`, `cu::*`, `EmberCard`).

#![allow(non_snake_case)]

use std::future::Future;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use compose_rust::runtime::{
    launched_effect, mutable_state_of, remember, remember_with_key,
    MutableState,
};
use crate::app::ui::window_size::current_window_size;
use compose_rust::ui::Modifier;
use compose_rust::{Alignment, ButtonVariant, Color, DrawList, IconRole, ShapeRole};

use crate::core::api::ApiError;

use crate::app::ui::routines::entry_next_text;

pub use crate::app::ui::routines::{
    apply_server_run_started, begin_demo_run, changed_patch, demo_run_allowed,
    demo_session_title, draft_schedule_kind, event_field_text, finish_demo_run, has_running_remote_run,
    parse_ci_event, patch_is_empty,
    resolve_run_session_id, rollback_optimistic_run, run_is_simulated, run_now_busy, DEMO_RUN_BUSY, DEMO_RUN_DONE,
    DEMO_RUN_MS, DEMO_RUN_STARTED, DEMO_SESSION_PREFIX,
    REMOTE_RUN_STARTED, SAMPLE_FLAG,
    not_saved_sentence, run_row_text, run_tile_sub, unsaved_fields,
    ago, big_time, civil_from_days, cron_valid, days_from_civil,
    describe_cron, filter_projects, format_next, group_by_project, kind_text, kpis,
    last_run_text, minutes_at, ms_to_minutes, name_from_prompt, new_schedule, next_run,
    overall_success, pane_mode, run_from_server, schedule_line, schedule_patch,
    schedule_to_entry, schedule_to_routine, success_percent, weekday, weekday_bar_parts, weekday_bar_radius,
    weekday_bars, weekday_card_height, weekday_chart_size, DayBar,
    Entry, FormDraft, FormError, FormField, Leave, LeaveDecision, leave_decision, routine_form_dirty,
    ROUTINE_DISCARD_QUESTION, FormLayout, Group, FORM_FIELDS, form_layout, form_rows, form_two_columns,
    agent_label, can_run, model_choices, schedule_description, UNKNOWN_AGENT, UNKNOWN_AGENT_RUN_NOTICE, when_big_max_lines, LocalStore, Minutes, PaneMode, Routine, RoutineKpi,
    RoutineStore, Run, RunStatus, StoreError, Trigger, LOCAL_NOTE, LOCAL_OFFSET_MIN, OFFLINE_NOTE,
};
use crate::app::ui::home::{
    bar_rects, computer_chip_text, default_mode, default_option, harness_block,
    model_catalog, modes_for, project_options, DEFAULT_PROJECT, Harness, Selection,
};
use super::components::{
    pill_colors, pill_metrics, pressable_on, AppButton, BackButton, ButtonKind, EmberCard, EmberField, EmberSheet, InsetPanel, SearchField,
    ChoiceRow, CloseButton, FieldOptions, Label, MonoLabel, NamedClickable, NamedClickableOn, NamedDisabled, NamedSelect, Pill, PillTone, SheetFooter,
};
use super::characters::{CharState, Character};
use super::compat::Spinner;
use super::shell::NavIcon;
use super::theme::*;
use crate::app::services::{run_shared, services, try_services};
use crate::app::ui::cr::notice;

// ---------------------------------------------------------------------------------------------
// Orchestration helpers
// ---------------------------------------------------------------------------------------------

const RUN_NOTICE: &str = "서버에 연결되지 않아 지금 실행할 수 없습니다";
const NO_CWD_NOTICE: &str =
    "이 프로젝트의 작업 폴더를 알 수 없습니다. 프로젝트에서 세션을 한 번 시작하셔야 합니다";
const RUNS_SHOWN: usize = 20;

fn store() -> &'static Mutex<LocalStore> {
    static STORE: OnceLock<Mutex<LocalStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(LocalStore::default()))
}

/// Runs `f` on the device-local store.
pub fn with_store<R>(f: impl FnOnce(&mut LocalStore) -> R) -> R {
    let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// Clears the device-local store.
pub fn clear_local_store() {
    with_store(|s| *s = LocalStore::default());
}

/// Whether Routines should display sample demo entries instead of querying the server.
pub fn should_use_sample_entries(route_env: Option<&str>, demo_active: bool) -> bool {
    route_env == Some("routines") || demo_active
}

fn sample_mode() -> bool {
    let has_server = std::env::var("EMBER_SERVER_URL")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    !has_server
        && should_use_sample_entries(
            std::env::var("EMBER_CR_ROUTE").ok().as_deref(),
            crate::app::demo::active_from_env() || try_services().is_some_and(|s| s.demo.is_some()),
        )
}

/// Whether the demo is on. The simulated run needs this, not just the sample route (#494).
fn demo_active() -> bool {
    crate::app::demo::active_from_env() || try_services().is_some_and(|s| s.demo.is_some())
}

/// The simulated run of the demo (#494): a "실행 중" entry now, then a finished one linking a new
/// sample session. Called only when [`demo_run_allowed`] says so.
fn demo_run(id: &str, entries_st: &MutableState<Vec<Entry>>, tick: &MutableState<u32>) {
    let mut list = entries_st.get();
    let Some(e) = list.iter_mut().find(|e| e.routine.id == id) else {
        notice::post("루틴을 찾을 수 없습니다");
        return;
    };
    if let Err(msg) = begin_demo_run(e, now_local()) {
        notice::post(msg);
        return;
    }
    let r = e.routine.clone();
    entries_st.set(list);
    tick.update(|v| *v += 1);
    notice::post(DEMO_RUN_STARTED);
    if try_services().is_none() {
        return;
    }
    // An unknown agent never runs (#1393); `on_run_now` refuses it before this.
    let Some(sel) = r.sel.selection() else {
        return;
    };
    let (entries_st, tick) = (*entries_st, *tick);
    let id = id.to_string();
    run_shared(
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(DEMO_RUN_MS)).await;
            let body = crate::core::wire::NewSession {
                project: sel.project.clone(),
                agent: sel.option.harness.kind().to_string(),
                cwd: String::new(),
                model: sel.option.model_id(),
                title: Some(demo_session_title(&r.name)),
                // A routine run is an agent conversation (FR-S19).
                chat_mode: crate::core::wire::ChatMode::Agent,
                agent_profile: None,
                account: None,
                mode: Some(sel.mode.key().to_string()),
                effort: sel.option.effort.map(str::to_string),
            };
            let svc = services();
            let sid = svc.create_session(&body).await.ok().map(|rec| rec.id);
            if let (Some(id), Some(demo)) = (&sid, &svc.demo) {
                demo.send_message(&svc.client, id, &r.prompt);
            }
            sid
        },
        move |session| {
            let mut list = entries_st.get();
            if let Some(e) = list.iter_mut().find(|e| e.routine.id == id) {
                finish_demo_run(e, session);
            }
            entries_st.set(list);
            tick.update(|v| *v += 1);
            notice::post(DEMO_RUN_DONE);
        },
    );
}

/// Capture-only hook, debug builds only: `EMBER_CR_ROUTINE_EDIT=1` opens the edit form of the
/// routine selected by `EMBER_CR_ROUTINE` at start.
fn capture_edit_panel(selected: Option<&str>) -> Panel {
    if cfg!(debug_assertions) && std::env::var("EMBER_CR_ROUTINE_EDIT").as_deref() == Ok("1")
        && let Some(id) = selected {
            return Panel::Edit(id.to_string());
        }
    Panel::View
}

/// Capture-only hook, debug builds and demo mode only: `EMBER_CR_ROUTINE_RUN=running` (or `1`)
/// starts the simulated run of the selected routine at start and holds the "실행 중" state
/// without finishing, `=done` shows the finished entry. It needs no timer, so a screenshot
/// always catches the state (`EMBER_CR_ROUTINE_RUN_AT` is therefore not needed).
fn capture_demo_run(entries: &mut [Entry], selected: Option<&str>) {
    if !cfg!(debug_assertions) || !demo_active() {
        return;
    }
    let mode = std::env::var("EMBER_CR_ROUTINE_RUN").unwrap_or_default();
    if !matches!(mode.as_str(), "1" | "running" | "done") {
        return;
    }
    let fallback = entries.first().map(|e| e.routine.id.clone());
    let Some(id) = selected.map(str::to_string).or(fallback) else { return };
    let Some(e) = entries.iter_mut().find(|e| e.routine.id == id) else { return };
    if !demo_run_allowed(true, sample_entries().iter().any(|s| s.routine.id == id)) {
        return;
    }
    if begin_demo_run(e, now_local()).is_ok() && mode == "done" {
        finish_demo_run(e, Some(format!("{DEMO_SESSION_PREFIX}capture")));
    }
}

/// Sync `entries_st` and `online_st` from [`Remote`] and [`LocalStore`].
pub fn sync_from_remote(entries_st: &MutableState<Vec<Entry>>, online_st: &MutableState<bool>) {
    let (on, mut remote_entries) = with_remote(|r| (r.online, r.entries.clone()));
    remote_entries.extend(with_store(|s| s.entries()));
    online_st.set(on);
    entries_st.set(remote_entries);
}

/// What the server last answered: `online` is false until a load succeeds.
#[derive(Default)]
pub struct Remote {
    pub online: bool,
    pub entries: Vec<Entry>,
}

fn remote() -> &'static Mutex<Remote> {
    static REMOTE: OnceLock<Mutex<Remote>> = OnceLock::new();
    REMOTE.get_or_init(|| Mutex::new(Remote::default()))
}

pub fn with_remote<R>(f: impl FnOnce(&mut Remote) -> R) -> R {
    let mut guard = remote().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

fn remote_schedule_allowed(sample: bool, online: bool) -> bool {
    !sample && online
}

/// Whether `id` is a server schedule (else it is on this device).
pub fn is_remote(id: &str) -> bool {
    with_remote(|r| remote_schedule_allowed(sample_mode(), r.online) && r.entries.iter().any(|e| e.routine.id == id))
}

/// The server's schedules with their recent runs.
pub async fn load_remote() -> Result<Vec<Entry>, ApiError> {
    load_remote_from(services().client.api()).await
}

/// Loads all schedules and their recent runs from `api` (FR-L25, #494).
pub async fn load_remote_from(api: &crate::core::api::Api) -> Result<Vec<Entry>, ApiError> {
    let mut out = Vec::new();
    for s in api.schedules(None).await? {
        let runs = api.schedule_runs(&s.id, Some(RUNS_SHOWN)).await?;
        out.push(schedule_to_entry(&s, &runs));
    }
    Ok(out)
}

fn unreachable_err(e: &ApiError) -> bool {
    e.status().is_none()
}

pub fn apply_load(r: Result<Vec<Entry>, ApiError>) {
    with_remote(|st| match r {
        Ok(entries) => {
            st.online = true;
            st.entries = entries;
        }
        Err(e) => {
            tracing::warn!("loading routines failed: {e}");
            if unreachable_err(&e) {
                st.online = false;
                st.entries.clear();
            }
        }
    });
}

fn refresh(tick: MutableState<u32>) {
    if try_services().is_none() {
        return;
    }
    run_shared(
        async move { load_remote().await },
        move |r| {
            apply_load(r);
            tick.update(|v| *v += 1);
        },
    );
}

fn remote_action<F>(
    tick: MutableState<u32>,
    entries_st: MutableState<Vec<Entry>>,
    online_st: MutableState<bool>,
    work: F,
) where
    F: Future<Output = Result<Option<String>, ApiError>> + Send + 'static,
{
    if try_services().is_none() {
        return;
    }
    run_shared(
        async move {
            let done = work.await;
            (done, load_remote().await)
        },
        move |(done, list)| {
            apply_load(list);
            sync_from_remote(&entries_st, &online_st);
            match done {
                Ok(Some(text)) => notice::post(text),
                Ok(None) => {}
                Err(e) => notice::post(format!("서버가 요청을 처리하지 못했습니다: {e}")),
            }
            tick.update(|v| *v += 1);
        },
    );
}

/// Inserts the optimistic `RunStatus::Running` placeholder into `entries_st` and `REMOTE` for
/// `id` before calling `POST /api/schedules/{id}/run` (FR-L25, #494).
pub fn begin_remote_run_now(
    id: &str,
    now: Minutes,
    entries_st: &MutableState<Vec<Entry>>,
) -> Result<(), &'static str> {
    let mut list = entries_st.get();
    let Some(e) = list.iter_mut().find(|e| e.routine.id == id) else {
        return Err("루틴을 찾을 수 없습니다");
    };
    begin_demo_run(e, now)?;
    entries_st.set(list);
    with_remote(|r| {
        if let Some(re) = r.entries.iter_mut().find(|e| e.routine.id == id) {
            let _ = begin_demo_run(re, now);
        }
    });
    Ok(())
}

/// Applies the result of `POST /api/schedules/{id}/run` (`run_res`) and the refreshed
/// schedule list (`list`) to `REMOTE`, `entries_st` and `online_st`, rolling back any
/// optimistic placeholder on error and returning the user-facing notice text (FR-L25, #494).
pub fn finish_remote_run_now(
    id: &str,
    run_res: Result<crate::core::wire::ScheduleRun, ApiError>,
    list: Result<Vec<Entry>, ApiError>,
    entries_st: &MutableState<Vec<Entry>>,
    online_st: &MutableState<bool>,
) -> String {
    apply_load(list);
    match run_res {
        Ok(run) => {
            let msg = with_remote(|r| {
                r.entries
                    .iter_mut()
                    .find(|e| e.routine.id == id)
                    .map(|e| apply_server_run_started(e, &run))
                    .unwrap_or_else(|| match &run.error {
                        Some(err) => format!("실행하지 못했습니다: {err}"),
                        None => REMOTE_RUN_STARTED.to_string(),
                    })
            });
            sync_from_remote(entries_st, online_st);
            msg
        }
        Err(e) => {
            with_remote(|r| {
                if let Some(re) = r.entries.iter_mut().find(|e| e.routine.id == id) {
                    rollback_optimistic_run(re);
                }
            });
            sync_from_remote(entries_st, online_st);
            let mut cur = entries_st.get();
            if let Some(le) = cur.iter_mut().find(|e| e.routine.id == id)
                && rollback_optimistic_run(le) {
                    entries_st.set(cur);
                }
            format!("서버가 요청을 처리하지 못했습니다: {e}")
        }
    }
}

/// Start a remote schedule run (`POST /api/schedules/{id}/run`), immediately marking the
/// routine as `"실행 중"` (`RunStatus::Running`), refreshing the client's session list when a
/// session is created, and syncing the updated run list from the server (FR-L25, #494).
fn remote_run_now(
    id: &str,
    entries_st: &MutableState<Vec<Entry>>,
    online_st: &MutableState<bool>,
    tick: &MutableState<u32>,
) {
    if try_services().is_none() {
        notice::post(RUN_NOTICE);
        return;
    }
    if let Err(msg) = begin_remote_run_now(id, now_local(), entries_st) {
        notice::post(msg);
        return;
    }
    tick.update(|v| *v += 1);
    let id = id.to_string();
    let entries_st = *entries_st;
    let online_st = *online_st;
    let tick = *tick;
    run_shared(
        async move {
            let svc = services();
            let api = svc.client.api();
            let run_res = api.run_schedule(&id).await;
            if let Ok(run) = &run_res
                && run.session_id.is_some()
                    && let Ok(sessions) = api.sessions(None).await {
                        svc.client.apply(crate::core::Input::SessionsLoaded(sessions));
                    }
            let list = load_remote().await;
            (id, run_res, list)
        },
        move |(id, run_res, list)| {
            let msg = finish_remote_run_now(&id, run_res, list, &entries_st, &online_st);
            notice::post(msg);
            tick.update(|v| *v += 1);
        },
    );
}

/// Local minutes now.
pub fn now_local() -> Minutes {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    secs / 60 + LOCAL_OFFSET_MIN
}

/// `(id, name)` of registered computers and existing project names.
fn live_choices() -> (Vec<(String, String)>, Vec<String>) {
    let Some(svc) = try_services() else {
        return (Vec::new(), Vec::new());
    };
    let _ = svc.ui.live.launcher.get();
    svc.client.read(|s| {
        let computers = s
            .computers()
            .iter()
            .filter(|c| c.id != "local")
            .map(|c| (c.id.clone(), c.name.clone()))
            .collect();
        let projects = crate::app::model::project_cards(s)
            .into_iter()
            .map(|c| c.name)
            .collect();
        (computers, projects)
    })
}

fn live_agents() -> Vec<(String, bool)> {
    let Some(svc) = try_services() else {
        return Vec::new();
    };
    svc.ui
        .live
        .agents
        .get()
        .iter()
        .map(|a| (a.kind.clone(), a.installed))
        .collect()
}

fn status_tone(s: RunStatus) -> PillTone {
    match s {
        RunStatus::Done => PillTone::Green,
        RunStatus::Failed => PillTone::Red,
        RunStatus::Running => PillTone::Blue,
        RunStatus::Skipped | RunStatus::Missed => PillTone::Orange,
    }
}

fn detail_state() -> Option<MutableState<bool>> {
    try_services().map(|s| s.ui.detail_open)
}

/// The room a phone keeps below the content so the floating tab bar (`TABBAR_H` plus its
/// `TABBAR_BOTTOM_GAP`, `shell.rs`) never covers the last row: the bar, its gap and one `SP[3]`.
pub fn compact_bottom_clearance() -> f32 {
    TABBAR_H + TABBAR_BOTTOM_GAP + SP[3]
}

/// The search field's width in the list pane, from the layout rules in `ListPane`: the screen
/// content (window minus the page padding twice) minus the list box's padding and border twice,
/// minus the search row's fixed parts (12 leading, 18 icon, `SP[1]` after the icon and `SP[1]`
/// trailing). The field is laid out by weight, so this is the share it receives, not a width it
/// is given.
pub fn search_field_width(width_dp: f32, compact: bool) -> f32 {
    let page_pad = if compact { SP[3] } else { SP[6] };
    let pane = if compact { width_dp - 2.0 * page_pad } else { list_pane_width(width_dp) };
    (pane - 2.0 * (13.0 + 1.0) - (12.0 + 18.0 + SP[1] + SP[1])).max(0.0)
}

/// The list panel's width: 400 above 1279 dp, 320 up to 1279, 300 up to 900.
pub fn list_pane_width(width_dp: f32) -> f32 {
    if width_dp > 1279.0 {
        400.0
    } else if width_dp > 900.0 {
        320.0
    } else {
        300.0
    }
}

/// How the detail header lays out its actions (FR-L25, #492).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailHeader {
    /// Title, trigger pill and the three actions in one row.
    Inline,
    /// The actions move under the title because the panel is too narrow for one row.
    Stacked,
    /// Phone: a back button and icon-only actions.
    Icons,
}

/// The detail panel is narrower than this and its actions move under the title.
pub const DETAIL_STACK_BELOW: f32 = 420.0;
/// The three tiles sit in one row from this panel width, and stack below it.
pub const DETAIL_TILES_ROW_FROM: f32 = 520.0;
/// The inset panel's own chrome on both sides: its padding, the 4 dp rails and the 12 dp inner.
pub const INSET_CHROME: f32 = 56.0;

/// The width of the detail panel: the content column, less the list column and the gap beside it
/// when both show.
pub fn detail_panel_width(window_dp: f32, content_dp: f32, compact: bool) -> f32 {
    if compact {
        content_dp
    } else {
        (content_dp - list_pane_width(window_dp) - SP[4]).max(0.0)
    }
}

pub fn detail_header_layout(panel_w: f32, compact: bool) -> DetailHeader {
    if compact {
        DetailHeader::Icons
    } else if panel_w < DETAIL_STACK_BELOW {
        DetailHeader::Stacked
    } else {
        DetailHeader::Inline
    }
}

pub fn detail_tile_columns(panel_w: f32) -> usize {
    if panel_w >= DETAIL_TILES_ROW_FROM {
        3
    } else {
        1
    }
}

/// The width the prompt text has inside the detail panel.
pub fn detail_prompt_width(panel_w: f32, compact: bool) -> f32 {
    let pad = if compact { SP[2] } else { SP[3] };
    (panel_w - 2.0 * pad - INSET_CHROME).max(0.0)
}

/// The detail header's height: the mockup's `.rt-dh` (`min-height: 56px`), for every layout
/// but the stacked one.
pub const DETAIL_HEADER_H: f32 = 56.0;
/// The ring beside the big time.
pub const DETAIL_RING: f32 = 76.0;
/// A run tile's padding (`.runtile { padding: 10px }`).
pub const RUN_TILE_PAD: f32 = 10.0;
/// One run tile (`.runtile`): 10 above and below the time and the session line (#848).
pub const RUN_TILE_H: f32 = 2.0 * RUN_TILE_PAD + 2.0 * Fs::Xs.line_height();
/// The run tile's character (`bot(.., 30)`).
pub const RUN_TILE_AVATAR: f32 = 30.0;
/// The accessible name of a run tile: the whole tile opens the run's session.
pub const OPEN_SESSION_LABEL: &str = "세션 열기";

/// The run history's columns: two (`.runtiles`), one on a phone (560 px and below).
pub fn run_tile_columns(compact: bool) -> usize {
    if compact {
        1
    } else {
        2
    }
}

/// The schedule line's type step: `.rt-sched` 15/500 `text-2` (#848).
pub const SCHED_FS: Fs = Fs::Lg;

/// The detail body's padding: 14 on a wide panel, 12 on a phone.
pub fn detail_body_pad(compact: bool) -> f32 {
    if compact {
        12.0
    } else {
        14.0
    }
}

/// The gap between the detail body's sections.
pub const DETAIL_GAP: f32 = SP[3];

/// The big time's type step: 40 on a wide panel, 28 on a phone (mockup `.rt-hero-when .when`,
/// `--fs-4xl`, and `--fs-2xl` at 560 px and below).
pub fn detail_when_fs(compact: bool) -> Fs {
    if compact {
        Fs::Xl2
    } else {
        Fs::Xl4
    }
}

/// One key-value tile: the inset's padding, the label, the value, and `sub_lines` of the muted
/// line under it. The inset already pads 12 16 (`.inset`), so the tile adds none of its own.
fn kv_tile_h(sub_lines: u32) -> f32 {
    let sub = if sub_lines > 0 { SP[0] + sub_lines as f32 * Fs::Xs.line_height() } else { 0.0 };
    PAD_ROW_V * 2.0 + Fs::Xs.line_height() + SP[0] + Fs::Sm.line_height() + sub
}

/// How far below the top of the detail card the first 실행 기록 row ends, from the same
/// constants the drawing uses (FR-L25, #494). `prompt_lines` is how many lines the prompt
/// takes, `computer_sub_lines` how many the 컴퓨터 tile's note takes (2 on a phone). A time
/// routine's big time is one line; an event's may take two and is not covered here.
pub fn detail_first_run_bottom(panel_w: f32, compact: bool, prompt_lines: u32, computer_sub_lines: u32) -> f32 {
    let header = match detail_header_layout(panel_w, compact) {
        DetailHeader::Stacked => 2.0 * SP[3] + Fs::Lg.line_height() * 2.0 + SP[2] + H_CTL,
        _ => DETAIL_HEADER_H,
    };
    let when_col = detail_when_fs(compact).line_height()
        + SP[0]
        + SCHED_FS.line_height()
        + SP[0]
        + Fs::Xs.line_height();
    let when = when_col.max(DETAIL_RING);
    let tiles = if detail_tile_columns(panel_w) >= 3 {
        kv_tile_h(1).max(kv_tile_h(computer_sub_lines))
    } else {
        kv_tile_h(1) + SP[2] + kv_tile_h(computer_sub_lines).max(kv_tile_h(0))
    };
    let prompt = PAD_ROW_V * 2.0 + Fs::Xs.line_height() + SP[0] + prompt_lines as f32 * Fs::Sm.line_height();
    let history = Fs::Md.line_height() + SP[1] + RUN_TILE_H;
    header + 1.0 + detail_body_pad(compact) + when + DETAIL_GAP + tiles + DETAIL_GAP + prompt + DETAIL_GAP + history
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Panel {
    #[default]
    View,
    Edit(String),
    New,
}

// ---------------------------------------------------------------------------------------------
// Public screen entry points
// ---------------------------------------------------------------------------------------------

/// 루틴 (Routines) screen on compose-rust (FR-L25).
pub fn RoutinesScreen() {
    let tick = remember(|| mutable_state_of(0_u32));
    let _ = try_services().map(|s| s.ui.live.launcher.get());
    let is_demo = sample_mode();
    if !is_demo {
        // Read at the start and again on every schedule push or reconnect (PR-1, #1049): the
        // bridge bumps `live.schedules`, so a running run's progress comes without a timer.
        let pushed = try_services().map(|s| s.ui.live.schedules.get()).unwrap_or(0);
        let tick_refresh = tick;
        launched_effect(pushed, move || async move {
            refresh(tick_refresh);
        });
    }
    let _ = tick.get();
    let (entries, online) = if is_demo {
        let mut sample = sample_entries();
        let local = with_store(|s| s.entries());
        for entry in local {
            if let Some(slot) = sample.iter_mut().find(|e| e.routine.id == entry.routine.id) {
                let runs = if entry.runs.is_empty() {
                    std::mem::take(&mut slot.runs)
                } else {
                    entry.runs
                };
                let next_at = entry.next_at.or(slot.next_at);
                *slot = Entry {
                    routine: entry.routine,
                    runs,
                    next_at,
                };
            } else {
                sample.push(entry);
            }
        }
        (sample, true)
    } else {
        let (online, mut entries) = with_remote(|r| (r.online, r.entries.clone()));
        let device = with_store(|s| s.entries());
        entries.extend(device);
        (entries, online)
    };
    RoutinesScreenWith(entries, online);
}

fn project_rank(p: &str) -> usize {
    match p {
        "ember" => 0,
        "core" => 1,
        "pyx" => 2,
        "site" => 3,
        DEFAULT_PROJECT => 4,
        _ => 5,
    }
}

fn ordered_filter_projects(all: &[Routine]) -> Vec<String> {
    let mut projects: Vec<String> = vec![
        "ember".into(),
        "core".into(),
        "pyx".into(),
        "site".into(),
        DEFAULT_PROJECT.into(),
    ];
    for r in all {
        if !projects.contains(&r.sel.project) {
            projects.push(r.sel.project.clone());
        }
    }
    projects.sort_by_key(|p| project_rank(p));
    projects
}

/// Routines screen with explicit entries, for review captures and previews.
pub fn RoutinesScreenWith(entries: Vec<Entry>, online: bool) {
    let theme = ember_theme();
    let p = theme.palette;
    let window = current_window_size();
    let compact = window.is_compact();

    let launch_tick = try_services().map(|s| s.ui.live.launcher.get()).unwrap_or(0);
    let tick = remember(|| mutable_state_of(0_u32));
    let entries_for_preset = entries.clone();
    let entries_for_selected = entries.clone();
    let selected = remember_with_key(launch_tick, move || {
        let preset = std::env::var("EMBER_CR_ROUTINE")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .and_then(|v| {
                v.parse::<usize>()
                    .ok()
                    .and_then(|i| entries_for_selected.get(i))
                    .map(|e| e.routine.id.clone())
                    .or(Some(v))
            });
        mutable_state_of(preset)
    });
    let panel_preset = capture_edit_panel(selected.get().as_deref());
    let preset_initial = match &panel_preset {
        Panel::Edit(id) => entries_for_preset
            .iter()
            .find(|e| e.routine.id == *id)
            .map(|e| FormDraft::from_routine(&e.routine)),
        _ => None,
    }
    .unwrap_or_else(|| FormDraft::new(DEFAULT_PROJECT));
    let panel = remember_with_key(launch_tick, move || mutable_state_of(panel_preset));
    // The form's draft and the draft it opened with live here, so every route out of the form
    // can ask whether it holds changes (FR-L25, #511).
    let form_draft = remember_with_key(launch_tick, {
        let d = preset_initial.clone();
        move || mutable_state_of(d)
    });
    let form_init = remember_with_key(launch_tick, move || mutable_state_of(preset_initial));
    let pending_leave = remember_with_key(launch_tick, || mutable_state_of(None::<Leave>));
    let filter = remember_with_key(launch_tick, || mutable_state_of(None::<String>));
    let query = remember_with_key(launch_tick, || mutable_state_of(String::new()));
    let capture_sel = selected.get();
    let entries_state = remember_with_key(launch_tick, move || {
        let mut entries = entries;
        capture_demo_run(&mut entries, capture_sel.as_deref());
        mutable_state_of(entries)
    });
    let online_state = remember_with_key(launch_tick, move || mutable_state_of(online));

    let _ = tick.get();
    if !sample_mode() {
        let (remote_online, mut remote_entries) = with_remote(|r| (r.online, r.entries.clone()));
        if remote_online || !remote_entries.is_empty() {
            remote_entries.extend(with_store(|s| s.entries()));
            if online_state.get_untracked() != remote_online {
                online_state.set(remote_online);
            }
            if entries_state.get_untracked() != remote_entries {
                entries_state.set(remote_entries);
            }
        }
    }
    let cur_entries = entries_state.get();
    let cur_online = online_state.get();
    let device_only = with_store(|s| !s.entries().is_empty());
    let now = now_local();
    let (computers, existing_projects) = live_choices();

    let routines: Vec<Routine> = cur_entries.iter().map(|e| e.routine.clone()).collect();
    let mut groups = group_by_project(&routines, filter.get().as_deref(), &query.get());
    groups.sort_by_key(|g| project_rank(&g.project));
    let pills = ordered_filter_projects(&routines);
    let cur_sel = selected.get();
    let current = cur_sel.as_ref().filter(|id| cur_entries.iter().any(|e| e.routine.id == **id));
    let shown = if compact {
        current.cloned()
    } else {
        current.cloned().or_else(|| {
            groups
                .first()
                .and_then(|g| g.routines.first())
                .map(|r| r.id.clone())
        })
    };
    let detail = shown
        .as_ref()
        .and_then(|id| cur_entries.iter().find(|e| e.routine.id == *id))
        .cloned();
    let mode = pane_mode(compact, current.is_some());
    if let Some(d) = detail_state() {
        d.set(compact && current.is_some());
    }
    let pad = if compact { SP[3] } else { SP[6] };
    let panel_w = detail_panel_width(
        window.width_dp,
        super::home::content_width(window.width_dp, pad),
        compact,
    );
    // The form's field widths, worked out here where the window is known: inside the sheet's
    // own content the window size reads 0 (#493).
    let form_w_inline = form_field_width(window.width_dp, panel_w, FormLayout::Inline);
    let form_w_sheet = form_field_width(window.width_dp, panel_w, FormLayout::Sheet);

    let on_toggle = {
        let entries_st = entries_state;
        let online_st = online_state;
        let tick_ref = tick;
        move |id: String, on: bool| {
            if is_remote(&id) {
                remote_action(
                    tick_ref,
                    entries_st,
                    online_st,
                    async move {
                        let api = services().client.api();
                        if on {
                            api.resume_schedule(&id).await?;
                        } else {
                            api.pause_schedule(&id).await?;
                        }
                        Ok(None)
                    },
                );
            } else {
                if with_store(|s| s.set_enabled(&id, on)).is_err()
                    && let Some(e) = entries_st.get().iter().find(|e| e.routine.id == id) {
                        let mut r = e.routine.clone();
                        r.enabled = on;
                        with_store(|s| s.save(r));
                    }
                entries_st.update(|list| {
                    if let Some(e) = list.iter_mut().find(|e| e.routine.id == id) {
                        e.routine.enabled = on;
                    }
                });
                tick_ref.update(|v| *v += 1);
            }
        }
    };

    let on_run_now = {
        let tick_ref = tick;
        let entries_st = entries_state;
        let online_st = online_state;
        move |id: String| {
            // A routine whose agent is unknown never runs as another harness (#1393).
            if entries_st.get().iter().any(|e| e.routine.id == id && !can_run(&e.routine)) {
                notice::post(UNKNOWN_AGENT_RUN_NOTICE);
                return;
            }
            if is_remote(&id) {
                remote_run_now(&id, &entries_st, &online_st, &tick_ref);
                return;
            }
            let sample = sample_entries().iter().any(|e| e.routine.id == id);
            if demo_run_allowed(demo_active(), sample) {
                demo_run(&id, &entries_st, &tick_ref);
                return;
            }
            if sample_mode() && sample {
                notice::post(RUN_NOTICE);
                return;
            }
            match with_store(|s| s.run_now(&id)) {
                Err(StoreError::Unavailable) => notice::post(RUN_NOTICE),
                Err(StoreError::NotFound) => notice::post("루틴을 찾을 수 없습니다"),
                Ok(()) => {}
            }
        }
    };

    let on_save = {
        let entries_st = entries_state;
        let online_st = online_state;
        let tick_ref = tick;
        let panel_ref = panel;
        let selected_ref = selected;
        move |(draft, editing): (FormDraft, Option<String>)| {
            if let Some(id) = editing.clone().filter(|id| is_remote(id)) {
                let old = with_remote(|r| {
                    r.entries
                        .iter()
                        .find(|e| e.routine.id == id)
                        .map(|e| e.routine.clone())
                });
                let unsaved = old.as_ref().map(|o| unsaved_fields(&draft, o)).unwrap_or_default();
                let mut patch = match &old {
                    Some(o) => changed_patch(&draft, o),
                    None => schedule_patch(&draft),
                };
                if patch.project.is_some() {
                    let cwd = try_services().and_then(|svc| {
                        svc.client.read(|s| crate::app::model::latest_cwd(s, &draft.sel.project))
                    });
                    let Some(cwd) = cwd else {
                        notice::post(NO_CWD_NOTICE);
                        return;
                    };
                    patch.cwd = Some(cwd);
                }
                if patch_is_empty(&patch) {
                    // Nothing the server can store changed; do not send an empty PATCH.
                    panel_ref.set(Panel::View);
                    notice::post(
                        not_saved_sentence(&unsaved)
                            .unwrap_or_else(|| "바뀐 내용이 없습니다".to_string()),
                    );
                    return;
                }
                remote_action(
                    tick_ref,
                    entries_st,
                    online_st,
                    async move {
                        services().client.api().update_schedule(&id, &patch).await?;
                        Ok(not_saved_sentence(&unsaved).map(|n| format!("{n}. 나머지 변경 사항은 저장했습니다")))
                    },
                );
                panel_ref.set(Panel::View);
                return;
            }
            if editing.is_none() && with_remote(|r| remote_schedule_allowed(sample_mode(), r.online)) {
                let cwd = try_services().and_then(|svc| {
                    svc.client.read(|s| crate::app::model::latest_cwd(s, &draft.sel.project))
                });
                let Some(cwd) = cwd else {
                    notice::post(NO_CWD_NOTICE);
                    return;
                };
                let body = new_schedule(&draft, &cwd);
                let tick_spawn = tick_ref;
                let sel_spawn = selected_ref;
                let ent_spawn = entries_st;
                let onl_spawn = online_st;
                run_shared(
                    async move {
                        let made = services().client.api().create_schedule(&body).await;
                        (made, load_remote().await)
                    },
                    move |(made, list)| {
                        apply_load(list);
                        match made {
                            Ok(s) => {
                                sel_spawn.set(Some(s.id));
                            }
                            Err(e) if unreachable_err(&e) => {
                                let id = with_store(|st| st.next_id());
                                with_store(|st| st.save(draft.into_routine(&id, true)));
                                sel_spawn.set(Some(id));
                                notice::post(OFFLINE_NOTE);
                            }
                            Err(e) => notice::post(format!("서버가 루틴을 만들지 못했습니다: {e}")),
                        }
                        let (on, mut remote_entries) = with_remote(|r| (r.online, r.entries.clone()));
                        remote_entries.extend(with_store(|s| s.entries()));
                        onl_spawn.set(on);
                        ent_spawn.set(remote_entries);
                        tick_spawn.update(|v| *v += 1);
                    },
                );
                panel_ref.set(Panel::View);
                return;
            }
            let id = editing
                .clone()
                .unwrap_or_else(|| with_store(|s| s.next_id()));
            let enabled = with_store(|s| {
                s.entries()
                    .iter()
                    .find(|e| e.routine.id == id)
                    .map(|e| e.routine.enabled)
            })
            .or_else(|| {
                entries_st
                    .get()
                    .iter()
                    .find(|e| e.routine.id == id)
                    .map(|e| e.routine.enabled)
            })
            .unwrap_or(true);
            let saved = draft.into_routine(&id, enabled);
            with_store(|s| s.save(saved.clone()));
            entries_st.update(|list| {
                match list.iter_mut().find(|e| e.routine.id == id) {
                    Some(slot) => slot.routine = saved,
                    None => list.push(Entry {
                        routine: saved,
                        runs: Vec::new(),
                        next_at: None,
                    }),
                }
            });
            selected_ref.set(Some(id));
            panel_ref.set(Panel::View);
            tick_ref.update(|v| *v += 1);
        }
    };

    let form_panel = panel.get();
    let form_initial = match &form_panel {
        Panel::View => None,
        Panel::New => Some((form_init.get(), None)),
        Panel::Edit(id) => cur_entries
            .iter()
            .any(|e| e.routine.id == *id)
            .then(|| (form_init.get(), Some(id.clone()))),
    };
    let form_dirty = form_initial.is_some() && routine_form_dirty(&form_init.get(), &form_draft.get());
    if let Some(svc) = try_services() {
        if svc.ui.routine_form_dirty.get_untracked() != form_dirty {
            svc.ui.routine_form_dirty.set(form_dirty);
        }
        if !form_dirty && svc.ui.routine_pending_leave.get().is_some() {
            svc.ui.routine_pending_leave.set(None);
        }
    }

    // Opening a form starts it from the stored routine (or an empty draft) and remembers that
    // starting point, which is what "changed" is measured against.
    let perform = {
        let (panel, selected, form_draft, form_init) =
            (panel, selected, form_draft, form_init);
        let (entries_st, filter) = (entries_state, filter);
        move |leave: Leave| {
            let open_form = |p: Panel| {
                let init = match &p {
                    Panel::Edit(id) => entries_st
                        .get()
                        .iter()
                        .find(|e| e.routine.id == *id)
                        .map(|e| FormDraft::from_routine(&e.routine)),
                    _ => None,
                }
                .unwrap_or_else(|| FormDraft::new(filter.get().as_deref().unwrap_or(DEFAULT_PROJECT)));
                form_init.set(init.clone());
                form_draft.set(init);
                panel.set(p);
            };
            match leave {
                Leave::Cancel => panel.set(Panel::View),
                Leave::OpenRoutine(id) => {
                    panel.set(Panel::View);
                    selected.set(Some(id));
                    if let Some(d) = detail_state() {
                        d.set(true);
                    }
                }
                Leave::NewForm => open_form(Panel::New),
                Leave::EditForm(id) => open_form(Panel::Edit(id)),
                Leave::NavMenu(menu) => {
                    panel.set(Panel::View);
                    if let Some(svc) = try_services() {
                        svc.ui.routine_form_dirty.set(false);
                        svc.ui.routine_pending_leave.set(None);
                        super::shell::choose(&svc.ui, menu);
                    }
                }
                Leave::Search => {
                    panel.set(Panel::View);
                    if let Some(svc) = try_services() {
                        svc.ui.routine_form_dirty.set(false);
                        svc.ui.routine_pending_leave.set(None);
                        svc.ui.go(crate::app::ui::Route::Search);
                    }
                }
            }
        }
    };
    let request_leave = {
        let (perform, pending) = (perform, pending_leave);
        let open = form_initial.is_some();
        move |leave: Leave| match leave_decision(open, form_dirty, false) {
            LeaveDecision::Go => perform(leave),
            LeaveDecision::Ask => pending.set(Some(leave)),
            LeaveDecision::Block => {}
        }
    };

    let inline_form = form_initial.is_some() && form_layout(mode) == FormLayout::Inline;

    { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(modifier = Modifier::new().fill_max_width().fill_max_height(), {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[4], modifier = Modifier::new().fill_max_width().padding(pad), {
                    if mode != PaneMode::DetailOnly {
                        let rl_new = request_leave;
                        RoutineHeader(compact, move || {
                            if compact {
                                // The painted pill is the control (compose-rust#429).
                                NamedClickableOn(
                                    "새 루틴",
                                    Modifier::new()
                                        .width(52.0)
                                        .height(40.0)
                                        .background(paint(p.ink))
                                        .border(1.0, paint(p.ink))
                                        .shape_role(ShapeRole::Full),
                                    Some(p.ink),
                                    Alignment::Center,
                                    move || rl_new(Leave::NewForm),
                                    move || NavIcon(super::shell::ICON_PLUS_SVG, p.ink_text.to_argb(), 18.0),
                                );
                            } else {
                                let label = "새 루틴";
                                let btn_w = (18.0 + 12.0 + super::home::text_px(label, Fs::Sm.size()) + 36.0)
                                    .ceil()
                                    .max(116.0);
                                { use ::compose_rust::ui::Button; Button!(label, move || rl_new(Leave::NewForm), icon = IconRole::Add, variant = ButtonVariant::Text, color = paint(p.ink_text), 
// Not `AppButton`: that sets the 14/500 label and no
// width, which changes this pill; it still sends the
// shared press values (FR-L34.5, #250).
modifier = pressable_on(
                                        Modifier::new()
                                            .width(btn_w)
                                            .height(40.0)
                                            .background(paint(p.ink))
                                            .border(1.0, paint(p.ink))
                                            .shape_role(ShapeRole::Full),
                                        p.ink,
                                    )) };
                            }
                        });
                    }
                    if !cur_online {
                        Label(OFFLINE_NOTE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(3));
                    } else if device_only {
                        Label(LOCAL_NOTE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(3));
                    }
                    if mode != PaneMode::DetailOnly {
                        Dashboard(&cur_entries, now, compact, window.width_dp);
                    }
                    match mode {
                        PaneMode::Both => {
                            { use ::compose_rust::ui::Row; Row!(spacing = SP[4], modifier = Modifier::new().fill_max_width(), {
                                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().width(list_pane_width(window.width_dp)), {
                                    ListPane(
                                        ListPaneProps { entries: &cur_entries, groups: &groups, pills: &pills, filter: &filter, query: &query, selected_id: shown.as_deref(), now, computers: &computers },
                                        {
                                            let _sel = selected;
                                            // Opening another routine leaves the inline form, asking first.
                                            let rl = request_leave;
                                            move |id| rl(Leave::OpenRoutine(id))
                                        },
                                        on_toggle,
                                    );
                                }) };
                                // Clipped to its column: the inline form never spreads over the
                                // list beside it (design review R6, #848).
                                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0).clip(true), {
                                    if let (true, Some((initial, editing))) = (inline_form, form_initial.as_ref()) {
                                        let rl_close = request_leave;
                                        let save_cb = on_save;
                                        let editing_save = editing.clone();
                                        RoutineForm(
                                            RoutineFormProps { initial: initial.clone(), editing: editing.clone(), computers: &computers, projects: &existing_projects, layout: FormLayout::Inline, field_w: form_w_inline, draft: &form_draft },
                                            move |d| save_cb((d, editing_save.clone())),
                                            move || rl_close(Leave::Cancel),
                                        );
                                        return;
                                    }
                                    DetailPane(
                                        DetailPaneProps { entry: detail.as_ref(), now, compact: false, panel_w, computers: &computers, empty: cur_entries.is_empty() },
                                        {
                                            let sel = selected;
                                            move || {
                                                sel.set(None);
                                                if let Some(d) = detail_state() {
                                                    d.set(false);
                                                }
                                            }
                                        },
                                        {
                                            let rl = request_leave;
                                            move |id| rl(Leave::EditForm(id))
                                        },
                                        on_run_now,
                                        on_toggle,
                                    );
                                }) };
                            }) };
                        }
                        PaneMode::ListOnly => {
                            ListPane(
                                ListPaneProps { entries: &cur_entries, groups: &groups, pills: &pills, filter: &filter, query: &query, selected_id: None, now, computers: &computers },
                                {
                                    let sel = selected;
                                    move |id| {
                                        sel.set(Some(id));
                                        if let Some(d) = detail_state() {
                                            d.set(true);
                                        }
                                    }
                                },
                                on_toggle,
                            );
                        }
                        PaneMode::DetailOnly => {
                            DetailPane(
                                DetailPaneProps { entry: detail.as_ref(), now, compact: true, panel_w, computers: &computers, empty: cur_entries.is_empty() },
                                {
                                    let sel = selected;
                                    move || {
                                        sel.set(None);
                                        if let Some(d) = detail_state() {
                                            d.set(false);
                                        }
                                    }
                                },
                                {
                                    let rl = request_leave;
                                    move |id| rl(Leave::EditForm(id))
                                },
                                on_run_now,
                                on_toggle,
                            );
                        }
                    }
                    if compact {
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(compact_bottom_clearance())) };
                    }
                }) };
        }) };

    if let (false, Some((initial, editing))) = (inline_form, form_initial) {
        let rl_close = request_leave;
        let save_cb = on_save;
        RoutineForm(
            RoutineFormProps { initial, editing: editing.clone(), computers: &computers, projects: &existing_projects, layout: FormLayout::Sheet, field_w: form_w_sheet, draft: &form_draft },
            move |d| save_cb((d, editing.clone())),
            move || rl_close(Leave::Cancel),
        );
    }
    // The unsaved-changes question: 버리기 goes where the user was going, 계속 편집 stays.
    {
        let keep = {
            let c = pending_leave;
            move || {
                c.set(None);
                if let Some(svc) = try_services() {
                    svc.ui.routine_pending_leave.set(None);
                }
            }
        };
        let asked = pending_leave
            .get()
            .or_else(|| try_services().and_then(|s| s.ui.routine_pending_leave.get()));
        EmberSheet("변경 사항", asked.is_some(), keep, None, || {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
                Label(ROUTINE_DISCARD_QUESTION, Fs::Md, Weight::Regular, None, Some(3));
            }) };
            SheetFooter(|| {
                AppButton("계속 편집", None, ButtonKind::Default, true, true, false, keep);
                let (c, perform) = (pending_leave, perform);
                AppButton("버리기", None, ButtonKind::Primary, true, true, false, move || {
                    let next = c.get().or_else(|| {
                        try_services().and_then(|s| s.ui.routine_pending_leave.get())
                    });
                    c.set(None);
                    if let Some(svc) = try_services() {
                        svc.ui.routine_pending_leave.set(None);
                    }
                    if let Some(l) = next {
                        perform(l);
                    }
                });
            });
        });
    }
}

/// A review window (`EMBER_CR_ROUTE=routines`): the routines screen with sample routines.
#[compose_rust::runtime::Composable]
pub fn preview_routines() {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().fill_max_size().background(paint(p.bg)), {
            RoutinesScreenWith(sample_entries(), true);
        }) };
}

// ---------------------------------------------------------------------------------------------
// Component helpers (Header, Switch, FilterSegButton)
// ---------------------------------------------------------------------------------------------

const ICON_CLOCK_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" fill=\"none\" viewBox=\"0 0 24 24\" stroke-width=\"1.5\" stroke=\"currentColor\"><path stroke-linecap=\"round\" stroke-linejoin=\"round\" d=\"M12 6v6h4.5m4.5 0a9 9 0 1 1-18 0 9 9 0 0 1 18 0Z\"/></svg>";
const ICON_ZAP_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" fill=\"none\" viewBox=\"0 0 24 24\" stroke-width=\"1.5\" stroke=\"currentColor\"><path stroke-linecap=\"round\" stroke-linejoin=\"round\" d=\"m3.75 13.5 10.5-11.25L12 10.5h8.25L9.75 21.75 12 13.5H3.75Z\"/></svg>";
const ICON_EDIT_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" fill=\"none\" viewBox=\"0 0 24 24\" stroke-width=\"1.5\" stroke=\"currentColor\"><path stroke-linecap=\"round\" stroke-linejoin=\"round\" d=\"m16.862 4.487 1.687-1.688a1.875 1.875 0 1 1 2.652 2.652L6.832 19.82a4.5 4.5 0 0 1-1.897 1.13l-2.685.8.8-2.685a4.5 4.5 0 0 1 1.13-1.897L16.863 4.487Zm0 0L19.5 7.125\"/></svg>";
const ICON_PLAY_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" fill=\"none\" viewBox=\"0 0 24 24\" stroke-width=\"1.5\" stroke=\"currentColor\"><path stroke-linecap=\"round\" stroke-linejoin=\"round\" d=\"M5.25 5.653c0-.856.917-1.398 1.667-.986l11.54 6.347a1.125 1.125 0 0 1 0 1.972l-11.54 6.347a1.125 1.125 0 0 1-1.667-.986V5.653Z\"/></svg>";

fn TriggerPill(trigger: Trigger, small: bool) {
    let theme = ember_theme();
    let tone = match trigger {
        Trigger::Time => PillTone::Blue,
        Trigger::Event => PillTone::Sky,
    };
    let (fg, bg) = pill_colors(tone, theme.palette);
    let (height, fs, weight) = pill_metrics(small);
    let icon_svg = match trigger {
        Trigger::Time => ICON_CLOCK_SVG,
        Trigger::Event => ICON_ZAP_SVG,
    };
    { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, modifier = Modifier::new()
                .height(height)
                .background(paint(bg))
                .shape_role(ShapeRole::Full), {
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
            NavIcon(icon_svg, fg.to_argb(), if small { 12.0 } else { 14.0 });
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(4.0)) };
            Label(trigger.label(), fs, weight, Some(paint(fg)), Some(1));
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
        }) };
}

/// The page header for Routines: 32px regular title, Korean subtitle, and action button.
/// On compact screens (phones), reserves room for the floating phone menu and stacks actions below.
fn RoutineHeader(compact: bool, trailing: impl FnOnce()) {
    super::project::Header(
        "루틴",
        "팀원이 일정이나 이벤트에 맞춰 스스로 하는 일",
        compact,
        trailing,
    );
}

/// What 지금 실행 reads while its routine has a run in progress.
pub const RUN_NOW_BUSY_LABEL: &str = "실행 중";

/// The header's 지금 실행. While a run is in progress it is disabled, reads 실행 중 and has a
/// spinner beside it, as a CI "run" button does while its job runs (FR-L25, #494).
fn RunNowButton(busy: bool, on_click: impl FnMut() + 'static) {
    if busy {
        { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[1], {
            Spinner(12.0);
            AppButton(RUN_NOW_BUSY_LABEL, None, ButtonKind::Primary, true, false, false, || {});
        }) };
    } else {
        GlyphButton("지금 실행", ICON_PLAY_SVG, true, on_click);
    }
}

/// The glyph button's label step: `.btn.sm` 13/500.
pub const GLYPH_BUTTON_FS: Fs = Fs::Sm;
/// The glyph's size, the gap after it and the padding on each side (`.btn.sm`: 12, gap 8).
pub const GLYPH_BUTTON_ICON: f32 = 16.0;
pub const GLYPH_BUTTON_GAP: f32 = SP[1];
pub const GLYPH_BUTTON_PAD: f32 = SP[2];

/// A glyph button's width, erring wide: the padding, the glyph, the gap and the label (a Latin
/// character at 0.62 em, a space at 0.3, a Hangul syllable at one em), 2 to spare.
pub fn glyph_button_width(label: &str) -> f32 {
    let em = GLYPH_BUTTON_FS.size();
    let text: f32 = label
        .chars()
        .map(|c| if c == ' ' { 0.3 * em } else if c.is_ascii() { 0.62 * em } else { em })
        .sum();
    (2.0 * GLYPH_BUTTON_PAD + GLYPH_BUTTON_ICON + GLYPH_BUTTON_GAP + text + 2.0).ceil()
}

/// A 32 dp pill with a line glyph before its label (the mockup's 편집 with a pencil and 지금
/// 실행 with a play glyph, design review R2, #848). `AppButton` takes only a toolkit
/// `IconRole`, which has no pencil and no play, so the pill is drawn here with the mockup's SVG
/// and the pill itself is the button, named by its label (`NamedClickable`, compose-rust#429).
pub(crate) fn GlyphButton(label: &'static str, svg: &'static str, primary: bool, on_click: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    let (fill, border, text) = if primary { (p.ink, p.ink, p.ink_text) } else { (p.surface, p.line, p.text) };
    NamedClickableOn(
        label,
        Modifier::new()
            .size(glyph_button_width(label), H_CTL)
            .background(paint(fill))
            .border(1.0, paint(border))
            .shape_role(ShapeRole::Full),
        Some(fill),
        Alignment::Center,
        on_click,
        move || {
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = GLYPH_BUTTON_GAP, {
                NavIcon(svg, text.to_argb(), GLYPH_BUTTON_ICON);
                Label(label, GLYPH_BUTTON_FS, Weight::Medium, Some(paint(text)), Some(1));
            }) };
        },
    );
}

/// The detail's schedule line (`.rt-sched`, 15/500 `text-2`) with the cron in a mono chip after
/// a middle dot (design review R4, #848).
fn ScheduleLine(line: &str, cron: Option<&str>) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[0], {
        Label(line, SCHED_FS, Weight::Medium, Some(paint(p.text_2)), Some(1));
        if let Some(c) = cron {
            Label("·", SCHED_FS, Weight::Medium, Some(paint(p.text_2)), Some(1));
            CronChip(c);
        }
    }) };
}

/// The mockup's `.cron`: mono 12 `text-2` on `surface-2`, a 1 dp `line` border, `r-xs` corners
/// and 4 dp on each side.
fn CronChip(cron: &str) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, modifier = Modifier::new()
                .background(paint(p.surface_2))
                .border(1.0, paint(p.line))
                .squircle(CORNER_XS), {
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
            MonoLabel(cron, Fs::Xs, Weight::Regular, Some(paint(p.text_2)));
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
        }) };
}

/// A 36x20 toggle switch matching the mockup (`.switch.on` ink, off `track`, thumb `surface`).
/// The toolkit `Switch` takes the size, the colours and the accessible name since compose-rust
/// v0.0.7 (#426, #372). It announces its own on or off state, so its name is
/// "<routine> 루틴", passed with `accessible_name` because a routine name is data (#455).
/// The thumb has the mockup's shadow and the track no ring, as the 에이전트 switches.
fn RoutineSwitch(routine_name: &str, checked: bool, on_change: impl FnMut(bool) + 'static) {
    let p = ember_theme().palette;
    let track_color = if checked { p.ink } else { p.track };
    let name = routine_switch_name(routine_name);
    { use ::compose_rust::ui::Switch; Switch!(checked, on_change, size = (36.0, 20.0), track_color = paint(track_color), thumb_color = paint(p.surface), thumb_elevation = super::agents::SWITCH_THUMB_ELEVATION, track_border = (0.0, paint(p.line)), accessible_name = Some(name.as_str())) };
}

/// The accessible name of a routine's switch.
pub fn routine_switch_name(routine_name: &str) -> String {
    format!("{routine_name} 루틴")
}

/// The segment's type step: the mockup's `.seg button` is `--fs-sm` (13) at 500.
pub const SEG_FS: Fs = Fs::Sm;

/// `(fill, border, text)` of a segment: `ink` with `ink-text` when chosen (`.seg button.on`),
/// `surface` on a `line` border with `text-2` when not.
pub fn seg_colors(selected: bool, p: &Palette) -> (Color, Color, Color) {
    if selected {
        (p.ink, p.ink, p.ink_text)
    } else {
        (p.surface, p.line, p.text_2)
    }
}

/// The space at each side of a segment's label (`.seg button{padding:0 12px}`). A segment takes
/// the width of its label and these two; the toolkit's `FlowRow` measures it there.
pub const SEG_PAD_X: f32 = 12.0;

/// The fields' width in the 390 phone's sheet: the window less the sheet's 20 on each side.
pub const NARROW_SHEET_FIELD_W: f32 = 390.0 - 2.0 * SP[4];

/// The width the form's fields get: the detail panel less its 1 dp border and 16 padding on
/// each side inline, or the sheet less its 20 padding on each side.
pub fn form_field_width(window_w: f32, panel_w: f32, layout: FormLayout) -> f32 {
    match layout {
        FormLayout::Inline => panel_w - 2.0 - 2.0 * 16.0,
        // An unknown window (0 before the first size event) packs against the narrowest sheet,
        // the 390 phone's, so nothing runs off it and the lines are not one option each.
        FormLayout::Sheet if window_w <= 0.0 => NARROW_SHEET_FIELD_W,
        FormLayout::Sheet => {
            super::components::sheet_width(window_w, super::components::SHEET_WIDTH_DEFAULT) - 2.0 * SP[4]
        }
    }
    .max(0.0)
}

/// Choice segments that wrap as the mockup's `.seg` does (`flex-wrap: wrap`, `gap: 8px`), so
/// every option and the chosen one stay in view: `labels[i]` is chosen when `selected(i)`, and a
/// tap calls `on_pick(i)`. The toolkit's `FlowRow` breaks the lines at each segment's real width
/// (compose-rust#521, `components::ChoiceRow`); the lines were packed by an estimated width.
fn SegChoices(
    labels: &[String],
    selected: impl Fn(usize) -> bool,
    on_pick: impl Fn(usize) + Clone + 'static,
) {
    ChoiceRow(|| {
        for (i, label) in labels.iter().enumerate() {
            let pick = on_pick.clone();
            FilterSegButton(label, selected(i), move || pick(i));
        }
    });
}

/// A segment pill button matching the mockup (`.seg button`): 32px height, pill shape, 13/500
/// text, ink fill when selected, surface with line border when unselected. The list's project
/// filter and the form's one-of choices (프로젝트, 트리거, 컴퓨터) both use it: the shared
/// `PickChip` is the composer's dropdown chip (`.pickchip`), whose label takes the toolkit's
/// button type and whose chosen state is `sel` on `surface-2`, too faint to read as chosen
/// (#493).
fn FilterSegButton(text: &str, selected: bool, on_click: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    let (bg, border, fg) = seg_colors(selected, p);
    NamedClickableOn(
        text,
        Modifier::new()
            .height(H_CTL)
            .background(paint(bg))
            .border(1.0, paint(border))
            .shape_role(ShapeRole::Full),
        Some(bg),
        Alignment::Center,
        on_click,
        move || {
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, {
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SEG_PAD_X)) };
                Label(text, SEG_FS, Weight::Medium, Some(paint(fg)), Some(1));
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SEG_PAD_X)) };
            }) };
        },
    );
}

// ---------------------------------------------------------------------------------------------
// Dashboard (KPI cards + Hero card with success ring and weekday bars)
// ---------------------------------------------------------------------------------------------

fn Dashboard(entries: &[Entry], now: Minutes, compact: bool, width_dp: f32) {
    let p = ember_theme().palette;
    let k = kpis(entries, now, LOCAL_OFFSET_MIN);
    let rate = overall_success(entries);
    let bars = weekday_bars(entries, now, LOCAL_OFFSET_MIN);

    let mut ring = DrawList::builder().circle(paint(p.track), 38.0, 38.0, 30.0, 8.0);
    if let Some(r) = rate.filter(|r| *r > 0) {
        ring = ring.arc(
            paint(if r < 60 {
                p.orange.strong
            } else {
                p.blue.strong
            }),
            38.0,
            38.0,
            30.0,
            -90.0,
            (359.9_f32).min(360.0 * r as f32 / 100.0),
            8.0,
        );
    }
    let ring_cmd = ring.build();

    let (chart_w, chart_h, chart_gap) = weekday_chart_size(compact);
    let card_h = weekday_card_height(compact);
    let busy = bars.iter().any(|b| b.ok + b.fail > 0);

    let kpis_content = move || {
        // The two KPI rows sit together at the top of the card (`.rt-topwrap .kpis` row gap
        // `--sp4`), not spread over the height the chart card beside it gives (design review B5).
        { use ::compose_rust::ui::Column; Column!(spacing = ROUTINE_KPI_ROW_GAP, modifier = Modifier::new().fill_max_width().height(card_h), {
                { use ::compose_rust::ui::Row; Row!(modifier = Modifier::new().fill_max_width(), {
                    RoutineKpiView(&k[0], 0);
                    RoutineKpiView(&k[1], 1);
                }) };
                { use ::compose_rust::ui::Row; Row!(modifier = Modifier::new().fill_max_width(), {
                    RoutineKpiView(&k[2], 2);
                    RoutineKpiView(&k[3], 3);
                }) };
            }) };
    };

    let hero_content = move || {
        HeroCardContent(&ring_cmd, rate, &bars, busy, (chart_w, chart_h, chart_gap), card_h);
    };

    if width_dp > 1279.0 {
        { use ::compose_rust::ui::Row; Row!(spacing = SP[4], modifier = Modifier::new().fill_max_width(), {
            EmberCard(false, true, Some(1.1), None, None, kpis_content);
            EmberCard(false, true, Some(1.0), None, None, hero_content);
        }) };
    } else {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[3], modifier = Modifier::new().fill_max_width(), {
            EmberCard(false, true, None, None, None, kpis_content);
            EmberCard(false, true, None, None, None, hero_content);
        }) };
    }
}

fn HeroCardContent(
    ring_cmd: &DrawList,
    rate: Option<u32>,
    bars: &[DayBar; 7],
    busy: bool,
    chart: (f32, f32, f32),
    card_h: f32,
) {
    let p = ember_theme().palette;
    let (chart_w, chart_h, chart_gap) = chart;
    { use ::compose_rust::ui::Row; Row!(spacing = SP[3], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().height(card_h), {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().weight(1.0), {
                Label("성공률 (전체 기록)", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(SP[1])) };
                { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, {
                    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().size(76.0, 76.0), alignment = Alignment::Center, {
                            { use ::compose_rust::ui::Canvas; Canvas!(ring_cmd.clone(), modifier = Modifier::new().size(76.0, 76.0)) };
                            Label(
                                &rate.map(|r| format!("{r}%")).unwrap_or_else(|| "-".into()),
                                Fs::Md,
                                Weight::Semibold,
                                None,
                                Some(1),
                            );
                        }) };
                    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], alignment = Alignment::CenterStart, {
                        { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[1], {
                            { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().size(8.0, 8.0).background(paint(p.blue.strong)).shape_role(ShapeRole::Full)) };
                            Label("성공", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                        }) };
                        { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[1], {
                            { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().size(8.0, 8.0).background(paint(p.orange.strong)).shape_role(ShapeRole::Full)) };
                            Label("실패", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                        }) };
                    }) };
                }) };
                if !busy {
                    Label("최근 7일 동안 끝난 실행이 없습니다", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                }
            }) };
            { use ::compose_rust::ui::Column; Column!(spacing = SP[0], modifier = Modifier::new().width(chart_w), {
                Label("요일별 실행", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(SP[0])) };
                WeekdayBars(bars, chart_w, chart_h, chart_gap);
                { use ::compose_rust::ui::Row; Row!(modifier = Modifier::new().width(chart_w).height(24.0), {
                    for b in bars {
                        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), alignment = Alignment::Center, {
                            Label(
                                b.label,
                                Fs::Xs,
                                if b.today { Weight::Semibold } else { Weight::Regular },
                                Some(paint(if b.today { p.text } else { p.muted })),
                                Some(1),
                            );
                        }) };
                    }
                }) };
            }) };
        }) };
}

/// The weekday bars as the mockup's `.bars2`: one pill per day clipped to its shape (`.bar
/// { border-radius: pill; overflow: hidden }`), the failed part on top of the successful part
/// 2 dp apart, so a day reads as one joined bar. A Canvas drew the two parts as separate pills,
/// a failed part shorter than the bar's width as a dot (review r3, #848). A 1 dp `line`
/// baseline closes the chart, as before.
pub fn WeekdayBars(bars: &[DayBar; 7], chart_w: f32, chart_h: f32, chart_gap: f32) {
    let p = ember_theme().palette;
    let totals: Vec<usize> = bars.iter().map(|b| b.ok + b.fail).collect();
    let rects = bar_rects(&totals, chart_w, chart_h, chart_gap);
    { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().size(chart_w, chart_h + 1.0), {
        { use ::compose_rust::ui::Row; Row!(spacing = chart_gap, modifier = Modifier::new().size(chart_w, chart_h), {
            for (b, &(_, _, w, h)) in bars.iter().zip(rects.iter()) {
                { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().size(w, chart_h), alignment = Alignment::BottomCenter, {
                        if h <= 0.0 {
                            return;
                        }
                        let (fail_h, gap_h, ok_h) = weekday_bar_parts(h, b.ok, b.fail);
                        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new()
                                    .size(w, h)
                                    .corner_radius(weekday_bar_radius(w, h))
                                    .clip(true), {
                                if fail_h > 0.0 {
                                    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().fill_max_width().height(fail_h).background(paint(p.orange.strong))) };
                                }
                                if gap_h > 0.0 {
                                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(gap_h)) };
                                }
                                if ok_h > 0.0 {
                                    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().fill_max_width().height(ok_h).background(paint(p.blue.strong))) };
                                }
                            }) };
                    }) };
            }
        }) };
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(chart_w).height(1.0).background(paint(p.line))) };
    }) };
}

/// A routine KPI number: `.kpi .v` 28/400 (`style.css:110`, `routines.css:64`), design review B5.
pub const ROUTINE_KPI_WEIGHT: Weight = Weight::Regular;
/// The gap between the two KPI rows (`.rt-topwrap .kpis` gap `--sp4`).
pub const ROUTINE_KPI_ROW_GAP: f32 = 16.0;
/// The detail pane's title: 15/600 (`DESIGN.md` 6.5), design review B5.
pub const ROUTINE_DETAIL_TITLE: (Fs, Weight) = (Fs::Lg, Weight::Semibold);

/// A KPI. Its label stays on one line with an ellipsis (#248: 지금 실행 중 and 이번 주 실행 must
/// not wrap mid-phrase in a narrow column); that is a design choice, not a toolkit gap, so
/// compose-rust#443's `overflow_wrap` does not change it.
fn RoutineKpiView(kpi: &RoutineKpi, index: usize) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), spacing = SP[0], {
        Label(kpi.label, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
        if index < 3 {
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[1], {
                Label(&kpi.value, Fs::Xl2, ROUTINE_KPI_WEIGHT, None, Some(1));
                if let Some(note) = &kpi.note {
                    let tone = match index {
                        1 => PillTone::Blue,
                        2 => PillTone::Orange,
                        _ => PillTone::Grey,
                    };
                    Pill(note, tone, true);
                }
            }) };
        } else {
            Label(&kpi.value, Fs::Xl2, ROUTINE_KPI_WEIGHT, None, Some(1));
            if let Some(note) = &kpi.note {
                Label(note, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
            }
        }
    }) };
}

// ---------------------------------------------------------------------------------------------
// List pane & Routine row
// ---------------------------------------------------------------------------------------------

/// What the routine list shows: the entries, their groups and filters, and the selection.
struct ListPaneProps<'a> {
    entries: &'a [Entry],
    groups: &'a [Group],
    pills: &'a [String],
    filter: &'a MutableState<Option<String>>,
    query: &'a MutableState<String>,
    selected_id: Option<&'a str>,
    now: Minutes,
    computers: &'a [(String, String)],
}

fn ListPane(
    props: ListPaneProps<'_>,
    on_open: impl Fn(String) + Clone + 'static,
    on_toggle: impl Fn(String, bool) + Clone + 'static,
) {
    let ListPaneProps { entries, groups, pills, filter, query, selected_id, now, computers } = props;
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new()
                .fill_max_width()
                .background(paint(p.surface_2))
                .border(1.0, paint(p.line))
                .squircle(CORNER_LG)
                .padding(13.0), {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
                // `.seg.scrollx`: the project filter is one line that scrolls sideways when it is
                // wider than the panel (`flex-wrap:nowrap;overflow-x:auto`); each label stays on
                // one line (compose-rust#328, #427).
                { use ::compose_rust::ui::ScrollRow; ScrollRow!(modifier = Modifier::new().fill_max_width().height(H_CTL + SP[0]), {
                        let f_all = *filter;
                        FilterSegButton("전체", filter.get().is_none(), move || f_all.set(None));
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
                        for name in pills {
                            let f_proj = *filter;
                            let n = name.clone();
                            let is_sel = filter.get().as_deref() == Some(name.as_str());
                            FilterSegButton(name, is_sel, move || f_proj.set(Some(n.clone())));
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
                        }
                    }) };
                let q_set = *query;
                SearchField("루틴 검색", H_BTN, move |v| q_set.set(v));
                if groups.is_empty() {
                    Label(
                        if entries.is_empty() {
                            "아직 루틴이 없습니다. 새 루틴을 만들어 주세요"
                        } else {
                            "맞는 루틴이 없습니다"
                        },
                        Fs::Md,
                        Weight::Regular,
                        Some(paint(p.muted)),
                        Some(2),
                    );
                }
                for g in groups {
                    { use ::compose_rust::ui::Column; Column!(spacing = SP[0], modifier = Modifier::new().fill_max_width(), {
                        Label(&g.title(), Fs::Xs, Weight::Semibold, Some(paint(p.muted)), Some(1));
                        for r in &g.routines {
                            let runs = entries
                                .iter()
                                .find(|e| e.routine.id == r.id)
                                .map(|e| e.runs.clone())
                                .unwrap_or_default();
                            let is_selected = selected_id == Some(r.id.as_str());
                            RoutineRow(
                                r,
                                &runs,
                                is_selected,
                                now,
                                computers,
                                on_open.clone(),
                                on_toggle.clone(),
                            );
                        }
                    }) };
                }
            }) };
        }) };
}

fn RoutineRow(
    routine: &Routine,
    runs: &[Run],
    selected: bool,
    now: Minutes,
    computers: &[(String, String)],
    on_open: impl Fn(String) + 'static,
    on_toggle: impl Fn(String, bool) + 'static,
) {
    let p = ember_theme().palette;
    let open_id = routine.id.clone();
    let toggle_id = routine.id.clone();
    let routine_name = routine.name.clone();
    let routine_enabled = routine.enabled;
    let routine_trigger = routine.trigger;
    let routine_line = schedule_line(routine);
    let routine_harness = agent_label(routine);
    let computer = computer_chip_text(routine.sel.computer.as_deref(), computers);
    let last_run = runs.first();

    // An unknown agent has no vendor colour (#1393).
    let vendor_color = match routine.sel.harness() {
        None => p.muted,
        Some(Harness::ClaudeCode) => p.orange.strong,
        Some(Harness::Codex) => p.blue.strong,
        Some(Harness::Gemini) => p.sky.strong,
    };

    let row_border = if selected { p.ink } else { p.line };
    let row_alpha = if routine_enabled { 1.0 } else { 0.6 };

    // The row is named by its routine directly on the painted box (`NamedClickable`,
    // compose-rust#831); the switch inside keeps its own handler.
    let row_label = routine_name.clone();
    NamedClickable(
        &row_label,
        Modifier::new()
            .fill_max_width()
            .height(103.0)
            .background(paint(p.surface))
            .border(1.0, paint(row_border))
            .squircle(CORNER_MD)
            .alpha(row_alpha),
        Alignment::TopStart,
        move || on_open(open_id.clone()),
        move || {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new()
                        .fill_max_width()
                        .height(103.0)
                        .padding(SP[2]), content = move || {
                    { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), content = move || {
                            Label(&routine_name, Fs::Md, Weight::Semibold, Some(paint(p.text)), Some(1));
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                            let toggle_fn = on_toggle;
                            RoutineSwitch(&routine_name, routine_enabled, move |v| toggle_fn(toggle_id.clone(), v));
                        }) };
                    { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[2], modifier = Modifier::new().fill_max_width(), content = move || {
                            TriggerPill(routine_trigger, true);
                            Label(&routine_line, Fs::Sm, Weight::Regular, Some(paint(p.text_2)), Some(1));
                        }) };
                    { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[1], modifier = Modifier::new().fill_max_width(), content = move || {
                            { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new()
                                        .size(8.0, 8.0)
                                        .background(paint(vendor_color))
                                        .shape_role(ShapeRole::Full)) };
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
                            Label(
                                &format!("{routine_harness} · {computer}"),
                                Fs::Xs,
                                Weight::Regular,
                                Some(paint(p.muted)),
                                Some(1),
                            );
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                            if let Some(r) = last_run {
                                Pill(r.status.label(), status_tone(r.status), true);
                                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
                                Label(&ago(now, r.at), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                            } else {
                                Label("실행 기록 없음", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                            }
                        }) };
                }) };
        },
    );
}

// ---------------------------------------------------------------------------------------------
// Detail pane
// ---------------------------------------------------------------------------------------------

/// What the detail pane shows for the selected routine and how it is laid out.
struct DetailPaneProps<'a> {
    entry: Option<&'a Entry>,
    now: Minutes,
    compact: bool,
    panel_w: f32,
    computers: &'a [(String, String)],
    empty: bool,
}

fn DetailPane(
    props: DetailPaneProps<'_>,
    on_back: impl Fn() + 'static,
    on_edit: impl Fn(String) + 'static,
    on_run: impl Fn(String) + 'static,
    on_toggle: impl Fn(String, bool) + 'static,
) {
    let DetailPaneProps { entry, now, compact, panel_w, computers, empty } = props;
    let p = ember_theme().palette;
    let Some(entry) = entry else {
        EmberCard(false, true, None, None, None, || {
            Label(
                if empty {
                    "루틴을 만들면 여기에 자세한 내용이 표시됩니다"
                } else {
                    "루틴을 골라 주세요"
                },
                Fs::Md,
                Weight::Regular,
                Some(paint(p.muted)),
                Some(2),
            );
        });
        return;
    };

    let r = &entry.routine;
    let edit_id = r.id.clone();
    let run_id = r.id.clone();
    let toggle_id = r.id.clone();
    let routine_name = r.name.clone();
    let routine_enabled = r.enabled;
    let routine_trigger = r.trigger;
    let routine_cron = r.cron.clone();
    let routine_line = schedule_line(r);
    let project_name = r.sel.project.clone();
    let harness_label = agent_label(r);
    // An unknown agent has no harness, so its character is drawn without a kind (#1393).
    let harness_kind: &'static str = r.sel.harness().map_or("", Harness::kind);
    let agent_project = r.sel.project.clone();
    let runs_project = r.sel.project.clone();
    // An unknown agent has no model or mode to name (#1393).
    let model_title = r.sel.option().map(|o| o.row_title()).unwrap_or_default();
    let mode_label = r.sel.mode().map_or("없음", |m| m.label()).to_string();
    let prompt_text = r.prompt.clone();
    let computer = computer_chip_text(r.sel.computer.as_deref(), computers);
    // A run in progress (the optimistic row or a server run still Running) disables 지금 실행,
    // so a second click cannot start a second run (FR-L25, #494).
    let busy = run_now_busy(entry);

    let layout = detail_header_layout(panel_w, compact);
    let tile_cols = detail_tile_columns(panel_w);
    let demo = demo_active();
    let rate = success_percent(&entry.runs);
    let when_big = match routine_trigger {
        Trigger::Time if !cron_valid(&routine_cron) => routine_cron.clone(),
        Trigger::Time => big_time(&routine_cron),
        Trigger::Event => routine_cron.clone(),
    };
    let next = match routine_trigger {
        _ if !routine_enabled => "꺼져 있습니다".to_string(),
        Trigger::Event => "이벤트가 있을 때 실행됩니다".to_string(),
        Trigger::Time => match entry_next_text(entry, now - LOCAL_OFFSET_MIN) {
            Some(t) => format!("다음 실행 {t}"),
            None => "다음 실행 없음".to_string(),
        },
    };

    let mut l = DrawList::builder().circle(paint(p.track), 38.0, 38.0, 32.0, 7.0);
    if let Some(v) = rate.filter(|v| *v > 0) {
        l = l.arc(
            paint(if v < 60 { p.orange.strong } else { p.blue.strong }),
            38.0,
            38.0,
            32.0,
            -90.0,
            (359.9_f32).min(360.0 * v as f32 / 100.0),
            7.0,
        );
    }
    let ring_cmd = l.build();
    // The cron goes in a mono chip on the schedule line (`.rt-sched .cron`).
    let cron_chip = (routine_trigger == Trigger::Time && cron_valid(&routine_cron)).then(|| routine_cron.clone());
    let sched_text = routine_line;

    let on_toggle = std::sync::Arc::new(on_toggle);
    let on_edit = std::sync::Arc::new(on_edit);
    let on_run = std::sync::Arc::new(on_run);
    let routine_name_c = routine_name.clone();
    let routine_name_w = routine_name.clone();
    let toggle_id_c = toggle_id.clone();
    let edit_id_c = edit_id.clone();
    let run_id_c = run_id.clone();
    let on_toggle_c = std::sync::Arc::clone(&on_toggle);
    let on_edit_c = std::sync::Arc::clone(&on_edit);
    let on_run_c = std::sync::Arc::clone(&on_run);

    EmberCard(false, true, None, Some(0.0), None, move || {
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width(), content = move || {
            // Header: Topbar with bottom border
            if layout == DetailHeader::Icons {
                // `.topbar.rt-dh` on a phone: 56 high, 20 in from each side, and the shared
                // `.icon-btn.sm.backbtn` (a 32 dp bordered rounded square named 뒤로), where a bare
                // drawn arrow stood (review r7, routines-detail-390).
                let on_back_fn = on_back;
                let toggle_fn = on_toggle_c;
                let edit_fn = on_edit_c;
                let run_fn = on_run_c;
                { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().height(DETAIL_HEADER_H), content = move || {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(TOPBAR_PAD_X)) };
                    { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[1], modifier = Modifier::new().weight(1.0), content = move || {
                        BackButton(on_back_fn);
                        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), alignment = Alignment::CenterStart, {
                                Label(&routine_name_c, Fs::Md, Weight::Semibold, None, Some(1));
                            }) };
                        TriggerPill(routine_trigger, true);
                        RoutineSwitch(&routine_name_c, routine_enabled, move |v| toggle_fn(toggle_id_c.clone(), v));
                        // Each 32 dp square is the control itself (compose-rust#429).
                        NamedClickable(
                            "편집",
                            Modifier::new()
                                .size(32.0, 32.0)
                                .background(paint(p.surface))
                                .border(1.0, paint(p.line))
                                .squircle(CORNER_SM),
                            Alignment::Center,
                            move || edit_fn(edit_id_c.clone()),
                            move || NavIcon(ICON_EDIT_SVG, p.text_2.to_argb(), 16.0),
                        );
                        // Busy: the muted fill of a disabled primary button (`button_style_for`)
                        // with a spinner in place of the play glyph.
                        let run_fill = if busy { p.muted } else { p.ink };
                        let run_box = Modifier::new()
                            .size(32.0, 32.0)
                            .background(paint(run_fill))
                            .border(1.0, paint(run_fill))
                            .squircle(CORNER_SM);
                        if busy {
                            // Named and disabled to assistive technology, with no click.
                            NamedDisabled(RUN_NOW_BUSY_LABEL, run_box, Alignment::Center, || Spinner(14.0));
                        } else {
                            NamedClickable(
                                "지금 실행",
                                run_box,
                                Alignment::Center,
                                move || run_fn(run_id_c.clone()),
                                move || NavIcon(ICON_PLAY_SVG, p.ink_text.to_argb(), 16.0),
                            );
                        }
                    }) };
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(TOPBAR_PAD_X)) };
                    }) };
            } else if layout == DetailHeader::Stacked {
                // Narrow panel (768): the title and pill on top, the actions on their own row,
                // so none of them is clipped.
                let toggle_fn = on_toggle;
                let edit_fn = on_edit;
                let run_fn = on_run;
                let title_name = routine_name.clone();
                { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width().padding(SP[3]), content = move || {
                        { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[2], modifier = Modifier::new().fill_max_width(), content = move || {
                            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), content = move || {
                                Label(&title_name, Fs::Lg, Weight::Semibold, None, Some(2));
                            }) };
                            TriggerPill(routine_trigger, true);
                        }) };
                        { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[2], modifier = Modifier::new().fill_max_width(), content = move || {
                            RoutineSwitch(&routine_name, routine_enabled, move |v| toggle_fn(toggle_id.clone(), v));
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                            GlyphButton("편집", ICON_EDIT_SVG, false, move || edit_fn(edit_id.clone()));
                            RunNowButton(busy, move || run_fn(run_id.clone()));
                        }) };
                    }) };
            } else {
                let toggle_fn = on_toggle;
                let edit_fn = on_edit;
                let run_fn = on_run;
                // 56 high as the mockup's `.rt-dh`: 12 above and below the 32 dp buttons, and
                // 4 more on each side for the card's 16.
                { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[2], modifier = Modifier::new().fill_max_width().height(DETAIL_HEADER_H).padding(PAD_ROW_V), content = move || {
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
                        // The title takes what the actions leave and ellipsizes, so the actions
                        // never leave the panel.
                        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), content = move || {
                            Label(&routine_name, ROUTINE_DETAIL_TITLE.0, ROUTINE_DETAIL_TITLE.1, None, Some(1));
                        }) };
                        TriggerPill(routine_trigger, true);
                        RoutineSwitch(&routine_name_w, routine_enabled, move |v| toggle_fn(toggle_id.clone(), v));
                        GlyphButton("편집", ICON_EDIT_SVG, false, move || edit_fn(edit_id.clone()));
                        RunNowButton(busy, move || run_fn(run_id.clone()));
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
                    }) };
            }
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().fill_max_width().height(1.0).background(paint(p.line))) };

            { use ::compose_rust::ui::Column; Column!(spacing = DETAIL_GAP, modifier = Modifier::new().fill_max_width().padding(detail_body_pad(compact)), content = move || {
                    // Schedule & Ring
                    { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[3], modifier = Modifier::new().fill_max_width(), content = move || {
                        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), spacing = SP[0], content = move || {
                            Label(&when_big, if routine_trigger == Trigger::Event { Fs::Xl2 } else { detail_when_fs(compact) }, Weight::Semibold, None, Some(when_big_max_lines(routine_trigger)));
                            // The cron sits on the schedule's line, as the mockup's `.rt-sched`
                            // ("매일 오전 9시 · 0 9 * * *"), in a mono chip (R4, #848).
                            ScheduleLine(&sched_text, cron_chip.as_deref());
                            Label(&next, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                        }) };
                        { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().size(DETAIL_RING, DETAIL_RING), alignment = Alignment::Center, content = move || {
                                { use ::compose_rust::ui::Canvas; Canvas!(ring_cmd, modifier = Modifier::new().size(DETAIL_RING, DETAIL_RING)) };
                                Label(
                                    &rate.map(|v| format!("{v}%")).unwrap_or_else(|| "-".to_string()),
                                    Fs::Md,
                                    Weight::Semibold,
                                    None,
                                    None,
                                );
                            }) };
                    }) };

                    // Inset cards: 3 cards in one row on wide, 2x2 grid on narrow so the run
                    // history below stays visible above the fold on 390 dp phone screens.
                    // Every tile in a row is as high as the tallest (`.rdetail` grid `stretch`;
                    // review r3: uneven tiles at 390 and 1440).
                    if tile_cols < 3 {
                        { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), content = move || {
                            TileRow(move || {
                                TileCell(move || KeyValue("프로젝트", &project_name, ""));
                                TileCell(move || AgentKeyValue(harness_kind, &harness_label, &model_title, &agent_project));
                            });
                            TileRow(move || {
                                TileCell(move || KeyValue("컴퓨터 · 프로필", &computer, "프로필은 하네스를 따릅니다"));
                                TileCell(move || KeyValue("권한 모드", &mode_label, ""));
                            });
                        }) };
                    } else {
                        TileRow(move || {
                            TileCell(move || KeyValue("프로젝트", &project_name, ""));
                            TileCell(move || AgentKeyValue(harness_kind, &harness_label, &model_title, &agent_project));
                            TileCell(move || KeyValue("컴퓨터 · 프로필", &computer, "프로필은 하네스를 따릅니다"));
                        });
                    }
                    // The inset pads 12 16 itself (`.inset`); no second padding inside it.
                    InsetPanel(true, move || {
                        { use ::compose_rust::ui::Column; Column!(spacing = SP[0], modifier = Modifier::new().fill_max_width(), content = move || {
                            Label("프롬프트", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                            Label(&prompt_text, Fs::Sm, Weight::Regular, None, None);
                        }) };
                    });
                    // The heading sits 8 above its rows (mockup `.runtiles { margin-top: 8px }`),
                    // at the body's 14 semibold (`<b>`).
                    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), content = move || {
                        Label("실행 기록", Fs::Md, Weight::Semibold, None, Some(1));
                        if entry.runs.is_empty() {
                            Label("아직 실행하지 않았습니다", Fs::Md, Weight::Regular, Some(paint(p.muted)), Some(1));
                        }
                        // Tiles two to a row (`.runtiles`), one on a phone (R3, #848).
                        let cols = run_tile_columns(compact);
                        for pair in entry.runs.chunks(cols) {
                            { use ::compose_rust::ui::Row; Row!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                                for run in pair {
                                    { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                                        RunTile(run, now, run_is_simulated(run, demo), harness_kind, &runs_project);
                                    }) };
                                }
                                for _ in pair.len()..cols {
                                    { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {}) };
                                }
                            }) };
                        }
                    }) };
                }) };
        }) };
    });
}

/// A row of detail tiles: each tile as high as the row's tallest (`equal_height`), the mockup's
/// grid `align-items: stretch` (review r3, #848).
fn TileRow(content: impl FnOnce()) {
    { use ::compose_rust::ui::Row; Row!(spacing = SP[2], intrinsic_size = true, modifier = Modifier::new().fill_max_width(), content = content) };
}

/// One cell of a `TileRow`: a share of the width and the row's whole height.
fn TileCell(content: impl FnOnce()) {
    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().weight(1.0).fill_max_height(), content = content) };
}

/// The detail tile's inset (`.inset`: `surface-2`, `corner-md`, 12 16 padding), filling the
/// height its `TileCell` gives it. The shared `InsetPanel` keeps its content's height, so a
/// short tile stood shorter than its neighbour.
fn TileInset(content: impl FnOnce()) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new()
                .fill_max_width()
                .fill_max_height()
                .background(paint(p.surface_2))
                .squircle(CORNER_MD)
                .padding(PAD_ROW_V), {
            { use ::compose_rust::ui::Row; Row!(modifier = Modifier::new().fill_max_width(), {
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), content = content) };
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
            }) };
        }) };
}

fn KeyValue(title: &str, value: &str, sub: &str) {
    let p = ember_theme().palette;
    let t = title.to_string();
    let v = value.to_string();
    let s = sub.to_string();
    // The inset pads 12 16 itself (`.inset`); a second padding inside doubled it (#494).
    TileInset(move || {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[0], modifier = Modifier::new().fill_max_width(), content = move || {
                Label(&t, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                // Two lines, then an ellipsis: the tile is at least a third of the panel.
                Label(&v, Fs::Sm, Weight::Medium, None, Some(2));
                if !s.is_empty() {
                    Label(&s, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
                }
            }) };
    });
}

/// The 에이전트 tile: the harness's character beside its name, the model below (R5, #848).
fn AgentKeyValue(agent: &'static str, label: &str, sub: &str, project: &str) {
    let p = ember_theme().palette;
    let (v, s, proj) = (label.to_string(), sub.to_string(), project.to_string());
    TileInset(move || {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[0], modifier = Modifier::new().fill_max_width(), content = move || {
                Label("에이전트", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[1], {
                    Character(agent, false, 20.0, &v, &proj, CharState::Idle, None);
                    Label(&v, Fs::Sm, Weight::Medium, None, Some(1));
                }) };
                if !s.is_empty() {
                    Label(&s, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
                }
            }) };
    });
}

/// The character's state for a run's status.
pub fn run_char_state(s: RunStatus) -> CharState {
    match s {
        RunStatus::Done => CharState::Done,
        RunStatus::Failed => CharState::Fail,
        RunStatus::Running => CharState::Run,
        RunStatus::Skipped | RunStatus::Missed => CharState::Idle,
    }
}

/// The member a run's session belongs to, named as the project screen names it (team name,
/// else `<project>-<harness>`), when the client knows the session (`mname` in the mockup).
pub fn run_member_name(session: &str) -> Option<String> {
    let svc = try_services()?;
    let id = resolve_run_session_id(session, demo_active());
    svc.client.read(|s| {
        let v = s.session(&id)?;
        let team = s.team_for_session(&id);
        Some(crate::app::ui::project::member_name(
            team.and_then(|t| t.member(&id)).map(|m| m.name.as_str()),
            &v.record.project,
            &v.record.agent,
            &v.record.title,
        ))
    })
}

/// One `.runtile` (R3, #848): the harness's character, the run's time over the session line,
/// and the status pill, on `surface-2`. The whole tile opens the run's session (세션 열기).
fn RunTile(run: &Run, now: Minutes, simulated: bool, agent: &'static str, project: &str) {
    let p = ember_theme().palette;
    let tone = status_tone(run.status);
    let session = run.session.clone();
    let row = run_row_text(run, now, simulated);
    let sub = run_tile_sub(run, run.session.as_deref().and_then(run_member_name).as_deref());
    let state = run_char_state(run.status);
    let name = Harness::from_kind(agent).map(|h| h.label()).unwrap_or(UNKNOWN_AGENT);
    let project = project.to_string();
    let tile = Modifier::new()
        .fill_max_width()
        .height(RUN_TILE_H)
        .background(paint(p.surface_2))
        .squircle(CORNER_MD);
    let content = move || {
        { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = RUN_TILE_PAD, modifier = Modifier::new().fill_max_width().padding(RUN_TILE_PAD), {
                Character(agent, false, RUN_TILE_AVATAR, name, &project, state, None);
                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                    Label(&row.when, Fs::Xs, Weight::Semibold, None, Some(1));
                    Label(&sub, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                }) };
                Pill(row.status, tone, true);
                if let Some(flag) = row.flag {
                    Pill(flag, PillTone::Grey, true);
                }
            }) };
    };
    // A tile with a session is the control itself, named 세션 열기 (compose-rust#429); one
    // without a session is a plain box.
    match session {
        Some(id) => {
            let open = move || {
                if let Some(svc) = try_services() {
                    let target = resolve_run_session_id(&id, demo_active());
                    svc.ui.open_conversation(&target);
                }
            };
            NamedClickable(OPEN_SESSION_LABEL, tile, Alignment::CenterStart, open, content);
        }
        None => {
            { use ::compose_rust::ui::Box; Box!(modifier = tile, alignment = Alignment::CenterStart, content = content) };
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Routine form
// ---------------------------------------------------------------------------------------------

/// The state and handlers both form shells (inline panel, sheet) share, so the save path is
/// written once (FR-L25, #511).
#[derive(Clone)]
struct FormCtx {
    /// The fields' width, for wrapping the choice segments (`form_field_width`). The screen
    /// passes it in: inside the sheet's content the window size reads 0 (#493).
    field_w: f32,
    draft: MutableState<FormDraft>,
    tried: MutableState<bool>,
    initial: FormDraft,
    editing: bool,
    computers: Vec<(String, String)>,
    projects: Vec<String>,
    /// Inline or sheet: the inline form pairs fields in two columns when wide (#848).
    layout: FormLayout,
}

/// The 저장 handler of either shell: validate, then hand the draft to the one save path.
fn form_save_handler(
    draft: MutableState<FormDraft>,
    tried: MutableState<bool>,
    initial: Option<FormDraft>,
    mut on_save: impl FnMut(FormDraft) + 'static,
) -> impl FnMut() + 'static {
    move || {
        let cur = draft.get();
        if cur.errors_with_initial(initial.as_ref()).is_empty() {
            on_save(cur);
        } else {
            tried.set(true);
        }
    }
}

/// The routine form's starting draft, its choices and its layout.
pub(super) struct RoutineFormProps<'a> {
    pub(super) initial: FormDraft,
    pub(super) editing: Option<String>,
    pub(super) computers: &'a [(String, String)],
    pub(super) projects: &'a [String],
    pub(super) layout: FormLayout,
    pub(super) field_w: f32,
    pub(super) draft: &'a MutableState<FormDraft>,
}

pub(super) fn RoutineForm(
    props: RoutineFormProps<'_>,
    on_save: impl FnMut(FormDraft) + Clone + 'static,
    on_close: impl FnMut() + Clone + 'static,
) {
    let RoutineFormProps { initial, editing, computers, projects, layout, field_w, draft } = props;
    let p = ember_theme().palette;
    let draft = *draft;
    let tried = remember(|| mutable_state_of(false));
    let ctx = FormCtx {
        field_w,
        draft,
        tried,
        initial: initial.clone(),
        editing: editing.is_some(),
        computers: computers.to_vec(),
        projects: projects.to_vec(),
        layout,
    };
    let title = if editing.is_some() {
        "루틴 편집"
    } else {
        "새 루틴"
    };

    if layout == FormLayout::Inline {
        // The detail area: a card with the title, 취소 and 저장 in its header, then the fields
        // in the page's own scroll (mockup v8: the form replaces the detail panel).
        let (close, save) = (
            on_close.clone(),
            form_save_handler(
                ctx.draft,
                ctx.tried,
                ctx.editing.then(|| ctx.initial.clone()),
                on_save.clone(),
            ),
        );
        let close_x = on_close.clone();
        EmberCard(false, true, None, Some(0.0), None, move || {
            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width(), content = move || {
                { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[2], modifier = Modifier::new().fill_max_width().height(64.0).padding(16.0), content = move || {
                        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                            Label(title, Fs::Xl, Weight::Semibold, None, Some(1));
                        }) };
                        let close = close;
                        AppButton("취소", None, ButtonKind::Default, true, true, false, close);
                        AppButton("저장", None, ButtonKind::Primary, true, true, false, save);
                        // The mockup's close button beside 취소 and 저장 (R7, #848).
                        CloseButton(close_x);
                    }) };
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().fill_max_width().height(1.0).background(paint(p.line))) };
                // The first error also sits under the header buttons once a save was tried, so
                // it is seen without scrolling to the end of the form.
                if ctx.tried.get()
                    && let Some(e) = ctx.draft.get().errors_with_initial(ctx.editing.then_some(&ctx.initial)).first() {
                        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width().padding(16.0), {
                            Label(e.message(), Fs::Sm, Weight::Medium, Some(paint(p.red.strong)), Some(2));
                        }) };
                    }
                { use ::compose_rust::ui::Column; Column!(spacing = SP[3], modifier = Modifier::new().fill_max_width().padding(16.0), content = move || {
                        FormFields(&ctx);
                        // The last field clears the page bottom.
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(SP[4])) };
                    }) };
            }) };
        });
        return;
    }

    let w = current_window_size();
    // FR-L32.1 (#596): in the bottom sheet (below 560 dp) the body is a plain column so the
    // toolkit bottom sheet sizes to its content up to 85 percent of the window and scrolls taller
    // content itself; the dialog keeps the capped scrolling body.
    let wraps = super::components::sheet_wraps_content(w.width_dp);
    let body_height = super::components::sheet_body_max_height(
        w.width_dp,
        w.height_dp,
        false,
        super::components::SHEET_HEADER_CHROME_H + super::components::SHEET_FOOTER_H,
    )
    .min(600.0);
    // The phone bottom sheet (below 560 dp) scrolls as one container up to 85 percent of the
    // window, so its 취소 and 저장 sit in the header before the close button (`.sheet-acts`), as
    // the 새 프로젝트 and 프로젝트 설정 sheets do, keeping them on screen without scrolling; the
    // dialog (560 dp and wider) keeps `SheetFooter` below its capped scrolling body.
    let mut header_actions = {
        let close = on_close.clone();
        let draft = ctx.draft;
        let tried = ctx.tried;
        let editing_initial = ctx.editing.then(|| ctx.initial.clone());
        let save_cb = on_save.clone();
        move || {
            let c = close.clone();
            AppButton("취소", None, ButtonKind::Default, true, true, false, c);
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
            let save = form_save_handler(draft, tried, editing_initial.clone(), save_cb.clone());
            AppButton("저장", None, ButtonKind::Primary, true, true, false, save);
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
        }
    };
    EmberSheet(title, true, on_close.clone(), wraps.then_some(&mut header_actions as &mut dyn FnMut()), move || {
            let fields = || {
                { use ::compose_rust::ui::Column; Column!(spacing = SP[3], modifier = Modifier::new().fill_max_width().padding(SP[4]), content = || FormFields(&ctx)) };
            };
            if wraps {
                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width(), content = fields) };
            } else {
                { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(modifier = Modifier::new().fill_max_width().height(body_height), content = fields) };
                SheetFooter(move || {
                    let close = on_close.clone();
                    AppButton("취소", None, ButtonKind::Default, true, true, false, close);
                    AppButton(
                        "저장",
                        None,
                        ButtonKind::Primary,
                        true,
                        true,
                        false,
                        form_save_handler(
                            ctx.draft,
                            ctx.tried,
                            ctx.editing.then(|| ctx.initial.clone()),
                            on_save.clone(),
                        ),
                    );
                });
            }
        },
    );
}

/// The fields, in `FORM_FIELDS` order, for both shells.
fn FormFields(ctx: &FormCtx) {
    let p = ember_theme().palette;
    let field_w = ctx.field_w;
    let (draft, tried, initial) = (&ctx.draft, &ctx.tried, &ctx.initial);
    let editing = ctx.editing;
    let agents = live_agents();
    let d = draft.get();
    let errors = d.errors_with_initial(editing.then_some(initial));
    let mut project_choices = project_options(&ctx.projects);
    if !project_choices.contains(&d.sel.project) {
        project_choices.push(d.sel.project.clone());
    }
    let allowed: Vec<Harness> = Harness::ALL
        .iter()
        .copied()
        .filter(|h| harness_block(*h, &agents, &[]).is_none())
        .collect();
    let models = model_choices(&model_catalog(), &allowed, d.sel.harness(), false);
    let model_labels: Vec<String> = models.iter().map(|o| o.chip_label()).collect();
    let model_at = models.iter().position(|o| Some(*o) == d.sel.option()).unwrap_or(0);
    // An unknown agent has no modes until a harness is picked (#1393).
    let modes: Vec<crate::app::ui::home::PermMode> =
        d.sel.harness().map(|h| modes_for(h).to_vec()).unwrap_or_default();
    let mode_labels: Vec<String> = modes.iter().map(|m| m.label().to_string()).collect();
    let mode_at = modes.iter().position(|m| Some(*m) == d.sel.mode()).unwrap_or(0);
    let schedule_hint = schedule_description(
        d.trigger,
        &d.cron,
        &d.time_zone,
        now_local() - LOCAL_OFFSET_MIN,
    );

    if editing {
        Label(
            "바꾸지 않은 항목은 지금 값을 유지합니다",
            Fs::Xs,
            Weight::Regular,
            Some(paint(p.muted)),
            None,
        );
    }
    // One field: its label and its control, `w` wide. `pick` turns the 프로젝트 and 트리거
    // segments into the mockup's selects, as the two-column inline form has them (R7, #848).
    let field = |f: FormField, w: f32, pick: bool| {
        match f {
            FormField::Name => {
                FormLabel("이름");
                let draft_name = *draft;
                EmberField(FieldOptions {
                    fill_max_width: true,
                    text: Some(d.name.clone()),
                    placeholder: if editing {
                        "바꾸려면 새 이름을 입력하세요".to_string()
                    } else {
                        "예: develop CI 실패 요약".to_string()
                    },
                    on_value_change: Some(Box::new(move |v| {
                        draft_name.update(|d| d.name = v);
                    })),
                    ..Default::default()
                });
            }
            FormField::Project => {
                FormLabel("프로젝트");
                // Wrapped, never scrolled sideways, so the chosen one is always in view (#493).
                let (sel_proj, names) = (*draft, project_choices.clone());
                if pick {
                    let at = project_choices.iter().position(|n| *n == d.sel.project).unwrap_or(0);
                    NamedSelect("프로젝트", &project_choices[at], &project_choices, at, w, move |i| {
                        let n = names[i].clone();
                        sel_proj.update(|d| d.sel.project = n);
                    });
                    return;
                }
                SegChoices(&project_choices, |i| d.sel.project == project_choices[i], move |i| {
                    let n = names[i].clone();
                    sel_proj.update(|d| d.sel.project = n);
                });
            }
            FormField::Trigger => {
                FormLabel("트리거");
                let labels: Vec<String> = Trigger::ALL.iter().map(|t| t.label().to_string()).collect();
                let sel_trig = *draft;
                if pick {
                    let at = Trigger::ALL.iter().position(|t| *t == d.trigger).unwrap_or(0);
                    NamedSelect("트리거", &labels[at], &labels, at, w, move |i| {
                        let t = Trigger::ALL[i];
                        sel_trig.update(|d| *d = d.with_trigger(t));
                    });
                    return;
                }
                SegChoices(&labels, |i| d.trigger == Trigger::ALL[i], move |i| {
                    let t = Trigger::ALL[i];
                    sel_trig.update(|d| *d = d.with_trigger(t));
                });
            }
            FormField::ScheduleDescription => {
                // Read only: the server stores no description, so this is the schedule in words.
                FormLabel("일정 설명");
                Label(&schedule_hint, Fs::Sm, Weight::Regular, Some(paint(p.text_2)), Some(2));
            }
            FormField::Schedule => {
                FormLabel(if d.trigger == Trigger::Time { "cron" } else { "이벤트" });
                let sel_cron = *draft;
                let ph = if editing && initial.trigger == d.trigger {
                    "바꾸려면 새 값을 입력하세요".to_string()
                } else if d.trigger == Trigger::Time {
                    "0 9 * * *".to_string()
                } else {
                    "예: owner/repo#develop".to_string()
                };
                EmberField(FieldOptions {
                    fill_max_width: true,
                    text: Some(d.cron.clone()),
                    placeholder: ph,
                    on_value_change: Some(Box::new(move |v| {
                        sel_cron.update(|d| d.cron = v);
                    })),
                    ..Default::default()
                });
            }
            FormField::TimeZone => {
                FormLabel("시간대");
                let draft_zone = *draft;
                EmberField(FieldOptions {
                    fill_max_width: true,
                    label: Some("시간대"),
                    text: Some(d.time_zone.clone()),
                    placeholder: "예: Asia/Seoul".into(),
                    on_value_change: Some(Box::new(move |v| {
                        draft_zone.update(|d| d.time_zone = v);
                    })),
                    ..Default::default()
                });
            }
            FormField::Model => {
                FormLabel("하네스 · 모델 · 추론 강도");
                let (pick, choices) = (*draft, models.clone());
                // An unknown agent shows its stored name until a known harness is picked (#1393).
                let current = match &d.sel.agent {
                    crate::app::ui::routines::RoutineAgent::Unknown(stored) => {
                        crate::app::ui::routines::unknown_agent_label(stored)
                    }
                    crate::app::ui::routines::RoutineAgent::Known { .. } => model_labels[model_at.min(model_labels.len().saturating_sub(1))].clone(),
                };
                NamedSelect("하네스 · 모델 · 추론 강도", &current, &model_labels, model_at, 320.0, move |i| {
                    if let Some(o) = choices.get(i).copied() {
                        pick.update(|d| {
                            d.pick_harness(o.harness);
                            d.sel = d.sel.with_option(o);
                        });
                    }
                });
                Label("프로필은 하네스를 따릅니다. 계정을 따로 고르지 않습니다", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
            }
            FormField::Mode => {
                FormLabel("권한 모드");
                if modes.is_empty() {
                    Label("하네스를 고르시면 권한 모드를 고를 수 있습니다", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
                } else {
                    let (pick, choices) = (*draft, modes.clone());
                    NamedSelect("권한 모드", &mode_labels[mode_at], &mode_labels, mode_at, 300.0, move |i| {
                        if let Some(m) = choices.get(i).copied() {
                            pick.update(|d| d.sel = d.sel.with_mode(m));
                        }
                    });
                }
            }
            FormField::Computer => {
                FormLabel("컴퓨터");
                // "이 서버" first, then the computers; `None` is this server.
                let ids: Vec<Option<String>> =
                    std::iter::once(None).chain(ctx.computers.iter().map(|(id, _)| Some(id.clone()))).collect();
                let labels: Vec<String> = std::iter::once("이 서버".to_string())
                    .chain(ctx.computers.iter().map(|(_, name)| name.clone()))
                    .collect();
                let (sel_c, pick_ids) = (*draft, ids.clone());
                SegChoices(&labels, |i| d.sel.computer == ids[i], move |i| {
                    let c = pick_ids[i].clone();
                    sel_c.update(|d| d.sel.computer = c);
                });
            }
            FormField::Prompt => {
                FormLabel("프롬프트");
                let sel_p = *draft;
                EmberField(FieldOptions {
                    fill_max_width: true,
                    height: Some(120.0),
                    multiline: true,
                    text: Some(d.prompt.clone()),
                    placeholder: if editing {
                        "바꾸려면 새 지시를 입력하세요".to_string()
                    } else {
                        "에이전트에게 매번 줄 지시를 적어 주세요".to_string()
                    },
                    on_value_change: Some(Box::new(move |v| {
                        sel_p.update(|d| d.prompt = v);
                    })),
                    ..Default::default()
                });
            }
        }
    };
    let two = form_two_columns(ctx.layout, field_w);
    for row in form_rows(two) {
        if row == [FormField::TimeZone] && d.trigger != Trigger::Time {
            continue;
        }
        if let [a, b] = row[..] {
            // The mockup's `.form` grid: 16 between the columns, 8 under each label.
            let half = ((field_w - SP[3]) / 2.0).max(0.0);
            { use ::compose_rust::ui::Row; Row!(spacing = SP[3], alignment = Alignment::TopStart, modifier = Modifier::new().fill_max_width(), {
                for f in [a, b] {
                    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().weight(1.0), content = || field(f, half, true)) };
                }
            }) };
        } else {
            for f in row {
                field(f, field_w, false);
            }
        }
    }
    if tried.get() {
        for e in errors {
            Label(e.message(), Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), None);
        }
    }
}

fn FormLabel(text: &str) {
    let p = ember_theme().palette;
    // `.form label`: 12 `text-2` (R7, #848).
    Label(text, Fs::Xs, Weight::Regular, Some(paint(p.text_2)), Some(1));
}

// ---------------------------------------------------------------------------------------------
// Sample data
// ---------------------------------------------------------------------------------------------

/// Realistic demo routines and runs used for captures and previews.
pub fn sample_entries() -> Vec<Entry> {
    let now = now_local();
    vec![
        Entry {
            routine: Routine {
                id: "rt1".into(),
                name: "develop CI 실패 요약".into(),
                trigger: Trigger::Time,
                cron: "0 9 * * *".into(),
                time_zone: Some("UTC".into()),
                prompt: "develop 브랜치에서 지난 24시간 동안 실패한 CI 체크를 모아 원인별로 요약하고, ember 개발방 채널에 올립니다.".into(),
                enabled: true,
                sel: Selection {
                    project: "ember".into(),
                    option: default_option(Harness::ClaudeCode),
                    mode: default_mode(Harness::ClaudeCode),
                    computer: Some("mac-mini".into()),
                    chat_mode: crate::core::wire::ChatMode::Agent,
                }.into(),
                continue_session: None,
                },
            runs: vec![
                Run {
                    at: now - 180,
                    status: RunStatus::Done,
                    session: Some("s9".into()),
                },
                Run {
                    at: now - 1440 - 180,
                    status: RunStatus::Done,
                    session: Some("s9".into()),
                },
                Run {
                    at: now - 2 * 1440,
                    status: RunStatus::Failed,
                    session: Some("s6".into()),
                },
            ],
            next_at: next_run("0 9 * * *", now),
        },
        Entry {
            routine: Routine {
                id: "rt2".into(),
                name: "PR 열리면 리뷰".into(),
                trigger: Trigger::Event,
                cron: "event: pull_request.opened, synchronize".into(),
                time_zone: None,
                prompt: "새 PR의 diff를 읽고 SPEC ID와 테스트가 있는지 확인한 뒤, 문제점을 PR 코멘트로 남깁니다.".into(),
                enabled: true,
                sel: Selection {
                    project: "ember".into(),
                    option: default_option(Harness::Codex),
                    mode: default_mode(Harness::Codex),
                    computer: Some("mac-mini".into()),
                    chat_mode: crate::core::wire::ChatMode::Agent,
                }.into(),
                continue_session: None,
                },
            runs: vec![
                Run {
                    at: now - 60,
                    status: RunStatus::Done,
                    session: Some("s4".into()),
                },
                Run {
                    at: now - 1440 + 60,
                    status: RunStatus::Done,
                    session: Some("s5".into()),
                },
            ],
            next_at: None,
        },
        Entry {
            routine: Routine {
                id: "rt3".into(),
                name: "주간 의존성 점검".into(),
                trigger: Trigger::Time,
                cron: "0 10 * * 1".into(),
                time_zone: Some("UTC".into()),
                prompt: "각 크레이트의 Cargo.lock에서 보안 권고와 오래된 의존성을 찾아 표로 정리하고, 갱신 PR 초안을 만듭니다.".into(),
                enabled: false,
                sel: Selection {
                    project: "ember".into(),
                    option: default_option(Harness::ClaudeCode),
                    mode: default_mode(Harness::ClaudeCode),
                    computer: Some("ws-linux-01".into()),
                    chat_mode: crate::core::wire::ChatMode::Agent,
                }.into(),
                continue_session: None,
                },
            runs: vec![Run {
                at: now - 5 * 1440,
                status: RunStatus::Done,
                session: Some("s5".into()),
            }],
            next_at: None,
        },
        Entry {
            routine: Routine {
                id: "rt4".into(),
                name: "OSE 야간 빌드".into(),
                trigger: Trigger::Time,
                cron: "0 2 * * *".into(),
                time_zone: Some("UTC".into()),
                prompt: "Windows에서 OSE 빌드를 돌리고 실패하면 로그 마지막 200줄과 함께 CI 알림 채널에 올립니다.".into(),
                enabled: true,
                sel: Selection {
                    project: "ember".into(),
                    option: default_option(Harness::Codex),
                    mode: default_mode(Harness::Codex),
                    computer: Some("win-desktop".into()),
                    chat_mode: crate::core::wire::ChatMode::Agent,
                }.into(),
                continue_session: None,
                },
            runs: vec![
                Run {
                    at: now - 420,
                    status: RunStatus::Failed,
                    session: Some("s6".into()),
                },
                Run {
                    at: now - 1440 - 420,
                    status: RunStatus::Failed,
                    session: Some("s6".into()),
                },
            ],
            next_at: next_run("0 2 * * *", now),
        },
        Entry {
            routine: Routine {
                id: "rt5".into(),
                name: "hub API 회귀 테스트".into(),
                trigger: Trigger::Event,
                cron: "event: push(develop)".into(),
                time_zone: None,
                prompt: "kernel, manager, hub API 통합 테스트를 돌리고 실패하면 원인을 찾아 수정 PR을 엽니다.".into(),
                enabled: true,
                sel: Selection {
                    project: "core".into(),
                    option: default_option(Harness::ClaudeCode),
                    mode: default_mode(Harness::ClaudeCode),
                    computer: Some("ws-linux-01".into()),
                    chat_mode: crate::core::wire::ChatMode::Agent,
                }.into(),
                continue_session: None,
                },
            runs: vec![
                Run {
                    at: now - 10,
                    status: RunStatus::Running,
                    session: Some("s3".into()),
                },
                Run {
                    at: now - 1440,
                    status: RunStatus::Done,
                    session: Some("s7".into()),
                },
            ],
            next_at: None,
        },
        Entry {
            routine: Routine {
                id: "rt6".into(),
                name: "벤치마크 리포트".into(),
                trigger: Trigger::Time,
                cron: "0 18 * * 5".into(),
                time_zone: Some("UTC".into()),
                prompt: "텍스트 레이아웃 벤치마크를 돌려 지난주와 비교한 표를 docs/bench.md에 갱신합니다.".into(),
                enabled: true,
                sel: Selection {
                    project: "pyx".into(),
                    option: default_option(Harness::Gemini),
                    mode: default_mode(Harness::Gemini),
                    computer: Some("win-desktop".into()),
                    chat_mode: crate::core::wire::ChatMode::Agent,
                }.into(),
                continue_session: None,
                },
            runs: vec![Run {
                at: now - 3 * 1440,
                status: RunStatus::Done,
                session: Some("s8".into()),
            }],
            next_at: next_run("0 18 * * 5", now),
        },
        Entry {
            routine: Routine {
                id: "rt7".into(),
                name: "아침 브리핑".into(),
                trigger: Trigger::Time,
                cron: "30 8 * * 1-5".into(),
                time_zone: Some("UTC".into()),
                prompt: "모든 프로젝트의 밤사이 세션 결과, 승인 대기, 사용량을 한 화면으로 요약합니다.".into(),
                enabled: true,
                sel: Selection {
                    project: DEFAULT_PROJECT.into(),
                    option: default_option(Harness::ClaudeCode),
                    mode: default_mode(Harness::ClaudeCode),
                    computer: Some("mac-mini".into()),
                    chat_mode: crate::core::wire::ChatMode::Agent,
                }.into(),
                continue_session: None,
                },
            runs: vec![Run {
                at: now - 1440,
                status: RunStatus::Done,
                session: Some("s9".into()),
            }],
            next_at: next_run("30 8 * * 1-5", now),
        },
    ]
}

// ---------------------------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use compose_rust::protocol::{decode_batch, HostEvent, Mutation, PropertyValue};
    use compose_rust::{
        EventPayload, Host, PropertyKind, Recomposer, WidgetKind, WindowHeightClass,
        WindowSizeClass,
    };
    use crate::app::ui::home::PermMode;

    fn at(y: i64, mo: u32, d: u32, h: u32, mi: u32) -> Minutes {
        minutes_at(y, mo, d, h, mi)
    }

    fn routine(id: &str, name: &str, project: &str, cron: &str) -> Routine {
        Routine {
            id: id.into(),
            name: name.into(),
            trigger: Trigger::Time,
            cron: cron.into(),
            time_zone: Some("UTC".into()),
            prompt: "CI 실패를 요약합니다".into(),
            enabled: true,
            sel: Selection {
                project: project.into(),
                ..Selection::initial()
            }.into(),
            continue_session: None,
        }
    }

    fn run(at: Minutes, status: RunStatus) -> Run {
        Run {
            at,
            status,
            session: None,
        }
    }

    fn entry(r: Routine, runs: Vec<Run>) -> Entry {
        Entry {
            routine: r,
            runs,
            next_at: None,
        }
    }

    // ---- calendar ---------------------------------------------------------------------------

    #[test]
    fn fr_l25_search_field_fits_the_content_width_at_390() {
        let content = 390.0 - 2.0 * SP[3];
        let w = search_field_width(390.0, true);
        assert!(w > 0.0 && w <= content, "search field {w} exceeds content {content}");
        for width in [320.0, 360.0, 390.0, 430.0] {
            assert!(search_field_width(width, true) <= width - 2.0 * SP[3]);
        }
        assert!(compact_bottom_clearance() >= TABBAR_H + TABBAR_BOTTOM_GAP);
    }

    #[test]
    fn fr_l25_calendar_round_trips_and_knows_the_weekday() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        let d = days_from_civil(2026, 10, 25);
        assert_eq!(civil_from_days(d), (2026, 10, 25));
        assert_eq!(weekday(d), 0, "2026-10-25 is a Sunday");
        assert_eq!(weekday(0), 4, "1970-01-01 was a Thursday");
        assert_eq!(civil_from_days(days_from_civil(2028, 2, 29)), (2028, 2, 29));
        assert_eq!(at(1970, 1, 2, 1, 30), 1440 + 90);
    }

    // ---- cron to sentence -------------------------------------------------------------------

    #[test]
    fn fr_l25_cron_reads_as_a_sentence() {
        let cases = [
            ("0 9 * * *", "매일 오전 9시"),
            ("30 14 * * *", "매일 오후 2시 30분"),
            ("0 0 * * *", "매일 자정"),
            ("0 12 * * *", "매일 정오"),
            ("0 9 * * 1-5", "평일 오전 9시"),
            ("0 9 * * 1", "매주 월요일 오전 9시"),
            ("0 9 * * 0", "매주 일요일 오전 9시"),
            ("0 9 1 * *", "매월 1일 오전 9시"),
            ("*/15 * * * *", "15분마다"),
            ("0 */2 * * *", "2시간마다"),
            ("* * * * *", "매분"),
            ("0 * * * *", "매시 정각"),
        ];
        for (cron, want) in cases {
            assert_eq!(describe_cron(cron), want, "{cron}");
        }
    }

    #[test]
    fn fr_l25_cron_outside_the_subset_or_invalid_says_so() {
        assert_eq!(describe_cron("5 4 * 6 *"), "사용자 지정 일정");
        assert_eq!(describe_cron("abc"), "올바르지 않은 cron입니다");
        assert_eq!(describe_cron("0 9 * *"), "올바르지 않은 cron입니다");
        assert_eq!(describe_cron("61 9 * * *"), "올바르지 않은 cron입니다");
    }

    #[test]
    fn fr_l25_cron_validity() {
        for ok in [
            "0 9 * * *",
            "*/5 * * * *",
            "0 9,18 * * 1-5",
            "0 0 1 1 *",
            "0 9 * * 7",
        ] {
            assert!(cron_valid(ok), "{ok}");
        }
        for bad in [
            "",
            "0 9 * *",
            "0 25 * * *",
            "0 9 32 * *",
            "0 9 * 13 *",
            "*/0 * * * *",
            "a b c d e",
        ] {
            assert!(!cron_valid(bad), "{bad}");
        }
    }

    #[test]
    fn fr_l25_big_time_is_hh_mm_for_a_fixed_time() {
        assert_eq!(big_time("0 9 * * *"), "09:00");
        assert_eq!(big_time("30 14 * * 1-5"), "14:30");
        assert_eq!(big_time("*/15 * * * *"), "15분마다");
    }

    // ---- next run ---------------------------------------------------------------------------

    #[test]
    fn fr_l25_next_run_is_strictly_after() {
        let nine = at(2026, 10, 25, 9, 0);
        assert_eq!(next_run("0 9 * * *", at(2026, 10, 25, 8, 0)), Some(nine));
        assert_eq!(next_run("0 9 * * *", nine), Some(at(2026, 10, 26, 9, 0)));
    }

    #[test]
    fn fr_l25_next_run_rolls_over_month_and_year() {
        assert_eq!(
            next_run("0 9 * * *", at(2026, 10, 31, 10, 0)),
            Some(at(2026, 11, 1, 9, 0))
        );
        assert_eq!(
            next_run("0 9 * * *", at(2026, 12, 31, 10, 0)),
            Some(at(2027, 1, 1, 9, 0))
        );
    }

    #[test]
    fn fr_l25_next_run_follows_weekdays_and_lists_and_steps() {
        assert_eq!(
            next_run("0 9 * * 1-5", at(2026, 10, 25, 12, 0)),
            Some(at(2026, 10, 26, 9, 0))
        );
        assert_eq!(
            next_run("0 9,18 * * *", at(2026, 10, 25, 10, 0)),
            Some(at(2026, 10, 25, 18, 0))
        );
        assert_eq!(
            next_run("*/15 * * * *", at(2026, 10, 25, 10, 7)),
            Some(at(2026, 10, 25, 10, 15))
        );
        let want = Some(at(2026, 11, 1, 9, 0));
        assert_eq!(next_run("0 9 * * 0", at(2026, 10, 25, 9, 0)), want);
        assert_eq!(next_run("0 9 * * 7", at(2026, 10, 25, 9, 0)), want);
    }

    #[test]
    fn fr_l25_next_run_skips_months_without_the_day_and_gives_up_on_never() {
        assert_eq!(
            next_run("0 9 31 * *", at(2026, 11, 1, 0, 0)),
            Some(at(2026, 12, 31, 9, 0))
        );
        assert_eq!(next_run("0 0 30 2 *", at(2026, 1, 1, 0, 0)), None);
        assert_eq!(next_run("nonsense", at(2026, 1, 1, 0, 0)), None);
    }

    #[test]
    fn fr_l25_next_run_text() {
        let now = at(2026, 10, 25, 8, 0);
        assert_eq!(format_next(at(2026, 10, 25, 9, 0), now), "오늘 09:00");
        assert_eq!(format_next(at(2026, 10, 26, 9, 5), now), "내일 09:05");
        assert_eq!(
            format_next(at(2026, 10, 28, 18, 30), now),
            "10월 28일 18:30"
        );
    }

    #[test]
    fn fr_l25_ago_text() {
        let now = at(2026, 10, 25, 12, 0);
        assert_eq!(ago(now, now), "방금 전");
        assert_eq!(ago(now, now - 5), "5분 전");
        assert_eq!(ago(now, now - 180), "3시간 전");
        assert_eq!(ago(now, now - 2 * 1440), "2일 전");
    }

    // ---- lines ------------------------------------------------------------------------------

    #[test]
    fn fr_l25_schedule_line_and_last_run_text() {
        let mut r = routine("a", "아침 요약", "ember", "0 9 * * 1-5");
        assert_eq!(schedule_line(&r), "평일 오전 9시");
        r.trigger = Trigger::Event;
        r.cron = "PR이 열릴 때".into();
        assert_eq!(schedule_line(&r), "PR이 열릴 때");

        let now = at(2026, 10, 25, 12, 0);
        assert_eq!(last_run_text(&[], now), "실행 기록 없음");
        assert_eq!(
            last_run_text(&[run(now - 180, RunStatus::Done)], now),
            "완료 · 3시간 전"
        );
        assert_eq!(
            last_run_text(&[run(now - 5, RunStatus::Failed)], now),
            "실패 · 5분 전"
        );
        assert_eq!(
            last_run_text(&[run(now, RunStatus::Running)], now),
            "실행 중 · 방금 전"
        );
    }

    // ---- grouping ---------------------------------------------------------------------------

    fn sample() -> Vec<Routine> {
        vec![
            routine("1", "CI 요약", "ember", "0 9 * * *"),
            routine("2", "잡담 정리", DEFAULT_PROJECT, "0 18 * * *"),
            routine("3", "릴리스 점검", "core", "0 10 * * 1"),
            routine("4", "의존성 확인", "ember", "0 8 * * 1"),
        ]
    }

    #[test]
    fn fr_l25_routines_group_by_project_with_the_default_last() {
        let g = group_by_project(&sample(), None, "");
        let names: Vec<&str> = g.iter().map(|g| g.project.as_str()).collect();
        assert_eq!(names, ["core", "ember", DEFAULT_PROJECT]);
        let ember: Vec<&str> = g[1].routines.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ember, ["1", "4"]);
        assert_eq!(g[1].title(), "ember (2)");
    }

    #[test]
    fn fr_l25_grouping_filters_by_project_and_query() {
        let g = group_by_project(&sample(), Some("ember"), "");
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].routines.len(), 2);

        let g = group_by_project(&sample(), None, "릴리스");
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].project, "core");

        let mut all = sample();
        all[0].name = "CI Summary".into();
        let g = group_by_project(&all, None, "ci summary");
        assert_eq!(g[0].routines[0].id, "1");

        assert!(group_by_project(&sample(), None, "없는 이름").is_empty());
        assert!(group_by_project(&[], None, "").is_empty());
    }

    #[test]
    fn fr_l25_filter_pills_follow_the_groups() {
        assert_eq!(
            filter_projects(&sample()),
            ["core", "ember", DEFAULT_PROJECT]
        );
        assert!(filter_projects(&[]).is_empty());
    }

    #[test]
    fn fr_l25_compact_swaps_list_and_detail() {
        assert_eq!(pane_mode(false, false), PaneMode::Both);
        assert_eq!(pane_mode(false, true), PaneMode::Both);
        assert_eq!(pane_mode(true, false), PaneMode::ListOnly);
        assert_eq!(pane_mode(true, true), PaneMode::DetailOnly);
    }

    // ---- detail layout by width (#492) -------------------------------------------------------

    /// The content width the screen has at a window width: the window less the navigation (234
    /// sidebar from 1280, 72 rail from 600, none on a phone) and the page padding.
    fn content_at(w: f32) -> (f32, bool) {
        let compact = w < 600.0;
        let nav = if w >= 1280.0 { 234.0 } else if compact { 0.0 } else { 72.0 };
        let pad = if compact { SP[3] } else { SP[6] };
        (w - nav - 2.0 * pad, compact)
    }

    #[test]
    fn fr_l25_form_is_inline_where_the_detail_area_exists_and_a_sheet_when_compact() {
        for (w, expect) in [
            (1440.0, FormLayout::Inline),
            (1024.0, FormLayout::Inline),
            (768.0, FormLayout::Inline),
            (390.0, FormLayout::Sheet),
        ] {
            let (_, compact) = content_at(w);
            // New is pressed from the list, edit from an open detail: both layouts agree.
            for open in [false, true] {
                assert_eq!(form_layout(pane_mode(compact, open)), expect, "width {w}, open {open}");
            }
        }
    }

    #[test]
    fn fr_l25_form_is_dirty_when_any_field_differs_from_where_it_opened() {
        let init = FormDraft::new("ember");
        assert!(!routine_form_dirty(&init, &init.clone()));
        let mut d = init.clone();
        d.name = "a".into();
        assert!(routine_form_dirty(&init, &d));
        d.name.clear();
        assert!(!routine_form_dirty(&init, &d), "typing and deleting again is clean");
        for edit in [
            |d: &mut FormDraft| d.cron = "0 10 * * *".into(),
            |d: &mut FormDraft| d.time_zone = "Asia/Seoul".into(),
            |d: &mut FormDraft| d.prompt = "x".into(),
            |d: &mut FormDraft| d.sel.project = "core".into(),
            |d: &mut FormDraft| d.sel.computer = Some("c1".into()),
            |d: &mut FormDraft| d.sel = d.sel.with_harness(Harness::Codex),
            |d: &mut FormDraft| *d = d.with_trigger(Trigger::Event),
        ] {
            let mut d = init.clone();
            edit(&mut d);
            assert!(routine_form_dirty(&init, &d));
        }
        let mut m = init.clone();
        m.sel = m.sel.with_mode(PermMode::Plan);
        assert!(routine_form_dirty(&init, &m));
    }

    #[test]
    fn fr_l25_every_route_out_of_a_dirty_form_asks_and_a_clean_one_goes() {
        assert_eq!(leave_decision(true, true, false), LeaveDecision::Ask);
        assert_eq!(leave_decision(true, false, false), LeaveDecision::Go);
        assert_eq!(leave_decision(false, true, false), LeaveDecision::Go, "no form, nothing to lose");
        assert_eq!(leave_decision(true, true, true), LeaveDecision::Block);
        assert_eq!(leave_decision(true, false, true), LeaveDecision::Block);
    }

    #[test]
    fn fr_l25_form_routes_all_go_through_request_leave() {
        let src = include_str!("routines.rs");
        let screen = src.split("pub fn RoutinesScreenWith").nth(1).unwrap().split("pub fn preview_routines").next().unwrap();
        for route in [
            "Leave::NewForm",
            "Leave::OpenRoutine",
            "Leave::Cancel",
            "Leave::EditForm",
            "Leave::NavMenu",
            "Leave::Search",
        ] {
            assert!(screen.contains(route), "{route}");
        }
        assert!(!screen.contains("pan.set(Panel::Edit"));
        assert!(!screen.contains("panel_new.set"));
        assert_eq!(ROUTINE_DISCARD_QUESTION, "변경 사항을 버릴까요?");
    }

    /// FR-L25 (#596 (1), (5)): leaving a dirty routine form via 취소, clicking another routine
    /// row, or shell navigation (`shell::choose` / `shell::open_search`) opens the `"변경 사항"`
    /// discard confirmation sheet (`"변경 사항을 버릴까요?"`); `"계속 편집"` keeps the dirty form
    /// open, and `"버리기"` discards changes and completes the leave.
    #[test]
    fn fr_l25_host_dirty_form_discard_confirm_on_cancel_row_and_sidebar_nav() {
        let _guard = crate::app::services::test_guard();
        let svc = crate::app::services::test_services();
        svc.reset_demo();
        svc.ui.menu.set(crate::app::ui::cr::shell::NavMenu::Routines);
        svc.ui.go(crate::app::ui::Route::Projects);
        compose_rust::window::reset_window_size();

        let mut host = Host::new(|| Box::new(Recomposer::new(|| RoutinesScreenWith(sample_entries(), true))));
        let mut seen = Seen::default();
        let mut value_change: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
        let mut placeholders: std::collections::HashMap<u32, String> = std::collections::HashMap::new();
        let scan_all = |batch: &[Mutation<'_>],
                            seen: &mut Seen,
                            vc: &mut std::collections::HashMap<u32, u64>,
                            ph: &mut std::collections::HashMap<u32, String>| {
            seen.scan(batch);
            for m in batch {
                match m {
                    Mutation::SetProp {
                        node_id,
                        property: PropertyKind::OnValueChange,
                        value: PropertyValue::Integer(h),
                    } => {
                        vc.insert(*node_id, *h as u64);
                    }
                    Mutation::SetProp {
                        node_id,
                        property: PropertyKind::Placeholder,
                        value: PropertyValue::String(s),
                    } => {
                        ph.insert(*node_id, s.to_string());
                    }
                    Mutation::Remove { node_id } => {
                        vc.remove(node_id);
                        ph.remove(node_id);
                    }
                    _ => {}
                }
            }
        };

        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        scan_all(&batch, &mut seen, &mut value_change, &mut placeholders);
        let (bytes, _) = host
            .dispatch(HostEvent::new(0, 0, EventPayload::WindowSizeChanged {
                    width_dp: 1440.0,
                    height_dp: 900.0,
                    class: WindowSizeClass::Expanded,
                    height_class: WindowHeightClass::Medium,
                    safe_area_top: 0.0,
                    safe_area_leading: 0.0,
                    safe_area_trailing: 0.0,
                    safe_area_bottom: 0.0,
                }))
            .expect("dispatch resize");
        scan_all(&decode_batch(bytes).expect("decode"), &mut seen, &mut value_change, &mut placeholders);

        let find_clickable = |seen: &Seen, label: &str| -> u32 {
            seen.texts
                .iter()
                .find(|(id, t)| *t == label && seen.clickables.contains_key(id))
                .map(|(id, _)| *id)
                .unwrap_or_else(|| panic!("no clickable {label}"))
        };

        // 1. Click "편집" to open the inline routine form; it starts clean.
        let edit_btn = find_clickable(&seen, "편집");
        let (bytes, _) = host
            .dispatch(HostEvent::new(edit_btn, seen.clickables[&edit_btn], EventPayload::Clicked))
            .expect("click 편집");
        scan_all(&decode_batch(bytes).expect("decode"), &mut seen, &mut value_change, &mut placeholders);
        assert!(seen.texts.values().any(|t| t == "루틴 편집"), "inline edit form opened");
        assert!(!svc.ui.routine_form_dirty.get(), "freshly opened form is not dirty");

        // 2. Edit the Name field via OnValueChange -> form becomes dirty.
        let name_field = placeholders
            .iter()
            .find(|(id, p)| *p == "바꾸려면 새 이름을 입력하세요" && value_change.contains_key(id))
            .map(|(id, _)| *id)
            .expect("name field with OnValueChange");
        let (bytes, _) = host
            .dispatch(HostEvent::new(name_field, value_change[&name_field], EventPayload::TextChanged("수정된 루틴 이름")))
            .expect("change routine name");
        scan_all(&decode_batch(bytes).expect("decode"), &mut seen, &mut value_change, &mut placeholders);
        assert!(svc.ui.routine_form_dirty.get(), "editing a field marks routine_form_dirty");

        // 3. Click "취소" -> asks "변경 사항을 버릴까요?", click "계속 편집" -> stays in dirty form.
        let cancel_btn = find_clickable(&seen, "취소");
        let (bytes, _) = host
            .dispatch(HostEvent::new(cancel_btn, seen.clickables[&cancel_btn], EventPayload::Clicked))
            .expect("click 취소");
        scan_all(&decode_batch(bytes).expect("decode"), &mut seen, &mut value_change, &mut placeholders);
        assert!(
            seen.texts.values().any(|t| t == ROUTINE_DISCARD_QUESTION),
            "clicking 취소 on a dirty form opens the discard confirmation sheet"
        );
        let keep_btn = find_clickable(&seen, "계속 편집");
        let (bytes, _) = host
            .dispatch(HostEvent::new(keep_btn, seen.clickables[&keep_btn], EventPayload::Clicked))
            .expect("click 계속 편집");
        scan_all(&decode_batch(bytes).expect("decode"), &mut seen, &mut value_change, &mut placeholders);
        assert!(seen.texts.values().any(|t| t == "루틴 편집"), "form remains open after 계속 편집");
        assert!(svc.ui.routine_form_dirty.get(), "form remains dirty after 계속 편집");

        // 4. Click another routine row ("PR 열리면 리뷰") -> asks "변경 사항을 버릴까요?", click "계속 편집".
        let other_row = find_clickable(&seen, "PR 열리면 리뷰");
        let (bytes, _) = host
            .dispatch(HostEvent::new(other_row, seen.clickables[&other_row], EventPayload::Clicked))
            .expect("click another routine row");
        scan_all(&decode_batch(bytes).expect("decode"), &mut seen, &mut value_change, &mut placeholders);
        assert!(
            seen.texts.values().any(|t| t == ROUTINE_DISCARD_QUESTION),
            "clicking another routine row on a dirty form opens the discard confirmation sheet"
        );
        let keep_btn = find_clickable(&seen, "계속 편집");
        let (bytes, _) = host
            .dispatch(HostEvent::new(keep_btn, seen.clickables[&keep_btn], EventPayload::Clicked))
            .expect("click 계속 편집 after row click");
        scan_all(&decode_batch(bytes).expect("decode"), &mut seen, &mut value_change, &mut placeholders);
        assert!(seen.texts.values().any(|t| t == "루틴 편집"), "form remains open after row 계속 편집");

        // 5. Shell navigation away (`shell::choose` to Projects) is intercepted while dirty:
        // menu stays Routines, `routine_pending_leave` is set, and the confirm sheet opens.
        crate::app::ui::cr::shell::choose(&svc.ui, crate::app::ui::cr::shell::NavMenu::Projects);
        assert_eq!(svc.ui.menu.get(), crate::app::ui::cr::shell::NavMenu::Routines, "navigation is held while dirty");
        assert_eq!(
            svc.ui.routine_pending_leave.get(),
            Some(crate::app::ui::routines::Leave::NavMenu(crate::app::ui::cr::shell::NavMenu::Projects))
        );
        let batch = decode_batch(host.rebuild().expect("rebuild after shell::choose")).expect("decode");
        scan_all(&batch, &mut seen, &mut value_change, &mut placeholders);
        assert!(
            seen.texts.values().any(|t| t == ROUTINE_DISCARD_QUESTION),
            "sidebar navigation while dirty opens the discard confirmation sheet"
        );

        // Clicking "계속 편집" cancels the pending navigation and stays on Routines.
        let keep_btn = find_clickable(&seen, "계속 편집");
        let (bytes, _) = host
            .dispatch(HostEvent::new(keep_btn, seen.clickables[&keep_btn], EventPayload::Clicked))
            .expect("click 계속 편집 after sidebar nav");
        scan_all(&decode_batch(bytes).expect("decode"), &mut seen, &mut value_change, &mut placeholders);
        assert_eq!(svc.ui.menu.get(), crate::app::ui::cr::shell::NavMenu::Routines);
        assert_eq!(svc.ui.routine_pending_leave.get(), None);

        // Trigger sidebar navigation again and click "버리기" -> form closes, dirty resets, and
        // menu navigates to Projects.
        crate::app::ui::cr::shell::choose(&svc.ui, crate::app::ui::cr::shell::NavMenu::Projects);
        let batch = decode_batch(host.rebuild().expect("rebuild for discard")).expect("decode");
        scan_all(&batch, &mut seen, &mut value_change, &mut placeholders);
        let discard_btn = find_clickable(&seen, "버리기");
        let (bytes, _) = host
            .dispatch(HostEvent::new(discard_btn, seen.clickables[&discard_btn], EventPayload::Clicked))
            .expect("click 버리기");
        scan_all(&decode_batch(bytes).expect("decode"), &mut seen, &mut value_change, &mut placeholders);
        assert_eq!(
            svc.ui.menu.get(),
            crate::app::ui::cr::shell::NavMenu::Projects,
            "clicking 버리기 completes the held sidebar navigation"
        );
        assert!(!svc.ui.routine_form_dirty.get(), "dirty flag cleared after discarding");
        assert_eq!(svc.ui.routine_pending_leave.get(), None);
        compose_rust::window::reset_window_size();
    }

    /// The form's one-of choices are the mockup's `.seg` buttons: 13/500 text, and the chosen
    /// one in `ink`, not the composer's dropdown chip with its faint `sel` fill (#493).
    #[test]
    fn fr_l25_form_choices_are_segments_with_an_ink_chosen_state() {
        assert_eq!((SEG_FS, SEG_FS.size()), (Fs::Sm, 13.0));
        for p in [&LIGHT, &DARK] {
            assert_eq!(seg_colors(true, p), (p.ink, p.ink, p.ink_text));
            assert_eq!(seg_colors(false, p), (p.surface, p.line, p.text_2));
        }
        let src = include_str!("routines.rs");
        let form = src.split("fn FormFields(").nth(1).unwrap().split("\nfn FormLabel(").next().unwrap();
        for field in ["FormField::Project", "FormField::Trigger", "FormField::Computer"] {
            let arm = form.split(field).nth(1).unwrap().split("FormField::").next().unwrap();
            assert!(arm.contains("SegChoices("), "{field} uses the wrapped segments");
            assert!(!arm.contains("ScrollRow("), "{field} never scrolls sideways");
            assert!(!arm.contains("PickChip("), "{field} does not use the dropdown chip");
        }
    }

    /// The form's choice segments wrap in the toolkit's `FlowRow` (compose-rust#521, #673): each
    /// segment is measured at its own width, so no estimate packs the lines. The screen still
    /// hands the fields' width down for the two-column form (#493).
    #[test]
    fn fr_l25_form_segments_wrap_in_a_flow_row() {
        let _guard = crate::app::services::test_guard();
        assert_eq!(form_field_width(390.0, 0.0, FormLayout::Sheet), 350.0);
        assert_eq!(
            form_field_width(0.0, 0.0, FormLayout::Sheet),
            NARROW_SHEET_FIELD_W,
            "an unknown window takes the 390 sheet's width"
        );
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                let labels: Vec<String> = ["기본 프로젝트", "demo-project", "second-project", "ember"].iter().map(|s| s.to_string()).collect();
                SegChoices(&labels, |i| i == 3, |_| {});
            }))
        });
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let flow: Vec<u32> = batch
            .iter()
            .filter_map(|m| match m {
                Mutation::Create { node_id, widget: WidgetKind::FlowRow } => Some(*node_id),
                _ => None,
            })
            .collect();
        assert_eq!(flow.len(), 1, "one wrapping row");
        let segments = batch.iter().filter(|m| matches!(m, Mutation::Insert { parent_id, .. } if *parent_id == flow[0])).count();
        assert_eq!(segments, 4, "every option is a child of the wrapping row, in one group");
        let mods: Vec<String> = batch
            .iter()
            .filter_map(|m| match m {
                Mutation::SetModifier { modifier, .. } => Some(format!("{modifier:?}")),
                _ => None,
            })
            .collect();
        assert!(!mods.iter().any(|m| m.starts_with("Width(") && m != "Width(12.0)"), "a segment sends no width of its own: {mods:?}");
        assert_eq!(mods.iter().filter(|m| *m == "Width(12.0)").count(), 8, "12 at each side of each label");
        let all: String = batch.iter().map(|m| format!("{m:?}")).collect();
        assert!(all.contains("HorizontalSpacing") && all.contains("VerticalSpacing"), "8 between segments and between lines: {all}");
        // The screen works the width out before the sheet opens and hands it down.
        let src = include_str!("routines.rs");
        let fields = src.split("fn FormFields(").nth(1).unwrap().split("\nfn FormLabel(").next().unwrap();
        assert!(!fields.contains("current_window_size()"), "the fields never read the window inside the sheet");
        assert!(src.contains("let form_w_sheet = form_field_width(window.width_dp, panel_w, FormLayout::Sheet);"));
        assert!(src.contains("field_w: form_w_sheet, draft: &form_draft"), "the sheet gets the screen's width");
        let production = src.split("#[cfg(test)]").next().unwrap();
        for gone in [["fn seg", "_lines"].concat(), ["fn seg", "_width"].concat(), ["fn seg_line", "_room"].concat()] {
            assert!(!production.contains(&gone), "{gone}: the estimate is gone");
        }
    }

    #[test]
    fn fr_l25_form_fields_follow_the_mockup_order_with_one_model_picker() {
        assert_eq!(
            FORM_FIELDS,
            [
                FormField::Name,
                FormField::Project,
                FormField::Trigger,
                FormField::ScheduleDescription,
                FormField::Schedule,
                FormField::TimeZone,
                FormField::Model,
                FormField::Mode,
                FormField::Computer,
                FormField::Prompt,
            ]
        );
        // One picker for harness, model and effort: no separate harness field.
        assert_eq!(FORM_FIELDS.iter().filter(|f| **f == FormField::Model).count(), 1);
    }

    #[test]
    fn fr_l25_model_picker_lists_every_runnable_harness_but_one_for_a_server_routine() {
        let all = model_catalog();
        let free = model_choices(&all, &[Harness::ClaudeCode, Harness::Codex], Some(Harness::ClaudeCode), false);
        assert!(free.iter().any(|o| o.harness == Harness::ClaudeCode));
        assert!(free.iter().any(|o| o.harness == Harness::Codex));
        assert!(!free.iter().any(|o| o.harness == Harness::Gemini));
        let server = model_choices(&all, &[Harness::ClaudeCode, Harness::Codex], Some(Harness::Codex), true);
        assert!(!server.is_empty() && server.iter().all(|o| o.harness == Harness::Codex));
        // The current harness stays listed even when it cannot run now, so the picker shows it.
        let kept = model_choices(&all, &[], Some(Harness::Codex), false);
        assert!(kept.iter().all(|o| o.harness == Harness::Codex) && !kept.is_empty());
    }

    #[test]
    fn fr_l25_schedule_description_reads_the_cron_and_the_event() {
        let now = at(2026, 11, 6, 8, 0);
        let t = schedule_description(Trigger::Time, "0 9 * * *", "UTC", now);
        assert!(t.starts_with("매일 오전 9시 · 다음 실행"), "{t}");
        assert_eq!(schedule_description(Trigger::Time, "nope", "UTC", now), describe_cron("nope"));
        assert_eq!(
            schedule_description(Trigger::Event, "pull_request.opened", "UTC", now),
            "이벤트가 일어날 때 실행됩니다"
        );
    }

    #[test]
    fn fr_l25_event_title_wraps_and_a_time_stays_on_one_line() {
        assert_eq!(when_big_max_lines(Trigger::Time), 1);
        assert!(when_big_max_lines(Trigger::Event) > 1);
    }

    #[test]
    fn fr_l25_detail_layout_follows_the_panel_width() {
        let cases = [
            (1440.0, 722.0, DetailHeader::Inline, 3),
            (1024.0, 548.0, DetailHeader::Inline, 3),
            (768.0, 312.0, DetailHeader::Stacked, 1),
            (390.0, 358.0, DetailHeader::Icons, 1),
        ];
        for (w, panel, header, cols) in cases {
            let (content, compact) = content_at(w);
            let pw = detail_panel_width(w, content, compact);
            assert_eq!(pw, panel, "panel width at {w}");
            assert_eq!(detail_header_layout(pw, compact), header, "header at {w}");
            assert_eq!(detail_tile_columns(pw), cols, "tiles at {w}");
        }
    }

    /// The first 실행 기록 row shows without scrolling at 1440x900 and 390x844 (FR-L25, #494).
    /// The detail card's top is measured on the r3 captures of PR #721 (`running-1440-*.png`:
    /// 386; `done-390-*.png`: 84), since the dashboard above it is laid out by the toolkit. The
    /// prompt is given one line more than the sample prompt takes at each width, so the check
    /// errs on the safe side.
    #[test]
    fn fr_l25_first_run_row_is_visible_without_scrolling_at_1440_and_390() {
        // (window w, window h, card top, prompt lines, 컴퓨터 note lines, room kept at the bottom)
        let cases = [
            (1440.0, 900.0, 386.0, 2, 1, SP[6]),
            (390.0, 844.0, 84.0, 3, 2, compact_bottom_clearance()),
        ];
        for (w, h, top, prompt_lines, sub_lines, room) in cases {
            let (content, compact) = content_at(w);
            let pw = detail_panel_width(w, content, compact);
            let bottom = top + detail_first_run_bottom(pw, compact, prompt_lines, sub_lines);
            assert!(
                bottom <= h - room,
                "first run row ends at {bottom} dp at {w}x{h}, past {} dp",
                h - room
            );
        }
        // The pieces the sum is made of are the mockup's.
        assert_eq!(DETAIL_HEADER_H, 56.0, "`.rt-dh` min-height");
        assert_eq!(RUN_TILE_H, 56.0, "10 + 18 + 18 + 10");
        assert_eq!(detail_when_fs(false), Fs::Xl4);
        assert_eq!(detail_when_fs(true), Fs::Xl2, "28 px at 560 px and below");
    }

    #[test]
    fn fr_l25_detail_tiles_and_run_rows_are_padded_once() {
        let src = include_str!("routines.rs");
        let kv = src.split("fn KeyValue(").nth(1).unwrap().split("\n}\n").next().unwrap();
        let tile = src.split("fn RunTile(").nth(1).unwrap().split("\n}\n").next().unwrap();
        assert!(kv.contains("TileInset(move ||"), "KeyValue sits in an inset");
        assert!(!kv.contains(".padding("), "KeyValue adds no padding inside the inset's own");
        // The run tile is the mockup's `.runtile`: 10 padding on `surface-2`, not an inset (#848).
        assert!(tile.contains(".height(RUN_TILE_H)"));
        assert!(tile.contains(".padding(RUN_TILE_PAD)"));
        assert!(tile.contains(".background(paint(p.surface_2))"));
        assert!(!tile.contains("InsetPanel("));
    }

    #[test]
    fn fr_l25_detail_prompt_has_paragraph_width_at_every_size() {
        for w in [1440.0, 1024.0, 768.0, 390.0] {
            let (content, compact) = content_at(w);
            let pw = detail_panel_width(w, content, compact);
            let text = detail_prompt_width(pw, compact);
            assert!(text >= 200.0, "the prompt is {text} dp wide at {w}, not a 60 dp column");
        }
    }

    #[test]
    fn fr_l25_detail_inset_panel_fills_its_width() {
        let src = include_str!("components.rs");
        // `InsetPanel` hands its arguments to `InsetPanelSized`, which builds the panel (#886).
        // The panel and its column both take the width, so the prompt is not one word per line
        // (#492); the padding is the panel's own (compose-rust#982, #1201).
        let inset = src.split("pub fn InsetPanelSized(").nth(1).unwrap().split("\n}\n").next().unwrap();
        assert!(inset.contains("let mut m = Modifier::new().fill_max_width_if(fill_max_width);"));
        assert!(inset.contains("Column!(modifier = Modifier::new().fill_max_width_if(fill_max_width), content = content)"));
    }

    #[test]
    fn fr_l25_demo_run_button_reaches_the_simulation_only_in_the_demo() {
        let src = include_str!("routines.rs");
        let handler = src.split("let on_run_now = {").nth(1).unwrap().split("let on_save = {").next().unwrap();
        let demo = handler.find("demo_run_allowed(demo_active(), sample)").expect("gated on demo mode");
        let honest = handler.find("notice::post(RUN_NOTICE)").expect("the honest toast stays");
        assert!(demo < honest, "the demo branch comes first and the toast stays for no server");
    }

    // ---- form -------------------------------------------------------------------------------

    #[test]
    fn fr_l25_a_new_draft_starts_at_nine_with_the_composer_defaults() {
        let d = FormDraft::new("ember");
        assert_eq!(d.trigger, Trigger::Time);
        assert_eq!(d.cron, "0 9 * * *");
        assert_eq!(d.sel.project, "ember");
        assert_eq!(d.sel.option().unwrap(), default_option(Harness::ClaudeCode));
        assert_eq!(d.sel.mode().unwrap(), default_mode(Harness::ClaudeCode));
        assert_eq!(d.sel.computer, None);
    }

    #[test]
    fn fr_l25_validation_lists_what_blocks_saving_in_field_order() {
        let mut d = FormDraft::new("ember");
        assert_eq!(
            d.errors(),
            [FormError::NameEmpty, FormError::PromptEmpty],
        );
        d.name = "  ".into();
        assert!(d.errors().contains(&FormError::NameEmpty));
        d.name = "CI 요약".into();
        d.prompt = "실패를 요약합니다".into();
        assert!(d.errors().is_empty());

        d.cron = "0 25 * * *".into();
        assert_eq!(d.errors(), [FormError::ScheduleInvalid]);

        let mut e = d.with_trigger(Trigger::Event);
        assert_eq!(e.errors(), [FormError::EventEmpty]);
        e.cron = "PR이 열릴 때".into();
        assert_eq!(e.errors(), [FormError::EventInvalid]);
        e.cron = "DarkPyonix/darkpyonix-ember#develop".into();
        assert!(e.errors().is_empty());
        let back = e.with_trigger(Trigger::Time);
        assert_eq!(back.cron, "0 9 * * *");
        assert_eq!(back.with_trigger(Trigger::Time), back);
    }

    #[test]
    fn fr_l25_form_error_messages_are_polite() {
        for e in [
            FormError::NameEmpty,
            FormError::ScheduleInvalid,
            FormError::EventEmpty,
            FormError::EventInvalid,
            FormError::PromptEmpty,
        ] {
            assert!(e.message().ends_with("니다"), "{}", e.message());
        }
    }

    #[test]
    fn fr_l25_harness_change_moves_the_mode_like_the_composer() {
        let mut d = FormDraft::new("ember");
        d.sel = d.sel.with_mode(PermMode::Plan);
        assert_eq!(d.sel.mode().unwrap(), PermMode::Plan);
        d.sel = d.sel.with_harness(Harness::Codex);
        assert_eq!(d.sel.mode().unwrap(), default_mode(Harness::Codex));
    }

    #[test]
    fn fr_l25_draft_round_trips_a_routine_and_trims() {
        let mut d = FormDraft::new("ember");
        d.name = "  CI 요약 ".into();
        d.prompt = " 실패를 요약합니다\n".into();
        let r = d.into_routine("r1", true);
        assert_eq!((r.id.as_str(), r.name.as_str()), ("r1", "CI 요약"));
        assert_eq!(r.prompt, "실패를 요약합니다");
        assert!(r.enabled);
        let again = FormDraft::from_routine(&r);
        assert_eq!(again.name, "CI 요약");
        assert_eq!(again.sel, r.sel);
    }

    // ---- dashboard --------------------------------------------------------------------------

    #[test]
    fn fr_l25_success_percent_counts_ended_runs_only() {
        assert_eq!(success_percent(&[]), None);
        assert_eq!(success_percent(&[run(1, RunStatus::Running)]), None);
        let runs = [
            run(1, RunStatus::Done),
            run(2, RunStatus::Done),
            run(3, RunStatus::Done),
            run(4, RunStatus::Failed),
            run(5, RunStatus::Running),
        ];
        assert_eq!(success_percent(&runs), Some(75));
        let e = [
            entry(routine("1", "a", "p", "0 9 * * *"), runs.to_vec()),
            entry(
                routine("2", "b", "p", "0 9 * * *"),
                vec![run(6, RunStatus::Failed)],
            ),
        ];
        assert_eq!(overall_success(&e), Some(60));
        assert_eq!(overall_success(&[]), None);
    }

    #[test]
    fn fr_l25_kpis_of_an_empty_list_are_zero_and_honest() {
        let k = kpis(&[], at(2026, 10, 25, 12, 0), 0);
        assert_eq!(k[0].label, "켜진 루틴");
        assert_eq!(k[0].value, "0");
        assert_eq!(k[0].note.as_deref(), Some("전체 0"));
        assert_eq!(k[1].value, "0");
        assert_eq!(k[2].value, "0");
        assert_eq!(k[3].label, "다음 실행");
        assert_eq!(k[3].value, "없음");
        assert_eq!(k[3].note, None);
    }

    #[test]
    fn fr_l25_kpis_count_enabled_running_week_and_next() {
        let now = at(2026, 10, 25, 8, 0);
        let mut off = routine("2", "꺼진 것", "p", "0 7 * * *");
        off.enabled = false;
        let e = [
            entry(
                routine("1", "CI 요약", "p", "0 9 * * *"),
                vec![
                    run(now - 10, RunStatus::Running),
                    run(now - 1440, RunStatus::Failed),
                    run(now - 3 * 1440, RunStatus::Done),
                    run(now - 9 * 1440, RunStatus::Done),
                ],
            ),
            entry(off, vec![]),
        ];
        let k = kpis(&e, now, 0);
        assert_eq!(
            (k[0].value.as_str(), k[0].note.as_deref()),
            ("1", Some("전체 2"))
        );
        assert_eq!(k[1].value, "1");
        assert_eq!(k[2].value, "3");
        assert_eq!(k[2].note.as_deref(), Some("실패 1"));
        assert_eq!(k[3].value, "오늘 09:00");
        assert_eq!(k[3].note.as_deref(), Some("CI 요약"));
    }

    #[test]
    fn fr_l25_next_kpi_skips_disabled_and_event_routines() {
        let now = at(2026, 10, 25, 8, 0);
        let mut ev = routine("1", "이벤트", "p", "PR이 열릴 때");
        ev.trigger = Trigger::Event;
        let mut off = routine("2", "꺼짐", "p", "30 8 * * *");
        off.enabled = false;
        let later = routine("3", "저녁", "p", "0 18 * * *");
        let sooner = routine("4", "아침", "p", "15 8 * * *");
        let e = [ev, off, later, sooner].map(|r| entry(r, vec![]));
        let k = kpis(&e, now, 0);
        assert_eq!(k[3].value, "오늘 08:15");
        assert_eq!(k[3].note.as_deref(), Some("아침"));
    }

    #[test]
    fn fr_l25_weekday_bars_cover_seven_days_ending_today() {
        let now = at(2026, 10, 25, 12, 0);
        let e = [entry(
            routine("1", "a", "p", "0 9 * * *"),
            vec![
                run(now - 60, RunStatus::Done),
                run(now - 120, RunStatus::Failed),
                run(now - 1440, RunStatus::Done),
                run(now - 6 * 1440, RunStatus::Done),
                run(now - 7 * 1440, RunStatus::Done),
                run(now, RunStatus::Running),
            ],
        )];
        let bars = weekday_bars(&e, now, 0);
        let labels: Vec<&str> = bars.iter().map(|b| b.label).collect();
        assert_eq!(labels, ["월", "화", "수", "목", "금", "토", "일"]);
        assert!(bars[6].today && !bars[5].today);
        assert_eq!((bars[6].ok, bars[6].fail), (1, 1));
        assert_eq!((bars[5].ok, bars[5].fail), (1, 0));
        assert_eq!((bars[0].ok, bars[0].fail), (1, 0));
        let total: usize = bars.iter().map(|b| b.ok + b.fail).sum();
        assert_eq!(total, 4);
    }

    #[test]
    fn fr_l25_weekday_bars_follow_the_offset() {
        let run_at = at(2026, 10, 24, 23, 30);
        let now = at(2026, 10, 25, 12, 0);
        let e = [entry(
            routine("1", "a", "p", "0 9 * * *"),
            vec![run(run_at, RunStatus::Done)],
        )];
        let utc = weekday_bars(&e, now, 0);
        assert_eq!(utc[5].ok, 1);
        let kst = weekday_bars(&e, now + 540, 540);
        assert_eq!(kst[6].ok, 1);
    }

    // ---- store ------------------------------------------------------------------------------

    #[test]
    fn fr_l25_the_local_store_starts_empty_and_says_it_is_local() {
        let s = LocalStore::default();
        assert!(s.entries().is_empty());
        assert!(s.is_local());
    }

    #[test]
    fn fr_l25_save_creates_then_replaces_by_id() {
        let mut s = LocalStore::default();
        let id = s.next_id();
        s.save(routine(&id, "첫째", "ember", "0 9 * * *"));
        assert_eq!(s.entries().len(), 1);
        assert_ne!(s.next_id(), id);
        let mut edited = routine(&id, "고친 이름", "ember", "0 9 * * *");
        edited.enabled = false;
        s.save(edited);
        let e = s.entries();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].routine.name, "고친 이름");
        assert!(e[0].runs.is_empty());
    }

    #[test]
    fn fr_l25_toggle_and_run_now() {
        let mut s = LocalStore::default();
        let id = s.next_id();
        s.save(routine(&id, "a", "ember", "0 9 * * *"));
        assert_eq!(s.set_enabled(&id, false), Ok(()));
        assert!(!s.entries()[0].routine.enabled);
        assert_eq!(s.set_enabled("nope", true), Err(StoreError::NotFound));
        assert_eq!(s.run_now(&id), Err(StoreError::Unavailable));
        assert!(s.entries()[0].runs.is_empty());
    }

    // ---- server schedules -------------------------------------------------------------------

    #[test]
    fn fr_a8_names_come_from_the_first_line_of_the_prompt() {
        assert_eq!(name_from_prompt("  \n daily report \nmore"), "daily report");
        assert_eq!(name_from_prompt(""), "");
    }

    #[test]
    fn fr_a8_a_draft_becomes_the_create_and_patch_bodies() {
        let mut d = FormDraft::new("ember");
        d.name = " 아침 요약 ".into();
        d.prompt = " Summarise ".into();
        d.cron = " 30 8 * * 1 ".into();
        d.sel.computer = Some("c1".into());
        let body = new_schedule(&d, "/w/ember");
        assert_eq!(body.project, "ember");
        assert_eq!(body.prompt, "Summarise");
        let patch = schedule_patch(&d);
        assert_eq!(patch.prompt.as_deref(), Some("Summarise"));
    }

    // ---- sample entries ---------------------------------------------------------------------

    #[test]
    fn fr_l25_sample_entries_are_realistic_and_cover_all_projects() {
        let samples = sample_entries();
        assert!(samples.len() >= 7);
        for s in &samples {
            assert!(!s.routine.name.is_empty());
            assert!(!s.routine.prompt.is_empty());
        }
        let rate = overall_success(&samples);
        assert!(rate.is_some());
        let k = kpis(&samples, now_local(), LOCAL_OFFSET_MIN);
        assert_ne!(k[0].value, "0");
    }

    // ---- Host composable rendering tests ----------------------------------------------------

    #[test]
    fn fr_l25_host_wide_routines_screen_renders_dashboard_and_list() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let mut host = Host::new(|| Box::new(Recomposer::new(|| RoutinesScreenWith(sample_entries(), true))));
        let mut text: String = decode_batch(host.rebuild().expect("rebuild"))
            .expect("decode")
            .iter()
            .map(|m| format!("{m:?}"))
            .collect();
        let event = HostEvent::new(0, 0, EventPayload::WindowSizeChanged {
                width_dp: 1440.0,
                height_dp: 900.0,
                class: WindowSizeClass::Expanded,
                height_class: WindowHeightClass::Medium,
                safe_area_top: 0.0,
                safe_area_leading: 0.0,
                safe_area_trailing: 0.0,
                safe_area_bottom: 0.0,
            });
        let (bytes, _) = host.dispatch(event).expect("dispatch");
        text.extend(decode_batch(bytes).expect("decode").iter().map(|m| format!("{m:?}")));
        for want in [
            "루틴",
            "새 루틴",
            "켜진 루틴",
            "지금 실행 중",
            "이번 주 실행",
            "다음 실행",
            "성공률",
            "요일별 실행",
            "develop CI 실패 요약",
            "PR 열리면 리뷰",
            "실행 기록",
        ] {
            assert!(text.contains(want), "missing {want}");
        }
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l25_host_compact_swaps_list_and_detail_views() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let mut host = Host::new(|| Box::new(Recomposer::new(|| RoutinesScreenWith(sample_entries(), true))));
        let mut text: String = decode_batch(host.rebuild().expect("rebuild"))
            .expect("decode")
            .iter()
            .map(|m| format!("{m:?}"))
            .collect();
        let event = HostEvent::new(0, 0, EventPayload::WindowSizeChanged {
                width_dp: 390.0,
                height_dp: 844.0,
                class: WindowSizeClass::Compact,
                height_class: WindowHeightClass::Medium,
                safe_area_top: 0.0,
                safe_area_leading: 0.0,
                safe_area_trailing: 0.0,
                safe_area_bottom: 0.0,
            });
        let (bytes, _) = host.dispatch(event).expect("dispatch");
        text.extend(decode_batch(bytes).expect("decode").iter().map(|m| format!("{m:?}")));
        for want in ["루틴", "새 루틴", "develop CI 실패 요약"] {
            assert!(text.contains(want), "missing {want}");
        }
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l25_host_empty_routines_shows_guidance_and_offline_note() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let mut host = Host::new(|| Box::new(Recomposer::new(|| RoutinesScreenWith(vec![], false))));
        let text: String = decode_batch(host.rebuild().expect("rebuild"))
            .expect("decode")
            .iter()
            .map(|m| format!("{m:?}"))
            .collect();
        assert!(text.contains("아직 루틴이 없습니다"));
        assert!(text.contains(OFFLINE_NOTE));
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l25_list_rows_are_accessible_buttons_with_focus_role() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let mut host = Host::new(|| Box::new(Recomposer::new(|| RoutinesScreenWith(sample_entries(), true))));
        let mutations = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        // A control is a toolkit button or a painted box that takes the click itself
        // (compose-rust#429): both carry `OnClick`.
        let control_count = mutations
            .iter()
            .filter(|m| matches!(m, Mutation::SetProp { property: PropertyKind::OnClick, .. }))
            .count();
        assert!(control_count >= 10, "expected accessible controls in tree, found {control_count}");
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l25_list_pane_width_on_wide_is_400() {
        assert_eq!(list_pane_width(1440.0), 400.0);
        assert_eq!(list_pane_width(1280.0), 400.0);
        assert_eq!(list_pane_width(1200.0), 320.0);
        assert_eq!(list_pane_width(900.0), 300.0);
    }

    // ---- polite ending & no em-dash tests ---------------------------------------------------

    #[test]
    fn nfr_l4_routine_text_has_no_plain_da_endings() {
        let mut strings: Vec<String> = vec![
            OFFLINE_NOTE.into(),
            LOCAL_NOTE.into(),
            RUN_NOTICE.into(),
            NO_CWD_NOTICE.into(),
        ];
        strings.extend(Trigger::ALL.iter().map(|t| t.label().to_string()));
        for e in [
            FormError::NameEmpty,
            FormError::ScheduleInvalid,
            FormError::EventEmpty,
            FormError::EventInvalid,
            FormError::PromptEmpty,
        ] {
            strings.push(e.message().into());
        }
        for c in ["0 9 * * *", "0 9 * * 1-5", "*/15 * * * *", "5 4 * 6 *", "x"] {
            strings.push(describe_cron(c));
        }
        strings.push(last_run_text(&[], 0));
        for s in strings {
            assert!(
                !s.ends_with('다')
                    || s.ends_with("입니다")
                    || s.ends_with("합니다")
                    || s.ends_with("니다")
                    || s.ends_with("마다"),
                "{s}"
            );
        }
    }

    #[test]
    fn nfr_no_em_dash_in_routines_screen() {
        assert!(!include_str!("routines.rs").contains('\u{2014}'));
    }

    #[test]
    fn a_fixed_name_sits_on_the_painted_box_and_a_routine_name_on_a_matched_button() {
        // compose-rust#429, #431 (#673): the screen's overlay functions are gone. 편집, 지금 실행,
        // 새 루틴 and 세션 열기 are painted boxes that are the control; a row named by its
        // routine keeps `components::DataNamedOverlay`, which takes its box's bounds and no more.
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        fn composed(content: fn()) -> Vec<(u32, String, Vec<String>, Vec<String>)> {
            let mut host = Host::new(move || Box::new(Recomposer::new(content)));
            let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
            let mut nodes: Vec<(u32, String, Vec<String>, Vec<String>)> = Vec::new();
            for m in batch.iter() {
                match m {
                    Mutation::Create { node_id, widget } => nodes.push((*node_id, format!("{widget:?}"), Vec::new(), Vec::new())),
                    Mutation::SetModifier { node_id, modifier, .. } => {
                        if let Some(n) = nodes.iter_mut().find(|n| n.0 == *node_id) {
                            n.2.push(format!("{modifier:?}"));
                        }
                    }
                    Mutation::SetProp { node_id, property, value } => {
                        if let Some(n) = nodes.iter_mut().find(|n| n.0 == *node_id) {
                            n.3.push(format!("{property:?}={value:?}"));
                        }
                    }
                    _ => {}
                }
            }
            nodes
        }
        // (The glyph and the fill are not the header's pair, which a source check counts.)
        let nodes = composed(|| GlyphButton("편집", ICON_PLAY_SVG, true, || {}));
        assert!(!nodes.iter().any(|n| n.1 == "Button"), "no button over the pill");
        let pill = nodes.iter().find(|n| n.3.iter().any(|p| p == "AccessibleName=String(\"편집\")")).expect("the named pill");
        assert_eq!(pill.1, "Box");
        assert!(pill.3.iter().any(|p| p.starts_with("OnClick=")), "{:?}", pill.3);
        assert!(pill.2.iter().any(|m| m.starts_with("Semantics") && m.contains("Button")), "{:?}", pill.2);
        assert_eq!(pill.2.iter().filter(|m| m.starts_with("PressFeedback")).count(), 1, "{:?}", pill.2);
        assert!(pill.2.iter().any(|m| *m == format!("Height({H_CTL:?})")) && pill.2.iter().any(|m| m.starts_with("Background")), "{:?}", pill.2);

        let nodes = composed(|| FilterSegButton("ember", true, || {}));
        assert!(!nodes.iter().any(|n| n.1 == "Button"), "no clear button over a pill named from data");
        let seg = nodes.iter().find(|n| n.3.iter().any(|p| p == "AccessibleName=String(\"ember\")")).expect("the named filter pill");
        assert_eq!(seg.1, "Box");
        assert!(seg.3.iter().any(|p| p.starts_with("OnClick=")), "{:?}", seg.3);
        assert!(seg.2.iter().any(|m| m.starts_with("Semantics") && m.contains("Button")), "{:?}", seg.2);
        assert_eq!(seg.2.iter().filter(|m| m.starts_with("PressFeedback")).count(), 1, "{:?}", seg.2);

        let production = include_str!("routines.rs").split("#[cfg(test)]").next().unwrap().to_string();
        for gone in [["Focus", "Overlay("].concat(), ["Named", "Overlay("].concat(), ["Disabled", "Overlay("].concat(), ["DataNamed", "Overlay("].concat()] {
            assert!(!production.contains(&gone), "{gone} is gone");
        }
        assert!(production.contains("NamedDisabled(RUN_NOW_BUSY_LABEL, run_box"), "the busy square is named and disabled, with no click");
        compose_rust::window::reset_window_size();
    }

    fn extract_buttons<'a>(mutations: &'a [Mutation<'a>]) -> Vec<(u32, Option<&'a str>)> {
        use std::collections::{HashMap, HashSet};
        let mut buttons: HashMap<u32, Option<&'a str>> = HashMap::new();
        let mut created_boxes: HashSet<u32> = HashSet::new();
        for m in mutations {
            match m {
                Mutation::Create { node_id, widget: WidgetKind::Button } => {
                    buttons.insert(*node_id, None);
                }
                Mutation::Create { node_id, widget: WidgetKind::Box } => {
                    created_boxes.insert(*node_id);
                }
                _ => {}
            }
        }
        for m in mutations {
            if let Mutation::SetModifier { node_id, modifier, .. } = m
                && created_boxes.contains(node_id)
                && matches!(modifier, compose_rust::Modifier::Semantics { .. })
                && format!("{modifier:?}").contains("role: Button,")
            {
                buttons.entry(*node_id).or_insert(None);
            }
        }
        for m in mutations {
            match m {
                Mutation::SetProp {
                    node_id,
                    property: PropertyKind::Text | PropertyKind::AccessibleName,
                    value: PropertyValue::String(s),
                } => {
                    if let Some(slot) = buttons.get_mut(node_id) {
                        *slot = Some(s);
                    }
                }
                Mutation::SetText { node_id, text, .. } => {
                    if let Some(slot) = buttons.get_mut(node_id) {
                        *slot = Some(text);
                    }
                }
                _ => {}
            }
        }
        buttons.into_iter().collect()
    }

    fn check_no_empty_buttons(mutations: &[Mutation<'_>], context: &str) {
        let buttons = extract_buttons(mutations);
        for (node_id, text) in &buttons {
            let label = text.unwrap_or("");
            assert!(
                !label.trim().is_empty(),
                "Button node {node_id} has empty Text prop in {context}"
            );
        }
    }

    #[test]
    fn fr_l25_no_button_has_empty_text_at_wide_and_compact() {
        let _guard = crate::app::services::test_guard();
        for (w, h, class) in [
            (1440.0, 900.0, WindowSizeClass::Expanded),
            (390.0, 844.0, WindowSizeClass::Compact),
        ] {
            compose_rust::window::reset_window_size();
            let mut host = Host::new(|| Box::new(Recomposer::new(|| RoutinesScreenWith(sample_entries(), true))));
            let initial = host.rebuild().expect("rebuild");
            let first = decode_batch(initial).expect("decode");
            check_no_empty_buttons(&first, &format!("initial width {w}"));

            let event = HostEvent::new(0, 0, EventPayload::WindowSizeChanged {
                    width_dp: w,
                    height_dp: h,
                    class,
                    height_class: WindowHeightClass::Medium,
                    safe_area_top: 0.0,
                    safe_area_leading: 0.0,
                    safe_area_trailing: 0.0,
                    safe_area_bottom: 0.0,
                });
            let (bytes, _) = host.dispatch(event).expect("dispatch");
            let m = decode_batch(bytes).expect("decode");
            check_no_empty_buttons(&m, &format!("width {w}"));
        }

        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l25_routine_switch_thumb_has_the_mockup_shadow_and_no_ring() {
        let src = include_str!("routines.rs").split("mod tests").next().unwrap();
        let switch = src.split("fn RoutineSwitch(").nth(1).unwrap().split("pub fn routine_switch_name(").next().unwrap();
        assert!(switch.contains("thumb_elevation = super::agents::SWITCH_THUMB_ELEVATION"), "{switch}");
        assert!(switch.contains("track_border = (0.0, "), "{switch}");
    }

    #[test]
    fn fr_l25_routine_rows_and_switches_expose_routine_names() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let entries = sample_entries();
        let mut host = Host::new(|| Box::new(Recomposer::new(|| RoutinesScreenWith(sample_entries(), true))));
        let mutations = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let buttons = extract_buttons(&mutations);
        let button_labels: Vec<&str> = buttons.iter().filter_map(|(_, t)| *t).collect();
        let switches: Vec<u32> = mutations
            .iter()
            .filter_map(|m| match m {
                Mutation::Create { node_id, widget: WidgetKind::Switch } => Some(*node_id),
                _ => None,
            })
            .collect();
        let switch_names: Vec<&str> = mutations
            .iter()
            .filter_map(|m| match m {
                Mutation::SetProp { node_id, property: PropertyKind::AccessibleName, value: PropertyValue::String(s) }
                    if switches.contains(node_id) => Some(*s),
                _ => None,
            })
            .collect();

        for e in &entries {
            let name = &e.routine.name;
            let has_row_button = button_labels.iter().any(|lbl| *lbl == name);
            assert!(
                has_row_button,
                "expected routine row button with exact name '{name}', found labels: {button_labels:?}"
            );

            // compose-rust#426 (v0.0.7): the switch is the toolkit's, named "<routine> 루틴".
            let want = routine_switch_name(name);
            let has_switch = switch_names.iter().any(|n| *n == want);
            assert!(
                has_switch,
                "expected a Switch named '{want}', found switches: {switch_names:?}"
            );
        }
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l25_demo_routines_do_not_use_stale_remote_state() {
        assert!(!remote_schedule_allowed(true, true));
        assert!(!remote_schedule_allowed(true, false));
        assert!(remote_schedule_allowed(false, true));
        assert!(!remote_schedule_allowed(false, false));
    }

    #[test]
    fn fr_l25_demo_mode_uses_sample_entries_and_reset_clears_local_store() {
        assert!(should_use_sample_entries(Some("routines"), false));
        assert!(should_use_sample_entries(Some("routines"), true));
        assert!(should_use_sample_entries(None, true));
        assert!(should_use_sample_entries(Some("other"), true));
        assert!(!should_use_sample_entries(None, false));
        assert!(!should_use_sample_entries(Some("other"), false));

        let _guard = crate::app::services::test_guard();
        assert!(crate::app::services::test_services().demo.is_some());

        let prev_route = std::env::var("EMBER_CR_ROUTE").ok();
        unsafe {
            std::env::remove_var("EMBER_CR_ROUTE");
        }

        compose_rust::window::reset_window_size();
        let mut host = Host::new(|| Box::new(Recomposer::new(RoutinesScreen)));
        let initial = host.rebuild().expect("rebuild");
        let mutations = decode_batch(initial).expect("decode");

        let buttons = extract_buttons(&mutations);
        let button_labels: Vec<&str> = buttons.iter().filter_map(|(_, t)| *t).collect();
        let has_ci = button_labels.contains(&"develop CI 실패 요약")
            || mutations.iter().any(|m| match m {
                Mutation::SetProp {
                    property: PropertyKind::Text,
                    value: PropertyValue::String(s),
                    ..
                } => *s == "develop CI 실패 요약",
                Mutation::SetText { text, .. } => *text == "develop CI 실패 요약",
                _ => false,
            });
        assert!(
            has_ci,
            "expected demo routine 'develop CI 실패 요약' to be rendered, buttons: {button_labels:?}"
        );

        with_store(|s| {
            s.save(Routine {
                id: "test-rt-local".into(),
                name: "로컬 테스트 루틴".into(),
                trigger: Trigger::Time,
                cron: "0 0 * * *".into(),
                time_zone: Some("UTC".into()),
                prompt: "로컬 프롬프트".into(),
                enabled: true,
                sel: Selection::initial().into(),
                continue_session: None,
                });
        });
        assert!(with_store(|s| s.entries().iter().any(|e| e.routine.id == "test-rt-local")));
        clear_local_store();
        assert!(with_store(|s| s.entries().is_empty()));

        with_store(|s| {
            s.save(Routine {
                id: "test-rt-local-2".into(),
                name: "로컬 테스트 루틴 2".into(),
                trigger: Trigger::Time,
                cron: "0 0 * * *".into(),
                time_zone: Some("UTC".into()),
                prompt: "로컬 프롬프트 2".into(),
                enabled: true,
                sel: Selection::initial().into(),
                continue_session: None,
                });
        });
        assert!(with_store(|s| s.entries().iter().any(|e| e.routine.id == "test-rt-local-2")));
        crate::app::services::services().reset_demo();
        assert!(with_store(|s| s.entries().is_empty()));

        unsafe {
            if let Some(r) = prev_route {
                std::env::set_var("EMBER_CR_ROUTE", r);
            } else {
                std::env::remove_var("EMBER_CR_ROUTE");
            }
        }
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l25_kpi_labels_set_max_lines_one_against_narrow_column_wrapping() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let mut host = Host::new(|| Box::new(Recomposer::new(|| RoutinesScreenWith(sample_entries(), true))));
        let mutations = decode_batch(host.rebuild().expect("rebuild")).expect("decode");

        let kpi_labels = ["켜진 루틴", "지금 실행 중", "이번 주 실행", "다음 실행"];
        for label in kpi_labels {
            let node_ids: Vec<u32> = mutations
                .iter()
                .filter_map(|m| match m {
                    Mutation::SetProp {
                        node_id,
                        property: PropertyKind::Text,
                        value: PropertyValue::String(s),
                    } if *s == label => Some(*node_id),
                    _ => None,
                })
                .collect();

            assert!(
                !node_ids.is_empty(),
                "expected at least one node with Text '{label}'"
            );

            for node_id in node_ids {
                let has_max_lines_one = mutations.iter().any(|m| matches!(m,
                    Mutation::SetProp {
                        node_id: n,
                        property: PropertyKind::MaxLines,
                        value: PropertyValue::Integer(1),
                    } if *n == node_id));

                assert!(
                    has_max_lines_one,
                    "expected node {node_id} with Text '{label}' to have PropertyKind::MaxLines set to PropertyValue::Integer(1)"
                );
            }
        }
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_a8_host_edit_form_prefills_fields_and_saved_zone() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let mut target = sample_entries().remove(0).routine;
        target.time_zone = Some("Europe/Berlin".into());
        let initial = FormDraft::from_routine(&target);
        let draft = mutable_state_of(initial.clone());
        let computers = vec![("mac-mini".to_string(), "Mac mini".to_string())];
        let projects = vec!["ember".to_string(), "core".to_string()];

        let mut host = Host::new({
            let initial = initial.clone();
            move || {
                let initial = initial.clone();
                let draft = draft;
                let computers = computers.clone();
                let projects = projects.clone();
                Box::new(Recomposer::new(move || {
                    RoutineForm(
                        RoutineFormProps { initial: initial.clone(), editing: Some("rt1".to_string()), computers: &computers, projects: &projects, layout: FormLayout::Inline, field_w: form_field_width(1440.0, 742.0, FormLayout::Inline), draft: &draft },
                        |_| {},
                        || {},
                    );
                }))
            }
        });

        let mutations = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let text_fields: Vec<u32> = mutations
            .iter()
            .filter_map(|m| match m {
                Mutation::Create {
                    node_id,
                    widget: WidgetKind::TextField,
                } => Some(*node_id),
                _ => None,
            })
            .collect();
        assert_eq!(text_fields.len(), 4, "expected Name, Schedule, Time Zone, and Prompt TextFields");

        let field_texts: Vec<&str> = mutations
            .iter()
            .filter_map(|m| match m {
                Mutation::SetProp {
                    node_id,
                    property: PropertyKind::Text,
                    value: PropertyValue::String(s),
                } if text_fields.contains(node_id) => Some(*s),
                _ => None,
            })
            .collect();
        assert!(
            field_texts.contains(&target.name.as_str()),
            "expected Name TextField pre-filled with '{}', got {field_texts:?}",
            target.name
        );
        assert!(
            field_texts.contains(&target.cron.as_str()),
            "expected Schedule TextField pre-filled with '{}', got {field_texts:?}",
            target.cron
        );
        assert!(
            field_texts.contains(&target.prompt.as_str()),
            "expected Prompt TextField pre-filled with '{}', got {field_texts:?}",
            target.prompt
        );

        assert!(field_texts.contains(&"Europe/Berlin"), "{field_texts:?}");
        let any_disabled = mutations.iter().any(|m| matches!(m,
            Mutation::SetProp {
                node_id,
                property: PropertyKind::Enabled,
                value: PropertyValue::Bool(false),
            } if text_fields.contains(node_id)));
        assert!(!any_disabled, "none of the edit form text fields should be disabled");
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l25_host_open_session_button_resolves_demo_session_and_opens_conversation() {
        let _guard = crate::app::services::test_guard();
        let svc = crate::app::services::test_services();
        svc.reset_demo();
        compose_rust::window::reset_window_size();

        // The shown routine keeps only its newest run (session s9), so the detail has exactly one
        // 세션 열기: with all three (s9, s9, s6) the test took whichever a HashMap gave first and
        // opened demo-s6 in some runs.
        let entries = || {
            let mut all = sample_entries();
            all[0].runs.truncate(1);
            assert_eq!(all[0].runs[0].session.as_deref(), Some("s9"));
            all
        };
        let mut host = Host::new(move || Box::new(Recomposer::new(move || RoutinesScreenWith(entries(), true))));
        let mut texts: std::collections::HashMap<u32, String> = std::collections::HashMap::new();
        let mut clickables: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
        let mut scan = |batch: &[Mutation<'_>]| {
            for m in batch {
                match m {
                    Mutation::SetProp { node_id, property: PropertyKind::Text | PropertyKind::AccessibleName, value: PropertyValue::String(s) } => {
                        texts.insert(*node_id, s.to_string());
                    }
                    Mutation::SetProp { node_id, property: PropertyKind::OnClick, value: PropertyValue::Integer(h) } => {
                        clickables.insert(*node_id, *h as u64);
                    }
                    _ => {}
                }
            }
        };
        scan(&decode_batch(host.rebuild().expect("rebuild")).expect("decode"));
        let resize = HostEvent::new(0, 0, EventPayload::WindowSizeChanged {
                width_dp: 1440.0,
                height_dp: 900.0,
                class: WindowSizeClass::Expanded,
                height_class: WindowHeightClass::Medium,
                safe_area_top: 0.0,
                safe_area_leading: 0.0,
                safe_area_trailing: 0.0,
                safe_area_bottom: 0.0,
            });
        let (bytes, _) = host.dispatch(resize).expect("dispatch resize");
        scan(&decode_batch(bytes).expect("decode"));

        let open: Vec<u32> = texts
            .iter()
            .filter(|(id, t)| *t == "세션 열기" && clickables.contains_key(id))
            .map(|(id, _)| *id)
            .collect();
        assert_eq!(open.len(), 1, "one run, one 세션 열기");
        let open_btn = open[0];
        let handler_id = clickables[&open_btn];
        host.dispatch(HostEvent::new(open_btn, handler_id, EventPayload::Clicked))
        .expect("dispatch click on 세션 열기");

        assert_eq!(
            svc.ui.route.get(),
            crate::app::ui::Route::Conversation("demo-s9".to_string()),
            "clicking '세션 열기' on sample run 's9' in demo mode should open conversation 'demo-s9'"
        );
        let is_open = svc.client.read(|st| {
            st.session("demo-s9")
                .is_some_and(|v| v.open && st.transcript("demo-s9").is_some())
        });
        assert!(is_open, "opening 'demo-s9' must mark it open and load its demo transcript");
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l25_host_run_now_click_starts_running_state_and_posts_notice() {
        let _guard = crate::app::services::test_guard();
        let svc = crate::app::services::test_services();
        svc.reset_demo();
        compose_rust::window::reset_window_size();

        let mut host = Host::new(|| Box::new(Recomposer::new(|| RoutinesScreenWith(sample_entries(), true))));
        let mut texts: std::collections::HashMap<u32, String> = std::collections::HashMap::new();
        let mut clickables: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
        let mut scan = |batch: &[Mutation<'_>]| {
            for m in batch {
                match m {
                    Mutation::SetProp { node_id, property: PropertyKind::Text | PropertyKind::AccessibleName, value: PropertyValue::String(s) } => {
                        texts.insert(*node_id, s.to_string());
                    }
                    Mutation::SetProp { node_id, property: PropertyKind::OnClick, value: PropertyValue::Integer(h) } => {
                        clickables.insert(*node_id, *h as u64);
                    }
                    _ => {}
                }
            }
        };
        scan(&decode_batch(host.rebuild().expect("rebuild")).expect("decode"));
        let resize = HostEvent::new(0, 0, EventPayload::WindowSizeChanged {
                width_dp: 1440.0,
                height_dp: 900.0,
                class: WindowSizeClass::Expanded,
                height_class: WindowHeightClass::Medium,
                safe_area_top: 0.0,
                safe_area_leading: 0.0,
                safe_area_trailing: 0.0,
                safe_area_bottom: 0.0,
            });
        let (bytes, _) = host.dispatch(resize).expect("dispatch resize");
        scan(&decode_batch(bytes).expect("decode"));

        let run_btn = texts
            .iter()
            .find(|(id, t)| *t == "지금 실행" && clickables.contains_key(id))
            .map(|(id, _)| *id)
            .expect("expected clickable '지금 실행' button in detail header");
        let handler_id = clickables[&run_btn];
        let (after_click, _) = host
            .dispatch(HostEvent::new(run_btn, handler_id, EventPayload::Clicked))
            .expect("dispatch click on 지금 실행");
        let after_mutations = decode_batch(after_click).expect("decode after click");
        let after_text: String = after_mutations.iter().map(|m| format!("{m:?}")).collect();
        assert!(
            after_text.contains("실행 중") && after_text.contains(SAMPLE_FLAG),
            "clicking '지금 실행' must immediately render '실행 중' and '{SAMPLE_FLAG}' in the detail run history"
        );
        assert_eq!(
            svc.ui.notice.get().map(|(_, s)| s).as_deref(),
            Some(DEMO_RUN_STARTED),
            "clicking '지금 실행' must post DEMO_RUN_STARTED notice"
        );
        compose_rust::window::reset_window_size();
    }

    /// What a test has seen of the tree so far: text, click handler and enabled flag per node.
    #[derive(Default)]
    struct Seen {
        texts: std::collections::HashMap<u32, String>,
        clickables: std::collections::HashMap<u32, u64>,
        enabled: std::collections::HashMap<u32, bool>,
        /// Child to parent, so a removed node takes its whole subtree with it (a glyph button's
        /// label is a child of the removed box, #848).
        parents: std::collections::HashMap<u32, u32>,
    }

    impl Seen {
        fn scan(&mut self, batch: &[Mutation<'_>]) {
            for m in batch {
                match m {
                    // A painted control carries its name as `AccessibleName` (compose-rust#429).
                    Mutation::SetProp { node_id, property: PropertyKind::Text | PropertyKind::AccessibleName, value: PropertyValue::String(s) } => {
                        self.texts.insert(*node_id, s.to_string());
                    }
                    Mutation::SetModifier { node_id, modifier: compose_rust::Modifier::Semantics { state, .. }, .. } => {
                        if (*state >> compose_rust::schema::SEMANTICS_DISABLED_SHIFT) & 3 == 2 {
                            self.enabled.insert(*node_id, false);
                        }
                    }
                    Mutation::SetProp { node_id, property: PropertyKind::OnClick, value: PropertyValue::Integer(h) } => {
                        self.clickables.insert(*node_id, *h as u64);
                    }
                    Mutation::SetProp { node_id, property: PropertyKind::Enabled, value: PropertyValue::Bool(b) } => {
                        self.enabled.insert(*node_id, *b);
                    }
                    Mutation::Insert { parent_id, node_id, .. } | Mutation::Move { parent_id, node_id, .. } => {
                        self.parents.insert(*node_id, *parent_id);
                    }
                    Mutation::Remove { node_id } => {
                        let gone: Vec<u32> = self
                            .parents
                            .keys()
                            .copied()
                            .filter(|n| self.descends_from(*n, *node_id))
                            .chain(std::iter::once(*node_id))
                            .collect();
                        for n in gone {
                            self.texts.remove(&n);
                            self.clickables.remove(&n);
                            self.enabled.remove(&n);
                            self.parents.remove(&n);
                        }
                    }
                    _ => {}
                }
            }
        }

        fn descends_from(&self, mut node: u32, root: u32) -> bool {
            while let Some(&up) = self.parents.get(&node) {
                if up == root {
                    return true;
                }
                node = up;
            }
            false
        }
    }

    /// While the run it started is in progress, 지금 실행 is disabled and reads 실행 중, at the
    /// wide header and the phone's icon header alike (FR-L25, #494).
    #[test]
    fn fr_l25_run_now_is_disabled_while_its_run_is_in_progress() {
        for (w, h, class) in [(1440.0, 900.0, WindowSizeClass::Expanded), (390.0, 844.0, WindowSizeClass::Compact)] {
            let _guard = crate::app::services::test_guard();
            let svc = crate::app::services::test_services();
            svc.reset_demo();
            compose_rust::window::reset_window_size();

            let mut host = Host::new(|| Box::new(Recomposer::new(|| RoutinesScreenWith(sample_entries(), true))));
            let mut seen = Seen::default();
            seen.scan(&decode_batch(host.rebuild().expect("rebuild")).expect("decode"));
            let resize = HostEvent::new(0, 0, EventPayload::WindowSizeChanged {
                    width_dp: w,
                    height_dp: h,
                    class,
                    height_class: WindowHeightClass::Medium,
                    safe_area_top: 0.0,
                    safe_area_leading: 0.0,
                    safe_area_trailing: 0.0,
                    safe_area_bottom: 0.0,
                });
            let (bytes, _) = host.dispatch(resize).expect("dispatch resize");
            seen.scan(&decode_batch(bytes).expect("decode"));
            if class == WindowSizeClass::Compact {
                // The phone shows the list first and the detail only for a chosen routine (no
                // routine is chosen by default there), so open the first one as a user would:
                // its row is a button named by the routine.
                let name = sample_entries()[0].routine.name.clone();
                let row = seen
                    .texts
                    .iter()
                    .find(|(id, t)| **t == name && seen.clickables.contains_key(id))
                    .map(|(id, _)| *id)
                    .unwrap_or_else(|| panic!("a clickable row named {name}"));
                let (bytes, _) = host
                    .dispatch(HostEvent::new(row, seen.clickables[&row], EventPayload::Clicked))
                    .expect("dispatch click on the routine row");
                seen.scan(&decode_batch(bytes).expect("decode"));
            }

            let run_btn = seen.texts
                .iter()
                .find(|(id, t)| *t == "지금 실행" && seen.clickables.contains_key(id))
                .map(|(id, _)| *id)
                .unwrap_or_else(|| panic!("a clickable 지금 실행 at {w}"));
            assert_ne!(seen.enabled.get(&run_btn), Some(&false), "지금 실행 starts enabled at {w}");
            let (bytes, _) = host
                .dispatch(HostEvent::new(run_btn, seen.clickables[&run_btn], EventPayload::Clicked))
                .expect("dispatch click on 지금 실행");
            seen.scan(&decode_batch(bytes).expect("decode"));

            let live_run_now: Vec<u32> = seen.texts
                .iter()
                .filter(|(id, t)| *t == "지금 실행" && seen.enabled.get(id) != Some(&false))
                .map(|(id, _)| *id)
                .collect();
            assert!(live_run_now.is_empty(), "no enabled 지금 실행 while the run is in progress at {w}");
            assert!(
                seen.texts.iter().any(|(id, t)| t == RUN_NOW_BUSY_LABEL && seen.enabled.get(id) == Some(&false)),
                "a disabled {RUN_NOW_BUSY_LABEL} button stands in for it at {w}"
            );
            compose_rust::window::reset_window_size();
        }
    }

    #[test]
    fn fr_l25_remote_run_now_live_progress_and_error_rollback() {
        let _guard = crate::app::services::test_guard();
        let svc = crate::app::services::test_services();
        with_store(|s| *s = LocalStore::default());
        with_remote(|r| *r = Remote::default());

        let state = std::sync::Arc::new(std::sync::Mutex::new((
            None::<crate::core::wire::RunStatus>,
            false,
        )));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("local addr");
        let state_srv = std::sync::Arc::clone(&state);

        svc.rt.spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::from_std(listener).expect("tokio listener");
            while let Ok((mut stream, _)) = listener.accept().await {
                let state_req = std::sync::Arc::clone(&state_srv);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let (run_st, fail_run) = *state_req.lock().unwrap();
                    let status_str = match run_st {
                        Some(crate::core::wire::RunStatus::Completed) => "completed",
                        Some(crate::core::wire::RunStatus::Running) | None => "running",
                        _ => "failed",
                    };
                    let (code, body) = if first_line.starts_with("POST /api/schedules/sch-live/run") {
                        if fail_run {
                            ("500 Internal Server Error", r#"{"error":"runner down"}"#.to_string())
                        } else {
                            (
                                "200 OK",
                                format!(
                                    r#"{{"id":"run-1","schedule_id":"sch-live","scheduled_at":1700000000000,"started_at":1700000000000,"ended_at":null,"status":"{status_str}","session_id":"ses-live-1","error":null}}"#
                                ),
                            )
                        }
                    } else if first_line.starts_with("GET /api/schedules/sch-live/runs") {
                        let runs_json = match (fail_run, run_st) {
                            (true, _) | (_, None) => "[]".to_string(),
                            (false, Some(_)) => format!(
                                r#"[{{"id":"run-1","schedule_id":"sch-live","scheduled_at":1700000000000,"started_at":1700000000000,"ended_at":1700000005000,"status":"{status_str}","session_id":"ses-live-1","error":null}}]"#
                            ),
                        };
                        ("200 OK", runs_json)
                    } else if first_line.starts_with("GET /api/schedules") {
                        (
                            "200 OK",
                            r#"[{"id":"sch-live","project":"ember","agent":"claude-code","computer_id":null,"cwd":"/tmp","prompt":"CI 요약\n자세히","kind":{"type":"cron","expr":"0 9 * * *","tz":"UTC"},"target":{"type":"new","title":"CI 요약"},"catch_up":false,"paused":false,"next_run_at":1700003600000,"last_run_at":null,"created_at":1700000000000}]"#
                                .to_string(),
                        )
                    } else {
                        ("404 Not Found", r#"{"error":"not found"}"#.to_string())
                    };
                    let resp = format!(
                        "HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });

        let api = crate::core::api::Api::new(&format!("http://{addr}")).expect("api");

        // 1. Initial load from server populates REMOTE and entries_st with 0 runs.
        let initial_list = svc.rt.block_on(load_remote_from(&api)).expect("initial load");
        assert_eq!(initial_list.len(), 1);
        assert_eq!(initial_list[0].routine.id, "sch-live");
        assert!(initial_list[0].runs.is_empty());

        let entries_st = mutable_state_of(Vec::<Entry>::new());
        let online_st = mutable_state_of(false);
        apply_load(Ok(initial_list));
        sync_from_remote(&entries_st, &online_st);
        assert!(online_st.get());
        assert_eq!(entries_st.get().len(), 1);
        assert!(!has_running_remote_run(false, online_st.get(), &entries_st.get()));

        // 2. Error path first: if POST /api/schedules/{id}/run fails, the optimistic Running
        // placeholder is rolled back even if load_remote also fails.
        state.lock().unwrap().1 = true;
        begin_remote_run_now("sch-live", 100, &entries_st).expect("begin optimistic run");
        assert!(has_running_remote_run(false, online_st.get(), &entries_st.get()));
        let err_res = svc.rt.block_on(api.run_schedule("sch-live"));
        assert!(err_res.is_err());
        let err_list = svc.rt.block_on(load_remote_from(&api));
        let err_msg = finish_remote_run_now("sch-live", err_res, err_list, &entries_st, &online_st);
        assert!(
            err_msg.starts_with("서버가 요청을 처리하지 못했습니다:"),
            "unexpected error notice: {err_msg}"
        );
        assert!(
            entries_st.get()[0].runs.is_empty(),
            "optimistic Running placeholder must be rolled back when run_schedule fails"
        );
        assert!(!has_running_remote_run(false, online_st.get(), &entries_st.get()));

        // Also verify rollback when load_remote itself fails with a status error.
        begin_remote_run_now("sch-live", 101, &entries_st).expect("begin optimistic run 2");
        let err_res2 = svc.rt.block_on(api.run_schedule("sch-live"));
        let err_load = Err(crate::core::api::ApiError::Status {
            status: 500,
            message: "db locked".into(),
            code: None,
        });
        let _ = finish_remote_run_now("sch-live", err_res2, err_load, &entries_st, &online_st);
        assert!(
            entries_st.get()[0].runs.is_empty(),
            "optimistic placeholder must be rolled back even when load_remote fails"
        );

        // 3. Live progress path: Running -> polling -> Completed (완료).
        *state.lock().unwrap() = (Some(crate::core::wire::RunStatus::Running), false);
        begin_remote_run_now("sch-live", 102, &entries_st).expect("begin live run");
        assert_eq!(entries_st.get()[0].runs.len(), 1);
        assert_eq!(entries_st.get()[0].runs[0].status, RunStatus::Running);
        assert_eq!(entries_st.get()[0].runs[0].session, None);

        let ok_res = svc.rt.block_on(api.run_schedule("sch-live"));
        let list_running = svc.rt.block_on(load_remote_from(&api));
        let ok_msg = finish_remote_run_now("sch-live", ok_res, list_running, &entries_st, &online_st);
        assert_eq!(ok_msg, REMOTE_RUN_STARTED);
        assert_eq!(entries_st.get()[0].runs.len(), 1);
        assert_eq!(entries_st.get()[0].runs[0].status, RunStatus::Running);
        assert_eq!(
            entries_st.get()[0].runs[0].session.as_deref(),
            Some("ses-live-1")
        );
        assert!(
            has_running_remote_run(false, online_st.get(), &entries_st.get()),
            "while server run is Running, has_running_remote_run must stay true to keep polling"
        );

        // Server transitions run-1 to Completed; next poll syncs Done ("완료") and stops polling.
        state.lock().unwrap().0 = Some(crate::core::wire::RunStatus::Completed);
        let polled = svc.rt.block_on(load_remote_from(&api));
        apply_load(polled);
        sync_from_remote(&entries_st, &online_st);
        assert_eq!(entries_st.get()[0].runs.len(), 1);
        assert_eq!(entries_st.get()[0].runs[0].status, RunStatus::Done);
        assert_eq!(entries_st.get()[0].runs[0].status.label(), "완료");
        assert_eq!(
            entries_st.get()[0].runs[0].session.as_deref(),
            Some("ses-live-1")
        );
        assert!(
            !has_running_remote_run(false, online_st.get(), &entries_st.get()),
            "once server run is Completed, polling stops"
        );

        with_remote(|r| *r = Remote::default());
    }
}

/// Design review 2026-11-13 B5: the routine dashboard and detail against the mockup.
#[cfg(test)]
mod design_review_tests {
    use super::*;

    /// This file without this module, so a source check never finds its own literal.
    fn source() -> &'static str {
        let src = include_str!("routines.rs");
        &src[..src.find("mod design_review_tests {").unwrap()]
    }

    #[test]
    fn design_b5_kpi_numbers_are_28_400_and_the_rows_sit_together() {
        assert_eq!(ROUTINE_KPI_WEIGHT, Weight::Regular);
        assert_eq!(ROUTINE_KPI_ROW_GAP, 16.0);
        let src = source();
        assert_eq!(src.matches("Label(&kpi.value, Fs::Xl2, ROUTINE_KPI_WEIGHT, None, Some(1));").count(), 2);
        let dash = &src[src.find("let kpis_content = move || {").unwrap()..src.find("let hero_content = move || {").unwrap()];
        assert!(!dash.contains("weight(1.0)"), "the KPI rows are still spread over the card");
    }

    #[test]
    fn design_b5_detail_title_is_15_600() {
        assert_eq!(ROUTINE_DETAIL_TITLE, (Fs::Lg, Weight::Semibold));
    }

    /// Design review 2026-11-14 R1: both top cards 205 at 1440 and 173 at 390; the KPI card no
    /// longer takes a floor that made it taller than the chart card.
    #[test]
    fn design_r1_dashboard_cards_follow_the_chart_height() {
        assert_eq!(weekday_card_height(false) + 2.0 * PAD_CARD_V + 2.0, 205.0);
        assert_eq!(weekday_card_height(true) + 2.0 * PAD_CARD_V + 2.0, 173.0);
        assert!(source().contains("let card_h = weekday_card_height(compact);"));
        assert!(!source().contains(".max(174.0)"));
    }

    // ---- a node tree of what a composable sends, for the checks below ----------------------

    use compose_rust::protocol::{decode_batch, Mutation};
    use compose_rust::{Host, Recomposer};

    #[derive(Debug)]
    struct Node {
        id: u32,
        parent: Option<u32>,
        mods: Vec<String>,
        props: Vec<String>,
    }

    fn nodes_of(content: fn()) -> Vec<Node> {
        let mut host = Host::new(move || Box::new(Recomposer::new(content)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let mut nodes: Vec<Node> = Vec::new();
        for m in batch.iter() {
            match m {
                Mutation::Create { node_id, .. } => {
                    nodes.push(Node { id: *node_id, parent: None, mods: Vec::new(), props: Vec::new() })
                }
                Mutation::Insert { parent_id, node_id, .. } => {
                    if let Some(n) = nodes.iter_mut().find(|n| n.id == *node_id) {
                        n.parent = Some(*parent_id);
                    }
                }
                Mutation::SetModifier { node_id, modifier, .. } => {
                    if let Some(n) = nodes.iter_mut().find(|n| n.id == *node_id) {
                        n.mods.push(format!("{modifier:?}"));
                    }
                }
                Mutation::SetProp { node_id, property, value } => {
                    if let Some(n) = nodes.iter_mut().find(|n| n.id == *node_id) {
                        n.props.push(format!("{property:?}={value:?}"));
                    }
                }
                _ => {}
            }
        }
        nodes
    }

    fn children<'a>(nodes: &'a [Node], parent: &Node) -> Vec<&'a Node> {
        nodes.iter().filter(|n| n.parent == Some(parent.id)).collect()
    }

    fn has_mod(n: &Node, m: &str) -> bool {
        n.mods.iter().any(|x| x == m)
    }

    fn day(ok: usize, fail: usize) -> DayBar {
        DayBar { label: "월", ok, fail, today: false }
    }

    fn sample_weekday_bars() {
        let bars = [day(3, 1), day(0, 0), day(4, 0), day(0, 2), day(1, 1), day(2, 0), day(1, 0)];
        let (w, h, g) = weekday_chart_size(false);
        WeekdayBars(&bars, w, h, g);
    }

    /// Review r3 (#848): a day's bar is one pill clipped to its shape, orange on top of blue
    /// 2 dp apart, not two separately rounded pills drawn on a Canvas.
    #[test]
    fn design_r3_weekday_bars_are_joined_clipped_pills() {
        let _guard = crate::app::services::test_guard();
        let nodes = nodes_of(sample_weekday_bars);
        let p = ember_theme().palette;
        let orange = format!("{:?}", compose_rust::schema::Modifier::Background(paint(p.orange.strong)));
        let blue = format!("{:?}", compose_rust::schema::Modifier::Background(paint(p.blue.strong)));
        let bars: Vec<&Node> = nodes.iter().filter(|n| has_mod(n, "Clip(true)")).collect();
        assert_eq!(bars.len(), 6, "one clipped bar per day with runs: {bars:?}");
        let src = source();
        let chart = src.split("pub fn WeekdayBars(").nth(1).unwrap().split("\n}\n").next().unwrap();
        assert!(!chart.contains("round_rect"), "no separately rounded parts");
        assert!(chart.contains(".corner_radius(weekday_bar_radius(w, h))"));
        // The 3-ok-1-fail day: orange part, the 2 dp gap, then the blue part, in that order.
        let parts = children(&nodes, bars[0]);
        assert_eq!(parts.len(), 3, "{parts:?}");
        assert!(parts[0].mods.contains(&orange), "{:?}", parts[0]);
        assert!(has_mod(parts[1], "Height(2.0)"), "{:?}", parts[1]);
        assert!(parts[2].mods.contains(&blue), "{:?}", parts[2]);
        // The all-success day has only a blue part, the all-failed day only an orange one.
        let ok_only = children(&nodes, bars[1]);
        assert_eq!(ok_only.len(), 1);
        assert!(ok_only[0].mods.contains(&blue));
        let fail_only = children(&nodes, bars[2]);
        assert_eq!(fail_only.len(), 1);
        assert!(fail_only[0].mods.contains(&orange));
    }

    fn sample_run_tile() {
        let run = Run { at: 0, status: RunStatus::Done, session: Some("s9".into()) };
        RunTile(&run, 0, false, "claude-code", "ember");
    }

    /// Review r3 (#848): the run tile's second line names the session's member, as the
    /// mockup's `mname(session)`, not "세션" on every run.
    #[test]
    fn design_r3_run_tile_names_the_member() {
        let _guard = crate::app::services::test_guard();
        let svc = crate::app::services::test_services();
        svc.reset_demo();
        let want = run_member_name("s9").expect("the demo knows demo-s9");
        assert_ne!(want, crate::app::ui::routines::RUN_TILE_SESSION);
        let nodes = nodes_of(sample_run_tile);
        let text = |t: &str| format!("Text=String({t:?})");
        assert!(nodes.iter().any(|n| n.props.contains(&text(&want))), "the tile shows {want}");
        assert!(
            !nodes.iter().any(|n| n.props.contains(&text(crate::app::ui::routines::RUN_TILE_SESSION))),
            "no bare 세션 line when the member is known"
        );
        assert_eq!(run_member_name("no-such-session"), None);
    }

    fn sample_tile_row() {
        TileRow(|| {
            TileCell(|| KeyValue("프로젝트", "ember", ""));
            TileCell(|| KeyValue("컴퓨터 · 프로필", "이 서버", "프로필은 하네스를 따릅니다"));
        });
    }

    /// Review r3 (#848): the detail tiles of a row are equally high (the mockup's grid
    /// stretches them); at 390 프로젝트 stood shorter than 에이전트, 권한 모드 than 컴퓨터.
    #[test]
    fn design_r3_detail_tiles_in_a_row_are_equally_high() {
        let _guard = crate::app::services::test_guard();
        let nodes = nodes_of(sample_tile_row);
        let rows: Vec<&Node> = nodes.iter().filter(|n| n.props.iter().any(|p| p == "Collapsible=Bool(true)")).collect();
        assert_eq!(rows.len(), 1, "one equal-height row");
        let cells = children(&nodes, rows[0]);
        assert_eq!(cells.len(), 2);
        for cell in &cells {
            assert!(has_mod(cell, "Weight(1.0)") && has_mod(cell, "FillMaxHeight"), "{cell:?}");
            let inset = children(&nodes, cell);
            assert_eq!(inset.len(), 1);
            assert!(has_mod(inset[0], "FillMaxHeight"), "the inset fills the cell: {:?}", inset[0]);
        }
        let src = source();
        assert!(!src.contains("Column!(modifier = Modifier::new().weight(1.0), content = move || {\n                                    KeyValue("));

    }

    fn sample_sheet_form() {
        let ctx = FormCtx {
            field_w: NARROW_SHEET_FIELD_W,
            draft: remember(|| mutable_state_of(FormDraft::new("ember"))),
            tried: remember(|| mutable_state_of(false)),
            initial: FormDraft::new("ember"),
            editing: false,
            computers: Vec::new(),
            projects: vec!["ember".to_string(), "second-project".to_string()],
            layout: FormLayout::Sheet,
        };
        FormFields(&ctx);
    }

    /// #596 (3), (4): the 390 sheet pairs 프로젝트 and 트리거 in one row, as the mockup's 390
    /// form (`routines-edit-390-light`), instead of one field and wrapped chips per row.
    #[test]
    fn issue_596_phone_sheet_pairs_project_and_trigger() {
        let _guard = crate::app::services::test_guard();
        let nodes = nodes_of(sample_sheet_form);
        let parent_of = |id: Option<u32>| id.and_then(|id| nodes.iter().find(|n| n.id == id)).and_then(|n| n.parent);
        let label = |text: &str| -> Option<u32> {
            let want = format!("Text=String({text:?})");
            Some(nodes.iter().find(|n| n.props.contains(&want)).unwrap_or_else(|| panic!("no {text}")).id)
        };
        for (a, b) in [("프로젝트", "트리거"), ("일정 설명", "cron")] {
            let (la, lb) = (label(a), label(b));
            // Each field has a column of its own, and the two columns share one row.
            assert_ne!(parent_of(la), parent_of(lb), "{a} and {b} sit in their own columns");
            let (ra, rb) = (parent_of(parent_of(la)), parent_of(parent_of(lb)));
            assert!(ra.is_some(), "{a} has a row");
            assert_eq!(ra, rb, "{a} and {b} share a row");
        }
    }

    fn sample_routine_form_sheet() {
        let draft = remember(|| mutable_state_of(FormDraft::new("ember")));
        let projects = vec!["ember".to_string(), "second-project".to_string()];
        RoutineForm(
            RoutineFormProps { initial: FormDraft::new("ember"), editing: Some("rt1".to_string()), computers: &[], projects: &projects, layout: FormLayout::Sheet, field_w: NARROW_SHEET_FIELD_W, draft: &draft },
            |_| {},
            || {},
        );
    }

    /// #596 (2): at 390 dp, `RoutineForm` (`FormLayout::Sheet`) uses a plain `Column` inside the
    /// bottom `Sheet` (`sheet_wraps_content`) so the sheet wraps its content up to 85% of the
    /// window and scrolls taller content itself instead of clipping the form body to a 240 dp
    /// inner `ScrollColumn`.
    #[test]
    fn issue_596_phone_routine_sheet_body_wraps_content_and_does_not_clip_at_240() {
        let _guard = crate::app::services::test_guard();
        crate::app::ui::window_size::set_opened_for_test(Some((390.0, 844.0)));
        compose_rust::window::reset_window_size();
        let mut host = Host::new(|| Box::new(Recomposer::new(sample_routine_form_sheet)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let has_sheet = batch.iter().any(|m| {
            matches!(
                m,
                Mutation::Create {
                    widget: compose_rust::WidgetKind::Sheet,
                    ..
                }
            )
        });
        let has_scroll_col = batch.iter().any(|m| {
            matches!(
                m,
                Mutation::Create {
                    widget: compose_rust::WidgetKind::ScrollColumn,
                    ..
                }
            )
        });
        let has_height_240 = batch.iter().any(|m| {
            matches!(
                m,
                Mutation::SetModifier { modifier, .. } if format!("{modifier:?}") == "Height(240.0)"
            )
        });
        crate::app::ui::window_size::set_opened_for_test(None);
        compose_rust::window::reset_window_size();
        assert!(has_sheet, "at 390 dp RoutineForm renders in a bottom Sheet");
        assert!(
            !has_scroll_col,
            "at 390 dp RoutineForm body is a plain Column, not an inner ScrollColumn"
        );
        assert!(
            !has_height_240,
            "at 390 dp RoutineForm body is never clipped to Height(240.0)"
        );
        use compose_rust::protocol::PropertyValue;
        use compose_rust::schema::PropertyKind;
        let texts: Vec<String> = batch
            .iter()
            .filter_map(|m| match m {
                Mutation::SetProp {
                    property: PropertyKind::Text,
                    value: PropertyValue::String(s),
                    ..
                } => Some(s.to_string()),
                _ => None,
            })
            .collect();
        let cancel_count = texts.iter().filter(|t| t.as_str() == "취소").count();
        let save_count = texts.iter().filter(|t| t.as_str() == "저장").count();
        assert_eq!(cancel_count, 1, "one 취소 button in the header: {texts:?}");
        assert_eq!(save_count, 1, "one 저장 button in the header: {texts:?}");
    }

    /// #596 (6): every select of the routine form is named by its field label for assistive
    /// technology (`NamedSelect`, compose-rust#460 fixed in v0.0.7), not only by its value.
    #[test]
    fn issue_596_form_selects_are_named_by_their_label() {
        let src = source();
        let fields = src.split("fn FormFields(").nth(1).unwrap().split("\nfn FormLabel(").next().unwrap();
        for name in ["프로젝트", "트리거", "하네스 · 모델 · 추론 강도", "권한 모드"] {
            assert!(fields.contains(&format!("NamedSelect(\"{name}\", &")), "{name}");
        }
        assert!(!fields.contains("                Select(&") && !fields.contains("                    Select(&"), "no unnamed select");
    }

    /// R2: 편집 has a pencil and 지금 실행 a play glyph, 13/500, in every header layout.
    #[test]
    fn design_r2_detail_buttons_carry_glyphs() {
        let src = source();
        assert_eq!(src.matches("GlyphButton(\"편집\", ICON_EDIT_SVG, false,").count(), 2);
        assert_eq!(src.matches("GlyphButton(\"지금 실행\", ICON_PLAY_SVG, true,").count(), 1);
        assert!(!src.contains("AppButton(\"편집\""));
        assert!(!src.contains("AppButton(\"지금 실행\""));
        assert_eq!((GLYPH_BUTTON_FS, GLYPH_BUTTON_ICON, GLYPH_BUTTON_GAP, GLYPH_BUTTON_PAD), (Fs::Sm, 16.0, 8.0, 12.0));
        // The mockup's 편집 is about 74 wide (x 953..1027 in routines-list-default-1440-light).
        let w = glyph_button_width("편집");
        assert!((70.0..=80.0).contains(&w), "편집 is {w} wide");
        assert!(glyph_button_width("지금 실행") > w);
    }

    /// R3: the run history is a two-column tile grid, one column on a phone.
    #[test]
    fn design_r3_run_history_is_a_tile_grid() {
        assert_eq!(run_tile_columns(false), 2);
        assert_eq!(run_tile_columns(true), 1);
        assert_eq!(RUN_TILE_AVATAR, 30.0);
        assert_eq!(run_char_state(RunStatus::Done), CharState::Done);
        assert_eq!(run_char_state(RunStatus::Failed), CharState::Fail);
        assert_eq!(run_char_state(RunStatus::Running), CharState::Run);
        let src = source();
        let tile = src.split("fn RunTile(").nth(1).unwrap().split("\n}\n").next().unwrap();
        assert!(tile.contains("Character("));
        assert!(tile.contains("NamedClickable(OPEN_SESSION_LABEL"), "the tile itself is the control");
        assert!(!tile.contains("AppButton("), "no separate 세션 열기 button");
        assert!(src.contains("for pair in entry.runs.chunks(cols)"));
    }

    /// R4: the schedule line is 15/500 `text-2` with the cron in a mono chip.
    #[test]
    fn design_r4_schedule_line_has_a_mono_cron_chip() {
        assert_eq!(SCHED_FS, Fs::Lg);
        let src = source();
        assert!(src.contains("ScheduleLine(&sched_text, cron_chip.as_deref());"));
        let chip = src.split("fn CronChip(").nth(1).unwrap().split("\n}\n").next().unwrap();
        assert!(chip.contains("MonoLabel(cron, Fs::Xs, Weight::Regular, Some(paint(p.text_2)))"));
        assert!(chip.contains(".border(1.0, paint(p.line))"));
        assert!(!src.contains("format!(\"{routine_line} · {routine_cron}\")"));
    }

    /// R5: the 에이전트 tile shows the harness's character.
    #[test]
    fn design_r5_agent_tile_has_the_character() {
        let src = source();
        // Each call sits in a `TileCell` since the tiles in a row share one height (#848).
        assert_eq!(src.matches("TileCell(move || AgentKeyValue(harness_kind, &harness_label, &model_title, &agent_project));").count(), 2);
        let kv = src.split("fn AgentKeyValue(").nth(1).unwrap().split("\n}\n").next().unwrap();
        assert!(kv.contains("Character(agent, false, 20.0"));
    }

    /// R6, R7: the inline form is clipped to the detail column, pairs its fields in two columns
    /// with selects for 프로젝트 and 트리거, labels them 12 `text-2`, and has a close button.
    #[test]
    fn design_r6_r7_inline_form_stays_in_its_column() {
        let src = source();
        assert!(src.contains("Column!(modifier = Modifier::new().weight(1.0).clip(true), {\n                                    if let (true, Some((initial, editing))) = (inline_form"));
        assert!(src.contains("CloseButton(close_x);"));
        assert!(src.contains("let two = form_two_columns(ctx.layout, field_w);"));
        let label = src.split("fn FormLabel(").nth(1).unwrap().split("\n}\n").next().unwrap();
        assert!(label.contains("Label(text, Fs::Xs, Weight::Regular, Some(paint(p.text_2)), Some(1));"));
        // At 1440 the inline fields are wide enough for two columns.
        let wide = form_field_width(1440.0, 722.0, FormLayout::Inline);
        assert!(form_two_columns(FormLayout::Inline, wide));
    }
}
