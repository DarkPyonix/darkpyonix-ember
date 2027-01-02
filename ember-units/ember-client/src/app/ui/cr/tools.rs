//! compose-rust Tools screen (FR-L38, #1181, INTENT D58; mockup `tools.html`, `tools.js`,
//! `toolacc.js`, `tools.css`, `toolacc.css`): the server's Tools section (`FR-S14`,
//! `GET /api/tools`) in three sections (연동 as the card grid, MCP 서버 and CLI & Skill as list
//! rows), each tool with what applies to the known sessions and how many agent and session
//! settings it holds (`허용 N`, `확인 N`, `차단 N`, `개별 N`), and an access sheet that edits one
//! scoped mode (`PUT /api/tools/{kind}/{id}/access`) with the default, each project, agent kind
//! and session. Only the owner edits; another member sees the sheet read-only. A CLI is marked as
//! run on the server and relayed to the node terminal (FR-X8); a skill in the same kind is handed
//! to the agent and never relayed (FR-S18). A CLI's sheet shows the recommended skills its
//! registration reported, each marked registered or not (FR-S18a); for the owner one that is not
//! registered has 스킬 등록, which opens the register sheet prefilled with it (FR-S18b).
//! An integration other than GitHub reads its state, account and numbers from
//! `GET /api/tools/integrations/{id}/metrics`, and its latest agent uses from `.../activity`.
//!
//! Registering (owner only): 도구 추가 in the head and CLI 또는 Skill 등록 in the CLI & Skill
//! section open [`RegisterSheet`] (`POST /api/tools/clis`, FR-S18a); 연동 추가 (`data-intadd`)
//! opens [`IntegrationSheet`] (`POST /api/tools/integrations`); MCP 서버 추가
//! (`data-tladd="mcp"`) opens [`McpSheet`] (`POST /api/mcp`, FR-A7). An integration card's 연결
//! and 다시 연결 and the 규칙 of an integration other than GitHub are not drawn: the client has
//! no call behind them, and a control that does nothing is not shipped.
//!
//! The same access is set from two more places (owner 2026-11-29): [`ScopeAccessList`] draws one
//! project's level in the project settings (도구 접근) and one session's level in the
//! conversation's 도구 접근 sheet ([`SessionToolsSheet`]); [`SessionToolsCard`] is the right
//! panel's summary that opens it.
//!
//! The GitHub card of `FR-L35` (states, numbers, CI strip, the CI rule row) moved here from the
//! Home dashboard's 연동 area and is drawn as the mockup's wide integration card (D59).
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
use compose_rust::ui::{Modifier, Role};
use compose_rust::{Alignment, Color, ShapeRole};

use super::channels::{Avatar, SegChip};
use super::components::{
    pill_colors, AppButton, ButtonKind, ClickableOn, CloseButton, EmberCard, EmberField, EmberSheetSized, FieldOptions,
    InkIconButton, Label, MonoLabel, Pill, PillTone, SheetTitle, SHEET_WIDTH_DEFAULT,
};
use super::home::{Cols, Part, Tile};
use super::session::ICON_SHIELD_SVG;
use super::shell::{self, NavIcon};
use super::theme::*;
use crate::app::services::{run_shared, try_services};
use crate::app::ui::coexist::{shared_ui, SharedUi};
use crate::app::ui::github_card::{
    github_sample_from_env, sample_header, CiResult, GithubCard, GithubPill, GithubState, CI_RULE_NOTE, CI_RULE_THEN,
    CI_RULE_WHEN, GITHUB_NAME,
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
    let c = catalog;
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
    let w = who;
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
    let w = window.width_dp;
    let phone = w <= PHONE_W;
    let pad = if phone { SP[3] } else { SP[6] };
    let filter = remember(|| mutable_state_of(filter_from_env()));
    let sheet = remember(|| mutable_state_of(initial_sheet()));
    let error = remember(|| mutable_state_of(None::<String>));
    let add = remember(|| mutable_state_of(false));
    let prefill = remember(|| mutable_state_of(None::<SkillPrefill>));
    let add_int = remember(|| mutable_state_of(false));
    let add_mcp = remember(|| mutable_state_of(false));
    let adds = Adds { cli: add, int: add_int, mcp: add_mcp };
    let held = catalog.get();
    { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(modifier = Modifier::new().fill_max_width().fill_max_height(), {
        // `.main.tools`: 20 between blocks, 16 on a phone.
        { use ::compose_rust::ui::Column; Column!(spacing = if phone { SP[3] } else { SP[4] }, modifier = Modifier::new().fill_max_width().padding(pad), {
            // `.head`: 도구, its line, the theme toggle and, for the owner, 도구 추가 (icon only on a
            // phone, where the buttons sit under the title at the right).
            super::project::HeaderGap(TITLE, SUBTITLE, phone, phone, SP[0], true, || {
                super::project::ThemeButton(ui);
                if editable {
                    let a = add;
                    AddToolButton(phone, move || a.set(true));
                }
            });
            if sample {
                Label(&format!("데모 데이터입니다 {SAMPLE_MARK}"), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
            }
            if let Some(t) = error.get() {
                Label(&t, Fs::Sm, Weight::Regular, Some(paint(p.red.strong)), Some(3));
            }
            match &held {
                Load::Loading => Label(LOADING, Fs::Md, Weight::Regular, Some(paint(p.muted)), Some(1)),
                Load::Failed(t) => Label(t, Fs::Md, Weight::Regular, Some(paint(p.red.strong)), Some(3)),
                Load::Ready(c) => {
                    ServerCard(c, w);
                    FilterBar(c, filter);
                    for section in sections(c, &dir, filter.get()) {
                        Section(ui, &section, &dir, w, sheet, editable.then_some(adds));
                    }
                    // `.tl-rule`: the shield and the rule.
                    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::TopStart, modifier = Modifier::new().fill_max_width(), {
                        NavIcon(ICON_SHIELD_SVG, p.muted.to_argb(), 16.0);
                        { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().weight(1.0), content = || {
                            Label(RULE_NOTE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                        }) };
                    }) };
                }
            }
        }) };
    }) };
    if add.get() && editable {
        RegisterSheet(catalog, error, add, sample, prefill);
    }
    if add_int.get() && editable {
        IntegrationSheet(catalog, error, add_int, sample);
    }
    if add_mcp.get() && editable {
        McpSheet(catalog, error, add_mcp, sample);
    }
    if let (Load::Ready(c), Some(target)) = (&held, sheet.get())
        && let Some(entry) = c.of(target.kind).iter().find(|t| t.id == target.id)
    {
        let recs = shows_rec_skills(target.kind, entry).then(|| rec_skills(c, entry));
        let register = editable.then_some(RecRegister { prefill, add, sheet });
        AccessSheet(entry, &target, &dir, editable, sample, recs, register, catalog, error, sheet);
    }
}

/// The mockup's phone width (`@media (max-width:560px)`): cards in one column, the header's
/// buttons icon only, the sheet's tiles stacked.
const PHONE_W: f32 = 560.0;
/// `@media (max-width:1279px)`: the integration grid in two columns, a list row's access below it.
const WIDE_W: f32 = 1279.0;

/// `I("server")`, the server card's tile and the relay mark (the same glyph as `I("server-stack")`).
const ICON_SERVER_SVG: &str = include_str!("../../../../assets/nav/server.svg");
const ICON_GEAR_SVG: &str = include_str!("../../../../assets/nav/gear.svg");

/// A Heroicons outline path drawn as the mockup's `I(...)` (1.5 stroke, round caps and joins).
macro_rules! line_icon {
    ($d:literal) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d=""#,
            $d,
            r#""/></svg>"#
        )
    };
}

/// `I("calendar")`.
const ICON_CALENDAR_SVG: &str = line_icon!("M6.75 3v2.25M17.25 3v2.25M3 18.75V7.5a2.25 2.25 0 0 1 2.25-2.25h13.5A2.25 2.25 0 0 1 21 7.5v11.25m-18 0A2.25 2.25 0 0 0 5.25 21h13.5A2.25 2.25 0 0 0 21 18.75m-18 0v-7.5A2.25 2.25 0 0 1 5.25 9h13.5A2.25 2.25 0 0 1 21 11.25v7.5");
/// `I("envelope")`.
const ICON_MAIL_SVG: &str = line_icon!("M21.75 6.75v10.5a2.25 2.25 0 0 1-2.25 2.25h-15a2.25 2.25 0 0 1-2.25-2.25V6.75m19.5 0A2.25 2.25 0 0 0 19.5 4.5h-15a2.25 2.25 0 0 0-2.25 2.25m19.5 0v.243a2.25 2.25 0 0 1-1.07 1.916l-7.5 4.615a2.25 2.25 0 0 1-2.36 0L3.32 8.91a2.25 2.25 0 0 1-1.07-1.916V6.75");
/// `I("chats")`.
const ICON_CHATS_SVG: &str = line_icon!("M20.25 8.511c.884.284 1.5 1.128 1.5 2.097v4.286c0 1.136-.847 2.1-1.98 2.193-.34.027-.68.052-1.02.072v3.091l-3-3c-1.354 0-2.694-.055-4.02-.163a2.115 2.115 0 0 1-.825-.242m9.345-8.334a2.126 2.126 0 0 0-.476-.095 48.64 48.64 0 0 0-8.048 0c-1.131.094-1.976 1.057-1.976 2.192v4.286c0 .837.46 1.58 1.155 1.951m9.345-8.334V6.637c0-1.621-1.152-3.026-2.76-3.235A48.455 48.455 0 0 0 11.25 3c-2.115 0-4.198.137-6.24.402-1.608.209-2.76 1.614-2.76 3.235v6.226c0 1.621 1.152 3.026 2.76 3.235.577.075 1.157.14 1.74.194V21l4.155-4.155");
/// `I("cmd")`.
const ICON_CMD_SVG: &str = line_icon!("m6.75 7.5 3 2.25-3 2.25m4.5 0h3m-9 8.25h13.5A2.25 2.25 0 0 0 21 18V6a2.25 2.25 0 0 0-2.25-2.25H5.25A2.25 2.25 0 0 0 3 6v12a2.25 2.25 0 0 0 2.25 2.25Z");
/// `I("spark")`, a skill (FR-S18).
const ICON_SPARK_SVG: &str = line_icon!("M9.813 15.904 9 18.75l-.813-2.846a4.5 4.5 0 0 0-3.09-3.09L2.25 12l2.846-.813a4.5 4.5 0 0 0 3.09-3.09L9 5.25l.813 2.846a4.5 4.5 0 0 0 3.09 3.09L15.75 12l-2.846.813a4.5 4.5 0 0 0-3.09 3.09ZM18.259 8.715 18 9.75l-.259-1.035a3.375 3.375 0 0 0-2.455-2.456L14.25 6l1.036-.259a3.375 3.375 0 0 0 2.455-2.456L18 2.25l.259 1.035a3.375 3.375 0 0 0 2.456 2.456L21.75 6l-1.035.259a3.375 3.375 0 0 0-2.456 2.456ZM16.894 20.567 16.5 21.75l-.394-1.183a2.25 2.25 0 0 0-1.423-1.423L13.5 18.75l1.183-.394a2.25 2.25 0 0 0 1.423-1.423l.394-1.183.394 1.183a2.25 2.25 0 0 0 1.423 1.423l1.183.394-1.183.394a2.25 2.25 0 0 0-1.423 1.423Z");
/// `tlGlyph("line")`, the Linear mark.
const ICON_LINEAR_SVG: &str = line_icon!("M4.5 13.5 10.5 19.5M4.5 9.75l9.75 9.75M6.75 6.75l10.5 10.5M10.5 4.5l9 9");
/// `I("arrow")`, between a rule's trigger and its work (`.int-rule`).
const ICON_ARROW_SVG: &str = line_icon!("m4.5 19.5 15-15m0 0H8.25m11.25 0v11.25");

