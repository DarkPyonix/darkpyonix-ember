//! compose-rust Tools screen (FR-L38, #1181, INTENT D58; mockup `tools.html`, `tools.js`,
//! `toolacc.js`, `tools.css`, `toolacc.css`): the server's Tools section (`FR-S14`,
//! `GET /api/tools`) in three sections (연동, MCP 서버, CLI & Skill), each tool with its default and
//! its project, agent and session settings, and an access sheet that edits one scoped mode
//! (`PUT /api/tools/{kind}/{id}/access`). Only the owner edits; another member sees the sheet
//! read-only. A server CLI is marked as run on the server and relayed to the node terminal
//! (FR-X8).
//!
//! The same access is set from two more places (owner 2026-11-29): [`ScopeAccessList`] draws one
//! project's level in the project settings (도구 접근) and one session's level in the
//! conversation's 도구 접근 sheet ([`SessionToolsSheet`]); [`SessionToolsCard`] is the right
//! panel's summary that opens it.
//!
//! The GitHub card of `FR-L35` (states, numbers, CI strip, the CI rule row) moved here from the
//! Home dashboard's 연동 area: its code is the same, drawn on the GitHub row.
//!
//! The decisions are `ui::tools` (rows, sections, access rules, what a press sends) and
//! `ui::github_card` (the card); this file draws them.
//!
//! Capture hooks (debug and release alike, read once at mount): `EMBER_CR_ROUTE=tools` opens the
//! screen; `EMBER_CR_TOOLS_FILTER=int|mcp|cli` picks a kind; `EMBER_CR_TOOLS_SHEET=int:github`
//! (or `mcp:playwright`, `cli:gh`) opens that tool's access sheet; `EMBER_CR_TOOLS_READONLY=1`
//! shows what another member sees; `EMBER_CR_GITHUB=ok|warn|off` picks the GitHub card's sample;
//! `EMBER_CR_SESSION_TOOLS=1` opens the conversation's 도구 접근 sheet.

#![allow(non_snake_case)]

use compose_rust::runtime::{launched_effect, mutable_state_of, remember, remember_with_key, MutableState};
use compose_rust::ui::Modifier;
use compose_rust::Alignment;

use super::components::{
    AppButton, ButtonKind, Choice, ChoiceButton, EmberCard, EmberField, EmberSheetSized, FieldOptions, FilterChip, InsetPanel, Label, Pill,
    PillTone, SheetTitle, SHEET_WIDTH_DEFAULT,
};
use super::home::{Cols, Part, Tile};
use super::shell::{self, NavIcon};
use super::theme::*;
use crate::app::services::{run_shared, try_services};
use crate::app::ui::coexist::{shared_ui, SharedUi};
use crate::app::ui::github_card::{
    github_sample_from_env, sample_header, CiResult, GithubCard, GithubPill, GithubState, CI_RULE_LINK, CI_RULE_NOTE,
    CI_RULE_THEN, CI_RULE_WHEN, GITHUB_NAME,
};
use crate::app::ui::shell::NavMenu;
use crate::app::ui::tools::*;

/// The catalog as the screen holds it.
#[derive(Debug, Clone, PartialEq)]
pub enum Load {
    Loading,
    Ready(ToolsCatalog),
    Failed(String),
}

/// Demo mode (`crate::app::demo`): the only time the screen shows the sample catalog.
fn is_demo() -> bool {
    try_services().is_some_and(|s| s.demo.is_some())
}

/// Read `GET /api/tools` into `state`. Demo mode shows the demo's catalog.
fn load(state: MutableState<Load>, sample: bool) {
    if sample {
        state.set(Load::Ready(crate::app::demo::tools_catalog()));
        return;
    }
    let Some(s) = try_services() else {
        state.set(Load::Failed(LOAD_FAILED.to_string()));
        return;
    };
    run_shared(
        async move { s.client.api().tools().await.map_err(|e| e.to_string()) },
        move |r| {
            state.set(match r {
                Ok(c) => Load::Ready(c),
                Err(e) => Load::Failed(format!("{LOAD_FAILED}: {e}")),
            })
        },
    );
}

fn load_who(who: MutableState<Option<crate::core::api::Whoami>>) {
    let Some(s) = try_services().filter(|s| s.demo.is_none()) else {
        return;
    };
    run_shared(async move { s.whoami().await }, move |w| who.set(w));
}

/// Apply one edit to the held catalog at once, then send it. A failed call says so and reads the
/// list again, so the screen never keeps a mode the server refused. An owner refusal also opens
/// the owner claim again (`notice::post`).
fn send_edit(catalog: MutableState<Load>, error: MutableState<Option<String>>, target: SheetTarget, edit: ToolAccessEdit, sample: bool) {
    if let Load::Ready(mut c) = catalog.get_untracked() {
        apply_to(&mut c, &target, &edit);
        catalog.set(Load::Ready(c));
    }
    error.set(None);
    if sample {
        return;
    }
    let Some(s) = try_services() else {
        error.set(Some(SAVE_FAILED.to_string()));
        load(catalog, false);
        return;
    };
    run_shared(
        async move {
            s.client
                .api()
                .set_tool_access(target.kind, &target.id, &edit)
                .await
                .map_err(|e| (e.is_owner_required(), e.to_string()))
        },
        move |r| {
            if let Err((owner, text)) = r {
                if owner {
                    super::notice::post(text.clone());
                }
                error.set(Some(format!("{SAVE_FAILED}: {text}")));
                load(catalog, false);
            }
        },
    );
}

/// The projects, agent kinds and sessions the sheets list, from the client's state (archived
/// sessions left out).
pub fn directory() -> Directory {
    let Some(s) = try_services() else {
        return Directory::default();
    };
    let _ = s.ui.live.launcher.get();
    s.client.read(|st| {
        let mut d = Directory::default();
        for p in st.projects() {
            d.projects.push(p.name.clone());
            for id in &p.sessions {
                if let Some(v) = st.session(id) {
                    if v.record.archived {
                        continue;
                    }
                    d.sessions.push(member_of(v.record));
                }
            }
        }
        d.agents = agents_of(&d.sessions);
        d
    })
}

/// A session as the access model sees it: its id, a name to show, its project and agent kind.
pub fn member_of(r: &crate::core::wire::SessionRecord) -> Member {
    let name = if r.title.is_empty() { agent_name(&r.agent) } else { r.title.clone() };
    Member { id: r.id.clone(), name, project: r.project.clone(), agent: r.agent.clone() }
}

