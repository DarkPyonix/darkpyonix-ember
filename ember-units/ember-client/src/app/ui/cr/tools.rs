//! compose-rust Tools screen (FR-L38, #1181, INTENT D58; mockup `tools.html`, `tools.js`,
//! `tools.css`): the server's Tools section (`FR-S14`, `GET /api/tools`) in three sections
//! (연동, MCP 서버, 서버 CLI), each tool with its default and its project and agent exceptions,
//! and an access sheet that edits one scoped mode (`PUT /api/tools/{kind}/{id}/access`). Only the
//! owner edits; another member sees the sheet read-only.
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
//! shows what another member sees; `EMBER_CR_GITHUB=ok|warn|off` picks the GitHub card's sample.

#![allow(non_snake_case)]

use compose_rust::runtime::{launched_effect, mutable_state_of, remember, MutableState};
use compose_rust::ui::Modifier;
use compose_rust::Alignment;

use super::components::{
    AppButton, ButtonKind, Choice, ChoiceButton, EmberCard, EmberSheetSized, FilterChip, InsetPanel, Label, Pill,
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

fn is_demo() -> bool {
    try_services().is_none_or(|s| s.demo.is_some())
}

/// Read `GET /api/tools` into `state`. The demo and a capture show the mockup's sample.
fn load(state: MutableState<Load>, sample: bool) {
    if sample || try_services().is_none() {
        state.set(Load::Ready(crate::app::demo::tools_catalog()));
        return;
    }
    run_shared(
        async move { crate::app::services::services().client.api().tools().await.map_err(|e| e.to_string()) },
        move |r| {
            state.set(match r {
                Ok(c) => Load::Ready(c),
                Err(e) => Load::Failed(format!("{LOAD_FAILED}: {e}")),
            })
        },
    );
}

fn load_who(who: MutableState<Option<crate::core::api::Whoami>>) {
    if is_demo() {
        return;
    }
    run_shared(async move { crate::app::services::services().whoami().await }, move |w| who.set(w));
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
    if sample || try_services().is_none() {
        return;
    }
    run_shared(
        async move {
            crate::app::services::services()
                .client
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

/// The projects and members the sheet lists, from the client's state (archived members left
/// out). Without a client (a probe), the demo's two projects.
fn directory() -> Directory {
    let Some(s) = try_services() else {
        return Directory { projects: vec!["demo-project".into(), "second-project".into()], members: Vec::new() };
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
                    let name = if v.record.title.is_empty() { v.record.agent.clone() } else { v.record.title.clone() };
                    d.members.push(Member { id: v.record.id.clone(), name, project: v.record.project.clone() });
                }
            }
        }
        d
    })
}

/// 도구 (FR-L38): reads the catalog and who may edit, then draws [`ToolsScreenWith`].
pub fn ToolsScreen() {
    let ui = shared_ui().clone();
    let sample = is_demo();
    let catalog = remember(|| mutable_state_of(Load::Loading));
    let who = remember(|| mutable_state_of(None::<crate::core::api::Whoami>));
    let c = catalog.clone();
    launched_effect(("tools-catalog",), move || async move { load(c, sample) });
    let w = who.clone();
    launched_effect(("tools-who",), move || async move { load_who(w) });
    // The GitHub card is read at once when Tools mounts (`shell::choose` also asks when the menu
    // comes back to Tools, `SharedUi::set_menu`), FR-L35, #621.
    let _requested = remember(|| {
        if try_services().is_some() {
            crate::app::bridge::request_github_summary();
        }
        0u8
    });
    let owner = super::editor_settings::can_edit(sample, &ui.owner_claim.get().state, who.get().as_ref());
    let editable = owner && !read_only_from_env();
    ToolsScreenWith(&ui, catalog, directory(), editable, sample);
}