fn glyph_svg(g: Glyph) -> &'static str {
    match g {
        Glyph::Git => super::session::ICON_GIT_SVG,
        Glyph::Calendar => ICON_CALENDAR_SVG,
        Glyph::Hash => super::shell::ICON_HASH_SVG,
        Glyph::Chats => ICON_CHATS_SVG,
        Glyph::Mail => ICON_MAIL_SVG,
        Glyph::Linear => ICON_LINEAR_SVG,
        Glyph::Globe => super::session::ICON_GLOBE_SVG,
        Glyph::ServerStack => ICON_SERVER_SVG,
        Glyph::Cmd => ICON_CMD_SVG,
        Glyph::Spark => ICON_SPARK_SVG,
    }
}

/// A tool's tile: `.int-logo` for an integration (`ink` with the `ink-text` glyph, outlined on
/// `surface` while it is off), else `.tile` (`surface-2` on a `line` border). 40 on a card, 36 in
/// the sheet's head and on a list row, 30 in an access row.
fn ToolTile(svg: &'static str, logo: bool, off: bool, size: f32) {
    let p = ember_theme().palette;
    let (bg, fg, border) = match (logo, off) {
        (true, false) => (p.ink, p.ink_text, p.ink),
        (true, true) => (p.surface, p.muted, p.line),
        (false, _) => (p.surface_2, p.text_2, p.line),
    };
    let radius = if logo { CORNER_MD } else { CORNER_SM };
    let glyph = if size >= 40.0 { 20.0 } else if size >= 36.0 { 18.0 } else { 16.0 };
    { use ::compose_rust::ui::Box; Box!(alignment = Alignment::Center, modifier = Modifier::new().size(size, size).background(paint(bg)).border(1.0, paint(border)).squircle(radius), content = || {
        NavIcon(svg, fg.to_argb(), glyph);
    }) };
}

/// `.head .btn.primary` 도구 추가 (owner only), the 40 dp ink `+` on a phone: it opens the CLI or
/// Skill register sheet, the one kind the client can register (FR-S18a).
fn AddToolButton(phone: bool, on_click: impl FnMut() + 'static) {
    if phone {
        InkIconButton(crate::app::ui::cr::shell::ICON_PLUS_SVG, ADD_TOOL, on_click);
    } else {
        AppButton(ADD_TOOL, Some(crate::app::ui::cr::shell::ICON_PLUS_SVG), ButtonKind::Primary, false, true, false, on_click);
    }
}

/// `.tl-server`: ember-server, where every agent CLI and every registered CLI runs (FR-X8): its
/// tile and name, the note, and the counts of connected integrations, usable MCP servers and CLIs
/// and skills (CLI & Skill). One row on a wide window, stacked below 1100.
fn ServerCard(c: &ToolsCatalog, w: f32) {
    let p = ember_theme().palette;
    let numbers = server_numbers(c);
    EmberCard(false, true, None, None, None, || {
        let head = || {
            { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, {
                ToolTile(ICON_SERVER_SVG, false, false, 36.0);
                { use ::compose_rust::ui::Column; Column!(spacing = 2.0, {
                    Label("ember-server", Fs::Md, Weight::Semibold, None, Some(1));
                    Label(SERVER_SUB, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                }) };
            }) };
        };
        let note = || Label(SERVER_NOTE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
        let counts = || {
            { use ::compose_rust::ui::Row; Row!(spacing = if w <= PHONE_W { SP[4] } else { SP[6] }, alignment = Alignment::CenterStart, {
                for (n, of, label) in &numbers {
                    { use ::compose_rust::ui::Column; Column!({
                        { use ::compose_rust::ui::Row; Row!(alignment = Alignment::BottomStart, {
                            Label(n, Fs::Xl2, Weight::Regular, None, Some(1));
                            if let Some(of) = of {
                                Label(&format!("/{of}"), Fs::Lg, Weight::Regular, Some(paint(p.muted)), Some(1));
                            }
                        }) };
                        Label(label, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                    }) };
                }
            }) };
        };
        if w > 1100.0 {
            { use ::compose_rust::ui::Row; Row!(spacing = SP[4], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                head();
                { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().weight(1.0), content = note) };
                counts();
            }) };
        } else {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
                head();
                note();
                counts();
            }) };
        }
    });
}

/// `.tl-filter`: 전체, 연동 N, MCP 서버 N, CLI & Skill N as `.seg` buttons.
fn FilterBar(c: &ToolsCatalog, filter: MutableState<Filter>) {
    { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = SP[1], vertical_spacing = SP[1], modifier = Modifier::new().fill_max_width(), content = || {
        for (f, label) in filter_chips(c) {
            let fs = filter;
            SegChip(&label, filter.get() == f, move || fs.set(f));
        }
    }) };
}

/// One kind's section: `.hm-sh` (the title, its line and, in CLI & Skill for the owner, CLI 또는
/// Skill 등록), then the integrations as the card grid or the MCP servers and CLIs and skills as
/// rows of one card.
/// The three register sheets' open switches (owner only).
#[derive(Clone, Copy)]
struct Adds {
    cli: MutableState<bool>,
    int: MutableState<bool>,
    mcp: MutableState<bool>,
}

fn Section(ui: &SharedUi, s: &ToolSection, dir: &Directory, w: f32, sheet: MutableState<Option<SheetTarget>>, add: Option<Adds>) {
    let p = ember_theme().palette;
    let int = s.kind == ToolKind::Integration;
    { use ::compose_rust::ui::Column; Column!(spacing = if int { SP[3] } else { SP[2] }, modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
            { use ::compose_rust::ui::Column; Column!(spacing = 2.0, modifier = Modifier::new().weight(1.0), {
                Label(s.title, Fs::Xl, Weight::Semibold, None, Some(1));
                Label(&section_line(s), Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
            }) };
            // The section's register button (mockup `data-intadd`, `data-tladd="mcp"`,
            // `data-tladd="cli"`), owner only.
            if let Some(adds) = add {
                let (label, open) = match s.kind {
                    ToolKind::Integration => (INT_ADD_LABEL, adds.int),
                    ToolKind::McpServer => (MCP_ADD_LABEL, adds.mcp),
                    ToolKind::Cli => (ADD_LABEL, adds.cli),
                };
                super::routines::GlyphButton(label, super::shell::ICON_PLUS_SVG, false, move || open.set(true));
            }
        }) };
        if s.rows.is_empty() {
            Label(EMPTY_SECTION, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1));
        } else if int {
            IntGrid(ui, s, dir, w, sheet);
        } else {
            ListCard(s, dir, w, sheet);
        }
    }) };
}

/// `.int-grid`: above 1279 the GitHub card takes the left half (`.int-wide`, two rows high) and
/// the others two across beside it; up to 1279 GitHub spans the width and the others are two
/// across; up to 560 every card is one column.
fn IntGrid(ui: &SharedUi, s: &ToolSection, dir: &Directory, w: f32, sheet: MutableState<Option<SheetTarget>>) {
    let github = s.rows.iter().find(|r| r.github_card);
    let parts = || -> Vec<Part> {
        s.rows
            .iter()
            .filter(|r| !r.github_card)
            .map(|r| -> Part {
                let sh = sheet;
                Box::new(move || IntCard(r, dir, sh))
            })
            .collect()
    };
    let cols = if w > WIDE_W { 4 } else if w > PHONE_W { 2 } else { 1 };
    match github {
        Some(g) if w > WIDE_W => {
            { use ::compose_rust::ui::Row; Row!(spacing = GAP_CARD, alignment = Alignment::TopStart, modifier = Modifier::new().fill_max_width(), {
                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), content = || GithubRow(ui, g, dir, sheet)) };
                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), content = || Cols(2, GAP_CARD, parts())) };
            }) };
        }
        Some(g) => {
            GithubRow(ui, g, dir, sheet);
            Cols(cols, GAP_CARD, parts());
        }
        None => Cols(cols, GAP_CARD, parts()),
    }
}

/// An integration card's frame: the shared card, or for a tool that is off `.int-card.is-off`
/// (`surface-2`, no shadow, a dashed `line` border).
fn IntFrame(off: bool, content: impl FnOnce()) {
    if !off {
        Tile(content);
        return;
    }
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new()
            .fill_max_width()
            .background(paint(p.surface_2))
            .border_dashed(1.0, paint(p.line), 3.0, 3.0)
            .squircle(CORNER_LG)
            .padding_xy(PAD_CARD_H, PAD_CARD_V), {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), content = content) };
    }) };
}

/// `.int-card`'s head: the logo, the name with the account and sync lines, and the state pill.
fn IntHead(name: &str, svg: &'static str, off: bool, lines: &[String], pill: Option<(&str, PillTone)>) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
        ToolTile(svg, true, off, 40.0);
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
            Label(name, Fs::Md, Weight::Semibold, None, Some(1));
            for l in lines {
                Label(l, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
            }
        }) };
        if let Some((text, tone)) = pill {
            Pill(text, tone, true);
        }
    }) };
}

fn is_off(r: &ToolRow) -> bool {
    r.state.as_deref() == Some("off")
}