/// The catalog for a list outside the Tools screen (the project settings, the session sheet and
/// card): read once per mount, the demo's sample in demo mode.
pub fn remember_catalog(key: &str) -> MutableState<Load> {
    let sample = is_demo();
    // In demo mode the demo's catalog is there at once, so the list never shows 불러오는 중.
    let catalog = remember_with_key(key.to_string(), || {
        mutable_state_of(if sample { Load::Ready(crate::app::demo::tools_catalog()) } else { Load::Loading })
    });
    let c = catalog.clone();
    launched_effect(("tools-catalog", key.to_string()), move || async move {
        if !sample {
            load(c, false)
        }
    });
    catalog
}

/// Whether this app may edit tool access: the owner, as the editor settings decide.
pub fn may_edit() -> bool {
    let sample = is_demo();
    let who = remember(|| mutable_state_of(None::<crate::core::api::Whoami>));
    let w = who.clone();
    launched_effect(("tools-who",), move || async move { load_who(w) });
    let ui = shared_ui().clone();
    super::editor_settings::can_edit(sample, &ui.owner_claim.get().state, who.get().as_ref()) && !read_only_from_env()
}

/// 도구 (FR-L38): reads the catalog and who may edit, then draws [`ToolsScreenWith`].
pub fn ToolsScreen() {
    let ui = shared_ui().clone();
    let sample = is_demo();
    let catalog = remember_catalog("tools-screen");
    // The GitHub card is read at once when Tools mounts (`shell::choose` also asks when the menu
    // comes back to Tools, `SharedUi::set_menu`), FR-L35, #621.
    let _requested = remember(|| {
        if try_services().is_some() {
            crate::app::bridge::request_github_summary();
        }
        0u8
    });
    let editable = may_edit();
    ToolsScreenWith(&ui, catalog, directory(), editable, sample);
}

/// The screen for a held catalog, a directory and whether this app may edit.
pub fn ToolsScreenWith(ui: &SharedUi, catalog: MutableState<Load>, dir: Directory, editable: bool, sample: bool) {
    let p = ember_theme().palette;
    let window = crate::app::ui::window_size::current_window_size();
    let compact = window.is_compact() || window.width_dp <= 900.0;
    let pad = if compact { SP[3] } else { SP[6] };
    let filter = remember(|| mutable_state_of(filter_from_env()));
    let sheet = remember(|| mutable_state_of(initial_sheet()));
    let error = remember(|| mutable_state_of(None::<String>));
    let add = remember(|| mutable_state_of(false));
    let held = catalog.get();
    { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(modifier = Modifier::new().fill_max_width().fill_max_height(), {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[4], modifier = Modifier::new().fill_max_width().padding(pad), {
            // `.head`: 도구 and its line.
            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width(), {
                Label(TITLE, if compact { Fs::Xl2 } else { Fs::Xl3 }, PAGE_TITLE_WEIGHT, None, Some(1));
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(SP[0])) };
                Label(SUBTITLE, Fs::Sm, Weight::Regular, Some(paint(p.text_2)), None);
                if sample {
                    Label(&format!("데모 데이터입니다 {SAMPLE_MARK}"), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                }
            }) };
            if let Some(t) = error.get() {
                Label(&t, Fs::Sm, Weight::Regular, Some(paint(p.red.strong)), Some(3));
            }
            match &held {
                Load::Loading => Label(LOADING, Fs::Md, Weight::Regular, Some(paint(p.muted)), Some(1)),
                Load::Failed(t) => Label(t, Fs::Md, Weight::Regular, Some(paint(p.red.strong)), Some(3)),
                Load::Ready(c) => {
                    ServerCard(c);
                    FilterBar(c, filter.clone());
                    for section in sections(c, &dir, filter.get()) {
                        Section(ui, &section, &dir, window.width_dp, sheet.clone(), editable.then(|| add.clone()));
                    }
                    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                        NavIcon(super::shell::ICON_INFO_SVG, p.muted.to_argb(), 16.0);
                        Label(RULE_NOTE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                    }) };
                }
            }
        }) };
    }) };
    if add.get() && editable {
        RegisterSheet(catalog.clone(), error.clone(), add.clone(), sample);
    }
    if let (Load::Ready(c), Some(target)) = (&held, sheet.get()) {
        if let Some(entry) = c.of(target.kind).iter().find(|t| t.id == target.id) {
            AccessSheet(entry, &target, &dir, editable, sample, catalog.clone(), error.clone(), sheet.clone());
        }
    }
}

/// `.tl-server`: ember-server, where every agent CLI and every server CLI runs (FR-X8), with the
/// counts of connected integrations, usable MCP servers and server CLIs.
fn ServerCard(c: &ToolsCatalog) {
    let p = ember_theme().palette;
    let on = |v: &[ToolEntry]| v.iter().filter(|t| t.state.as_deref() == Some("on")).count();
    EmberCard(false, true, None, None, None, || {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
            Label("ember-server", Fs::Md, Weight::Semibold, None, Some(1));
            Label("모든 에이전트 CLI가 여기서 실행됩니다", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
            Label(SERVER_NOTE, Fs::Xs, Weight::Regular, Some(paint(p.text_2)), None);
            Label(
                &format!(
                    "연동 연결 {}/{} · MCP 사용 가능 {}/{} · CLI & Skill {}",
                    on(c.integrations.as_slice()),
                    c.integrations.len(),
                    on(c.mcp_servers.as_slice()),
                    c.mcp_servers.len(),
                    c.clis.len()
                ),
                Fs::Xs,
                Weight::Medium,
                None,
                Some(1),
            );
        }) };
    });
}

/// `.tl-filter`: 전체, 연동 N, MCP 서버 N, CLI & Skill N.
fn FilterBar(c: &ToolsCatalog, filter: MutableState<Filter>) {
    { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = SP[1], vertical_spacing = SP[1], modifier = Modifier::new().fill_max_width(), content = || {
        for (f, label) in filter_chips(c) {
            let fs = filter.clone();
            FilterChip(&label, filter.get() == f, move || fs.set(f));
        }
    }) };
}