/// The screen for a held catalog, a directory and whether this app may edit.
pub fn ToolsScreenWith(ui: &SharedUi, catalog: MutableState<Load>, dir: Directory, editable: bool, sample: bool) {
    let p = ember_theme().palette;
    let window = crate::app::ui::window_size::current_window_size();
    let compact = window.is_compact() || window.width_dp <= 900.0;
    let pad = if compact { SP[3] } else { SP[6] };
    let filter = remember(|| mutable_state_of(filter_from_env()));
    let sheet = remember(|| mutable_state_of(sheet_from_env()));
    let error = remember(|| mutable_state_of(None::<String>));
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
                    FilterBar(c, filter.clone());
                    for section in sections(c, &dir, filter.get()) {
                        Section(ui, &section, &dir, window.width_dp, sheet.clone());
                    }
                    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                        NavIcon(super::shell::ICON_INFO_SVG, p.muted.to_argb(), 16.0);
                        Label(RULE_NOTE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                    }) };
                }
            }
        }) };
    }) };
    if let (Load::Ready(c), Some(target)) = (&held, sheet.get()) {
        if let Some(entry) = c.of(target.kind).iter().find(|t| t.id == target.id) {
            AccessSheet(entry, &target, &dir, editable, sample, catalog.clone(), error.clone(), sheet.clone());
        }
    }
}

/// `.tl-filter`: 전체, 연동 N, MCP 서버 N, 서버 CLI N.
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
fn Section(ui: &SharedUi, s: &ToolSection, dir: &Directory, width_dp: f32, sheet: MutableState<Option<SheetTarget>>) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
        Label(s.title, Fs::Lg, Weight::Semibold, None, Some(1));
        Label(s.hint, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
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
            Label(&r.name, Fs::Md, Weight::Semibold, None, Some(1));
            if let Some(d) = &r.detail {
                Label(d, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
            }
        }) };
        if let Some((text, tone)) = r.pill {
            Pill(text, state_tone(tone), true);
        }
    }) };
    AccessLine(r, dir, sheet);
}