/// An integration other than GitHub: its head, its numbers when the server reports them
/// (`GET /api/tools/integrations/{id}/metrics`, read once per mount; the demo reads none), its
/// latest agent uses (FR-S14c), its access chips and 접근 권한.
fn IntCard(r: &ToolRow, dir: &Directory, sheet: MutableState<Option<SheetTarget>>) {
    let p = ember_theme().palette;
    let fetch = r.metrics && !is_demo();
    let metrics = remember_with_key(format!("int-metrics-{}", r.id), || mutable_state_of(None::<Result<IntegrationMetrics, String>>));
    if fetch {
        let (m, id) = (metrics, r.id.clone());
        launched_effect(("int-metrics", r.id.clone()), move || async move { load_metrics(m, id) });
    }
    let held = metrics.get();
    let uses = remember_integration_uses(&r.id);
    let ready = match &held {
        Some(Ok(m)) => Some(m),
        _ => None,
    };
    let off = match ready {
        Some(m) => m.state == "disconnected",
        None => is_off(r),
    };
    let lines = match ready {
        Some(m) if !metrics_lines(m).is_empty() => metrics_lines(m),
        _ => detail_lines(r.detail.as_deref()),
    };
    let pill = match ready {
        Some(m) => Some(metrics_pill(m)),
        None => r.pill,
    };
    IntFrame(off, || {
        IntHead(&r.name, glyph_svg(r.glyph), off, &lines, pill.map(|(t, tone)| (t, state_tone(tone))));
        match (&held, fetch) {
            (Some(Ok(m)), _) => {
                let stats = metrics_stats(m);
                if !stats.is_empty() {
                    // `.int-stats`, as on the GitHub card.
                    { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = SP[6], vertical_spacing = SP[1], modifier = Modifier::new().fill_max_width(), content = || {
                        for (label, value) in &stats {
                            { use ::compose_rust::ui::Column; Column!({
                                Label(value, Fs::Xl2, Weight::Regular, None, Some(1));
                                Label(label, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                            }) };
                        }
                    }) };
                }
                let notes = metrics_notes(m);
                if !notes.is_empty() {
                    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                        for l in &notes {
                            Label(l, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
                        }
                    }) };
                }
            }
            (Some(Err(e)), _) => Label(&format!("{METRICS_FAILED}: {e}"), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2)),
            (None, true) => Label(METRICS_LOADING, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1)),
            (None, false) => {}
        }
        IntActivity(&activity_lines(&uses.get(), dir));
        AccessChips(r, dir, off);
        AccessButton(r, sheet);
    });
}

/// The integration's latest agent uses (`GET /api/tools/integrations/{id}/activity`), read once
/// per mount; empty in demo mode and when the read fails (the card then shows none).
fn remember_integration_uses(id: &str) -> MutableState<Vec<crate::core::api::IntegrationUse>> {
    let uses = remember_with_key(format!("int-uses:{id}"), || mutable_state_of(Vec::new()));
    let (u, id) = (uses, id.to_string());
    launched_effect(("int-uses", id.clone()), move || async move {
        let Some(s) = try_services().filter(|s| s.demo.is_none()) else {
            return;
        };
        run_shared(
            async move { s.client.api().integration_activity(&id).await.unwrap_or_default() },
            move |got| u.set(got),
        );
    });
    uses
}

/// 최근 에이전트 사용 with one muted line per use; nothing when there is none.
fn IntActivity(lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
        Label(ACTIVITY_TITLE, Fs::Xs, Weight::Semibold, None, Some(1));
        for l in lines {
            Label(l, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
        }
    }) };
}

/// Read one integration's metrics into `state`.
fn load_metrics(state: MutableState<Option<Result<IntegrationMetrics, String>>>, id: String) {
    let Some(s) = try_services() else {
        state.set(Some(Err(METRICS_FAILED.to_string())));
        return;
    };
    run_shared(
        async move { s.client.api().integration_metrics(&id).await.map_err(|e| e.to_string()) },
        move |r| state.set(Some(r)),
    );
}

/// `.tl-list`: MCP servers or CLIs as rows of one card, a `line` between rows.
fn ListCard(s: &ToolSection, dir: &Directory, w: f32, sheet: MutableState<Option<SheetTarget>>) {
    let p = ember_theme().palette;
    EmberCard(false, true, None, Some(0.0), None, || {
        for (i, r) in s.rows.iter().enumerate() {
            if i > 0 {
                { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };
            }
            ListRow(r, dir, w, sheet);
        }
    });
}

/// `.tl-row`: the tile, the name with its state, the server's detail line (mono) and, for a server
/// CLI, the relay mark; then the access chips and 접근 권한 at the right. Up to 1279 the access
/// moves under the row, from 48 in; up to 560 the row is 16/12 in and its access wraps.
fn ListRow(r: &ToolRow, dir: &Directory, w: f32, sheet: MutableState<Option<SheetTarget>>) {
    let p = ember_theme().palette;
    let off = is_off(r);
    let main = || {
        { use ::compose_rust::ui::Column; Column!(spacing = 3.0, modifier = Modifier::new().weight(1.0), {
            // CLI & Skill (mockup `tlCliSection`): the name in mono, the `CLI` or `Skill` pill and
            // the version before the state.
            { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = SP[1], vertical_spacing = SP[0], content = || {
                match r.pill_kind {
                    Some(_) => MonoLabel(&r.name, Fs::Md, Weight::Semibold, None),
                    None => Label(&r.name, Fs::Md, Weight::Semibold, None, Some(1)),
                }
                if let Some(k) = r.pill_kind {
                    Pill(k, kind_tone(r.skill), true);
                }
                if let Some(v) = &r.version {
                    Label(v, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                }
                if let Some((text, tone)) = r.pill {
                    Pill(text, state_tone(tone), true);
                }
            }) };
            if let Some(d) = &r.detail {
                MonoLabel(d, Fs::Xs, Weight::Regular, Some(paint(p.muted)));
            }
            if r.relayed {
                RelayMark();
            }
        }) };
    };
    let tile = || {
        { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().alpha(if off { 0.6 } else { 1.0 }), content = || {
            ToolTile(glyph_svg(r.glyph), false, off, 36.0);
        }) };
    };
    if w > WIDE_W {
        { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().padding_xy(SP[4], SP[3]), {
            tile();
            main();
            AccessChips(r, dir, false);
            AccessButton(r, sheet);
        }) };
    } else {
        let phone = w <= PHONE_W;
        let (h, v) = if phone { (SP[3], SP[2]) } else { (SP[4], SP[3]) };
        { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width().padding_xy(h, v), {
            { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = if phone { Alignment::TopStart } else { Alignment::CenterStart }, modifier = Modifier::new().fill_max_width(), {
                tile();
                main();
            }) };
            { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().padding_each(if phone { 0.0 } else { 48.0 }, 0.0, 0.0, 0.0), {
                { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().weight(1.0), content = || AccessChips(r, dir, false)) };
                AccessButton(r, sheet);
            }) };
        }) };
    }
}

/// `.tl-kind`: `CLI` on the grey pair (`k-cli`), `Skill` on the sky pair (`k-skill`).
fn kind_tone(skill: bool) -> PillTone {
    if skill { PillTone::Sky } else { PillTone::Grey }
}

/// `.tl-relay`: a server CLI runs on the server and its I/O is relayed to the node terminal
/// (FR-X8): a blue pill with the server glyph.
fn RelayMark() {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Row; Row!(spacing = 5.0, alignment = Alignment::CenterStart, modifier = Modifier::new().height(22.0).padding_xy(SP[1], 0.0).background(paint(p.blue.soft)).shape_role(ShapeRole::Full), {
        NavIcon(ICON_SERVER_SVG, p.blue.strong.to_argb(), 12.0);
        Label(RELAY_NOTE, Fs::Xs2, Weight::Medium, Some(paint(p.blue.strong)), Some(1));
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

/// A mode's `(strong, soft)` colours: green, orange or red.
fn mode_colors(m: ToolMode) -> (Color, Color) {
    let (fg, bg) = pill_colors(mode_tone(m), ember_theme().palette);
    (fg, bg)
}

/// A 7 dp dot in `c` (`.tl-c i`, `.tl-eff i`).
fn ModeDot(c: Color) {
    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().size(7.0, 7.0).background(paint(c)).shape_role(ShapeRole::Full)) };
}

/// `.tl-accrow` (mockup `tlSum`): what applies to each known session as 허용 N, 확인 N, 차단 N
/// with their dots, and 개별 N for the agent and session settings. On an off card the chips sit on
/// `surface`.
fn AccessChips(r: &ToolRow, dir: &Directory, off: bool) {
    let p = ember_theme().palette;
    let d = dir.with_access(&r.access);
    let sum = session_summary(&r.access, &d.sessions);
    { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = SP[0], vertical_spacing = SP[0], content = || {
        for chip in access_chips(&sum) {
            let fg = if chip.zero { p.muted } else { p.text_2 };
            { use ::compose_rust::ui::Row; Row!(spacing = 5.0, alignment = Alignment::CenterStart, modifier = Modifier::new()
                    .height(22.0)
                    .padding_xy(SP[1], 0.0)
                    .background(paint(if off { p.surface } else { p.surface_2 }))
                    .shape_role(ShapeRole::Full)
                    .alpha(if chip.zero { 0.7 } else { 1.0 }), {
                match chip.mode {
                    Some(m) => ModeDot(mode_colors(m).0),
                    None => NavIcon(super::session::ICON_USER_SVG, p.text_2.to_argb(), 12.0),
                }
                Label(&chip.label, Fs::Xs, Weight::Regular, Some(paint(fg)), Some(1));
            }) };
        }
    }) };
}

/// `.tl-accbtn`: the shield and 접근 권한, opening the tool's access sheet.
fn AccessButton(r: &ToolRow, sheet: MutableState<Option<SheetTarget>>) {
    let target = SheetTarget { kind: r.kind, id: r.id.clone() };
    super::routines::GlyphButton(ACCESS, ICON_SHIELD_SVG, false, move || sheet.set(Some(target.clone())));
}

// ---------------------------------------------------------------------------------------------
// The GitHub card: the FR-L35 card, moved from the Home dashboard's 연동 area (FR-L38)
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

/// The GitHub integration: the wide card of `FR-L35` with the row's access in its foot.
fn GithubRow(ui: &SharedUi, r: &ToolRow, dir: &Directory, sheet: MutableState<Option<SheetTarget>>) {
    let (state, is_sample) = github_card_state();
    let card = GithubCard::from_state(state.as_ref());
    IntFrame(card.tone == GithubPill::Off, || GithubCardBody(ui, &card, is_sample, Some((r, dir, sheet))));
}