/// One kind's section: its head, then its rows (integrations as cards, the GitHub card first and
/// wide; MCP servers and CLIs as rows of one card).
fn Section(ui: &SharedUi, s: &ToolSection, dir: &Directory, width_dp: f32, sheet: MutableState<Option<SheetTarget>>, add: Option<MutableState<bool>>) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
            Label(s.title, Fs::Lg, Weight::Semibold, None, Some(1));
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
            // The register button (mockup `data-tladd="cli"`), owner only.
            if let (ToolKind::Cli, Some(open)) = (s.kind, add.clone()) {
                AppButton(ADD_LABEL, None, ButtonKind::Default, true, true, false, move || open.set(true));
            }
        }) };
        Label(&s.hint, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
        if s.rows.is_empty() {
            Label(EMPTY_SECTION, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1));
        } else if s.kind == ToolKind::Integration {
            for r in s.rows.iter().filter(|r| r.github_card) {
                let sh = sheet.clone();
                GithubRow(ui, r, dir, sh);
            }
            // `.int-grid`: the other integrations, three across above 1279, two above 560.
            let cols = if width_dp > 1279.0 { 3 } else if width_dp > 560.0 { 2 } else { 1 };
            let cards: Vec<Part> = s
                .rows
                .iter()
                .filter(|r| !r.github_card)
                .map(|r| -> Part {
                    let sh = sheet.clone();
                    Box::new(move || Tile(|| ToolBody(r, dir, sh)))
                })
                .collect();
            Cols(cols, GAP_CARD, cards);
        } else {
            EmberCard(false, true, None, None, None, || {
                { use ::compose_rust::ui::Column; Column!(spacing = SP[3], modifier = Modifier::new().fill_max_width(), {
                    for (i, r) in s.rows.iter().enumerate() {
                        if i > 0 {
                            { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };
                        }
                        ToolBody(r, dir, sheet.clone());
                    }
                }) };
            });
        }
    }) };
}

fn mode_tone(m: ToolMode) -> PillTone {
    match m {
        ToolMode::Allow => PillTone::Green,
        ToolMode::Ask => PillTone::Orange,
        ToolMode::Deny => PillTone::Red,
    }
}

fn state_tone(t: StateTone) -> PillTone {
    match t {
        StateTone::Green => PillTone::Green,
        StateTone::Orange => PillTone::Orange,
        StateTone::Blue => PillTone::Blue,
        StateTone::Grey => PillTone::Grey,
    }
}

/// A tool's name, detail and state, then its access ([`AccessLine`]).
fn ToolBody(r: &ToolRow, dir: &Directory, sheet: MutableState<Option<SheetTarget>>) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
            { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, {
                Label(&r.name, Fs::Md, Weight::Semibold, None, Some(1));
                if let Some(k) = r.pill_kind {
                    Pill(k, PillTone::Grey, true);
                }
            }) };
            if let Some(d) = &r.detail {
                Label(d, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
            }
        }) };
        if let Some((text, tone)) = r.pill {
            Pill(text, state_tone(tone), true);
        }
    }) };
    if r.relayed {
        { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
            NavIcon(super::shell::ICON_INFO_SVG, p.blue.strong.to_argb(), 14.0);
            Label(RELAY_NOTE, Fs::Xs, Weight::Medium, Some(paint(p.blue.strong)), Some(1));
        }) };
    }
    AccessLine(r, dir, sheet);
}

/// The row's access (mockup `.tl-accrow`, `tlSum`): the default, each project, agent and session
/// setting as a pill, what applies to the known sessions, and the 접근 권한 button.
fn AccessLine(r: &ToolRow, dir: &Directory, sheet: MutableState<Option<SheetTarget>>) {
    let p = ember_theme().palette;
    let d = dir.with_access(&r.access);
    let sum = session_summary(&r.access, &d.sessions);
    { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = 6.0, vertical_spacing = 6.0, modifier = Modifier::new().fill_max_width(), content = || {
        Pill(&r.default_line, mode_tone(r.access.default), true);
        for (name, m) in &r.project_exceptions {
            Pill(&format!("{name} {}", mode_short(*m)), mode_tone(*m), true);
        }
        for (name, m) in &r.agent_exceptions {
            Pill(&format!("{AGENTS_HEAD} {name} {}", mode_short(*m)), mode_tone(*m), true);
        }
        for (name, m) in &r.session_exceptions {
            Pill(&format!("{SESSIONS_HEAD} {name} {}", mode_short(*m)), mode_tone(*m), true);
        }
    }) };
    { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
        let extra = if sum.exceptions > 0 { format!(" · 개별 {}", sum.exceptions) } else { String::new() };
        Label(&format!("세션 {}개 실제 적용 {}{extra}", d.sessions.len(), sum.line()), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
        let target = SheetTarget { kind: r.kind, id: r.id.clone() };
        let sh = sheet.clone();
        AppButton(ACCESS, None, ButtonKind::Default, true, true, false, move || sh.set(Some(target.clone())));
    }) };
}

// ---------------------------------------------------------------------------------------------
// The GitHub row: the FR-L35 card, moved from the Home dashboard's 연동 area (FR-L38)
// ---------------------------------------------------------------------------------------------

/// The card's state: the capture hook's sample, the demo's sample, or the live slot.
fn github_card_state() -> (Option<GithubState>, bool) {
    let hook_sample = github_sample_from_env();
    let demo = is_demo();
    let is_sample = demo || hook_sample.is_some();
    if is_sample {
        return (hook_sample.or_else(|| Some(crate::app::demo::github_state())), true);
    }
    let fetched = try_services().map(|s| s.ui.live.github.get());
    (fetched.and_then(|f| f.state().cloned()), false)
}

/// The GitHub integration: the wide card of `FR-L35` with the row's access under it.
fn GithubRow(ui: &SharedUi, r: &ToolRow, dir: &Directory, sheet: MutableState<Option<SheetTarget>>) {
    let (state, is_sample) = github_card_state();
    let card = GithubCard::from_state(state.as_ref());
    Tile(|| {
        GithubCardBody(ui, &card, is_sample);
        AccessLine(r, dir, sheet);
    });
}