/// The row's access (mockup `.tl-accrow`, `tlSum`): the default, each project exception and each
/// agent exception as a pill, the project counts, and the 접근 권한 button.
fn AccessLine(r: &ToolRow, dir: &Directory, sheet: MutableState<Option<SheetTarget>>) {
    let p = ember_theme().palette;
    let d = dir.with_access(&r.access);
    let sum = project_summary(&r.access, &d.projects);
    { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = 6.0, vertical_spacing = 6.0, modifier = Modifier::new().fill_max_width(), content = || {
        Pill(&r.default_line, mode_tone(r.access.default), true);
        for (name, m) in &r.project_exceptions {
            Pill(&format!("{name} {}", mode_short(*m)), mode_tone(*m), true);
        }
        for (name, m) in &r.agent_exceptions {
            Pill(&format!("팀원 {name} {}", mode_short(*m)), mode_tone(*m), true);
        }
    }) };
    { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
        Label(&format!("프로젝트 {}", sum.line()), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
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
    let name = if entry.name.is_empty() { entry.id.clone() } else { entry.name.clone() };
    let close = {
        let sh = sheet.clone();
        move || sh.set(None)
    };
    let w = crate::app::ui::window_size::current_window_size();
    let chrome = super::components::SHEET_HEADER_CHROME_H;
    let body_h = super::components::sheet_body_max_height(w.width_dp, w.height_dp, false, chrome);
    // One press: what it sends, applied at once and sent (nothing in the read-only view).
    let on_press = {
        let (catalog, error, target) = (catalog.clone(), error.clone(), target.clone());
        move |t: &Tri, m: ToolMode| {
            if let Some(edit) = press(editable, t, m) {
                send_edit(catalog.clone(), error.clone(), target.clone(), edit, sample);
            }
        }
    };
    let title = SheetTitle { text: &name, subtitle: Some(kind_label(target.kind)) };
    EmberSheetSized(title, true, SHEET_WIDTH_DEFAULT, false, close, None, || {
        { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(modifier = Modifier::new().fill_max_width().max_height(body_h), {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
                Label(kind_intro(target.kind), Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                if !editable {
                    Label(READ_ONLY_NOTE, Fs::Sm, Weight::Medium, Some(paint(p.orange.strong)), Some(2));
                }
                if let Some(t) = error.get() {
                    Label(&t, Fs::Sm, Weight::Regular, Some(paint(p.red.strong)), Some(3));
                }
                // `.tl-meta`: the projects' modes and the modes that apply to every member.
                InsetPanel(true, || {
                    Label(&format!("프로젝트 {}", project_summary(&a, &d.projects).line()), Fs::Sm, Weight::Medium, None, Some(1));
                    Label(&format!("팀원 (실제 적용) {}", member_summary(&a, &d.members).line()), Fs::Sm, Weight::Medium, None, Some(1));
                });
                TriRow(DEFAULT_ROW, DEFAULT_HINT, &default_tri(&a), editable, on_press.clone());
                Label(PROJECTS_HEAD, Fs::Md, Weight::Semibold, None, Some(1));
                for pid in &d.projects {
                    let t = project_tri(&a, pid);
                    TriRow(pid, &tri_caption(&t), &t, editable, on_press.clone());
                }
                Label(AGENTS_HEAD, Fs::Md, Weight::Semibold, None, Some(1));
                Label(AGENTS_HINT, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                // `.tl-pf`: every member, or one project's.
                { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = SP[1], vertical_spacing = SP[1], modifier = Modifier::new().fill_max_width(), content = || {
                    let pf = project_filter.clone();
                    FilterChip(&format!("전체 {}", d.members.len()), project_filter.get().is_none(), move || pf.set(None));
                    for pid in &d.projects {
                        let n = d.members.iter().filter(|m| &m.project == pid).count();
                        if n == 0 {
                            continue;
                        }
                        let pf = project_filter.clone();
                        let id = pid.clone();
                        FilterChip(&format!("{pid} {n}"), project_filter.get().as_deref() == Some(pid.as_str()), move || pf.set(Some(id.clone())));
                    }
                }) };
                let chosen = project_filter.get();
                let shown = members_shown(&d, chosen.as_deref());
                if shown.is_empty() {
                    Label(NO_MEMBERS, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1));
                }
                for member in shown {
                    let t = agent_tri(&a, member);
                    TriRow(&member.name, &tri_caption(&t), &t, editable, on_press.clone());
                }
            }) };
        }) };
    });
}

/// One row of the sheet: a name, its caption, and the three-way control (mockup `tlTri`). The
/// chosen button is the explicit mode; a row that follows the level above has none chosen and
/// its caption names the mode that applies. Pressing the chosen one again resets it.
fn TriRow(name: &str, caption: &str, t: &Tri, editable: bool, on_press: impl Fn(&Tri, ToolMode) + Clone + 'static) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
            Label(name, Fs::Md, Weight::Medium, None, Some(1));
            Label(caption, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
        }) };
        for m in MODES {
            let tri = t.clone();
            let op = on_press.clone();
            ChoiceButton(mode_short(m), Choice::Radio, t.explicit == Some(m), true, editable && !t.locked, move || op(&tri, m));
        }
    }) };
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
        Directory {
            projects: vec!["demo-project".into(), "second-project".into()],
            members: vec![
                Member { id: "demo-s1".into(), name: "포트 설정 추가".into(), project: "demo-project".into() },
                Member { id: "demo-s4".into(), name: "릴리스 노트 초안".into(), project: "second-project".into() },
            ],
        }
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
        for want in ["도구", "연동", "MCP 서버", "서버 CLI", "Playwright", "kubectl", "Slack", "기본값 요청 시 확인", "접근 권한", "demo-project 허용", RULE_NOTE] {
            assert!(text.contains(want), "{want}");
        }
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
        for want in [DEFAULT_ROW, PROJECTS_HEAD, AGENTS_HEAD, "demo-project", "포트 설정 추가"] {
            assert!(text.contains(want), "{want}");
        }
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