/// The GitHub card (FR-L35, #498, #621) in the mockup's `.int-card.int-wide`: the head (logo,
/// account, the state line and pill), the server's reason, the big numbers, the CI strip of the
/// first repository with runs, the other repositories, the CI rule (`.int-rule`), and with
/// `access` the access chips and the foot (접근 권한, and 규칙 opening 루틴, or 방법 보기 while it
/// is not connected). The card reads `GET /api/integrations/github` through the live slot. Before
/// the first answer, or when it failed, it says 준비 중입니다; a null number reads 알 수 없음. In
/// the demo the card shows a fixed sample and its header carries (예시). No number is drawn that
/// the server did not send.
pub fn GithubCardBody(ui: &SharedUi, card: &GithubCard, is_sample: bool, access: Option<(&ToolRow, &Directory, MutableState<Option<SheetTarget>>)>) {
    let p = ember_theme().palette;
    let header_line = if is_sample { sample_header(&card.header_line) } else { card.header_line.clone() };
    let guidance = remember(|| mutable_state_of(false));
    let tone = match card.tone {
        GithubPill::Soon => PillTone::Grey,
        GithubPill::Off => PillTone::Grey,
        GithubPill::Warn => PillTone::Orange,
        GithubPill::On => PillTone::Green,
    };
    let off = card.tone == GithubPill::Off;
    let lines: Vec<String> = card.account.iter().cloned().chain(std::iter::once(header_line)).collect();
    IntHead(GITHUB_NAME, glyph_svg(Glyph::Git), off, &lines, Some((card.pill, tone)));
    if let Some(note) = &card.note {
        Label(note, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
    }
    // `.int-stats`: 28/400 numbers, a word in the smaller type.
    { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = SP[6], vertical_spacing = SP[1], modifier = Modifier::new().fill_max_width(), content = || {
        for (label, value) in github_metrics(card) {
            { use ::compose_rust::ui::Column; Column!({
                if metric_is_number(&value) {
                    Label(&value, Fs::Xl2, Weight::Regular, None, Some(1));
                } else {
                    Label(&value, Fs::Lg, Weight::Semibold, None, Some(1));
                }
                Label(label, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
            }) };
        }
    }) };
    if let Some((runs, line)) = ci_strip(card) {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[0], modifier = Modifier::new().fill_max_width(), {
            CiBar(&runs);
            Label(&line, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
        }) };
    }
    // Every repository by name once there is more than one, or one the server could not read.
    if card.repos.len() > 1 || card.repos.iter().any(|r| r.error.is_some()) {
        for r in &card.repos {
            { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                Label(&r.name, Fs::Xs, Weight::Medium, None, Some(1));
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                match &r.error {
                    Some(e) => Label(e, Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), Some(2)),
                    None => Label(&format!("PR {} · 리뷰 {}", r.open_prs, r.review_requested), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1)),
                }
            }) };
        }
    }
    if let Some(more) = &card.more_repos {
        Label(more, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
    }
    CiRuleRow();
    if let Some((r, dir, _)) = &access {
        AccessChips(r, dir, off);
    }
    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
        if let Some((r, _, sheet)) = &access {
            AccessButton(r, *sheet);
        }
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
        match &card.action {
            // Pressing only shows how to log in; Ember runs nothing and stores no token.
            Some(action) => {
                let g = guidance;
                AppButton(action.label, None, ButtonKind::Primary, true, true, false, move || g.set(true));
            }
            None => {
                let u = ui.clone();
                AppButton(RULES, None, ButtonKind::Default, true, true, false, move || shell::choose(&u, NavMenu::Routines));
            }
        }
    }) };
    if let (Some(action), true) = (&card.action, guidance.get()) {
        Label(&action.guidance, Fs::Sm, Weight::Regular, None, None);
    }
}

/// `.int-rule`: CI 실패, the arrow, 루틴이 받아 팀원에게 맡깁니다 on `surface-2`, with the note
/// under it (FR-L23, #498, #759). The card's 규칙 opens the 루틴 screen; the server's CI watcher
/// runs event routines only when connected to a server (never in demo mode or while offline).
fn CiRuleRow() {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(spacing = SP[0], modifier = Modifier::new().fill_max_width().background(paint(p.surface_2)).squircle(CORNER_SM).padding_xy(10.0, SP[1]), {
        { use ::compose_rust::ui::Row; Row!(spacing = 6.0, alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
            Label(CI_RULE_WHEN, Fs::Xs, Weight::Semibold, None, Some(1));
            NavIcon(ICON_ARROW_SVG, p.muted.to_argb(), 13.0);
            { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().weight(1.0), content = || Label(CI_RULE_THEN, Fs::Xs, Weight::Regular, None, Some(1))) };
        }) };
        Label(CI_RULE_NOTE, Fs::Xs2, Weight::Regular, Some(paint(p.muted)), None);
    }) };
}

/// `.int-ci`: the recent CI results of one repository, newest first (left), as cells 40 high and
/// 4 apart that share the width.
fn CiBar(results: &[CiResult]) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Row; Row!(spacing = SP[0], modifier = Modifier::new().fill_max_width().height(40.0), {
        for r in results {
            let c = match r {
                CiResult::Success => p.green.strong,
                CiResult::Failure => p.red.strong,
                CiResult::Cancelled => p.grey.strong,
                CiResult::Pending => p.track,
            };
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0).height(40.0).background(paint(c)).squircle(CORNER_2XS)) };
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
    recs: Option<Vec<RecSkill>>,
    register: Option<RecRegister>,
    catalog: MutableState<Load>,
    error: MutableState<Option<String>>,
    sheet: MutableState<Option<SheetTarget>>,
) {
    let p = ember_theme().palette;
    let project_filter = remember(|| mutable_state_of(None::<String>));
    let a = entry.access.clone();
    let d = dir.with_access(&a);
    let close = move || sheet.set(None);
    let w = crate::app::ui::window_size::current_window_size();
    // The sheet is a bottom sheet up to 560 once the window has reported its width (a dialog
    // before, as `components::sheet_presentation` decides).
    let phone = w.width_dp > 0.0 && w.width_dp <= PHONE_W;
    let body_h = super::components::sheet_body_max_height(w.width_dp, w.height_dp, false, super::components::SHEET_HEADER_CHROME_H);
    let on_press = press_handler(catalog, error, target.clone(), editable, sample);
    let (h, top) = if phone { (SP[3], SP[2]) } else { (SP[4], SP[3]) };
    // No shared title: the head is the mockup's `.sheet-h` with the tool's tile, two lines and the
    // state pill ([`SheetHead`]).
    EmberSheetSized("", true, SHEET_WIDTH_DEFAULT, false, close, None, || {
        SheetHead(entry, target.kind, phone, close);
        { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };
        { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(modifier = Modifier::new().fill_max_width().max_height(body_h), {
            // `.tl-sbody`: 8 between blocks, 20/16 in, 32 at the bottom.
            { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width().padding_each(h, top, h, SP[6]), {
                Label(entry_intro(target.kind, entry), Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                // A CLI's 추천 스킬 (FR-S18a): what its registration reported.
                if let Some(recs) = &recs {
                    RecSkillsBox(Some(recs.as_slice()), Some(entry), register);
                }
                if target.kind == ToolKind::Cli && !is_skill(target.kind, entry) {
                    CliWebBox(entry, editable, sample, catalog, error);
                }
                if !editable {
                    Label(READ_ONLY_NOTE, Fs::Sm, Weight::Medium, Some(paint(p.orange.strong)), Some(2));
                }
                if let Some(t) = error.get() {
                    Label(&t, Fs::Sm, Weight::Regular, Some(paint(p.red.strong)), Some(3));
                }
                MetaTiles(&meta_tiles(&a, &d), phone);
                // `.tl-def`: the default on `surface-2`.
                { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().fill_max_width().background(paint(p.surface_2)).squircle(CORNER_MD).padding_xy(SP[2], 0.0), content = || {
                    AccessRow(Lead::Tile(ICON_GEAR_SVG), DEFAULT_ROW, &default_tri(entry, &a), None, editable, phone, on_press.clone());
                }) };
                Label(SHEET_RULE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                Group(PROJECTS_HEAD, None, || {
                    for (i, pid) in d.projects.iter().enumerate() {
                        Divider(i);
                        AccessRow(Lead::Tile(super::session::ICON_FOLDER_SVG), pid, &project_tri(&a, pid, &d), None, editable, phone, on_press.clone());
                    }
                });
                Group(AGENTS_HEAD, Some(AGENTS_HINT), || {
                    for (i, g) in d.agents.iter().enumerate() {
                        Divider(i);
                        let name = agent_name(g);
                        AccessRow(Lead::Avatar(&name, g), &name, &agent_tri(&a, g, &d), None, editable, phone, on_press.clone());
                    }
                });
                Group(SESSIONS_HEAD, Some(SESSIONS_HINT), || {
                    // `.tl-pf`: every session, or one project's.
                    { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = SP[1], vertical_spacing = SP[1], modifier = Modifier::new().fill_max_width().padding_each(0.0, SP[0], 0.0, SP[0]), content = || {
                        let pf = project_filter;
                        SegChip(&format!("전체 {}", d.sessions.len()), project_filter.get().is_none(), move || pf.set(None));
                        for pid in &d.projects {
                            let n = d.sessions.iter().filter(|m| &m.project == pid).count();
                            if n == 0 {
                                continue;
                            }
                            let pf = project_filter;
                            let id = pid.clone();
                            SegChip(&format!("{pid} {n}"), project_filter.get().as_deref() == Some(pid.as_str()), move || pf.set(Some(id.clone())));
                        }
                    }) };
                    let chosen = project_filter.get();
                    let shown = sessions_shown(&d, chosen.as_deref());
                    if shown.is_empty() {
                        Label(NO_SESSIONS, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1));
                    }
                    for (i, s) in shown.into_iter().enumerate() {
                        Divider(i);
                        let t = session_tri(&a, s);
                        let shown_tri = if s.agent.is_empty() { t } else { Tri { caption: format!("{} · {}", agent_name(&s.agent), t.caption), ..t } };
                        AccessRow(Lead::Avatar(&s.name, &s.agent), &s.name, &shown_tri, Some(session_effective(&a, s)), editable, phone, on_press.clone());
                    }
                });
            }) };
        }) };
    });
}

/// `.sheet-h` of the access sheet: the tool's tile (an integration's logo), its name over
/// `kind · detail`, the state pill (not on a phone, `hide-sm`) and the close button.
fn SheetHead(entry: &ToolEntry, kind: ToolKind, phone: bool, close: impl FnMut() + 'static) {
    let off = entry.state.as_deref() == Some("off");
    let pill = if phone { None } else { state_pill(kind, entry.state.as_deref()).map(|(t, tone)| (t, state_tone(tone))) };
    SheetHeadWith(glyph_svg(glyph(kind, entry)), kind == ToolKind::Integration, off, &tool_name(entry), &sheet_subtitle(kind, entry), pill, phone, close);
}

/// The `.sheet-h` both Tools sheets share: a 36 dp tile, the title over a muted line, an optional
/// pill and the close button, 60 high.
#[allow(clippy::too_many_arguments)]
fn SheetHeadWith(svg: &'static str, logo: bool, off: bool, title: &str, sub: &str, pill: Option<(&str, PillTone)>, phone: bool, close: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().height(SHEET_HEADER_H).padding_xy(if phone { SP[3] } else { SP[4] }, 0.0), {
        ToolTile(svg, logo, off, 36.0);
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
            Label(title, Fs::Lg, Weight::Semibold, None, Some(1));
            Label(sub, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
        }) };
        if let Some((text, tone)) = pill {
            Pill(text, tone, true);
        }
        CloseButton(close);
    }) };
}

/// What a recommendation's 스킬 등록 sets (FR-S18b): the register sheet's prefill, the register
/// sheet itself, and the access sheet it closes. Only the owner gets one.
#[derive(Clone, Copy)]
struct RecRegister {
    prefill: MutableState<Option<SkillPrefill>>,
    add: MutableState<bool>,
    sheet: MutableState<Option<SheetTarget>>,
}

impl RecRegister {
    /// Closes the access sheet and opens the register sheet on Skill with `prefill`. Nothing is
    /// sent until the register sheet's 등록.
    fn open(self, prefill: SkillPrefill) {
        self.prefill.set(Some(prefill));
        self.sheet.set(None);
        self.add.set(true);
    }
}