/// The GitHub card (FR-L35, #498, #621), as it was on the Home dashboard: the card reads
/// `GET /api/integrations/github` through the live slot. Before the first answer, or when it
/// failed, it says 준비 중입니다; a null number reads 알 수 없음. In the demo the card shows a
/// fixed sample and its header carries (예시). No number is drawn that the server did not send.
pub fn GithubCardBody(ui: &SharedUi, card: &GithubCard, is_sample: bool) {
    let p = ember_theme().palette;
    let header_line = if is_sample { sample_header(&card.header_line) } else { card.header_line.clone() };
    let guidance = remember(|| mutable_state_of(false));
    { use ::compose_rust::ui::Row; Row!(spacing = 10.0, alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Box; Box!(alignment = Alignment::Center, modifier = Modifier::new().size(30.0, 30.0).border(1.0, paint(p.line)).corner_radius(CORNER_SM), content = || Label("G", Fs::Md, Weight::Semibold, None, Some(1))) };
        Label(GITHUB_NAME, Fs::Lg, Weight::Semibold, None, Some(1));
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
        let tone = match card.tone {
            GithubPill::Soon => PillTone::Grey,
            GithubPill::Off => PillTone::Grey,
            GithubPill::Warn => PillTone::Orange,
            GithubPill::On => PillTone::Green,
        };
        Pill(card.pill, tone, true);
    }) };
    Label(&header_line, Fs::Md, Weight::Regular, Some(paint(p.muted)), Some(1));
    if let Some(account) = &card.account {
        Label(account, Fs::Md, Weight::Regular, Some(paint(p.muted)), Some(1));
    }
    if let Some(note) = &card.note {
        Label(note, Fs::Md, Weight::Regular, Some(paint(p.muted)), Some(1));
    }
    if let Some(action) = &card.action {
        // Pressing only shows how to log in; Ember runs nothing and stores no token.
        let g = guidance.clone();
        AppButton(action.label, None, ButtonKind::Default, true, true, false, move || g.set(true));
        if guidance.get() {
            Label(&action.guidance, Fs::Md, Weight::Regular, None, None);
        }
    }
    for (label, value) in &card.kpis {
        { use ::compose_rust::ui::Row; Row!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
            Label(label, Fs::Md, Weight::Regular, Some(paint(p.muted)), Some(1));
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
            Label(value, Fs::Md, Weight::Regular, None, Some(1));
        }) };
    }
    for r in &card.repos {
        { use ::compose_rust::ui::Column; Column!(spacing = 4.0, modifier = Modifier::new().fill_max_width(), {
            { use ::compose_rust::ui::Row; Row!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
                Label(&r.name, Fs::Md, Weight::Medium, None, Some(1));
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                if r.error.is_none() {
                    Label(&format!("PR {} · 리뷰 {}", r.open_prs, r.review_requested), Fs::Md, Weight::Regular, Some(paint(p.muted)), Some(1));
                }
            }) };
            if let Some(e) = &r.error {
                Label(e, Fs::Md, Weight::Regular, Some(paint(p.red.strong)), None);
            } else if !r.ci.is_empty() {
                CiBar(&r.ci);
            }
        }) };
    }
    if let Some(more) = &card.more_repos {
        Label(more, Fs::Md, Weight::Regular, Some(paint(p.muted)), Some(1));
    }
    // The server sends no list of what the integration did, so none is drawn.
    Label(card.activity_empty, Fs::Md, Weight::Regular, Some(paint(p.muted)), None);
    CiRuleRow(ui);
}

/// `.int-rule`: CI 실패 -> 루틴, with the note and a link to 루틴 (FR-L23, #498, #759). This row
/// only opens the 루틴 screen; the server's CI watcher runs event routines only when connected to a
/// server (never in demo mode or while offline).
fn CiRuleRow(ui: &SharedUi) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width().background(paint(p.surface_2)).corner_radius(CORNER_SM).padding(SP[2]), {
            { use ::compose_rust::ui::Row; Row!(spacing = 6.0, alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                Label(CI_RULE_WHEN, Fs::Xs, Weight::Semibold, None, Some(1));
                Label("\u{2192}", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                Label(CI_RULE_THEN, Fs::Xs, Weight::Regular, None, Some(1));
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                let u = ui.clone();
                AppButton(CI_RULE_LINK, None, ButtonKind::Default, true, true, false, move || shell::choose(&u, NavMenu::Routines));
            }) };
            Label(CI_RULE_NOTE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
        }) };
}

/// Recent CI results of one repository: small cells, newest first (left).
fn CiBar(results: &[CiResult]) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Row; Row!(spacing = 2.0, {
        for r in results {
            let c = match r {
                CiResult::Success => p.green.strong,
                CiResult::Failure => p.red.strong,
                CiResult::Cancelled => p.grey.strong,
                CiResult::Pending => p.track,
            };
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().size(8.0, 14.0).background(paint(c)).corner_radius(2.0)) };
        }
    }) };
}

// ---------------------------------------------------------------------------------------------
// The access sheet (mockup `tlDraw`, `tlAccessBody`)
// ---------------------------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn AccessSheet(
    entry: &ToolEntry,
    target: &SheetTarget,
    dir: &Directory,
    editable: bool,
    sample: bool,
    catalog: MutableState<Load>,
    error: MutableState<Option<String>>,
    sheet: MutableState<Option<SheetTarget>>,
) {
    let p = ember_theme().palette;
    let project_filter = remember(|| mutable_state_of(None::<String>));
    let a = entry.access.clone();
    let d = dir.with_access(&a);
    let name = tool_name(entry);
    let close = {
        let sh = sheet.clone();
        move || sh.set(None)
    };
    let w = crate::app::ui::window_size::current_window_size();
    let chrome = super::components::SHEET_HEADER_CHROME_H;
    let body_h = super::components::sheet_body_max_height(w.width_dp, w.height_dp, false, chrome);
    let on_press = press_handler(catalog.clone(), error.clone(), target.clone(), editable, sample);
    let subtitle = sheet_subtitle(target.kind, entry);
    let title = SheetTitle { text: &name, subtitle: Some(&subtitle) };
    EmberSheetSized(title, true, SHEET_WIDTH_DEFAULT, false, close, None, || {
        { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(modifier = Modifier::new().fill_max_width().max_height(body_h), {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
                Label(entry_intro(target.kind, entry), Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                if shows_rec_skills(target.kind, entry) {
                    // A static notice: how the recommended-skill list is kept is not decided (#1242).
                    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                        Label(REC_SKILLS_HEAD, Fs::Md, Weight::Semibold, None, Some(1));
                        Pill(REC_SKILLS_PILL, PillTone::Orange, true);
                    }) };
                    Label(REC_SKILLS_NOTE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                }
                if !editable {
                    Label(READ_ONLY_NOTE, Fs::Sm, Weight::Medium, Some(paint(p.orange.strong)), Some(2));
                }
                if let Some(t) = error.get() {
                    Label(&t, Fs::Sm, Weight::Regular, Some(paint(p.red.strong)), Some(3));
                }
                // `.tl-meta`: each level's settings, and what applies to every session.
                InsetPanel(true, || {
                    let projects = level_line(d.projects.iter().map(|id| a.projects.get(id).copied()));
                    let agents = level_line(d.agents.iter().map(|g| a.agents.get(g).copied()));
                    let applied = session_summary(&a, &d.sessions).line();
                    Label(&format!("{PROJECTS_HEAD} {} · {projects}", d.projects.len()), Fs::Sm, Weight::Medium, None, Some(1));
                    Label(&format!("{AGENTS_HEAD} {} · {agents}", d.agents.len()), Fs::Sm, Weight::Medium, None, Some(1));
                    Label(&format!("{SESSIONS_HEAD} {} (실제 적용) · {applied}", d.sessions.len()), Fs::Sm, Weight::Medium, None, Some(1));
                });
                TriRow(DEFAULT_ROW, &default_tri(&a), None, editable, on_press.clone());
                Label(SHEET_RULE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                Label(PROJECTS_HEAD, Fs::Md, Weight::Semibold, None, Some(1));
                for pid in &d.projects {
                    TriRow(pid, &project_tri(&a, pid, &d), None, editable, on_press.clone());
                }
                Label(AGENTS_HEAD, Fs::Md, Weight::Semibold, None, Some(1));
                Label(AGENTS_HINT, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                for g in &d.agents {
                    TriRow(&agent_name(g), &agent_tri(&a, g, &d), None, editable, on_press.clone());
                }
                Label(SESSIONS_HEAD, Fs::Md, Weight::Semibold, None, Some(1));
                Label(SESSIONS_HINT, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                // `.tl-pf`: every session, or one project's.
                { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = SP[1], vertical_spacing = SP[1], modifier = Modifier::new().fill_max_width(), content = || {
                    let pf = project_filter.clone();
                    FilterChip(&format!("전체 {}", d.sessions.len()), project_filter.get().is_none(), move || pf.set(None));
                    for pid in &d.projects {
                        let n = d.sessions.iter().filter(|m| &m.project == pid).count();
                        if n == 0 {
                            continue;
                        }
                        let pf = project_filter.clone();
                        let id = pid.clone();
                        FilterChip(&format!("{pid} {n}"), project_filter.get().as_deref() == Some(pid.as_str()), move || pf.set(Some(id.clone())));
                    }
                }) };
                let chosen = project_filter.get();
                let shown = sessions_shown(&d, chosen.as_deref());
                if shown.is_empty() {
                    Label(NO_SESSIONS, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1));
                }
                for s in shown {
                    let label = if s.agent.is_empty() { s.name.clone() } else { format!("{} · {}", s.name, agent_name(&s.agent)) };
                    TriRow(&label, &session_tri(&a, s), Some(session_effective(&a, s)), editable, on_press.clone());
                }
            }) };
        }) };
    });
}

/// The register sheet (mockup `tlAddOpen`): a CLI / Skill switch, the fields of the chosen kind
/// and 등록, which sends `POST /api/tools/clis` and reads the list again.
fn RegisterSheet(catalog: MutableState<Load>, error: MutableState<Option<String>>, open: MutableState<bool>, sample: bool) {
    let p = ember_theme().palette;
    let skill = remember(|| mutable_state_of(false));
    let command = remember(|| mutable_state_of(String::new()));
    let path = remember(|| mutable_state_of(String::new()));
    let is_skill = skill.get();
    let close = {
        let o = open.clone();
        move || o.set(false)
    };
    let w = crate::app::ui::window_size::current_window_size();
    let body_h = super::components::sheet_body_max_height(w.width_dp, w.height_dp, false, super::components::SHEET_HEADER_CHROME_H);
    let title = SheetTitle { text: ADD_LABEL, subtitle: Some(ADD_SUBTITLE) };
    EmberSheetSized(title, true, SHEET_WIDTH_DEFAULT, false, close, None, || {
        { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(modifier = Modifier::new().fill_max_width().max_height(body_h), {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
                { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = SP[1], vertical_spacing = SP[1], modifier = Modifier::new().fill_max_width(), content = || {
                    let s = skill.clone();
                    FilterChip(PILL_CLI, !is_skill, move || s.set(false));
                    let s = skill.clone();
                    FilterChip(PILL_SKILL, is_skill, move || s.set(true));
                }) };
                if is_skill {
                    Label(FIELD_SKILL_DIR, Fs::Sm, Weight::Medium, None, Some(1));
                    let v = path.clone();
                    EmberField(FieldOptions {
                        fill_max_width: true,
                        placeholder: "~/.ember/skills/pr-review".to_string(),
                        on_value_change: Some(Box::new(move |t| v.set(t))),
                        ..Default::default()
                    });
                    Label(ADD_SKILL_INTRO, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                } else {
                    Label(FIELD_COMMAND, Fs::Sm, Weight::Medium, None, Some(1));
                    let v = command.clone();
                    EmberField(FieldOptions {
                        fill_max_width: true,
                        placeholder: "gh".to_string(),
                        on_value_change: Some(Box::new(move |t| v.set(t))),
                        ..Default::default()
                    });
                    Label(FIELD_PATH, Fs::Sm, Weight::Medium, None, Some(1));
                    let v = path.clone();
                    EmberField(FieldOptions {
                        fill_max_width: true,
                        placeholder: "/opt/homebrew/bin/gh".to_string(),
                        on_value_change: Some(Box::new(move |t| v.set(t))),
                        ..Default::default()
                    });
                    Label(ADD_CLI_INTRO, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                    Label(REC_SKILLS_HEAD, Fs::Md, Weight::Semibold, None, Some(1));
                    Pill(REC_SKILLS_PILL, PillTone::Orange, true);
                    Label(REC_SKILLS_NOTE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                }
                { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterEnd, modifier = Modifier::new().fill_max_width(), {
                    let o = open.clone();
                    AppButton(CANCEL, None, ButtonKind::Default, true, true, false, move || o.set(false));
                    let (o, c, e) = (open.clone(), catalog.clone(), error.clone());
                    let (cmd, pth) = (command.clone(), path.clone());
                    AppButton(REGISTER, None, ButtonKind::Primary, true, true, false, move || {
                        if let Some(body) = registration(is_skill, &cmd.get_untracked(), &pth.get_untracked()) {
                            register(c.clone(), e.clone(), body, sample);
                            o.set(false);
                        }
                    });
                }) };
            }) };
        }) };
    });
}