/// `.tl-recsk`, a CLI's 추천 스킬 (FR-S18a, FR-S18b): a dashed box on `surface-2` with the spark
/// and the title, then with `recs` each recommended skill marked 등록됨 or 등록 안 됨 (or that
/// there is none), and the note. For the owner (`register`), a recommendation that is not
/// registered also has 스킬 등록, which opens the register sheet prefilled with it. The register
/// sheet shows the box without `recs`: nothing is reported before a CLI is registered.
fn RecSkillsBox(recs: Option<&[RecSkill]>, cli: Option<&ToolEntry>, register: Option<RecRegister>) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(spacing = 6.0, modifier = Modifier::new()
            .fill_max_width()
            .background(paint(p.surface_2))
            .border_dashed(1.5, paint(p.muted), 4.0, 3.0)
            .squircle(CORNER_MD)
            .padding_xy(SP[3], SP[2]), {
        { use ::compose_rust::ui::Row; Row!(spacing = 6.0, alignment = Alignment::CenterStart, {
            NavIcon(ICON_SPARK_SVG, p.text.to_argb(), 16.0);
            Label(REC_SKILLS_HEAD, Fs::Md, Weight::Semibold, None, Some(1));
        }) };
        match recs {
            Some([]) => Label(REC_NONE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None),
            Some(list) => {
                { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = SP[1], vertical_spacing = SP[0], modifier = Modifier::new().fill_max_width(), content = || {
                    for r in list {
                        { use ::compose_rust::ui::Row; Row!(spacing = 6.0, alignment = Alignment::CenterStart, modifier = Modifier::new().height(28.0).padding_xy(SP[1], 0.0).background(paint(p.surface)).border(1.0, paint(p.line)).shape_role(ShapeRole::Full), {
                            NavIcon(ICON_SPARK_SVG, p.text_2.to_argb(), 12.0);
                            Label(&r.name, Fs::Xs, Weight::Medium, None, Some(1));
                            if r.registered {
                                Pill(REC_REGISTERED, PillTone::Green, true);
                            } else {
                                Pill(REC_NOT_REGISTERED, PillTone::Grey, true);
                            }
                        }) };
                        if let (false, Some(reg), Some(cli)) = (r.registered, register, cli) {
                            let prefill = SkillPrefill::of(r, cli);
                            AppButton(REC_REGISTER, None, ButtonKind::Default, true, true, false, move || reg.open(prefill.clone()));
                        }
                    }
                }) };
            }
            None => {}
        }
        Label(REC_SKILLS_NOTE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
    }) };
}