/// Send a registration, then read the list again. The demo adds the row to its sample list.
fn register(catalog: MutableState<Load>, error: MutableState<Option<String>>, body: crate::core::api::RegisterCli, sample: bool) {
    error.set(None);
    if sample {
        if let Load::Ready(mut c) = catalog.get_untracked() {
            c.clis.push(ToolEntry {
                id: body.id.clone(),
                name: body.name.clone(),
                detail: body.server_path.clone(),
                kind_detail: Some(body.kind_detail.to_string()),
                ..Default::default()
            });
            catalog.set(Load::Ready(c));
        }
        return;
    }
    let Some(s) = try_services() else {
        error.set(Some(REGISTER_FAILED.to_string()));
        return;
    };
    run_shared(
        async move { s.client.api().register_cli(&body).await.map_err(|e| (e.is_owner_required(), e.to_string())) },
        move |r| match r {
            Ok(()) => load(catalog, false),
            Err((owner, text)) => {
                if owner {
                    super::notice::post(text.clone());
                }
                error.set(Some(format!("{REGISTER_FAILED}: {text}")));
            }
        },
    );
}

/// One press on a control of `target`: what it sends, applied at once and sent (nothing in the
/// read-only view, on a locked row or for a mode looser than a session's cap).
fn press_handler(
    catalog: MutableState<Load>,
    error: MutableState<Option<String>>,
    target: SheetTarget,
    editable: bool,
    sample: bool,
) -> impl Fn(&Tri, ToolMode) + Clone + 'static {
    move |t: &Tri, m: ToolMode| {
        if let Some(edit) = press(editable, t, m) {
            send_edit(catalog.clone(), error.clone(), target.clone(), edit, sample);
        }
    }
}

/// The effective mode and its reason (mockup `tlEffChip`): `확인 · 에이전트에서 확인`.
fn EffChip(e: EffectiveMode) {
    Pill(&format!("{} · {}", mode_short(e.mode), why(e)), mode_tone(e.mode), true);
}

/// One row of a sheet or a list: a name, its caption, the three-way control (mockup `tlTri`) and,
/// for a session, the effective chip. The chosen button is the explicit mode; an unset row has
/// none chosen and its caption names what it follows. Pressing the chosen one again resets it. A
/// mode a session cannot use (looser than its project or agent) is disabled, and a session whose
/// project or agent denies the tool is disabled as a whole.
fn TriRow(name: &str, t: &Tri, effective: Option<EffectiveMode>, editable: bool, on_press: impl Fn(&Tri, ToolMode) + Clone + 'static) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(spacing = 4.0, modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                Label(name, Fs::Md, Weight::Medium, None, Some(1));
                Label(&t.caption, Fs::Xs, Weight::Regular, Some(paint(if t.locked { p.red.strong } else { p.muted })), Some(1));
            }) };
            for m in MODES {
                let tri = t.clone();
                let op = on_press.clone();
                let chosen = t.explicit == Some(m) || (t.locked && m == ToolMode::Deny);
                ChoiceButton(mode_short(m), Choice::Radio, chosen, true, editable && t.offers(m), move || op(&tri, m));
            }
        }) };
        if let Some(e) = effective {
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterEnd, modifier = Modifier::new().fill_max_width(), {
                EffChip(e);
            }) };
        }
    }) };
}

// ---------------------------------------------------------------------------------------------
// One project's or one session's list: the project settings' 도구 접근 and the session sheet
// (mockup `tlScopeList`, owner 2026-11-29)
// ---------------------------------------------------------------------------------------------

/// Every tool by kind with `scope`'s own control: the project's setting, or the session's setting
/// beside its effective mode and reason. A press applies at once (no 저장), as on the Tools
/// screen; 도구 화면에서 보기 opens the Tools screen at that tool's sheet.
pub fn ScopeAccessList(scope: &Scope, editable: bool) {
    let p = ember_theme().palette;
    let sample = is_demo();
    let key = match scope {
        Scope::Project(id) => format!("project:{id}"),
        Scope::Session(s) => format!("session:{}", s.id),
    };
    let catalog = remember_catalog(&key);
    let error = remember_with_key(key.clone(), || mutable_state_of(None::<String>));
    let dir = directory();
    { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
        Label(
            match scope {
                Scope::Project(_) => PROJECT_SCOPE_INTRO,
                Scope::Session(_) => SESSION_SCOPE_INTRO,
            },
            Fs::Xs,
            Weight::Regular,
            Some(paint(p.muted)),
            None,
        );
        if !editable {
            Label(READ_ONLY_NOTE, Fs::Sm, Weight::Medium, Some(paint(p.orange.strong)), Some(2));
        }
        if let Some(t) = error.get() {
            Label(&t, Fs::Sm, Weight::Regular, Some(paint(p.red.strong)), Some(3));
        }
        match catalog.get() {
            Load::Loading => Label(LOADING, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1)),
            Load::Failed(t) => Label(&t, Fs::Sm, Weight::Regular, Some(paint(p.red.strong)), Some(3)),
            Load::Ready(c) => {
                for (kind, rows) in scope_groups(&c, &dir, scope) {
                    Label(&format!("{} {}", kind_label(kind), rows.len()), Fs::Sm, Weight::Semibold, None, Some(1));
                    if rows.is_empty() {
                        Label(EMPTY_SECTION, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                    }
                    for r in rows {
                        let target = SheetTarget { kind, id: r.id.clone() };
                        let on_press = press_handler(catalog.clone(), error.clone(), target.clone(), editable, sample);
                        let shown = Tri { caption: r.caption.clone(), ..r.tri.clone() };
                        TriRow(&r.name, &shown, r.effective, editable, on_press);
                        let ui = shared_ui().clone();
                        AppButton(OPEN_IN_TOOLS, None, ButtonKind::Default, true, true, false, move || open_in_tools(&ui, &target));
                    }
                }
            }
        }
    }) };
}

/// The Tools screen's sheet for `target`, opened from a project or a session list.
fn open_in_tools(ui: &SharedUi, target: &SheetTarget) {
    let key = match target.kind {
        ToolKind::Integration => "int",
        ToolKind::McpServer => "mcp",
        ToolKind::Cli => "cli",
    };
    PENDING_SHEET.with(|p| *p.borrow_mut() = Some(format!("{key}:{}", target.id)));
    shell::choose(ui, NavMenu::Tools);
}

thread_local! {
    /// The sheet the Tools screen opens on its next mount (`도구 화면에서 보기`).
    static PENDING_SHEET: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// The sheet to open when the Tools screen mounts: one asked by a project or session list, else
/// the capture hook.
fn initial_sheet() -> Option<SheetTarget> {
    let pending = PENDING_SHEET.with(|p| p.borrow_mut().take());
    parse_sheet(pending.as_deref()).or_else(sheet_from_env)
}

/// The session a conversation shows, as the access model sees it.
pub fn session_member(session: &str) -> Option<Member> {
    let s = try_services()?;
    let _ = s.ui.live.launcher.get();
    s.client.read(|st| st.session(session).map(|v| member_of(v.record)))
}

/// The right panel's 도구 접근 card body (mockup `rpSec("tools")`): the session's effective
/// counts and whether it sets any tool itself, with 설정 opening [`SessionToolsSheet`].
pub fn SessionToolsCard(member: &Member, open: MutableState<bool>) {
    let p = ember_theme().palette;
    let catalog = remember_catalog(&format!("card:{}", member.id));
    let Load::Ready(c) = catalog.get() else {
        Label(LOADING, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
        return;
    };
    let counts = session_counts(&c, member);
    { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = 6.0, vertical_spacing = 6.0, modifier = Modifier::new().fill_max_width(), content = || {
        for m in MODES {
            Pill(&format!("{} {}", mode_short(m), counts.count(m)), mode_tone(m), true);
        }
    }) };
    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().weight(1.0), content = || {
            Label(&session_card_line(&counts), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
        }) };
        AppButton(SESSION_OPEN, None, ButtonKind::Default, true, true, false, move || open.set(true));
    }) };
}