/// 웹 화면 in a CLI's access sheet (FR-S21.1 (4)): the page's address, 창으로 열기 while its port
/// listens or the line that says why it does not open, and for the owner the address field.
fn CliWebBox(entry: &ToolEntry, editable: bool, sample: bool, catalog: MutableState<Load>, error: MutableState<Option<String>>) {
    let p = ember_theme().palette;
    let why = remember(crate::app::web_window::unavailable);
    let start = entry.web.as_ref().map(web_address_text).unwrap_or_default();
    let text = {
        let start = start.clone();
        remember_with_key(format!("{}:web", entry.id), move || mutable_state_of(start))
    };
    let typed = text.get();
    let bad = web_address(&typed).is_err();
    let removes = removes_web(entry.web.as_ref(), &typed);
    { use ::compose_rust::ui::Column; Column!(spacing = 6.0, modifier = Modifier::new()
            .fill_max_width()
            .background(paint(p.surface_2))
            .squircle(CORNER_MD)
            .padding_xy(SP[3], SP[2]), {
        Label(WEB_HEAD, Fs::Md, Weight::Semibold, None, Some(1));
        match &entry.web {
            None => Label(WEB_NONE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None),
            Some(web) => {
                Label(&web_address_text(web), Fs::Sm, Weight::Medium, None, Some(1));
                if let Some(screen) = &web.screen {
                    let target = crate::app::web_window::Target { screen: screen.clone(), title: entry.name.clone(), session: None };
                    AppButton(crate::app::web_window::OPEN_ROW, None, ButtonKind::Default, true, why.is_none(), false, move || {
                        crate::app::web_window::open_or_notice(target.clone())
                    });
                    if let Some(why) = why {
                        Label(why, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                    }
                } else {
                    Label(WEB_IDLE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                    AppButton(WEB_CHECK, None, ButtonKind::Default, true, true, false, move || load(catalog, sample));
                }
            }
        }
        if editable {
            Label(FIELD_WEB, Fs::Sm, Weight::Regular, Some(paint(p.text_2)), Some(1));
            EmberField(FieldOptions {
                fill_max_width: true,
                placeholder: FIELD_WEB_EXAMPLE.to_string(),
                text: Some(start),
                label: Some(FIELD_WEB),
                on_value_change: Some(Box::new(move |t| text.set(t))),
                ..Default::default()
            });
            if bad {
                Label(WEB_BAD, Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), None);
            }
            if removes {
                Label(WEB_REMOVES, Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), None);
            }
            let id = entry.id.clone();
            AppButton(WEB_SAVE, None, ButtonKind::Default, true, !bad, false, move || {
                let Ok(web) = web_address(&text.get_untracked()) else { return };
                save_cli_web(catalog, error, id.clone(), web, sample);
            });
        }
        Label(WEB_NOTE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
    }) };
}

/// Set CLI `id`'s page, or remove it (FR-S21.1 (3)). The demo changes its sample list.
fn save_cli_web(catalog: MutableState<Load>, error: MutableState<Option<String>>, id: String, web: Option<CliWeb>, sample: bool) {
    if sample {
        if let Load::Ready(mut c) = catalog.get_untracked() {
            if let Some(cli) = c.clis.iter_mut().find(|t| t.id == id) {
                cli.web = web;
            }
            catalog.set(Load::Ready(c));
        }
        return;
    }
    send_owner_call(catalog, error, WEB_SAVE_FAILED, move |api: crate::core::api::Api| async move { api.set_cli_web(&id, web.as_ref()).await });
}

/// The register sheet (mockup `tlAddOpen`, `#cli/add`), owner only: the head with the CLI or
/// skill tile, the CLI / Skill switch, the chosen kind's fields and line, for a CLI the 추천 스킬
/// box, and 취소 and 등록. 등록 sends `POST /api/tools/clis` (FR-S18a) and reads the list again;
/// while a field it needs is empty it sends nothing ([`registration`]). Opened from a
/// recommendation (`prefill`, FR-S18b) it is the Skill form with the recommendation's name and
/// CLI and no switch, and 등록 keeps the recommendation's id ([`skill_registration`]); 취소 or
/// closing drops the prefill and sends nothing.
fn RegisterSheet(catalog: MutableState<Load>, error: MutableState<Option<String>>, open: MutableState<bool>, sample: bool, prefill: MutableState<Option<SkillPrefill>>) {
    let p = ember_theme().palette;
    let skill = remember(|| mutable_state_of(false));
    let command = remember(|| mutable_state_of(String::new()));
    let path = remember(|| mutable_state_of(String::new()));
    let web = remember(|| mutable_state_of(String::new()));
    let pre = prefill.get();
    let is_skill = pre.is_some() || skill.get();
    let close = {
        let (o, f) = (open, prefill);
        move || {
            f.set(None);
            o.set(false);
        }
    };
    let w = crate::app::ui::window_size::current_window_size();
    let phone = w.width_dp > 0.0 && w.width_dp <= PHONE_W;
    let body_h = super::components::sheet_body_max_height(w.width_dp, w.height_dp, false, super::components::SHEET_HEADER_CHROME_H);
    let (h, top) = if phone { (SP[3], SP[2]) } else { (SP[4], SP[3]) };
    let field = |label: &str, placeholder: &str, value: MutableState<String>| {
        { use ::compose_rust::ui::Column; Column!(spacing = 6.0, modifier = Modifier::new().fill_max_width(), {
            Label(label, Fs::Sm, Weight::Regular, Some(paint(p.text_2)), Some(1));
            EmberField(FieldOptions {
                fill_max_width: true,
                placeholder: placeholder.to_string(),
                on_value_change: Some(Box::new(move |t| value.set(t))),
                ..Default::default()
            });
        }) };
    };
    EmberSheetSized("", true, SHEET_WIDTH_DEFAULT, false, close, None, || {
        SheetHeadWith(if is_skill { ICON_SPARK_SVG } else { ICON_CMD_SVG }, false, false, ADD_LABEL, ADD_SUBTITLE, None, phone, close);
        { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };
        { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(modifier = Modifier::new().fill_max_width().max_height(body_h), {
            // `.tl-add`: 12 between blocks.
            { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width().padding_each(h, top, h, SP[6]), {
                if let Some(pf) = &pre {
                    // A recommendation's register (FR-S18b): its name and CLI, then the folder.
                    Label(&pf.line(), Fs::Md, Weight::Semibold, None, Some(2));
                    Label(PREFILL_INTRO, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                    field(FIELD_SKILL_DIR, "~/.ember/skills/pr-review", path);
                    Label(ADD_SKILL_INTRO, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                } else {
                    // `.seg.tl-tabs`: CLI or Skill.
                    { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = SP[1], vertical_spacing = SP[1], modifier = Modifier::new().fill_max_width(), content = || {
                        let s = skill;
                        SegChip(PILL_CLI, !is_skill, move || s.set(false));
                        let s = skill;
                        SegChip(PILL_SKILL, is_skill, move || s.set(true));
                    }) };
                    if is_skill {
                        field(FIELD_SKILL_DIR, "~/.ember/skills/pr-review", path);
                        Label(ADD_SKILL_INTRO, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                    } else {
                        field(FIELD_COMMAND, "gh", command);
                        field(FIELD_PATH, "/opt/homebrew/bin/gh", path);
                        field(FIELD_WEB, FIELD_WEB_EXAMPLE, web);
                        if web_address(&web.get()).is_err() {
                            Label(WEB_BAD, Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), None);
                        }
                        Label(ADD_CLI_INTRO, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
                        RecSkillsBox(None, None, None);
                    }
                }
                { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                    AppButton(CANCEL, None, ButtonKind::Default, true, true, false, close);
                    let (c, e) = (catalog, error);
                    let (cmd, pth) = (command, path);
                    let pf = pre.clone();
                    AppButton(REGISTER, None, ButtonKind::Primary, true, true, false, move || {
                        let body = match &pf {
                            Some(pf) => skill_registration(pf, &pth.get_untracked()),
                            None => registration(is_skill, &cmd.get_untracked(), &pth.get_untracked(), &web.get_untracked()),
                        };
                        if let Some(body) = body {
                            register(c, e, body, sample);
                            close();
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
                web: body.web.clone(),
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

/// One labelled field of a register sheet.
fn SheetField(label: &str, placeholder: &str, value: MutableState<String>) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(spacing = 6.0, modifier = Modifier::new().fill_max_width(), {
        Label(label, Fs::Sm, Weight::Regular, Some(paint(p.text_2)), Some(1));
        EmberField(FieldOptions {
            fill_max_width: true,
            placeholder: placeholder.to_string(),
            on_value_change: Some(Box::new(move |t| value.set(t))),
            ..Default::default()
        });
    }) };
}

/// A register sheet's frame (as [`RegisterSheet`]): the head, then `body`, then 취소 and 등록.
/// 등록 runs `submit`, which returns whether it sent, and closes the sheet when it did.
fn AddSheetFrame(svg: &'static str, title: &str, open: MutableState<bool>, body: impl FnOnce(), mut submit: impl FnMut() -> bool + 'static) {
    let p = ember_theme().palette;
    let close = move || open.set(false);
    let w = crate::app::ui::window_size::current_window_size();
    let phone = w.width_dp > 0.0 && w.width_dp <= PHONE_W;
    let body_h = super::components::sheet_body_max_height(w.width_dp, w.height_dp, false, super::components::SHEET_HEADER_CHROME_H);
    let (h, top) = if phone { (SP[3], SP[2]) } else { (SP[4], SP[3]) };
    EmberSheetSized("", true, SHEET_WIDTH_DEFAULT, false, close, None, || {
        SheetHeadWith(svg, false, false, title, ADD_SUBTITLE, None, phone, close);
        { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };
        { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(modifier = Modifier::new().fill_max_width().max_height(body_h), {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width().padding_each(h, top, h, SP[6]), {
                body();
                { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                    AppButton(CANCEL, None, ButtonKind::Default, true, true, false, move || open.set(false));
                    AppButton(REGISTER, None, ButtonKind::Primary, true, true, false, move || {
                        if submit() {
                            open.set(false);
                        }
                    });
                }) };
            }) };
        }) };
    });
}

/// 연동 추가 (mockup `data-intadd`), owner only: the provider, a name and the server's connection
/// name. 등록 sends `POST /api/tools/integrations` and reads the list again.
fn IntegrationSheet(catalog: MutableState<Load>, error: MutableState<Option<String>>, open: MutableState<bool>, sample: bool) {
    let p = ember_theme().palette;
    let provider = remember(|| mutable_state_of(INT_PROVIDERS[0].0));
    let name = remember(|| mutable_state_of(String::new()));
    let connection = remember(|| mutable_state_of(String::new()));
    let chosen = provider.get();
    let body = || {
        { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = SP[1], vertical_spacing = SP[1], modifier = Modifier::new().fill_max_width(), content = || {
            for (value, label) in INT_PROVIDERS {
                SegChip(label, chosen == value, move || provider.set(value));
            }
        }) };
        SheetField(FIELD_INT_NAME, "팀 캘린더", name);
        SheetField(FIELD_INT_CONNECTION, "team", connection);
        Label(INT_ADD_INTRO, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
    };
    AddSheetFrame(ICON_CALENDAR_SVG, INT_ADD_LABEL, open, body, move || {
        let Some(req) = integration_registration(provider.get_untracked(), &name.get_untracked(), &connection.get_untracked()) else {
            return false;
        };
        if sample {
            if let Load::Ready(mut c) = catalog.get_untracked() {
                c.integrations.push(ToolEntry { id: req.id.clone(), name: req.name.clone(), ..Default::default() });
                catalog.set(Load::Ready(c));
            }
            return true;
        }
        send_owner_call(catalog, error, REGISTER_FAILED, move |api: crate::core::api::Api| async move { api.register_integration(&req).await.map(|_| ()) });
        true
    });
}

/// MCP 서버 추가 (mockup `data-tladd="mcp"`), owner only: stdio (a command and its arguments) or
/// HTTP (an endpoint). 등록 sends `POST /api/mcp` (FR-A7) and reads the list again.
fn McpSheet(catalog: MutableState<Load>, error: MutableState<Option<String>>, open: MutableState<bool>, sample: bool) {
    let p = ember_theme().palette;
    let http = remember(|| mutable_state_of(false));
    let name = remember(|| mutable_state_of(String::new()));
    let target = remember(|| mutable_state_of(String::new()));
    let is_http = http.get();
    let body = || {
        { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = SP[1], vertical_spacing = SP[1], modifier = Modifier::new().fill_max_width(), content = || {
            SegChip(MCP_STDIO, !is_http, move || http.set(false));
            SegChip(MCP_HTTP, is_http, move || http.set(true));
        }) };
        SheetField(FIELD_MCP_NAME, "Playwright", name);
        if is_http {
            SheetField(FIELD_MCP_URL, "https://mcp.example.com/mcp", target);
        } else {
            SheetField(FIELD_MCP_COMMAND, "npx @playwright/mcp", target);
        }
        Label(MCP_ADD_INTRO, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
    };
    AddSheetFrame(ICON_SERVER_SVG, MCP_ADD_LABEL, open, body, move || {
        let Some(req) = mcp_registration(http.get_untracked(), &name.get_untracked(), &target.get_untracked()) else {
            return false;
        };
        if sample {
            if let Load::Ready(mut c) = catalog.get_untracked() {
                let detail = req.url.clone().unwrap_or_else(|| format!("{} · {}", req.transport, req.command));
                c.mcp_servers.push(ToolEntry { id: req.name.to_lowercase(), name: req.name.clone(), detail: Some(detail), ..Default::default() });
                catalog.set(Load::Ready(c));
            }
            return true;
        }
        send_owner_call(catalog, error, REGISTER_FAILED, move |api: crate::core::api::Api| async move { api.register_mcp(&req).await });
        true
    });
}

/// Send one owner call, then read the list again; a refusal says so after `failed` (an owner
/// refusal also opens the owner claim again).
fn send_owner_call<F, Fut>(catalog: MutableState<Load>, error: MutableState<Option<String>>, failed: &'static str, call: F)
where
    F: FnOnce(crate::core::api::Api) -> Fut,
    Fut: std::future::Future<Output = crate::core::api::ApiResult<()>> + Send + 'static,
{
    error.set(None);
    let Some(s) = try_services() else {
        error.set(Some(failed.to_string()));
        return;
    };
    let work = call(s.client.api().clone());
    run_shared(
        async move { work.await.map_err(|e| (e.is_owner_required(), e.to_string())) },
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

/// `.tl-meta`: the three summary tiles side by side (stacked on a phone), each on `surface-2`.
fn MetaTiles(tiles: &[MetaTile; 3], phone: bool) {
    let p = ember_theme().palette;
    let parts: Vec<Part> = tiles
        .iter()
        .map(|t| -> Part {
            Box::new(move || {
                { use ::compose_rust::ui::Column; Column!(spacing = 2.0, modifier = Modifier::new().fill_max_width().background(paint(p.surface_2)).squircle(CORNER_MD).padding_xy(SP[2], 10.0), {
                    Label(&t.head, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                    Label(&t.line, Fs::Sm, Weight::Medium, None, None);
                }) };
            })
        })
        .collect();
    { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width().padding_each(0.0, SP[0], 0.0, SP[0]), content = || {
        Cols(if phone { 1 } else { 3 }, SP[1], parts);
    }) };
}

/// A sheet group: `.tl-h3` 16 above, its hint, then its rows (no gap: each row pads itself and a
/// `line` divides them).
fn Group(title: &str, hint: Option<&str>, rows: impl FnOnce()) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(spacing = SP[0], modifier = Modifier::new().fill_max_width().padding_each(0.0, SP[1], 0.0, 0.0), {
        Label(title, Fs::Md, Weight::Semibold, None, Some(1));
        if let Some(h) = hint {
            Label(h, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
        }
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width(), content = rows) };
    }) };
}

/// `.tl-arow`'s top border, between rows (not above the first).
fn Divider(index: usize) {
    if index > 0 {
        { use ::compose_rust::ui::Separator; Separator!(Some(paint(ember_theme().palette.line))) };
    }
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
            send_edit(catalog, error, target.clone(), edit, sample);
        }
    }
}

/// `.tl-eff` (mockup `tlEffChip`): the effective mode's dot and short name in its colour, then the
/// reason muted, on `surface-2`; 170 wide beside a control, as wide as it needs on a phone.
fn EffChip(e: EffectiveMode, phone: bool) {
    let p = ember_theme().palette;
    let (strong, _) = mode_colors(e.mode);
    let frame = Modifier::new().height(24.0).padding_xy(9.0, 0.0).background(paint(p.surface_2)).shape_role(ShapeRole::Full);
    let frame = if phone { frame } else { frame.width(170.0) };
    { use ::compose_rust::ui::Row; Row!(spacing = 5.0, alignment = Alignment::CenterStart, modifier = frame, {
        ModeDot(strong);
        Label(mode_short(e.mode), Fs::Xs, Weight::Semibold, Some(paint(strong)), Some(1));
        Label(&why(e), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
    }) };
}

/// What leads an access row: a 30 dp tile with a glyph (`.sm-tile`, a project, the default, a
/// tool) or the picture of an agent kind or a session.
enum Lead<'a> {
    Tile(&'static str),
    Avatar(&'a str, &'a str),
}

/// `.tl-tri`: 허용, 확인, 차단 as one segmented control (a `line` pill around 28 dp segments). The
/// explicit mode is filled with its soft colour; an unset session row outlines the mode it
/// follows; a mode looser than the session's cap is faint and not pressable; a row its project or
/// agent denies is dimmed as a whole and shows 차단. Pressing the chosen mode again resets it.
fn ModeSegment(t: &Tri, editable: bool, on_press: impl Fn(&Tri, ToolMode) + Clone + 'static) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Row; Row!(spacing = 2.0, alignment = Alignment::CenterStart, modifier = Modifier::new()
            .padding(2.0)
            .background(paint(p.surface))
            .border(1.0, paint(p.line))
            .shape_role(ShapeRole::Full)
            .alpha(if t.locked { 0.55 } else { 1.0 }), {
        for m in MODES {
            let (strong, soft) = mode_colors(m);
            let chosen = t.explicit == Some(m) || (t.locked && m == ToolMode::Deny);
            let ghost = !chosen && !t.locked && t.explicit.is_none() && t.follow == Some(m);
            let capped = !t.locked && !t.offers(m);
            let fg = if chosen || ghost { strong } else { p.muted };
            let mut seg = Modifier::new()
                .height(28.0)
                .min_width(46.0)
                .padding_xy(10.0, 0.0)
                .shape_role(ShapeRole::Full)
                .role(Role::RadioButton)
                .checked(chosen);
            if chosen {
                seg = seg.background(paint(soft));
            }
            if ghost {
                seg = seg.border(1.0, paint(strong));
            }
            let label = move || Label(mode_short(m), Fs::Xs, Weight::Medium, Some(paint(fg)), Some(1));
            if editable && t.offers(m) {
                let tri = t.clone();
                let op = on_press.clone();
                ClickableOn(seg, Some(if chosen { soft } else { p.surface }), Alignment::Center, move || op(&tri, m), label);
            } else {
                { use ::compose_rust::ui::Box; Box!(modifier = seg.disabled(true).alpha(if capped { 0.4 } else { 1.0 }), alignment = Alignment::Center, content = label) };
            }
        }
    }) };
}

/// `.tl-arow`: the lead, the name over its caption (red on a locked session), the segmented
/// control and, for a session, the effective chip. On a phone the control (and the chip) take a
/// second line, the control at the right.
fn AccessRow(lead: Lead<'_>, name: &str, t: &Tri, effective: Option<EffectiveMode>, editable: bool, phone: bool, on_press: impl Fn(&Tri, ToolMode) + Clone + 'static) {
    let p = ember_theme().palette;
    let head = || {
        match &lead {
            Lead::Tile(svg) => {
                let svg: &'static str = svg;
                { use ::compose_rust::ui::Box; Box!(alignment = Alignment::Center, modifier = Modifier::new().size(30.0, 30.0).background(paint(p.surface_2)).border(1.0, paint(p.line)).squircle(CORNER_SM), content = move || {
                    NavIcon(svg, p.text_2.to_argb(), 16.0);
                }) };
            }
            Lead::Avatar(n, harness) => Avatar(n, harness, 30.0),
        }
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
            Label(name, Fs::Sm, Weight::Semibold, Some(paint(if t.locked { p.muted } else { p.text })), Some(1));
            Label(&t.caption, Fs::Xs, Weight::Regular, Some(paint(if t.locked { p.red.strong } else { p.muted })), Some(1));
        }) };
    };
    if phone {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[0], modifier = Modifier::new().fill_max_width().padding_xy(0.0, SP[1]), {
            { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), content = head) };
            { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                match effective {
                    Some(e) => {
                        ModeSegment(t, editable, on_press);
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                        EffChip(e, true);
                    }
                    None => {
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                        ModeSegment(t, editable, on_press);
                    }
                }
            }) };
        }) };
    } else {
        { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().padding_xy(0.0, SP[1]), {
            head();
            ModeSegment(t, editable, on_press);
            if let Some(e) = effective {
                EffChip(e, false);
            }
        }) };
    }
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
                    let phone = crate::app::ui::window_size::current_window_size().width_dp <= PHONE_W;
                    for (i, r) in rows.into_iter().enumerate() {
                        Divider(i);
                        let target = SheetTarget { kind, id: r.id.clone() };
                        let on_press = press_handler(catalog, error, target.clone(), editable, sample);
                        let shown = Tri { caption: r.caption.clone(), ..r.tri.clone() };
                        AccessRow(Lead::Tile(glyph_svg(r.glyph)), &r.name, &shown, r.effective, editable, phone, on_press);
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
        for want in ["도구", "연동", "MCP 서버", "CLI & Skill", "Playwright", "kubectl", "Slack", "Google 캘린더", "접근 권한", RULE_NOTE] {
            assert!(text.contains(want), "{want}");
        }
        // The owner registers in every section: an integration (`POST /api/tools/integrations`),
        // an MCP server (`POST /api/mcp`) and a CLI or a skill (FR-S18a).
        for want in [ADD_LABEL, INT_ADD_LABEL, MCP_ADD_LABEL] {
            assert!(text.contains(want), "{want}: {text}");
        }
        // The integration section's line counts what is connected and what needs attention.
        assert!(text.contains("3개 연결 · 1개 주의 · 외부 신호가 팀원의 일이 됩니다"), "{text}");
        // A card's account and sync line come from the server's detail.
        assert!(text.contains("ncmnd13") && text.contains("5분 전 동기화"));
        // The access chips (mockup `tlSum`): what applies to the sessions, and 개별 N for the
        // agent and session settings (FR-S14's three levels).
        assert!(text.contains("허용 ") && text.contains("확인 ") && text.contains("차단 "));
        assert!(text.contains("개별 "), "slack's codex setting counts as an individual one");
        // FR-X8: server CLIs run on the server, relayed to the node terminal.
        assert!(text.contains(SERVER_NOTE) && text.contains(RELAY_NOTE) && text.contains(SERVER_SUB));
        // FR-S18: the same section holds skills, each with its `Skill` pill, the CLIs with `CLI`
        // and their version, and the section line counts both.
        assert!(text.contains("gh-pr") && text.contains(PILL_SKILL) && text.contains(PILL_CLI) && text.contains("2.62.0"));
        assert!(text.contains("CLI 5개 · Skill 2개"), "{text}");
        // The GitHub row carries the FR-L35 card, marked as a sample in the demo.
        assert!(text.contains(GITHUB_NAME));
        assert!(text.contains("(예시)"));
        assert!(text.contains(CI_RULE_WHEN));
    }

    #[Composable]
    fn github_ok() {
        let ui = remember(|| SharedUi::new(crate::app::prefs::Prefs::default()));
        let s = crate::app::ui::github_card::sample_github_state(crate::app::ui::github_card::GithubSampleKind::Ok);
        GithubCardBody(&ui, &GithubCard::from_state(Some(&s)), true, None);
    }

    #[Composable]
    fn github_warn() {
        let ui = remember(|| SharedUi::new(crate::app::prefs::Prefs::default()));
        let s = crate::app::ui::github_card::sample_github_state(crate::app::ui::github_card::GithubSampleKind::Warn);
        GithubCardBody(&ui, &GithubCard::from_state(Some(&s)), true, None);
    }

    #[Composable]
    fn github_off() {
        let ui = remember(|| SharedUi::new(crate::app::prefs::Prefs::default()));
        let s = crate::app::ui::github_card::sample_github_state(crate::app::ui::github_card::GithubSampleKind::Off);
        GithubCardBody(&ui, &GithubCard::from_state(Some(&s)), true, None);
    }

    #[Composable]
    fn github_none() {
        let ui = remember(|| SharedUi::new(crate::app::prefs::Prefs::default()));
        GithubCardBody(&ui, &GithubCard::from_state(None), false, None);
    }

    #[test]
    fn fr_l38_tools_screen_renders_the_github_card_states() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let ok = text_of(github_ok);
        assert!(ok.contains("연결됨") && ok.contains("GitHub 연결됨 (예시)") && ok.contains("demo/ember"), "{ok}");
        // The big numbers, the CI strip's line and 규칙 (mockup `.int-stats`, `.int-ci`).
        for want in ["열린 PR", "CI 통과율", "86%", "최근 CI 4회 · demo/ember", "demo/notes", RULES] {
            assert!(ok.contains(want), "{want}: {ok}");
        }
        assert!(!ok.contains("방법 보기"));
        let warn = text_of(github_warn);
        assert!(warn.contains("재인증 필요") && warn.contains("방법 보기"), "{warn}");
        assert!(!warn.contains(RULES), "방법 보기 takes 규칙's place while it is not connected");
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
        AccessSheet(&entry, &target, &sample_dir(), false, true, None, None, c, err, sheet);
    }

    #[Composable]
    fn tools_probe_read_only() {
        let ui = remember(|| SharedUi::new(crate::app::prefs::Prefs::default()));
        let c = remember(|| mutable_state_of(Load::Ready(crate::app::demo::tools_catalog())));
        ToolsScreenWith(&ui, c, sample_dir(), false, true);
    }

    #[test]
    fn fr_s18a_only_the_owner_sees_the_register_button() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let text = text_of(tools_probe_read_only);
        assert!(text.contains("CLI & Skill") && !text.contains(ADD_LABEL), "{text}");
        assert!(!text.contains(INT_ADD_LABEL) && !text.contains(MCP_ADD_LABEL), "{text}");
    }

    #[Composable]
    fn int_add_probe() {
        let c = remember(|| mutable_state_of(Load::Ready(crate::app::demo::tools_catalog())));
        let err = remember(|| mutable_state_of(None::<String>));
        let open = remember(|| mutable_state_of(true));
        IntegrationSheet(c, err, open, true);
    }

    #[Composable]
    fn mcp_add_probe() {
        let c = remember(|| mutable_state_of(Load::Ready(crate::app::demo::tools_catalog())));
        let err = remember(|| mutable_state_of(None::<String>));
        let open = remember(|| mutable_state_of(true));
        McpSheet(c, err, open, true);
    }

    #[test]
    fn fr_l38_the_integration_and_mcp_register_sheets_have_their_fields() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let int = text_of(int_add_probe);
        for want in [INT_ADD_LABEL, FIELD_INT_NAME, FIELD_INT_CONNECTION, INT_ADD_INTRO, "Google 캘린더", "Slack", "Discord", "Gmail", CANCEL, REGISTER] {
            assert!(int.contains(want), "{want}: {int}");
        }
        let mcp = text_of(mcp_add_probe);
        for want in [MCP_ADD_LABEL, MCP_STDIO, MCP_HTTP, FIELD_MCP_NAME, FIELD_MCP_COMMAND, MCP_ADD_INTRO, CANCEL, REGISTER] {
            assert!(mcp.contains(want), "{want}: {mcp}");
        }
    }

    /// The access sheet of a CLI & Skill row of the demo, by id.
    fn cli_sheet(id: &str) {
        let held = crate::app::demo::tools_catalog();
        let c = remember(|| mutable_state_of(Load::Ready(crate::app::demo::tools_catalog())));
        let entry = held.clis.iter().find(|t| t.id == id).unwrap().clone();
        let target = SheetTarget { kind: ToolKind::Cli, id: entry.id.clone() };
        let err = remember(|| mutable_state_of(None::<String>));
        let sheet = remember(|| mutable_state_of(Some(target.clone())));
        let recs = shows_rec_skills(ToolKind::Cli, &entry).then(|| rec_skills(&held, &entry));
        AccessSheet(&entry, &target, &sample_dir(), true, true, recs, None, c, err, sheet);
    }

    /// The 웹 화면 box of a CLI that serves `web`, as the owner (`editable`) or another member.
    fn web_box(web: Option<CliWeb>, editable: bool) {
        let c = remember(|| mutable_state_of(Load::Ready(crate::app::demo::tools_catalog())));
        let err = remember(|| mutable_state_of(None::<String>));
        let entry = ToolEntry { id: "jupyter".into(), name: "jupyter".into(), web, ..Default::default() };
        CliWebBox(&entry, editable, true, c, err);
    }

    fn lab(screen: Option<&str>) -> Option<CliWeb> {
        Some(CliWeb { port: 8888, path: "/lab".into(), screen: screen.map(str::to_string) })
    }

    #[Composable]
    fn web_listening_member() {
        web_box(lab(Some("cli-jupyter")), false);
    }

    #[Composable]
    fn web_idle_member() {
        web_box(lab(None), false);
    }

    #[Composable]
    fn web_none_owner() {
        web_box(None, true);
    }

    #[test]
    fn fr_s21_1_a_clis_sheet_opens_its_page_or_says_why_not() {
        let _guard = crate::app::services::test_guard();
        let listening = text_of(web_listening_member);
        for want in [WEB_HEAD, "8888/lab", crate::app::web_window::OPEN_ROW] {
            assert!(listening.contains(want), "{want}: {listening}");
        }
        assert!(!listening.contains(WEB_IDLE) && !listening.contains(WEB_SAVE), "only the owner edits: {listening}");
        let idle = text_of(web_idle_member);
        assert!(idle.contains("8888/lab") && idle.contains(WEB_IDLE) && idle.contains(WEB_CHECK), "{idle}");
        assert!(!idle.contains(crate::app::web_window::OPEN_ROW), "{idle}");
        let none = text_of(web_none_owner);
        for want in [WEB_NONE, FIELD_WEB, WEB_SAVE] {
            assert!(none.contains(want), "{want}: {none}");
        }
    }

    #[test]
    fn fr_s21_1_the_box_is_in_a_clis_sheet_and_not_in_a_skills() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        assert!(text_of(gh_sheet_probe).contains(WEB_NONE));
        assert!(!text_of(skill_sheet_probe).contains(WEB_NONE));
    }

    #[Composable]
    fn gh_sheet_probe() {
        cli_sheet("gh");
    }

    #[Composable]
    fn skill_sheet_probe() {
        cli_sheet("pdf");
    }

    #[Composable]
    fn no_recs_probe() {
        let held = crate::app::demo::tools_catalog();
        let c = remember(|| mutable_state_of(Load::Ready(crate::app::demo::tools_catalog())));
        let entry = held.clis.iter().find(|t| t.id == "gh").unwrap().clone();
        let target = SheetTarget { kind: ToolKind::Cli, id: entry.id.clone() };
        let err = remember(|| mutable_state_of(None::<String>));
        let sheet = remember(|| mutable_state_of(Some(target.clone())));
        AccessSheet(&entry, &target, &sample_dir(), true, true, Some(Vec::new()), None, c, err, sheet);
    }

    #[test]
    fn fr_s18b_no_recommendations_shows_the_none_line() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let text = text_of(no_recs_probe);
        assert!(text.contains(REC_SKILLS_HEAD) && text.contains(REC_NONE), "{text}");
        assert!(!text.contains(REC_REGISTER), "nothing to register: {text}");
    }

    /// The states of [`rec_register_probe`], read by the test after each frame.
    type RegisterStates = (MutableState<Load>, MutableState<Option<SkillPrefill>>, MutableState<bool>, MutableState<Option<SheetTarget>>);

    thread_local! {
        static REGISTER_STATES: std::cell::RefCell<Option<RegisterStates>> = const { std::cell::RefCell::new(None) };
    }

    /// The tail of [`ToolsScreenWith`] for the owner: gh's access sheet with its recommendations,
    /// and the register sheet once something opens it.
    #[Composable]
    fn rec_register_probe() {
        let c = remember(|| mutable_state_of(Load::Ready(crate::app::demo::tools_catalog())));
        let err = remember(|| mutable_state_of(None::<String>));
        let sheet = remember(|| mutable_state_of(Some(SheetTarget { kind: ToolKind::Cli, id: "gh".into() })));
        let add = remember(|| mutable_state_of(false));
        let prefill = remember(|| mutable_state_of(None::<SkillPrefill>));
        REGISTER_STATES.with(|s| *s.borrow_mut() = Some((c, prefill, add, sheet)));
        if let (Load::Ready(held), Some(target)) = (c.get(), sheet.get()) {
            let entry = held.clis.iter().find(|t| t.id == target.id).unwrap().clone();
            let recs = Some(rec_skills(&held, &entry));
            AccessSheet(&entry, &target, &sample_dir(), true, true, recs, Some(RecRegister { prefill, add, sheet }), c, err, sheet);
        }
        if add.get() {
            RegisterSheet(c, err, add, true, prefill);
        }
    }

    /// The texts on screen and the click handler of the nearest clickable ancestor of each text,
    /// kept across frames (node ids stay the same).
    #[derive(Default)]
    struct Screen {
        text: std::collections::HashMap<u32, String>,
        parent: std::collections::HashMap<u32, u32>,
        click: std::collections::HashMap<u32, u64>,
    }

    impl Screen {
        fn read(&mut self, bytes: &[u8]) {
            use compose_rust::protocol::{Mutation, PropertyValue};
            use compose_rust::schema::PropertyKind;
            for m in decode_batch(bytes).expect("decode") {
                match m {
                    Mutation::SetProp { node_id, property: PropertyKind::Text, value: PropertyValue::String(s) } => {
                        self.text.insert(node_id, s.to_string());
                    }
                    Mutation::SetProp { node_id, property: PropertyKind::OnClick, value: PropertyValue::Integer(h) } => {
                        self.click.insert(node_id, h as u64);
                    }
                    Mutation::Insert { parent_id, node_id, .. } => {
                        self.parent.insert(node_id, parent_id);
                    }
                    Mutation::Remove { node_id } => {
                        // The node and everything under it leave the screen.
                        let gone: Vec<u32> = self
                            .text
                            .keys()
                            .copied()
                            .filter(|n| {
                                let mut at = *n;
                                loop {
                                    if at == node_id {
                                        return true;
                                    }
                                    match self.parent.get(&at) {
                                        Some(up) => at = *up,
                                        None => return false,
                                    }
                                }
                            })
                            .collect();
                        for n in gone {
                            self.text.remove(&n);
                        }
                    }
                    _ => {}
                }
            }
        }

        fn has(&self, want: &str) -> bool {
            self.text.values().any(|t| t == want)
        }

        fn click(&mut self, host: &mut Host, label: &str) {
            let mut node = *self.text.iter().find(|(_, t)| t.as_str() == label).unwrap_or_else(|| panic!("no text {label}")).0;
            let handler = loop {
                if let Some(h) = self.click.get(&node) {
                    break *h;
                }
                node = *self.parent.get(&node).unwrap_or_else(|| panic!("{label} has no clickable ancestor"));
            };
            let event = compose_rust::protocol::HostEvent::new(node, handler, compose_rust::EventPayload::Clicked);
            let (bytes, _) = host.dispatch(event).expect("click");
            self.read(bytes);
        }
    }

    fn register_states() -> RegisterStates {
        REGISTER_STATES.with(|s| (*s.borrow()).expect("composed"))
    }

    fn cli_rows(c: MutableState<Load>) -> usize {
        match c.get_untracked() {
            Load::Ready(c) => c.clis.len(),
            _ => panic!("the catalog is loaded"),
        }
    }

    #[test]
    fn fr_s18b_register_click_opens_prefilled_form_and_waits_for_confirm() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let mut host = Host::new(|| Box::new(Recomposer::new(rec_register_probe)));
        let mut screen = Screen::default();
        screen.read(host.rebuild().expect("rebuild"));
        let (catalog, prefill, add, sheet) = register_states();
        let rows = cli_rows(catalog);
        // gh's recommendations: gh-pr is registered, PR 리뷰 is not and has the one 스킬 등록.
        assert!(screen.has("gh-pr") && screen.has("PR 리뷰") && screen.has(REC_REGISTER));

        screen.click(&mut host, REC_REGISTER);
        screen.read(host.render_frame(1).expect("frame"));
        let want = SkillPrefill { id: "pr-review".into(), name: "PR 리뷰".into(), cli: "gh".into() };
        assert_eq!(prefill.get_untracked(), Some(want.clone()));
        assert!(add.get_untracked() && sheet.get_untracked().is_none(), "the access sheet closes and the register sheet opens");
        assert!(screen.has(&want.line()) && screen.has(PREFILL_INTRO) && screen.has(FIELD_SKILL_DIR), "the Skill form, prefilled");
        assert!(!screen.has(PILL_CLI), "no CLI / Skill switch for a recommendation");
        assert_eq!(cli_rows(catalog), rows, "opening the form registers nothing");

        // 등록 with no folder sends nothing and keeps the form.
        screen.click(&mut host, REGISTER);
        screen.read(host.render_frame(2).expect("frame"));
        assert_eq!(cli_rows(catalog), rows);
        assert!(add.get_untracked() && prefill.get_untracked().is_some());

        // 취소 drops the prefill and sends nothing.
        screen.click(&mut host, CANCEL);
        screen.read(host.render_frame(3).expect("frame"));
        assert!(!add.get_untracked() && prefill.get_untracked().is_none());
        assert_eq!(cli_rows(catalog), rows);
    }

    #[test]
    fn fr_s18a_a_clis_sheet_shows_its_recommended_skills() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let text = text_of(gh_sheet_probe);
        // The head (mockup `tlDraw`) and the 추천 스킬 box with what gh's registration reported.
        for want in ["CLI & Skill · 2.62.0 · 서버에서 실행", REC_SKILLS_HEAD, REC_SKILLS_NOTE, "gh-pr", "PR 리뷰", REC_REGISTERED, REC_NOT_REGISTERED] {
            assert!(text.contains(want), "{want}: {text}");
        }
        assert!(text.contains(kind_intro(ToolKind::Cli)));
        // A skill's sheet has its own line and no 추천 스킬.
        let skill = text_of(skill_sheet_probe);
        assert!(skill.contains(SKILL_INTRO) && skill.contains("CLI & Skill · Skill · 1.0.0"), "{skill}");
        assert!(!skill.contains(REC_SKILLS_HEAD));
    }

    #[Composable]
    fn register_probe() {
        let c = remember(|| mutable_state_of(Load::Ready(crate::app::demo::tools_catalog())));
        let err = remember(|| mutable_state_of(None::<String>));
        let open = remember(|| mutable_state_of(true));
        let prefill = remember(|| mutable_state_of(None::<SkillPrefill>));
        RegisterSheet(c, err, open, true, prefill);
    }

    #[test]
    fn fr_s18a_the_register_sheet_has_the_cli_fields_and_the_recommended_skill_spot() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let text = text_of(register_probe);
        for want in [ADD_LABEL, ADD_SUBTITLE, PILL_CLI, PILL_SKILL, FIELD_COMMAND, FIELD_PATH, FIELD_WEB, ADD_CLI_INTRO, REC_SKILLS_HEAD, REC_SKILLS_NOTE, CANCEL, REGISTER] {
            assert!(text.contains(want), "{want}: {text}");
        }
        // Nothing is reported before a CLI is registered, so the box lists nothing.
        assert!(!text.contains(REC_REGISTERED) && !text.contains(REC_NONE));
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
        // The head: the name over `kind · detail`, and the state pill.
        assert!(text.contains("연동 · DarkPyonix · 1분 전 동기화") && text.contains("연결됨"), "{text}");
        // The three summary tiles (demo-s9, named only in GitHub's access, counts as a session).
        for want in ["프로젝트 2", "에이전트 1", "세션 3 (실제 적용)"] {
            assert!(text.contains(want), "{want}: {text}");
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
        // The effective chip draws the mode and its reason apart (mockup `.tl-eff`).
        for want in [SESSION_SCOPE_INTRO, "Playwright", "프로젝트 허용 · Codex 미설정", "세션 차단", "에이전트에서 확인", "프로젝트 허용"] {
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
        for want in ["fn GithubCardBody(", "fn CiRuleRow(", "fn CiBar(", "GithubCard::from_state(", "sample_header(", "CiRuleRow();"] {
            assert!(prod.contains(want), "{want}");
        }
    }
}