/// The conversation's 도구 접근 sheet (mockup `taOpen`): this session's own level for every
/// tool, beside the effective mode and its reason.
pub fn SessionToolsSheet(member: &Member, open: MutableState<bool>) {
    let editable = may_edit();
    if !open.get() {
        return;
    }
    let title = format!("{} {SCOPE_TITLE}", member.name);
    let subtitle = format!("{} · {}", member.project, agent_name(&member.agent));
    let w = crate::app::ui::window_size::current_window_size();
    let body_h = super::components::sheet_body_max_height(w.width_dp, w.height_dp, false, super::components::SHEET_HEADER_CHROME_H);
    let close = move || open.set(false);
    EmberSheetSized(SheetTitle { text: title.as_str(), subtitle: Some(subtitle.as_str()) }, true, SHEET_WIDTH_DEFAULT, false, close, None, || {
        { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(modifier = Modifier::new().fill_max_width().max_height(body_h), {
            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width().padding(SP[4]), {
                ScopeAccessList(&Scope::Session(member.clone()), editable);
            }) };
        }) };
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use compose_rust::protocol::decode_batch;
    use compose_rust::runtime::Composable;
    use compose_rust::{Host, Recomposer};

    fn text_of(content: fn()) -> String {
        let mut host = Host::new(move || Box::new(Recomposer::new(content)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        batch.iter().map(|m| format!("{m:?}")).collect()
    }

    fn sample_dir() -> Directory {
        let sessions = vec![
            Member { id: "demo-s1".into(), name: "포트 설정 추가".into(), project: "demo-project".into(), agent: "claude-code".into() },
            Member { id: "demo-s4".into(), name: "릴리스 노트 초안".into(), project: "second-project".into(), agent: "claude-code".into() },
        ];
        Directory { projects: vec!["demo-project".into(), "second-project".into()], agents: agents_of(&sessions), sessions }
    }

    fn demo_s2() -> Member {
        Member { id: "demo-s2".into(), name: "README 정리".into(), project: "demo-project".into(), agent: "codex".into() }
    }

    #[Composable]
    fn tools_probe() {
        let ui = remember(|| SharedUi::new(crate::app::prefs::Prefs::default()));
        let c = remember(|| mutable_state_of(Load::Ready(crate::app::demo::tools_catalog())));
        ToolsScreenWith(&ui, c, sample_dir(), true, true);
    }

    #[test]
    fn fr_l38_tools_screen_lists_the_three_kinds_with_their_access() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let text = text_of(tools_probe);
        for want in ["도구", "연동", "MCP 서버", "CLI & Skill", "Playwright", "kubectl", "Slack", "기본값 요청 시 확인", "접근 권한", "demo-project 허용", RULE_NOTE] {
            assert!(text.contains(want), "{want}");
        }
        // Agent and session settings show on the rows (FR-S14's three levels).
        assert!(text.contains("에이전트 Codex 확인"), "slack's codex setting");
        assert!(text.contains("세션 릴리스 노트 초안 확인"), "github's demo-s4 setting, by name");
        // FR-X8: server CLIs run on the server, relayed to the node terminal.
        assert!(text.contains(SERVER_NOTE) && text.contains(RELAY_NOTE));
        // FR-S18: the same section holds skills, each marked as handed to the agent.
        assert!(text.contains("gh-pr") && text.contains("Skill") && text.contains("CLI 5개 · Skill 2개"));
        // The GitHub row carries the FR-L35 card, marked as a sample in the demo.
        assert!(text.contains(GITHUB_NAME));
        assert!(text.contains("(예시)"));
        assert!(text.contains(CI_RULE_WHEN));
    }

    #[Composable]
    fn github_ok() {
        let ui = remember(|| SharedUi::new(crate::app::prefs::Prefs::default()));
        let s = crate::app::ui::github_card::sample_github_state(crate::app::ui::github_card::GithubSampleKind::Ok);
        GithubCardBody(&ui, &GithubCard::from_state(Some(&s)), true);
    }

    #[Composable]
    fn github_warn() {
        let ui = remember(|| SharedUi::new(crate::app::prefs::Prefs::default()));
        let s = crate::app::ui::github_card::sample_github_state(crate::app::ui::github_card::GithubSampleKind::Warn);
        GithubCardBody(&ui, &GithubCard::from_state(Some(&s)), true);
    }

    #[Composable]
    fn github_off() {
        let ui = remember(|| SharedUi::new(crate::app::prefs::Prefs::default()));
        let s = crate::app::ui::github_card::sample_github_state(crate::app::ui::github_card::GithubSampleKind::Off);
        GithubCardBody(&ui, &GithubCard::from_state(Some(&s)), true);
    }

    #[Composable]
    fn github_none() {
        let ui = remember(|| SharedUi::new(crate::app::prefs::Prefs::default()));
        GithubCardBody(&ui, &GithubCard::from_state(None), false);
    }

    #[test]
    fn fr_l38_tools_screen_renders_the_github_card_states() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let ok = text_of(github_ok);
        assert!(ok.contains("연결됨") && ok.contains("GitHub 연결됨 (예시)") && ok.contains("demo/ember"), "{ok}");
        assert!(!ok.contains("방법 보기"));
        let warn = text_of(github_warn);
        assert!(warn.contains("재인증 필요") && warn.contains("방법 보기"), "{warn}");
        let off = text_of(github_off);
        assert!(off.contains("연결 안 됨") && off.contains("방법 보기") && off.contains("아직 정보가 없습니다"), "{off}");
        let none = text_of(github_none);
        assert!(none.contains("준비 중입니다") && none.contains("GitHub 연결 확인 전"), "{none}");
    }

    #[Composable]
    fn sheet_probe_read_only() {
        let c = remember(|| mutable_state_of(Load::Ready(crate::app::demo::tools_catalog())));
        let entry = crate::app::demo::tools_catalog().integrations[0].clone();
        let target = SheetTarget { kind: ToolKind::Integration, id: entry.id.clone() };
        let err = remember(|| mutable_state_of(None::<String>));
        let sheet = remember(|| mutable_state_of(Some(target.clone())));
        AccessSheet(&entry, &target, &sample_dir(), false, true, c, err, sheet);
    }

    #[test]
    fn fr_l38_access_sheet_is_read_only_for_non_owners() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let text = text_of(sheet_probe_read_only);
        assert!(text.contains(READ_ONLY_NOTE), "{text}");
        for want in [DEFAULT_ROW, DEFAULT_HINT, SHEET_RULE, PROJECTS_HEAD, AGENTS_HEAD, SESSIONS_HEAD, "demo-project", "Claude Code", "포트 설정 추가"] {
            assert!(text.contains(want), "{want}");
        }
    }

    #[Composable]
    fn project_list_probe() {
        ScopeAccessList(&Scope::Project("demo-project".into()), true);
    }

    #[test]
    fn fr_l38_project_settings_list_every_tool_with_the_projects_setting() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let text = text_of(project_list_probe);
        for want in [PROJECT_SCOPE_INTRO, "연동 6", "MCP 서버 4", "CLI & Skill 7", "GitHub", "kubectl", "허용 설정", "설정 안 함 · 기본값 차단", OPEN_IN_TOOLS] {
            assert!(text.contains(want), "{want}: {text}");
        }
    }

    #[Composable]
    fn session_list_probe() {
        ScopeAccessList(&Scope::Session(demo_s2()), true);
    }

    #[test]
    fn fr_l38_session_sheet_shows_its_setting_the_effective_mode_and_the_reason() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let text = text_of(session_list_probe);
        for want in [SESSION_SCOPE_INTRO, "Playwright", "프로젝트 허용 · Codex 미설정", "차단 · 세션 차단", "확인 · 에이전트에서 확인", "허용 · 프로젝트 허용"] {
            assert!(text.contains(want), "{want}: {text}");
        }
    }

    #[Composable]
    fn session_card_probe() {
        let open = remember(|| mutable_state_of(false));
        SessionToolsCard(&demo_s2(), open);
    }

    #[test]
    fn fr_l38_session_card_counts_what_applies_and_opens_the_sheet() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let text = text_of(session_card_probe);
        assert!(text.contains("이 세션에서 정한 도구 2개"), "{text}");
        assert!(text.contains(SESSION_OPEN));
    }

    #[test]
    fn fr_l38_open_in_tools_opens_that_tools_sheet() {
        PENDING_SHEET.with(|p| *p.borrow_mut() = Some("mcp:playwright".into()));
        assert_eq!(initial_sheet(), Some(SheetTarget { kind: ToolKind::McpServer, id: "playwright".into() }));
        // Taken once: the next mount follows the capture hook again.
        assert_eq!(PENDING_SHEET.with(|p| p.borrow().clone()), None);
    }

    #[test]
    fn fr_l38_tools_mount_requests_the_github_card_and_returning_to_tools_asks_again() {
        // Moved from Home (`fr_l35_home_requests_github_summary_on_mount_and_on_returning_to_home`):
        // the card is on the Tools screen now, so Tools asks for it on mount and on return.
        let _guard = crate::app::services::test_guard();
        let ui = shared_ui();
        ui.set_menu(NavMenu::Tools);
        let before = crate::app::bridge::github_request_count();
        let mut host = Host::new(|| Box::new(Recomposer::new(ToolsScreen)));
        host.rebuild().expect("first tools mount");
        let after_mount = crate::app::bridge::github_request_count();
        assert_eq!(after_mount, before + 1);

        // Staying on Tools and rebuilding does not re-request.
        host.rebuild().expect("still on tools");
        assert_eq!(crate::app::bridge::github_request_count(), after_mount);

        // Switching to another menu does not request; returning to Tools requests immediately,
        // and Home no longer asks.
        ui.set_menu(NavMenu::Home);
        assert_eq!(crate::app::bridge::github_request_count(), after_mount);
        ui.set_menu(NavMenu::Tools);
        assert_eq!(crate::app::bridge::github_request_count(), after_mount + 1);
        ui.set_menu(NavMenu::Home);
    }

    #[test]
    fn fr_l38_the_screen_draws_the_moved_card_code() {
        // The card's code moved from cr/home.rs unchanged in substance: the same pill tones, rows,
        // CI strip and rule row.
        let src = include_str!("tools.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap();
        for want in ["fn GithubCardBody(", "fn CiRuleRow(", "fn CiBar(", "GithubCard::from_state(", "sample_header(", "CiRuleRow(ui);"] {
            assert!(prod.contains(want), "{want}");
        }
    }
}
