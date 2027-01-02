//! compose-rust version of the Project screen (#220 phase 5; FR-L1 to FR-L4, FR-L24, FR-L26,
//! `docs/DESIGN.md` section 6.2): the computer strip, a grid of project boxes with their team
//! members, the full view of one project and its settings sheet.
//!
//! The decisions (boxes, members, ordering, filters, deck, settings rules) are `ui::project`'s
//! plain functions, used as they are. The settings sheet saves name, repository, default
//! branch, new member defaults, character style, leader session and profile override per harness
//! with `PATCH /api/projects/{name}` (FR-L26, #327, #384). The danger zone archives and restores
//! with the same PATCH and deletes with `DELETE /api/projects/{name}` after archiving and a
//! second tap. The full view's 루틴 and 채널 tiles list the project's server routines and
//! channels and open their screens.

#![allow(non_snake_case)]

use compose_rust::runtime::{launched_effect, mutable_state_of, remember, remember_with_key, MutableState};
use compose_rust::ui as cu;
use compose_rust::ui::Modifier;
use compose_rust::{Alignment, ColorRole, Paint, ShapeRole};

use crate::core::wire::Project;
use crate::core::LauncherStatus;

pub use crate::app::ui::project::{
    agent_options, build_patch, deck_avatars, deck_names, DECK_AVATARS, DECK_NAMES, strip_arrow_enabled, strip_arrows_visible, strip_scroll_target, chip_line, computer_chips, danger_allowed, danger_rows, mode_options, patch_error_message, deck_count, deck_label, display_name, filter_members,
    is_default_project, leader_choice_visible, part_supported, project_boxes, project_boxes_with_archived,
    reach_pill, status_pill, validate_settings, visible_tiles, ComputerChip, Member, MemberFilter,
    effective_style, follow_rename, override_harnesses, override_label, override_options, pick_override, AccountsState, CloseAction, SettingsGuard, DISCARD_QUESTION,
    create_error_message, NewProjectDraft, NewProjectOutcome, ProjectBox, SettingsDraft, SettingsPart, MAX_TILES, NOT_YET, SETTINGS_SAVE_AVAILABLE, SOON,
};
use super::characters::{CharState, Character, StylePicker};
use super::components::{
    AppButton, ButtonKind, Clickable, NamedClickable, EmberField, EmberSheetFooted, EmberSheetSized, SHEET_WIDTH_DEFAULT, FieldOptions, FilterChip,
    IconButton, InkIconButton, Label, Pill, PillTone, PopKind, PopMenu, PopRow, PopoverMenu, SearchField, SearchFieldFocus, SearchFieldKbd, Select,
};
use super::home::{content_width, fit_label, ring_image, text_px, Cols, Part};
use super::notice;
use super::shell::{self, NavIcon};
use super::theme::*;
use crate::app::model::status_rank;
use crate::core::api::IdeLaunch;
use crate::app::services::{run_shared, services};
use crate::app::ui::project::{
    archive_patch, danger_hint, danger_rows_for, delete_armed, delete_error_message, delete_step, full_after_removal,
    is_owner_refusal, member_default_mode_choices, member_default_mode_label, member_default_model_choices,
    member_default_model_label, project_channel_tile, project_links_from, project_routine_tile, ChannelTileLoad,
    DeleteStep, ProjectLinks, TileLoad,
};
use crate::app::ui::coexist::{shared_ui, SharedUi};
use crate::app::ui::shell::NavMenu;

// ---------------------------------------------------------------------------------------------
// Layout decisions (project.css breakpoints, on the window width)
// ---------------------------------------------------------------------------------------------

/// Project box columns: 3 above 1279, 2 above 900, 1 below (`.pgrid`).
pub fn grid_cols(width_dp: f32) -> usize {
    if width_dp > 1279.0 {
        3
    } else if width_dp > 900.0 {
        2
    } else {
        1
    }
}

/// Member tile columns inside a box: 2, 1 on a phone (`.pbox-team`).
pub fn team_cols(width_dp: f32) -> usize {
    if width_dp > 560.0 {
        2
    } else {
        1
    }
}

/// The full view puts the routine and channel cards beside the members above 900 px.
pub fn full_two_columns(width_dp: f32) -> bool {
    width_dp > 900.0
}

/// The colour of a status in the donut and the stats (`teamSegs`).
fn status_color(s: LauncherStatus, p: &Palette) -> compose_rust::Color {
    match s {
        LauncherStatus::Running => p.blue.strong,
        LauncherStatus::WaitingForApproval => p.orange.strong,
        LauncherStatus::FinishedUnread => p.sky.strong,
        LauncherStatus::Finished => p.grey.strong,
        LauncherStatus::Failed => p.red.strong,
        _ => p.grey.strong,
    }
}

/// The five segments of a project's team, in the mockup's order: (label, status, count).
pub fn team_segments(members: &[Member]) -> Vec<(&'static str, LauncherStatus, usize)> {
    let n = |s: LauncherStatus| members.iter().filter(|m| m.status == s).count();
    vec![
        ("실행", LauncherStatus::Running, n(LauncherStatus::Running)),
        ("승인 대기", LauncherStatus::WaitingForApproval, n(LauncherStatus::WaitingForApproval)),
        ("새 결과", LauncherStatus::FinishedUnread, n(LauncherStatus::FinishedUnread)),
        ("완료", LauncherStatus::Finished, n(LauncherStatus::Finished)),
        ("실패", LauncherStatus::Failed, n(LauncherStatus::Failed)),
    ]
}

/// The members of one status in the full view's list, in the mockup's group order (`memberList`).
pub fn grouped(members: &[Member]) -> Vec<(LauncherStatus, Vec<Member>)> {
    let mut groups: Vec<(LauncherStatus, Vec<Member>)> = Vec::new();
    for m in members {
        match groups.iter_mut().find(|(s, _)| *s == m.status) {
            Some((_, v)) => v.push(m.clone()),
            None => groups.push((m.status, vec![m.clone()])),
        }
    }
    groups.sort_by_key(|g| std::cmp::Reverse(status_rank(g.0)));
    groups
}

/// Whether a project box matches the search text: its name or one of its members.
pub fn box_matches(b: &ProjectBox, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty()
        || b.name.to_lowercase().contains(&q)
        || b.members.iter().any(|m| m.name.to_lowercase().contains(&q) || m.task.to_lowercase().contains(&q))
}

/// Greedy line breaking for the stats: the indices of `widths` per line, `gap` apart, in `avail`.
pub fn wrap_lines(widths: &[f32], gap: f32, avail: f32) -> Vec<Vec<usize>> {
    let mut lines: Vec<Vec<usize>> = Vec::new();
    let mut used = 0.0;
    for (i, w) in widths.iter().enumerate() {
        match lines.last_mut() {
            Some(line) if used + gap + w <= avail => {
                line.push(i);
                used += gap + w;
            }
            _ => {
                lines.push(vec![i]);
                used = *w;
            }
        }
    }
    lines
}

/// The width of one stat: the 8 px mark, the number and the label, 4 px apart.
pub fn stat_width(n: usize, label: &str) -> f32 {
    8.0 + 4.0 + text_px(&n.to_string(), Fs::Md.size()) + 4.0 + text_px(label, Fs::Md.size())
}

/// The computer chip's second line: the status, the OS its node announced and the running
/// members (`온라인 · macOS 15.2 · 실행 2`, FR-X10a, FR-X7b), the same line as the pure model's
/// [`crate::app::ui::project::chip_line`]. The project count is left out because the 180 px
/// line cut it (#490); the monitor sheet lists the projects.
pub fn chip_sub(c: &ComputerChip) -> String {
    crate::app::ui::project::chip_line(c)
}

// ---------------------------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------------------------

/// What the screen has open and typed. `EMBER_CR_ROUTE=project-detail` opens the first
/// project's full view (`EMBER_CR_PROJECT=<id>` another), `EMBER_CR_PROJECT_SHEET=settings|
/// tools|computer|new|add-computer` a sheet (`tools`: the settings at 도구 접근), `EMBER_CR_PROJECT_EXPAND=1` expands every box's deck.
#[derive(Clone)]
pub(super) struct Ui {
    pub(super) full: MutableState<Option<String>>,
    pub(super) settings: MutableState<Option<String>>,
    pub(super) computer: MutableState<Option<String>>,
    pub(super) new_project: MutableState<bool>,
    pub(super) new_draft: MutableState<NewProjectDraft>,
    pub(super) new_saving: MutableState<bool>,
    pub(super) new_failure: MutableState<Option<String>>,
    pub(super) new_confirm: MutableState<bool>,
    pub(super) add: super::add_computer::AddUi,
    query: MutableState<String>,
    expanded: MutableState<Vec<String>>,
    filter: MutableState<MemberFilter>,
    member_query: MutableState<String>,
    /// The inline search row opened by the header icon at 900 dp and below (FR-L26).
    search_open: MutableState<bool>,
}

/// `EMBER_CR_PROJECT_SEARCH=open` starts with the inline search row open. Review-capture builds only.
fn search_hook_open(debug: bool, value: Option<&str>) -> bool {
    debug && value == Some("open")
}

impl Ui {
    pub(super) fn new(boxes: &[ProjectBox], chips: &[ComputerChip]) -> Ui {
        let first = boxes.first().map(|b| b.id.clone());
        let full = match crate::app::capture::env("EMBER_CR_PROJECT") {
            Some(id) if !id.is_empty() => Some(id),
            _ if crate::app::capture::is("EMBER_CR_ROUTE", "project-detail") => first.clone(),
            _ => None,
        };
        let sheet = crate::app::capture::env("EMBER_CR_PROJECT_SHEET");
        let expand = crate::app::capture::is("EMBER_CR_PROJECT_EXPAND", "1");
        let search = search_hook_open(
            crate::app::capture::ON,
            crate::app::capture::env("EMBER_CR_PROJECT_SEARCH").as_deref(),
        );
        Ui {
            settings: mutable_state_of(opens_settings(sheet.as_deref()).then(|| full.clone().or(first.clone())).flatten()),
            computer: mutable_state_of((sheet.as_deref() == Some("computer")).then(|| chips.first().map(|c| c.id.clone())).flatten()),
            new_project: mutable_state_of(sheet.as_deref() == Some("new")),
            full: mutable_state_of(full),
            new_draft: mutable_state_of(NewProjectDraft::default()),
            new_saving: mutable_state_of(false),
            new_failure: mutable_state_of(None),
            new_confirm: mutable_state_of(false),
            add: super::add_computer::AddUi::for_review(),
            query: mutable_state_of(String::new()),
            expanded: mutable_state_of(if expand { boxes.iter().map(|b| b.id.clone()).collect() } else { Vec::new() }),
            filter: mutable_state_of(MemberFilter::All),
            member_query: mutable_state_of(String::new()),
            search_open: mutable_state_of(search),
        }
    }
}

/// Assign or unassign a computer on the main server (FR-L4); say so when it fails.
fn set_assignment(project: String, computer_id: String, assign: bool) {
    run_shared(
        async move {
            let c = &services().client;
            let r = if assign { c.assign_computer(&project, &computer_id).await } else { c.unassign_computer(&project, &computer_id).await };
            r.map(|_| ()).map_err(|e| e.to_string())
        },
        |r| {
            if let Err(e) = r {
                notice::post(format!("컴퓨터 할당을 바꾸지 못했습니다: {e}"));
            }
        },
    );
}

// ---------------------------------------------------------------------------------------------
// The screen
// ---------------------------------------------------------------------------------------------

pub fn ProjectScreen() {
    let ui = shared_ui().clone();
    let _ = ui.live.launcher.get();
    let show_archived = ui.show_archived.get();
    let (boxes, chips) = services().client.read(|s| {
        let boxes = project_boxes_with_archived(s, show_archived);
        let chips = computer_chips(s, &boxes);
        (boxes, chips)
    });
    // The open full view lives in the shared state, so the shell's back can return to the list.
    // A fresh screen starts from the review hook's choice, as it did when the state was local.
    let st = remember(|| {
        let st = Ui::new(&boxes, &chips);
        ui.project_full.set(st.full.get_untracked());
        Ui { full: ui.project_full, ..st }
    });
    let window = crate::app::ui::window_size::current_window_size();
    let w = window.width_dp;
    let compact = w <= 560.0;
    let pad = if compact { SP[3] } else { SP[6] };
    let full = st.full.get();

    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().fill_max_width().fill_max_height(), {
        { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(modifier = Modifier::new().fill_max_width().fill_max_height(), {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[4], modifier = Modifier::new().fill_max_width().padding(pad), {
                super::launcher::ConnectionBanner();
                match full.as_ref().and_then(|id| boxes.iter().find(|b| &b.id == id)) {
                    Some(b) => FullProject(b, &chips, &st, &ui, w),
                    None if full.is_some() => {
                        Label("프로젝트를 찾을 수 없습니다", Fs::Md, Weight::Regular, Some(paint(ember_theme().palette.muted)), None)
                    }
                    None => Grid(&boxes, &chips, &st, &ui, w),
                }
            }) };
        }) };
        Sheets(&boxes, &chips, &st, &ui);
    }) };
}

/// The page header: the title and subtitle, and the actions at the right; on a phone the actions
/// are a row below the title (and the title leaves room for the menu button at the top right).
pub fn Header(title: &str, sub: &str, compact: bool, trailing: impl FnOnce()) {
    HeaderGap(title, sub, compact, compact, 0.0, false, trailing)
}

/// [`Header`] with `gap` dp between the title and the subtitle, and the actions stacked below
/// the title when `stacked` (a phone, or a tablet in the mockup's files header); `compact` is the
/// phone: the smaller title and the room for the menu button. `end` puts the stacked actions at
/// the row's right end (the files header on a phone, review row F6: in the mockup the subtitle
/// fills the line, so `.spacer{flex:1}` wraps with the buttons and pushes them right).
pub fn HeaderGap(title: &str, sub: &str, compact: bool, stacked: bool, gap: f32, end: bool, trailing: impl FnOnce()) {
    let p = ember_theme().palette;
    // On a phone only the title line leaves room for the menu button; the subtitle runs the
    // whole width under it (#878: it wrapped at x 284 of a row that ends at x 374).
    let menu_room = if stacked && compact { PHONE_MENU_ROOM } else { 0.0 };
    let titles = || {
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().weight(1.0), {
                    Label(title, if compact { Fs::Xl2 } else { Fs::Xl3 }, PAGE_TITLE_WEIGHT, None, Some(1));
                }) };
                if menu_room > 0.0 {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(menu_room)) };
                }
            }) };
            if !sub.is_empty() {
                if gap > 0.0 {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(gap)) };
                }
                Label(sub, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
            }
        }) };
    };
    if stacked {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
            { use ::compose_rust::ui::Row; Row!(modifier = Modifier::new().fill_max_width(), content = titles) };
            if end {
                { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                    trailing();
                }) };
            } else {
                { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, content = trailing) };
            }
        }) };
    } else {
        { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
            titles();
            trailing();
        }) };
    }
}

/// The room the shell's floating menu button takes at the top right of a phone.
pub const PHONE_MENU_ROOM: f32 = 52.0;

/// The theme toggle of the page header: a 40 px round button with a sun or a moon (Ember's SVG,
/// the toolkit has no such glyph), named "테마 전환" (compose-rust v0.0.7, #372, #460).
/// The icon of a header's theme button: the theme in use, sun in light and moon in dark, as the
/// sidebar's 테마 row and the mockup's `updateThemeButtons` draw it (FR-L10.7).
pub fn theme_icon(dark: bool) -> &'static str {
    if dark { shell::ICON_MOON_SVG } else { shell::ICON_SUN_SVG }
}

pub fn ThemeButton(ui: &SharedUi) {
    let p = ember_theme().palette;
    let dark = ember_theme().scheme == Scheme::Dark;
    let u = ui.clone();
    NamedClickable(
        super::a11y::THEME,
        Modifier::new().size(H_BTN, H_BTN).background(paint(p.surface)).border(1.0, paint(p.line)).shape_role(ShapeRole::Full),
        Alignment::Center,
        move || u.set_theme_pref(u.theme_pref.get_untracked().next()),
        || {
            NavIcon(theme_icon(dark), p.text_2.to_argb(), 18.0);
        },
    );
}

/// The icon toggles the filter row. Closing it clears the query, so the list is never left
/// filtered by a field nobody can see.
pub fn toggle_search(open: bool, query: &str) -> (bool, String) {
    if open {
        (false, String::new())
    } else {
        (true, query.to_string())
    }
}

/// Whether the inline project filter is drawn: always above 900 dp, else when the icon opened it.
pub fn search_field_visible(w: f32, open: bool) -> bool {
    w > 900.0 || open
}

/// The side of the header's search glyph (the mockup's 18 px icon in a 40 px `.icon-btn`).
pub const SEARCH_GLYPH: f32 = 18.0;

/// Whether the search icon button is drawn: only at 900 dp and below (the mockup hides it above).
pub fn search_icon_visible(w: f32) -> bool {
    w <= 900.0
}

/// The list header's actions: the inline filter (above 900 dp), 새 프로젝트, the theme toggle and
/// 새 팀원. At 900 dp and below a search icon toggles the filter row under the header. The global
/// search is the 검색 row of the sidebar tools (FR-L10).
fn ListActions(st: &Ui, ui: &SharedUi, w: f32) {
    if w > 900.0 {
        let q = st.query;
        // The header's `.searchbox` with its `/` key hint (`core.js`).
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().width(240.0), {
            SearchFieldKbd("팀원 검색", H_BTN, "/", move |v| q.set(v));
        }) };
    }
    if search_icon_visible(w) {
        let o = st.search_open;
        let q = st.query;
        // The app's own search glyph in the 40 px ring (`.icon-btn`), named 팀원 검색 열기, and
        // it says whether the search row it opens is open (compose-rust#428, #429). It was the
        // toolkit glyph with no name and no state.
        let p = ember_theme().palette;
        NamedClickable(
            super::a11y::OPEN_MEMBER_SEARCH,
            Modifier::new()
                .size(H_BTN, H_BTN)
                .background(paint(p.surface))
                .border(1.0, paint(p.line))
                .shape_role(ShapeRole::Full)
                .expanded(st.search_open.get()),
            Alignment::Center,
            move || {
                let (open, query) = toggle_search(o.get_untracked(), &q.get_untracked());
                o.set(open);
                q.set(query);
            },
            move || NavIcon(shell::ICON_SEARCH_SVG, p.text_2.to_argb(), SEARCH_GLYPH),
        );
    }
    let n = st.new_project;
    // FR-L26: 새 프로젝트 opens the creation sheet in live mode as well as demo mode.
    let open_new = move || n.set(true);
    if w > 900.0 {
        AppButton("새 프로젝트", Some(crate::app::ui::cr::session::ICON_FOLDER_SVG), ButtonKind::Default, false, true, false, open_new);
    } else {
        // `project.js`: the `folder` icon button named 새 프로젝트.
        IconButton(super::session::ICON_FOLDER_SVG, "새 프로젝트", false, open_new);
    }
    ThemeButton(ui);
    NewMemberButton(ui, None, w);
}

/// 새 팀원: a primary button; a 40 px ink circle on a phone.
fn NewMemberButton(ui: &SharedUi, project: Option<String>, w: f32) {
    let u = ui.clone();
    if w > 560.0 {
        AppButton("새 팀원", Some(crate::app::ui::cr::shell::ICON_PLUS_SVG), ButtonKind::Primary, false, true, false, move || u.open_new_session(project.clone()));
    } else {
        InkIconButton(crate::app::ui::cr::shell::ICON_PLUS_SVG, "새 팀원", move || u.open_new_session(project.clone()));
    }
}

fn Grid(boxes: &[ProjectBox], chips: &[ComputerChip], st: &Ui, ui: &SharedUi, w: f32) {
    let p = ember_theme().palette;
    let query = st.query.get();
    let shown: Vec<&ProjectBox> = boxes.iter().filter(|b| box_matches(b, &query)).collect();
    Header("프로젝트", "프로젝트를 누르면 세션으로 들어가 팀원들의 대화를 함께 봅니다.", w <= 560.0, || ListActions(st, ui, w));
    if w <= 900.0 && search_field_visible(w, st.search_open.get()) {
        // The row is drawn only while the search icon has it open, so composing it is the
        // opening: the field takes the focus then (compose-rust#410). The request runs as an
        // effect, after the batch that creates the field's node; one made earlier is dropped.
        let q = st.query;
        let focus = cu::use_focus_handle();
        let field = focus.clone();
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width(), content = move || {
            SearchFieldFocus("팀원 검색", H_BTN, Some(field), move |v| q.set(v));
        }) };
        launched_effect((), move || async move { focus.request() });
    }
    ComputerStrip(chips, st);
    if shown.is_empty() {
        let text = if boxes.is_empty() { "아직 프로젝트가 없습니다" } else { "일치하는 프로젝트가 없습니다" };
        Label(text, Fs::Md, Weight::Regular, Some(paint(p.muted)), None);
    }
    let cols = grid_cols(w);
    let pad = if w <= 560.0 { SP[3] } else { SP[6] };
    // The box's inner width: its share of the content, less the 20 px side padding.
    let box_inner = ((content_width(w, pad) - (cols as f32 - 1.0) * SP[4]) / cols as f32 - 2.0 * SP[4]).max(200.0);
    let parts: Vec<Part> = shown
        .into_iter()
        .map(|b| -> Part { Box::new(move || ProjectBoxView(b, st, ui, w, box_inner)) })
        .collect();
    Cols(cols, SP[4], parts);
}

// --- computers -------------------------------------------------------------------------------

/// `.cstrip`: a row of computer chips, then the add chip.
fn ComputerStrip(chips: &[ComputerChip], st: &Ui) {
    let p = ember_theme().palette;
    if chips.is_empty() {
        Label("등록된 컴퓨터가 없습니다", Fs::Md, Weight::Regular, Some(paint(p.text_2)), None);
        return;
    }
    let scroll = compose_rust::ui::remember_scroll_state();
    // Only the overflow is read here; each arrow reads the offset itself (#671).
    let arrows = strip_arrows_visible(scroll.max_offset());
    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().height(64.0), {
        if arrows {
            StripArrow(ICON_ARROW_LEFT_SVG, super::a11y::SCROLL_LEFT, -1.0, &scroll);
        }
        { use ::compose_rust::ui::ScrollRow; ScrollRow!(scroll_state = &scroll, modifier = Modifier::new().weight(1.0).height(64.0), {
            for c in chips {
                let (open, id) = (st.computer, c.id.clone());
                ComputerChipView(c, move || open.set(Some(id.clone())));
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
            }
            // The hub's devices, registered by their peer id (FR-C2, FR-X9h, #490).
            let add = add_computer_chip_frame(p);
            let ui = st.add.clone();
            Clickable(add, Alignment::CenterStart, move || ui.show(), || {
                { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[2])) };
                    NavIcon(shell::ICON_PLUS_SVG, p.text_2.to_argb(), 18.0);
                    Label("컴퓨터 추가", Fs::Sm, Weight::Medium, Some(paint(p.text_2)), Some(1));
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[3])) };
                }) };
            });
        }) };
        if arrows {
            StripArrow(ICON_ARROW_RIGHT_SVG, super::a11y::SCROLL_RIGHT, 1.0, &scroll);
        }
    }) };
}

/// The add chip's frame, `.cchip.add`: 56 px high, the md corner and a dashed 1 px `line`
/// border (`border-style:dashed`), drawn with `Modifier::border_dashed` since compose-rust
/// v0.0.12 (#817). A browser dashes a 1 px border in 3 px dashes and 3 px gaps.
pub(crate) fn add_computer_chip_frame(p: &Palette) -> Modifier {
    Modifier::new().height(56.0).border_dashed(1.0, paint(p.line), ADD_CHIP_DASH, ADD_CHIP_DASH).squircle(CORNER_MD)
}

/// The dash and the gap of the add chip's border, in dp.
pub(crate) const ADD_CHIP_DASH: f32 = 3.0;

const ICON_ARROW_LEFT_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M15 6l-6 6 6 6"/></svg>"#;
const ICON_ARROW_RIGHT_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M9 6l6 6-6 6"/></svg>"#;

/// A scroll arrow of the computer strip, pointing in `dir` (-1 or 1) and named `label` for
/// assistive technology (`Modifier::label`, #671). Dimmed, inert and reported disabled at the end
/// it points to: it reads the strip's `ScrollState` here, so a scroll composes it again, and a
/// press reads the offset again and never a value kept from composition.
fn StripArrow(svg: &'static str, label: &'static str, dir: f32, scroll: &cu::ScrollState) {
    let p = ember_theme().palette;
    let enabled = strip_arrow_enabled(scroll.offset(), scroll.max_offset(), dir);
    let color = if enabled { p.text_2 } else { p.line };
    let s = scroll.clone();
    NamedClickable(
        label,
        Modifier::new().size(H_CTL, H_CTL).background(paint(p.surface)).border(1.0, paint(p.line)).shape_role(ShapeRole::Full).disabled(!enabled),
        Alignment::Center,
        move || {
            let (offset, max) = (s.offset(), s.max_offset());
            if strip_arrow_enabled(offset, max, dir) {
                // One step is the strip's own visible width, as the renderer reported it.
                let viewport = s.viewport_size();
                s.animate_scroll_to(strip_scroll_target(offset, viewport, max + viewport, dir));
            }
        },
        move || {
            NavIcon(svg, color.to_argb(), 16.0);
        },
    );
}

/// `.cchip` (`project.css:176`): 200 by 56 px, design review 2026-11-13 B7.
pub const COMPUTER_CHIP: (f32, f32) = (200.0, 56.0);
/// The chip's text width: 200 less the 8 px lead, the 38 px tile, two 10 px gaps and the 14 px end.
pub const COMPUTER_CHIP_TEXT_W: f32 = 200.0 - 8.0 - 38.0 - 10.0 - 10.0 - 14.0;
/// The project box's name: `.pbox .pname` `fs-xl` 18/600 (`project.css:174`, `DESIGN.md` 6.2), B7.
pub const PROJECT_NAME: (Fs, Weight) = (Fs::Xl, Weight::Semibold);

/// `.cchip`: 56 px, an icon tile with a status dot, the name and the status line; the
/// container's `on_click` (compose-rust#372), named by its text.
fn ComputerChipView(c: &ComputerChip, on_open: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    let (_, tone) = reach_pill(c.reachability);
    let dot = super::components::pill_colors(tone.into(), p).0;
    let offline = !matches!(c.reachability, crate::core::state::Reachability::Online);
    let m = Modifier::new().size(COMPUTER_CHIP.0, COMPUTER_CHIP.1).background(paint(p.surface)).border(1.0, paint(p.line)).squircle(CORNER_MD);
    Clickable(if offline { m.alpha(0.6) } else { m }, Alignment::CenterStart, on_open, || {
        { use ::compose_rust::ui::Row; Row!(spacing = 10.0, alignment = Alignment::CenterStart, {
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(1.0)) };
            { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().size(38.0, 38.0), {
                { use ::compose_rust::ui::Box; Box!(alignment = Alignment::Center, modifier = Modifier::new().size(38.0, 38.0).background(paint(p.surface_2)).squircle(CORNER_SM), content = || NavIcon(shell::ICON_CPU_SVG, p.text_2.to_argb(), 18.0)) };
                { use ::compose_rust::ui::Box; Box!(alignment = Alignment::BottomEnd, modifier = Modifier::new().size(38.0, 38.0), {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().size(10.0, 10.0).background(paint(dot)).border(2.0, paint(p.surface)).shape_role(ShapeRole::Full)) };
                }) };
            }) };
            { use ::compose_rust::ui::Column; Column!({
                Label(&fit_label(&c.name, COMPUTER_CHIP_TEXT_W, Fs::Sm.size()), Fs::Sm, Weight::Semibold, None, Some(1));
                Label(&fit_label(&chip_sub(c), COMPUTER_CHIP_TEXT_W, Fs::Xs.size()), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
            }) };
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(4.0)) };
        }) };
    });
}

// --- project boxes ---------------------------------------------------------------------------

/// `.donut`: the team ring, the member count and "팀원".
fn TeamDonut(members: &[Member], size: f32) {
    let p = ember_theme().palette;
    let total = members.len().max(1) as f32;
    let parts: Vec<(u32, f32)> = team_segments(members)
        .into_iter()
        .map(|(_, s, n)| (status_color(s, p).to_argb(), n as f32 / total))
        .collect();
    { use ::compose_rust::ui::Box; Box!(alignment = Alignment::Center, modifier = Modifier::new().size(size, size), {
        ring_image(size, 6.0, &parts);
        { use ::compose_rust::ui::Column; Column!(alignment = Alignment::Center, {
            Label(&members.len().to_string(), Fs::Lg, Weight::Semibold, None, Some(1));
            Label("팀원", Fs::Xs2, Weight::Regular, Some(paint(p.muted)), Some(1));
        }) };
    }) };
}

/// `.pbox`: the header (ring, name and repository, actions, stats) and, below a rule, the
/// full-width `surface-2` team area.
/// The team area is square at the top, under the rule, and takes the card's radius at the bottom
/// (`Modifier::corner_radii`, compose-rust#392); it was a box rounded at all four corners.
fn ProjectBoxView(b: &ProjectBox, st: &Ui, ui: &SharedUi, w: f32, inner: f32) {
    let p = ember_theme().palette;
    let expanded = st.expanded.get().contains(&b.id);
    let total = b.members.len();
    let shown = visible_tiles(total, expanded);
    let deck = deck_count(total, expanded);
    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().fill_max_width().background(paint(p.surface)).border(1.0, paint(p.line)).squircle(CORNER_XL), {
            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width(), {
                { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
                    // `.pbox-act`: version control, settings, and the primary "세션 열기".
                    let actions = || {
                        { use ::compose_rust::ui::Row; Row!(spacing = SP[0], alignment = Alignment::CenterStart, {
                            let (u, id) = (ui.clone(), b.id.clone());
                            IconAction(super::session::ICON_GIT_SVG, super::a11y::VERSION_CONTROL, move || {
                                u.set_selected_project(Some(id.clone()));
                                shell::choose(&u, NavMenu::VersionControl);
                            });
                            let (settings, id) = (st.settings, b.id.clone());
                            IconAction(shell::ICON_GEAR_SVG, super::a11y::PROJECT_SETTINGS, move || settings.set(Some(id.clone())));
                            OpenSessionButton(b, ui, true);
                        }) };
                    };
                    let below = box_actions_below(w);
                    { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                        TeamDonut(&b.members, 60.0);
                        let (full, id) = (st.full, b.id.clone());
                        // The name opens the full view (the container's `on_click`, compose-rust#372).
                        Clickable(Modifier::new().weight(1.0), Alignment::CenterStart, move || full.set(Some(id.clone())), || {
                            { use ::compose_rust::ui::Column; Column!({
                                Label(&b.name, PROJECT_NAME.0, PROJECT_NAME.1, None, Some(1));
                                Label(&b.repo_line(), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                            }) };
                        });
                        if !below {
                            actions();
                        }
                    }) };
                    if below {
                        // The mockup's `.pbox-h` areas "t t" / "s a" (`project.css`): the stats,
                        // then the actions at the end of the same row, so the name keeps the
                        // title row (FR-L28.7, Flip 4 review 2.2).
                        { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                                Stats(b, (inner - BOX_ACTIONS_W - SP[2]).max(0.0));
                            }) };
                            actions();
                        }) };
                    } else {
                        Stats(b, inner);
                    }
                }) };
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().fill_max_width().height(1.0).background(paint(p.line))) };
                { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().fill_max_width().background(paint(p.surface_2)).squircle_radii([0.0, 0.0, CORNER_XL, CORNER_XL]).padding(SP[3]), {
                        { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                            if total == 0 {
                                Label("아직 팀원이 없습니다", Fs::Sm, Weight::Regular, Some(paint(p.text_2)), Some(1));
                            }
                            let tiles: Vec<Part> = b
                                .members
                                .iter()
                                .take(shown)
                                .map(|m| -> Part { Box::new(move || MemberTile(m, &b.id, ui)) })
                                .collect();
                            Cols(team_cols(w), SP[1], tiles);
                            if deck > 0 {
                                let rest = &b.members[shown..];
                                let (e, id) = (st.expanded, b.id.clone());
                                DeckCard(rest, &b.id, deck, move || {
                                    let mut v = e.get_untracked();
                                    v.push(id.clone());
                                    e.set(v);
                                });
                            } else if total > MAX_TILES {
                                let e = st.expanded;
                                let id = b.id.clone();
                                AppButton("접기", None, ButtonKind::Default, true, true, true, move || {
                                    let mut v = e.get_untracked();
                                    v.retain(|x| x != &id);
                                    e.set(v);
                                });
                            }
                        }) };
                    }) };
            }) };
        }) };
}

/// Whether a project box puts its actions beside the stats instead of beside the name: at 560
/// and below, where three 32 dp buttons beside the 60 dp ring left the name about 85 dp at 360
/// (FR-L28.7). An unreported width (0) is not a phone.
pub fn box_actions_below(width_dp: f32) -> bool {
    width_dp > 0.0 && width_dp <= 560.0
}

/// The width of `.pbox-act`: three 32 dp buttons 4 apart.
pub const BOX_ACTIONS_W: f32 = 3.0 * H_CTL + 2.0 * SP[0];

/// The deck: overlapped avatars of the first hidden members, `외 N명` and the first three names.
/// Clicking it expands the box (the container's `on_click`, compose-rust#372).
fn DeckCard(rest: &[Member], project_id: &str, count: usize, on_click: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    const AV: f32 = 26.0;
    const STEP: f32 = 16.0;
    Clickable(
        Modifier::new().fill_max_width().background(paint(p.surface)).border(1.0, paint(p.line)).squircle(CORNER_MD).padding(10.0),
        Alignment::CenterStart,
        on_click,
        || {
            { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                let avatars = deck_avatars(rest, DECK_AVATARS);
                let width = AV + STEP * avatars.len().saturating_sub(1) as f32;
                { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().size(width, AV), {
                    for (i, m) in avatars.iter().enumerate() {
                        { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().size(AV, AV).offset(STEP * i as f32, 0.0), {
                            Character(&m.agent, m.leader, AV, &m.name, project_id, CharState::from_status(m.status), None);
                        }) };
                    }
                }) };
                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                    Label(&deck_label(count), Fs::Sm, Weight::Semibold, None, Some(1));
                    Label(&deck_names(rest, DECK_NAMES), Fs::Xs, Weight::Regular, Some(paint(p.text_2)), Some(1));
                }) };
            }) };
        },
    );
}

/// 세션 열기: the first member's conversation, or a new session when the project has none.
/// The mockup's grid glyph, named 세션 열기 (FR-L26, #501).
fn OpenSessionButton(b: &ProjectBox, ui: &SharedUi, small: bool) {
    let p = ember_theme().palette;
    let size = if small { H_CTL } else { H_BTN };
    let (u, first, id) = (ui.clone(), b.members.first().map(|m| m.session_id.clone()), b.id.clone());
    NamedClickable(
        super::a11y::OPEN_SESSION,
        Modifier::new().size(size, size).background(paint(p.ink)).shape_role(ShapeRole::Full),
        Alignment::Center,
        move || match &first {
            Some(s) => u.open_conversation(s),
            None => u.open_new_session(Some(id.clone())),
        },
        || {
            NavIcon(super::session::ICON_GRID_SVG, p.ink_text.to_argb(), if small { 16.0 } else { 18.0 });
        },
    );
}

/// A 32 px round icon button from the app's own SVG set (the mockup's `.icon-btn.sm`), named
/// for assistive technology by `label` (compose-rust v0.0.7, #460).
fn IconAction(svg: &'static str, label: &'static str, on_click: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    NamedClickable(
        label,
        Modifier::new().size(H_CTL, H_CTL).background(paint(p.surface)).border(1.0, paint(p.line)).shape_role(ShapeRole::Full),
        Alignment::Center,
        on_click,
        move || {
            NavIcon(svg, p.text_2.to_argb(), 16.0);
        },
    );
}

/// `.pbox-stats`: the non-empty segments and the computer count flow left to right, 14 px apart,
/// and wrap; the computer count sits at the right end of the last line.
fn Stats(b: &ProjectBox, inner: f32) {
    let p = ember_theme().palette;
    let mut items: Vec<(String, usize, Option<compose_rust::Color>)> = team_segments(&b.members)
        .into_iter()
        .filter(|(_, _, n)| *n > 0)
        .map(|(label, s, n)| (label.to_string(), n, Some(status_color(s, p))))
        .collect();
    items.push(("컴퓨터".to_string(), b.computers.len(), None));
    let widths: Vec<f32> = items.iter().map(|(l, n, _)| stat_width(*n, l)).collect();
    let lines = wrap_lines(&widths, 14.0, inner);
    let last = items.len() - 1;
    { use ::compose_rust::ui::Column; Column!(spacing = SP[0], modifier = Modifier::new().fill_max_width(), {
        for line in lines {
            { use ::compose_rust::ui::Row; Row!(spacing = 14.0, alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                for i in line {
                    let (label, n, color) = &items[i];
                    if i == last {
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                    }
                    { use ::compose_rust::ui::Row; Row!(spacing = 4.0, alignment = Alignment::CenterStart, {
                        match color {
                            // The mark is an 8 px rounded square (radius 3).
                            Some(c) => {
                                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().size(8.0, 8.0).background(paint(*c)).corner_radius(3.0)) };
                            }
                            None => NavIcon(shell::ICON_CPU_SVG, p.muted.to_argb(), 14.0),
                        }
                        Label(&n.to_string(), Fs::Md, Weight::Semibold, None, Some(1));
                        Label(label, Fs::Md, Weight::Regular, Some(paint(p.muted)), Some(1));
                    }) };
                }
            }) };
        }
    }) };
}

/// `.mtile`: the character, the name, the task and the status; a waiting member's border takes
/// the orange. The tile is the container's `on_click` (compose-rust#372).
fn MemberTile(m: &Member, project_id: &str, ui: &SharedUi) {
    let p = ember_theme().palette;
    let (label, tone) = status_pill(m.status);
    let border = if m.status == LauncherStatus::WaitingForApproval {
        super::compat::mix(p.orange.strong, p.line, 0.55)
    } else {
        p.line
    };
    let (u, id) = (ui.clone(), m.session_id.clone());
    Clickable(
        Modifier::new().fill_max_width().background(paint(p.surface)).border(1.0, paint(border)).squircle(CORNER_MD).padding(10.0),
        Alignment::CenterStart,
        move || u.open_conversation(&id),
        || {
            { use ::compose_rust::ui::Column; Column!(spacing = 6.0, modifier = Modifier::new().fill_max_width(), {
                { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                    Character(&m.agent, m.leader, 34.0, &m.name, project_id, CharState::from_status(m.status), None);
                    Label(&m.accessible_name(), Fs::Sm, Weight::Semibold, None, Some(2));
                }) };
                Label(&m.task, Fs::Xs, Weight::Regular, Some(paint(p.text_2)), Some(2));
                Pill(label, tone.into(), true);
            }) };
        },
    );
}

// --- full project view -----------------------------------------------------------------------

fn FullProject(b: &ProjectBox, chips: &[ComputerChip], st: &Ui, ui: &SharedUi, w: f32) {
    let p = ember_theme().palette;
    let compact = w <= 560.0;
    let assigned: Vec<ComputerChip> = chips.iter().filter(|c| b.computers.contains(&c.id)).cloned().collect();
    let two = full_two_columns(w);
    // The top bar: back at the left; version control, settings and "세션 열기" at the right
    // (round icon buttons on a phone, leaving room for the menu button).
    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
        let full = st.full;
        AppButton("프로젝트", Some(crate::app::ui::cr::shell::ICON_BACK_SVG), ButtonKind::Default, true, true, false, move || full.set(None));
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
        let (u, id) = (ui.clone(), b.id.clone());
        let vcs = move || {
            u.set_selected_project(Some(id.clone()));
            shell::choose(&u, NavMenu::VersionControl);
        };
        let (settings, id) = (st.settings, b.id.clone());
        let open_settings = move || settings.set(Some(id.clone()));
        if compact {
            IconAction(super::session::ICON_GIT_SVG, super::a11y::VERSION_CONTROL, vcs);
            IconAction(shell::ICON_GEAR_SVG, super::a11y::PROJECT_SETTINGS, open_settings);
            OpenSessionButton(b, ui, true);
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(PHONE_MENU_ROOM)) };
        } else {
            AppButton("버전 관리", Some(crate::app::ui::cr::shell::ICON_CLOCK_SVG), ButtonKind::Default, true, true, false, vcs);
            AppButton("설정", Some(crate::app::ui::shell::ICON_GEAR_SVG), ButtonKind::Default, true, true, false, open_settings);
            let (u, first, id) = (ui.clone(), b.members.first().map(|m| m.session_id.clone()), b.id.clone());
            AppButton("세션 열기", Some(crate::app::ui::cr::shell::ICON_FORWARD_SVG), ButtonKind::Primary, true, true, false, move || match &first {
                Some(s) => u.open_conversation(s),
                None => u.open_new_session(Some(id.clone())),
            });
        }
    }) };
    Header(&b.name, &b.repo_line(), compact, || {
        IdeMenu(b, ui, compact);
        ThemeButton(ui);
        NewMemberButton(ui, Some(b.id.clone()), w);
    });
    if assigned.is_empty() {
        Label("할당된 컴퓨터가 없습니다", Fs::Md, Weight::Regular, Some(paint(p.text_2)), None);
    } else {
        ComputerStrip(&assigned, st);
    }
    KpiStrip(b, ui, w);
    // The project's routines and channels from the server (FR-L26, #327); the demo lists its samples.
    let routines = remember_with_key(b.id.clone(), || {
        mutable_state_of(if services().demo.is_some() { TileLoad::Loaded(crate::app::demo::demo_routines()) } else { TileLoad::Loading })
    });
    let channels = remember_with_key(b.id.clone(), || {
        mutable_state_of(if services().demo.is_some() {
            ChannelTileLoad::Loaded(crate::app::demo::demo_channels())
        } else {
            ChannelTileLoad::Loading
        })
    });
    if services().demo.is_none() {
        let (slot, id) = (routines, b.id.clone());
        launched_effect(b.id.clone(), move || async move {
            run_shared(async move { crate::app::ui::project::load_project_tile(services().client.api(), &id).await }, move |l| slot.set(l));
        });
        let (slot, id) = (channels, b.id.clone());
        launched_effect(b.id.clone(), move || async move {
            run_shared(
                async move { crate::app::ui::project::load_project_channels(services().client.api(), &id).await },
                move |l| slot.set(l),
            );
        });
    }
    let routine_lines = project_routine_tile(&routines.get(), &b.id, super::routines::now_local()).lines();
    let channel_lines = project_channel_tile(&channels.get(), &b.id).lines();
    let members = || MembersCard(b, st, ui);
    let know = {
        services().client.read(|s| crate::app::model::knowledge_rows(s, &b.id))
    };
    let side = || {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[4], modifier = Modifier::new().fill_max_width(), {
            // FR-L42: the 지식 card is at the top of the right column.
            KnowledgeCard(&know, ui);
            super::knowledge::MadeAgentsCard(&b.id, Some(b.id.clone()), ui);
            for (icon, title, menu, lines) in [
                (shell::ICON_GAUGE_SVG, "루틴", NavMenu::Routines, &routine_lines),
                (shell::ICON_HASH_SVG, "채널", NavMenu::Channels, &channel_lines),
            ] {
                let (u, id) = (ui.clone(), b.id.clone());
                super::home::Tile(|| {
                    super::home::CardHead(icon, title, || {
                        NamedClickable(
                            super::a11y::OPEN_SCREEN,
                            Modifier::new().size(30.0, 30.0).border(1.0, paint(p.line)).shape_role(ShapeRole::Full),
                            Alignment::Center,
                            move || {
                                u.set_selected_project(Some(id.clone()));
                                shell::choose(&u, menu);
                            },
                            || NavIcon(ICON_ARROW_RIGHT_SVG, p.muted.to_argb(), 16.0),
                        );
                    });
                    for line in lines {
                        Label(line, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(2));
                    }
                });
            }
        }) };
    };
    if two {
        { use ::compose_rust::ui::Row; Row!(spacing = SP[4], modifier = Modifier::new().fill_max_width(), {
            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(2.0), content = members) };
            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), content = side) };
        }) };
    } else {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[4], modifier = Modifier::new().fill_max_width(), {
            members();
            side();
        }) };
    }
}

// --- IDE 열기 ---------------------------------------------------------------------------------

/// "IDE 열기" with the three-entry chooser. It asks the server for the targets of the project's
/// first session when it appears (the demo serves the list itself); a project without a session
/// has nothing to open.
fn IdeMenu(b: &ProjectBox, ui: &SharedUi, compact: bool) {
    let session = b.members.first().map(|m| m.session_id.clone());
    let key = session.clone().unwrap_or_default();
    // `EMBER_CR_IDE_MENU=1` opens the chooser at the start, for review captures.
    let open = remember_with_key(key.clone(), || mutable_state_of(crate::app::capture::is("EMBER_CR_IDE_MENU", "1")));
    let ide = remember_with_key(key.clone(), || mutable_state_of(None::<Result<IdeLaunch, String>>));
    let computer = remember_with_key(key.clone(), || mutable_state_of(None::<String>));
    let started = remember_with_key(key, || mutable_state_of(false));
    if let (Some(sid), false) = (session.clone(), started.get_untracked()) {
        started.set(true);
        crate::app::ui::cr::session::load_session_computer(sid.clone(), computer);
        if services().demo.is_some() {
            let (project, cwd) = services()
                .client
                .read(|s| s.session(&sid).map(|v| (v.record.project.clone(), v.record.cwd.clone())))
                .unwrap_or_default();
            ide.set(Some(Ok(crate::app::demo::ide_launch(&sid, &project, &cwd))));
        } else {
            run_shared(
                async move { services().client.api().ide_targets(&sid, None).await.map_err(|e| e.to_string()) },
                move |r| ide.set(Some(r)),
            );
        }
    }
    // This project's pick, else its session's computer's default (FR-W7b, D56).
    let project = b.id.clone();
    let remembered = ui.prefs.get().ide_for(&project, crate::app::ide::effective_default_ide(ide.get().as_ref()));
    let choices = crate::app::ui::session::ide_choices(remembered);
    let has_session = session.is_some();
    let cwd = session
        .as_ref()
        .and_then(|sid| services().client.read(|s| s.session(sid).map(|v| v.record.cwd.clone())))
        .unwrap_or_default();
    // `computer:~/project` (mockup `ideMenu`), not the raw folder (review r8).
    let ide_sub = crate::app::ui::session::ide_menu_subtitle(crate::app::ui::session::ide_menu_computer(ide.get().as_ref(), computer.get().as_deref()).as_deref(), &cwd);
    let rows = crate::app::ui::cr::session::ide_pop_rows(&choices, remembered);
    let rows = crate::app::ui::cr::session::with_ember_notice(rows, &choices, ide.get().as_ref());
    let (close, ui2, ide2) = (open, ui.clone(), ide);
    // The chooser hangs from the IDE button, lined up with its end (FR-L10.4, #888, review P10).
    PopoverMenu(
        open.get(),
        PopMenu {
            name: super::a11y::IDE_PICKER,
            kind: PopKind::Drop,
            head: crate::app::ui::session::IDE_MENU_HEAD,
            sub: ide_sub.as_deref(),
            rows: &rows,
            align: compose_rust::PopoverAlign::End,
        },
        move || close.set(false),
        move |i| {
            if let Some(c) = choices.get(i) {
                crate::app::ui::cr::session::record_ide_pick(&ui2, &project, c.kind);
                super::session::launch_ide_shared(&ui2, c.kind, ide2.get_untracked());
            }
        },
        || {
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::Center, spacing = 4.0, {
                let (o, ui_btn, ide_btn) = (open, ui.clone(), ide);
                AppButton(if compact { "IDE" } else { "IDE 열기" }, Some(crate::app::ui::cr::shell::ICON_FORWARD_SVG), ButtonKind::Default, false, true, false, move || {
                    if !has_session {
                        notice::post("세션이 없어 IDE를 열 수 없습니다");
                    } else {
                        crate::app::ui::cr::session::ide_main_click(remembered, &o, |kind| {
                            super::session::launch_ide_shared(&ui_btn, kind, ide_btn.get_untracked())
                        });
                    }
                });
                if has_session {
                    crate::app::ui::cr::session::IdeChevronSized(open, false, H_BTN);
                }
            }) };
        },
        None,
    );
}

/// `.strip`: members, waiting, running and the week's tokens, with the pinned sessions as chips.
fn KpiStrip(b: &ProjectBox, ui: &SharedUi, w: f32) {
    let p = ember_theme().palette;
    let items = [
        ("멤버", b.members.len().to_string()),
        ("승인 대기", b.waiting.to_string()),
        ("실행 중", b.running.to_string()),
        ("이번 주 토큰", SOON.to_string()),
    ];
    let pinned: Vec<&Member> = services().client.read(|s| {
        b.members.iter().filter(|m| s.session(&m.session_id).is_some_and(|v| v.record.pinned)).collect::<Vec<_>>()
    });
    let kpis = || {
        let cells: Vec<Part> = items
            .iter()
            .map(|(label, v)| -> Part {
                Box::new(move || {
                    { use ::compose_rust::ui::Column; Column!(spacing = SP[0], {
                        Label(label, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1));
                        if *v == SOON {
                            Label(v, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1));
                        } else {
                            Label(v, Fs::Xl2, Weight::Regular, None, Some(1));
                        }
                    }) };
                })
            })
            .collect();
        Cols(if w > 560.0 { 4 } else { 2 }, SP[4], cells);
    };
    let pins = || {
        if pinned.is_empty() {
            return;
        }
        { use ::compose_rust::ui::Column; Column!(spacing = 6.0, {
            Label("고정", Fs::Sm, Weight::Regular, Some(paint(p.text_2)), Some(1));
            for m in pinned.iter() {
                let (u, id) = (ui.clone(), m.session_id.clone());
                // `.pins .chip`: an outlined chip with the status mark and the title.
                Clickable(
                    Modifier::new().height(H_CTL).background(paint(p.surface)).border(1.0, paint(p.line)).shape_role(ShapeRole::Full),
                    Alignment::CenterStart,
                    move || u.open_conversation(&id),
                    || {
                        { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, {
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
                            super::home::Dot(status_color(m.status, p));
                            Label(&fit_label(&m.task, 220.0, Fs::Sm.size()), Fs::Sm, Weight::Regular, None, Some(1));
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
                        }) };
                    },
                );
            }
        }) };
    };
    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().fill_max_width().background(paint(p.surface)).border(1.0, paint(p.line)).squircle(CORNER_LG).padding(SP[3]), {
            if w > 1279.0 && !pinned.is_empty() {
                { use ::compose_rust::ui::Row; Row!(spacing = SP[5], modifier = Modifier::new().fill_max_width(), {
                    { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(4.0), content = kpis) };
                    { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(2.0), content = pins) };
                }) };
            } else {
                { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
                    kpis();
                    pins();
                }) };
            }
        }) };
}

/// 멤버: the search, the status filters and the members grouped by status.
fn MembersCard(b: &ProjectBox, st: &Ui, ui: &SharedUi) {
    let p = ember_theme().palette;
    let filter = st.filter.get();
    let list = filter_members(&b.members, filter, &st.member_query.get());
    super::components::EmberCard(false, true, None, None, None, || {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
            super::home::CardHead(shell::ICON_USERS_SVG, "멤버", || {
                Pill(&format!("{}명", b.members.len()), PillTone::Grey, false);
            });
            let q = st.member_query;
            SearchField("멤버 검색", H_CTL, move |v| q.set(v));
            { use ::compose_rust::ui::ScrollRow; ScrollRow!(modifier = Modifier::new().fill_max_width().height(H_CTL + SP[0]), {
                for f in MemberFilter::ALL {
                    let s = st.filter;
                    FilterChip(f.label(), f == filter, move || s.set(f));
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
                }
            }) };
            if list.is_empty() {
                Label("일치하는 멤버가 없습니다", Fs::Md, Weight::Regular, Some(paint(p.text_2)), None);
            }
            for (gi, (status, members)) in grouped(&list).into_iter().enumerate() {
                // `.grp`: a rule above every group but the first, the status and its count.
                if gi > 0 {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().fill_max_width().height(1.0).background(paint(p.line))) };
                }
                Label(&format!("{} \u{b7} {}", status_pill(status).0, members.len()), Fs::Xs, Weight::Semibold, Some(paint(p.muted)), Some(1));
                for (i, m) in members.iter().enumerate() {
                    MemberRow(m, &b.id, ui, i > 0);
                }
            }
        }) };
    });
}

/// The project's 지식 conversations (FR-L42, mockup `knowCard`): a count pill, and a row each with
/// the title and the last message; empty text when there are none.
fn KnowledgeCard(rows: &[crate::app::model::KnowledgeRow], ui: &SharedUi) {
    let p = ember_theme().palette;
    super::home::Tile(|| {
        super::home::CardHead(shell::ICON_DATABASE_SVG, "지식", || {
            Pill(&format!("{}", rows.len()), PillTone::Grey, false);
        });
        if rows.is_empty() {
            Label(crate::app::model::KNOWLEDGE_EMPTY, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(3));
        }
        for r in rows {
            let (u, id) = (ui.clone(), r.id.clone());
            Clickable(Modifier::new().fill_max_width(), Alignment::CenterStart, move || u.open_conversation(&id), || {
                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width(), {
                    Label(&r.title, Fs::Sm, Weight::Medium, Some(paint(p.text)), Some(1));
                    if !r.last.is_empty() {
                        Label(&r.last, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                    }
                }) };
            });
        }
    });
}

/// `.member`: a 36 px character, the name with its status pill, and the task line; the
/// container's `on_click` (compose-rust#372).
fn MemberRow(m: &Member, project_id: &str, ui: &SharedUi, rule: bool) {
    let p = ember_theme().palette;
    let (label, tone) = status_pill(m.status);
    let (u, id) = (ui.clone(), m.session_id.clone());
    if rule {
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().fill_max_width().height(1.0).background(paint(p.line))) };
    }
    // The task line names the computer the member's session runs on (FR-X7b), as the mockup's
    // `title · agent · computer`; under it the `.act` line: the open approval's request or the
    // last message, with its time (FR-S17), kept live by the event pushes.
    let now = crate::app::clock::now_ms();
    let (computer, (act, act_time)) = services().client.read(|s| {
        (
            crate::app::ui::project::session_computer_name(s, &m.session_id),
            crate::app::ui::project::activity_line(s.activity(&m.session_id), now),
        )
    });
    Clickable(Modifier::new().fill_max_width().padding(SP[0]), Alignment::CenterStart, move || u.open_conversation(&id), || {
        { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
            Character(&m.agent, m.leader, 36.0, &m.name, project_id, CharState::from_status(m.status), None);
            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, {
                    Label(&fit_label(&m.accessible_name(), 220.0, Fs::Md.size()), Fs::Md, Weight::Medium, None, Some(1));
                    Pill(label, tone.into(), true);
                }) };
                let line = format!("{} \u{b7} {} \u{b7} {computer}", m.task, m.agent);
                Label(&fit_label(&line, 520.0, Fs::Xs.size()), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                    Label(&fit_label(&act, 460.0, Fs::Xs.size()), Fs::Xs, Weight::Regular, Some(paint(p.text_2)), Some(1));
                    if !act_time.is_empty() {
                        Label(&act_time, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                    }
                }) };
            }) };
        }) };
    });
}

// ---------------------------------------------------------------------------------------------
// Sheets
// ---------------------------------------------------------------------------------------------

pub(super) fn Sheets(boxes: &[ProjectBox], chips: &[ComputerChip], st: &Ui, ui: &SharedUi) {
    // New project (FR-L26, FR-L1): name, repository, default branch and team character. Creating
    // takes only the name; the other fields go in a second PATCH.
    {
        let d = st.new_draft.get();
        let existing: Vec<String> = services().client.read(|s| s.projects().into_iter().map(|p| p.name).collect());
        let errors = d.validate(&existing);
        let saving = st.new_saving.get();
        let can_create = errors.is_empty() && !saving;
        // 취소, X and the backdrop: nothing while saving, a question when something was typed.
        let guard = SettingsGuard::new(saving, d.is_blank());
        let leave = {
            let (n, dr, f) = (st.new_project, st.new_draft, st.new_failure);
            move || {
                n.set(false);
                dr.set(NewProjectDraft::default());
                f.set(None);
            }
        };
        let request_close = {
            let (confirm, leave) = (st.new_confirm, leave);
            move || match guard.on_close() {
                CloseAction::Ignore => {}
                CloseAction::Confirm => confirm.set(true),
                CloseAction::Close => leave(),
            }
        };
        let p = ember_theme().palette;
        // The body follows the window like the settings sheet (a fixed 560 dp cut the last
        // style rows at 390). When the window has not reported a size (390 can read 0x0) the
        // shared formula falls back to 240 dp. v0.0.7: #479 fixed (`with_report_size`);
        // fallback kept until checked on a display (the first composition still reads 0x0).
        // FR-L32.1, FR-L26.1 (#876, #878, compose-rust#778, v0.0.11): 취소/만들기 sit in the header
        // as the mockup's `.sheet-acts` (`project.js` projNew), and the body is capped at the
        // room left by the header (`Modifier::max_height`), so the 1440 dialog shrinks to its
        // content and a 390 sheet scrolls inside the cap.
        let new_window = crate::app::ui::window_size::current_window_size();
        let new_body_height = super::components::sheet_body_max_height(
            new_window.width_dp,
            new_window.height_dp,
            false,
            super::components::SHEET_HEADER_CHROME_H,
        )
        .min(900.0);
        let new_stacked = new_project_fields_stacked(new_window.width_dp);
        let new_scroll = cu::remember_scroll_state();
        let review_end = new_sheet_review_end();
        // `.sheet-acts`: 취소 and 만들기 (small) before the close button, 4 apart, as the project
        // settings sheet's 취소/저장.
        let mut new_actions = {
            let close = request_close;
            let (dr, saving_s, failure, leave) =
                (st.new_draft, st.new_saving, st.new_failure, leave);
            move || {
                AppButton("취소", None, ButtonKind::Default, true, true, false, close);
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
                let (dr, saving_s, failure, leave) = (dr, saving_s, failure, leave);
                AppButton(if saving { "만드는 중" } else { "만들기" }, None, ButtonKind::Primary, true, can_create, false, move || {
                    create_project(dr.get_untracked(), saving_s, failure, leave)
                });
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
            }
        };
        EmberSheetSized("새 프로젝트", st.new_project.get(), SHEET_WIDTH_DEFAULT, false, request_close, Some(&mut new_actions), || {
            if review_end {
                ScrollToEnd(new_scroll.clone());
            }
            let new_body = || {
                // `.ps-form`: the 기본 and 팀 캐릭터 sections (`psSection`), each with its title
                // and hint, as the project settings sheet draws them.
                { use ::compose_rust::ui::Column; Column!(spacing = SP[3], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
                    // The fields are uncontrolled (the toolkit's `TextField`): each starts from the
                    // draft, so a field drawn again (the grid restacks at 560 px) keeps what was typed.
                    let NewProjectDraft { name: start_name, repo: start_repo, branch: start_branch, .. } = st.new_draft.get_untracked();
                    let (d1, d2, d3) = (st.new_draft, st.new_draft, st.new_draft);
                    let (f1, f2, f3) = (st.new_failure, st.new_failure, st.new_failure);
                    let submit = {
                        let (dr, saving_s, failure, leave) =
                            (st.new_draft, st.new_saving, st.new_failure, leave);
                        let existing = existing.clone();
                        move |_: String| {
                            let d = dr.get_untracked();
                            if d.validate(&existing).is_empty() && !saving_s.get_untracked() {
                                create_project(d, saving_s, failure, leave);
                            }
                        }
                    };
                    let (s1, s2, s3) = (submit.clone(), submit.clone(), submit);
                    // The mockup's `projNew` focuses 이름 as the sheet opens, so typing starts
                    // there and the field shows its focus border.
                    let name_focus = cu::use_focus_handle();
                    {
                        let take = name_focus.clone();
                        launched_effect((), move || async move { take.request() });
                    }
                    Section(NEW_SEC_BASIC.0, NEW_SEC_BASIC.1, true, None, || {
                        // `.ps-grid`: 이름 across both columns, then 저장소 and 기본 브랜치 side by
                        // side 16 apart; one column at 560 px and below. Rows are 12 apart.
                        { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
                            FieldRow("이름", || {
                                EmberField(FieldOptions {
                                    fill_max_width: true,
                                    placeholder: NEW_NAME_HINT.to_string(),
                                    text: Some(start_name.clone()),
                                    on_value_change: Some(Box::new(move |v| {
                                        f1.set(None);
                                        d1.update(|s| s.name = v)
                                    })),
                                    on_submit: Some(Box::new(s1)),
                                    focus: Some(name_focus.clone()),
                                    ..Default::default()
                                });
                            });
                            let repo_field = move || {
                                FieldRow("저장소", || {
                                    EmberField(FieldOptions {
                                        fill_max_width: true,
                                        placeholder: "github.com/...".to_string(),
                                        text: Some(start_repo.clone()),
                                        on_value_change: Some(Box::new(move |v| {
                                            f2.set(None);
                                            d2.update(|s| s.repo = v)
                                        })),
                                        on_submit: Some(Box::new(s2)),
                                        ..Default::default()
                                    });
                                });
                            };
                            let branch_field = move || {
                                FieldRow("기본 브랜치", || {
                                    EmberField(FieldOptions {
                                        fill_max_width: true,
                                        placeholder: "develop".to_string(),
                                        text: Some(start_branch.clone()),
                                        on_value_change: Some(Box::new(move |v| {
                                            f3.set(None);
                                            d3.update(|s| s.branch = v)
                                        })),
                                        on_submit: Some(Box::new(s3)),
                                        ..Default::default()
                                    });
                                });
                            };
                            if new_stacked {
                                repo_field();
                                branch_field();
                            } else {
                                { use ::compose_rust::ui::Row; Row!(spacing = SP[3], modifier = Modifier::new().fill_max_width(), {
                                    { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), content = repo_field) };
                                    { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), content = branch_field) };
                                }) };
                            }
                            if d.branch.trim().is_empty() {
                                Label(&format!("비워 두면 {}을 씁니다", NewProjectDraft::DEFAULT_BRANCH), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                            }
                        }) };
                    });
                    Section(NEW_SEC_STYLE.0, NEW_SEC_STYLE.1, false, None, || {
                        let dr = st.new_draft;
                        let shown = effective_style(Some(&d.style));
                        StylePicker(&d.name, shown, move |c| dr.update(|s| s.style = c.id().to_string()));
                    });
                    // Errors only once something was typed, so an empty sheet is not red.
                    if !d.is_blank() {
                        for e in errors.iter() {
                            Label(e.message(), Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), None);
                        }
                    }
                    if let Some(m) = st.new_failure.get() {
                        Label(&m, Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), None);
                    }
                }) };
            };
            { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(scroll_state = &new_scroll, modifier = Modifier::new().fill_max_width().max_height(new_body_height), content = new_body) };
        });
        // The unsaved-changes question, as the settings sheet asks it.
        let keep = {
            let c = st.new_confirm;
            move || c.set(false)
        };
        EmberSheetFooted("변경 사항", st.new_confirm.get(), keep, || {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
                Label(DISCARD_QUESTION, Fs::Md, Weight::Regular, None, Some(3));
            }) };
        }, || {
            AppButton("계속 편집", None, ButtonKind::Default, true, true, false, keep);
            let (c, leave) = (st.new_confirm, leave);
            AppButton("닫기", None, ButtonKind::Primary, true, true, false, move || {
                c.set(false);
                leave();
            });
        });
    }
    super::add_computer::AddComputerSheet(&st.add);
    // A computer's monitor.
    if let Some(id) = st.computer.get() {
        let c = st.computer;
        super::monitor::MonitorSheet(chips.iter().find(|x| x.id == id), boxes, move || c.set(None));
    }
    // The project's settings.
    if let Some(id) = st.settings.get() {
        if let Some(b) = boxes.iter().find(|b| b.id == id) {
            let s = st.settings;
            SettingsSheet(b, chips, st.settings, st.full, move || s.set(None));
        }
        let _ = ui;
    }
}

// --- review captures: the settings sheet body ------------------------------------------------

/// About how far down the settings body 도구 접근 starts (the sections above it: 기본 330,
/// 컴퓨터 170, 기본값 330, 프로필 120, 팀 캐릭터 500, 리더 110), for the `tools` review start.
pub const TOOLS_SECTION_OFFSET: f32 = 1560.0;

/// Where `EMBER_CR_SHEET_SCROLL=<dp|end>` starts the settings sheet body for review captures:
/// a number scrolls the body that many dp down with the toolkit's scroll state
/// (`ScrollState::scroll_to`, compose-rust#385), `end` keeps it at its end ([`ScrollToEnd`]), and
/// `tools` puts 도구 접근 at the top (`EMBER_CR_PROJECT_SHEET=tools`, FR-L38).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SheetScroll {
    To(f32),
    End,
}

/// The settings sheet's review start from `EMBER_CR_SHEET_SCROLL`, if it names one.
pub fn sheet_scroll(value: Option<&str>) -> Option<SheetScroll> {
    match value.map(str::trim) {
        Some("end") => Some(SheetScroll::End),
        Some("tools") => Some(SheetScroll::To(TOOLS_SECTION_OFFSET)),
        Some(n) => n.parse::<f32>().ok().filter(|dp| *dp > 0.0).map(SheetScroll::To),
        None => None,
    }
}

/// Whether `EMBER_CR_PROJECT_SHEET` opens the settings sheet: `settings`, or `tools` for the
/// settings at 도구 접근 (the mockup's `project.html#<id>/tools`, FR-L38).
pub fn opens_settings(sheet: Option<&str>) -> bool {
    matches!(sheet, Some("settings") | Some("tools"))
}

/// The settings sheet's skip: `EMBER_CR_SHEET_SCROLL` when set, else `tools` when
/// `EMBER_CR_PROJECT_SHEET=tools` asked for 도구 접근.
pub fn sheet_scroll_value(scroll: Option<&str>, sheet: Option<&str>) -> Option<String> {
    scroll.map(str::to_string).or_else(|| (sheet == Some("tools")).then(|| "tools".to_string()))
}

/// Whether `EMBER_CR_SHEET_SCROLL` asks for a sheet's end state (`end`), FR-L32.1.
pub fn sheet_scroll_is_end(value: Option<&str>) -> bool {
    value == Some("end")
}

/// The new-project sheet's sections (`project.js` projNew `psSection`): title and hint.
pub const NEW_SEC_BASIC: (&str, &str) = ("기본", "프로젝트 이름과 저장소");
pub const NEW_SEC_STYLE: (&str, &str) =
    ("팀 캐릭터", "이 프로젝트의 팀원이 모두 이 모양으로 보입니다. 나중에 설정에서 바꿀 수 있습니다");

/// The 이름 field's hint (`project.js` projNew `placeholder`).
pub const NEW_NAME_HINT: &str = "예: darkpyonix-docs";

/// Whether 저장소 and 기본 브랜치 sit under each other: `.ps-grid` is one column at a window
/// 560 dp wide or narrower (`@media (max-width:560px)`), two above. A window that has not
/// reported its width counts as wide.
pub fn new_project_fields_stacked(window_width_dp: f32) -> bool {
    window_width_dp > 0.0 && window_width_dp <= 560.0
}

/// The new-project sheet's review setting: `EMBER_CR_SHEET_SCROLL=end` scrolls its body to the
/// end (review-capture builds only), so the end state can be captured as the settings sheet's can.
fn new_sheet_review_end() -> bool {
    let value = crate::app::capture::env("EMBER_CR_SHEET_SCROLL");
    sheet_scroll_is_end(value.as_deref())
}

/// Keeps `scroll` at its end once the content is measured (review captures, FR-L32.1). It draws
/// nothing; it is a composable of its own so reading the distance runs only this function again.
#[compose_rust::runtime::Composable]
pub(super) fn ScrollToEnd(scroll: cu::ScrollState) {
    // Only the distance is read, so the user can still scroll back up after the jump.
    let max = scroll.max_offset();
    if max > 0.0 {
        compose_rust::runtime::side_effect(move || scroll.scroll_to(max));
    }
}

/// Scrolls `scroll` to `dp` when it enters the composition, and again only when `dp` changes
/// (review captures: a start the capture names, compose-rust#385). It draws nothing. The
/// Renderer clamps the target to the scrollable distance.
#[compose_rust::runtime::Composable]
pub(super) fn ScrollToOnce(scroll: cu::ScrollState, dp: f32) {
    compose_rust::runtime::launched_effect(dp.to_bits(), move || async move { scroll.scroll_to(dp) });
}

/// The settings sheet's review start.
fn settings_sheet_review_scroll() -> Option<SheetScroll> {
    let value = sheet_scroll_value(
        crate::app::capture::env("EMBER_CR_SHEET_SCROLL").as_deref(),
        crate::app::capture::env("EMBER_CR_PROJECT_SHEET").as_deref(),
    );
    sheet_scroll(value.as_deref())
}

/// A settings section: a rule above (except the first), the 16 px title, its hint, the content.
fn Section(title: &str, hint: &str, first: bool, title_color: Option<compose_rust::Paint>, content: impl FnOnce()) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
        if !first {
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().fill_max_width().height(1.0).background(paint(p.line))) };
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(SP[1])) };
        }
        Label(title, Fs::Lg, Weight::Semibold, title_color, Some(1));
        if !hint.is_empty() {
            Label(hint, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(3));
        }
        content();
    }) };
}

/// `.ps-field`: a small label above its field.
fn FieldRow(label: &str, content: impl FnOnce()) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(spacing = 4.0, modifier = Modifier::new().fill_max_width(), {
        Label(label, Fs::Xs, Weight::Medium, Some(paint(p.text_2)), Some(1));
        content();
    }) };
}

/// Creates the project, then sends the filled fields in a second PATCH (FR-L26). A failed second
/// step keeps the project and says so with a fixed sentence; a failed first step keeps the sheet
/// open with its content. The repository value is never logged.
fn create_project(
    draft: NewProjectDraft,
    saving: MutableState<bool>,
    failure: MutableState<Option<String>>,
    leave: impl FnOnce() + Send + 'static,
) {
    saving.set(true);
    failure.set(None);
    let patch = draft.followup_patch();
    let name = draft.trimmed_name();
    run_shared(
        async move {
            let s = services();
            if let Some(d) = &s.demo {
                let mut project = d.create_project(&s.client, &name)?;
                if !patch.is_empty() {
                    project.repository = patch.repository.clone();
                    project.default_branch = patch.default_branch.clone();
                    project.character_style = patch.character_style.clone();
                    s.client.apply(crate::core::state::Input::Push(crate::core::wire::Push::ProjectUpdated { project }));
                }
                return Ok(false);
            }
            s.client
                .api()
                .create_project(&name)
                .await
                .map_err(|e| create_error_message(e.code()).to_string())?;
            let _ = s.client.load_projects().await;
            if patch.is_empty() {
                return Ok(false);
            }
            Ok::<bool, String>(s.client.patch_project(&name, &patch).await.is_err())
        },
        move |r: Result<bool, String>| {
            saving.set(false);
            match r {
                Ok(followup_failed) => {
                    let outcome = NewProjectOutcome::after_followup(followup_failed);
                    if let Some(m) = outcome.notice {
                        notice::post(m.to_string());
                    }
                    leave();
                }
                Err(e) => failure.set(Some(e)),
            }
        },
    );
}

/// Sends the patch and shows the honest result: close on success, a fixed Korean sentence on
/// failure (FR-L26). After a rename the selected project and the open project view follow the new
/// name, and this device's per-project prefs move with it. The character style is saved on the
/// server only (FR-L26.3).
/// The 보관 and 보관 해제 buttons send their one-field patch through here too (#327).
fn save_settings(
    project: String,
    patch: crate::core::wire::ProjectPatch,
    closed: MutableState<Option<String>>,
    full: MutableState<Option<String>>,
    saving: MutableState<bool>,
    failure: MutableState<Option<String>>,
) {
    saving.set(true);
    failure.set(None);
    let ui = shared_ui().clone();
    let renamed = patch.name.clone();
    let sent = patch.clone();
    let saved_as = renamed.clone().unwrap_or_else(|| project.clone());
    let old = project.clone();
    run_shared(
        async move { services().client.patch_project(&project, &patch).await.map(|_| ()) },
        move |r| {
            saving.set(false);
            match r {
                Ok(()) => {
                    if let Some(new) = &renamed {
                        ui.set_selected_project(follow_rename(ui.selected_project.get_untracked().as_deref(), &old, new));
                        let open = follow_rename(full.get_untracked().as_deref(), &old, new);
                        full.set(open);
                        ui.update_prefs(|pr| pr.rename_project_keys(&old, new));
                    }
                    // An archived project leaves the list, so its open view closes with it (#327).
                    if sent.archived == Some(true) && !ui.show_archived.get_untracked() {
                        full.set(full_after_removal(full.get_untracked().as_deref(), &saved_as));
                    }
                    closed.set(None);
                }
                Err(e) if is_owner_refusal(e.status(), e.code()) => notice::post(e.to_string()),
                Err(e) => failure.set(Some(patch_error_message(e.status(), e.code(), &sent).to_string())),
            }
        },
    );
}

/// Delete the project on the main server (FR-L26, #327), after the second tap. The settings
/// sheet and the project's open view close; a refusal reads its fixed sentence in the sheet.
fn delete_project_now(
    project: String,
    closed: MutableState<Option<String>>,
    full: MutableState<Option<String>>,
    saving: MutableState<bool>,
    failure: MutableState<Option<String>>,
) {
    saving.set(true);
    failure.set(None);
    let ui = shared_ui().clone();
    let name = project.clone();
    run_shared(
        async move { services().client.delete_project(&project).await },
        move |r| {
            saving.set(false);
            match r {
                Ok(()) => {
                    ui.set_selected_project(full_after_removal(ui.selected_project.get_untracked().as_deref(), &name));
                    full.set(full_after_removal(full.get_untracked().as_deref(), &name));
                    closed.set(None);
                }
                Err(e) if is_owner_refusal(e.status(), e.code()) => notice::post(e.to_string()),
                Err(e) => failure.set(Some(delete_error_message(e.status(), e.code()).to_string())),
            }
        },
    );
}

/// The settings sheet has 취소 and 저장 in the header beside the close button.
pub(super) fn SettingsSheet(
    b: &ProjectBox,
    chips: &[ComputerChip],
    closed: MutableState<Option<String>>,
    full: MutableState<Option<String>>,
    on_close: impl FnMut() + Clone + 'static,
) {
    let p = ember_theme().palette;
    let default_project = is_default_project(&b.id);
    // What the server holds now; the draft starts from it and 저장 sends only the difference.
    let server = services().client.read(|s| s.project(&b.id).cloned()).unwrap_or_else(|| Project { name: b.id.clone(), ..Default::default() });
    let draft = remember_with_key(b.id.clone(), {
        let server = server.clone();
        move || mutable_state_of(SettingsDraft::from_project(&server))
    });
    let saving = remember_with_key(b.id.clone(), || mutable_state_of(false));
    let failure = remember_with_key(b.id.clone(), || mutable_state_of(None::<String>));
    let sheet_start = settings_sheet_review_scroll();
    let sheet_scroll_state = cu::remember_scroll_state();
    // 도구 접근 (FR-L38, owner 2026-11-29): only the owner changes tool access.
    let tools_editable = super::tools::may_edit();
    let confirm = remember_with_key(b.id.clone(), || mutable_state_of(false));
    let links = remember_with_key(b.id.clone(), || {
        mutable_state_of(if services().demo.is_some() {
            project_links_from(
                &b.id,
                &crate::app::demo::demo_routines(),
                &crate::app::demo::demo_channels(),
            )
        } else {
            ProjectLinks::loading()
        })
    });
    if services().demo.is_none() {
        let (slot, id) = (links, b.id.clone());
        launched_effect(b.id.clone(), move || async move {
            run_shared(
                async move { crate::app::ui::project::load_project_links(services().client.api(), &id).await },
                move |l| slot.set(l),
            );
        });
    }
    let links_now = links.get();
    let d = draft.get();
    let errors = validate_settings(&d, &b.id);
    let patch = build_patch(&server, &d);
    let can_save = SETTINGS_SAVE_AVAILABLE && errors.is_empty() && !patch.is_empty() && !saving.get();
    let window = crate::app::ui::window_size::current_window_size();
    let body_height = super::components::sheet_body_max_height(window.width_dp, window.height_dp, false, 60.0).min(900.0);
    // 취소, X and the backdrop: nothing while saving, a question when the draft has changes.
    let guard = SettingsGuard::new(saving.get(), patch.is_empty());
    let request_close = {
        let (confirm, on_close) = (confirm, on_close.clone());
        move || match guard.on_close() {
            CloseAction::Ignore => {}
            CloseAction::Confirm => confirm.set(true),
            CloseAction::Close => on_close.clone()(),
        }
    };
    let mut actions = {
        let close = request_close.clone();
        let (patch, project, closed, saving, failure) = (patch.clone(), b.id.clone(), closed, saving, failure);
        let (full, saving_now) = (full, saving.get());
        move || {
            AppButton("취소", None, ButtonKind::Default, true, true, false, close.clone());
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
            let (patch, project, closed, saving, failure) = (patch.clone(), project.clone(), closed, saving, failure);
            let full = full;
            AppButton(if saving_now { "저장 중" } else { "저장" }, None, ButtonKind::Primary, true, can_save, false, move || {
                save_settings(project.clone(), patch.clone(), closed, full, saving, failure)
            });
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
        }
    };
    EmberSheetSized(format!("{} 설정", b.name).as_str(), true, SHEET_WIDTH_DEFAULT, false, request_close, Some(&mut actions), || {
        match sheet_start {
            Some(SheetScroll::End) => ScrollToEnd(sheet_scroll_state.clone()),
            Some(SheetScroll::To(dp)) => ScrollToOnce(sheet_scroll_state.clone(), dp),
            None => {}
        }
        { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(scroll_state = &sheet_scroll_state, modifier = Modifier::new().fill_max_width().height(body_height), {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[3], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
                Section("기본", "프로젝트 이름과 저장소입니다. 비워서 저장하면 저장소와 브랜치 설정이 지워집니다", true, None, || {
                    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                        let (d1, d2, d3) = (draft, draft, draft);
                        FieldRow("이름", || {
                            EmberField(FieldOptions {
                                fill_max_width: true,
                                text: Some(if default_project { b.name.clone() } else { d.name.clone() }),
                                placeholder: b.name.clone(),
                                enabled: Some(part_supported(SettingsPart::Name) && !default_project),
                                on_value_change: Some(Box::new(move |v| d1.update(|s| s.name = v))),
                                ..Default::default()
                            });
                        });
                        let repo_field = || {
                            FieldRow("저장소", || {
                                EmberField(FieldOptions {
                                    fill_max_width: true,
                                    text: Some(d.repo.clone()),
                                    placeholder: "github.com/...".to_string(),
                                    enabled: Some(part_supported(SettingsPart::Repository)),
                                    on_value_change: Some(Box::new(move |v| d2.update(|s| s.repo = v))),
                                    ..Default::default()
                                });
                            });
                        };
                        let branch_field = || {
                            FieldRow("기본 브랜치", || {
                                EmberField(FieldOptions {
                                    fill_max_width: true,
                                    text: Some(d.branch.clone()),
                                    placeholder: "develop".to_string(),
                                    enabled: Some(part_supported(SettingsPart::Repository)),
                                    on_value_change: Some(Box::new(move |v| d3.update(|s| s.branch = v))),
                                    ..Default::default()
                                });
                            });
                        };
                        // `.ps-grid`: two columns, one at 560 px and below.
                        if new_project_fields_stacked(window.width_dp) {
                            repo_field();
                            branch_field();
                        } else {
                            { use ::compose_rust::ui::Row; Row!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), content = repo_field) };
                                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), content = branch_field) };
                            }) };
                        }
                        for e in errors.iter() {
                            Label(e.message(), Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), None);
                        }
                        if let Some(m) = failure.get() {
                            Label(&m, Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), None);
                        }
                    }) };
                });
                Section("컴퓨터", "이 프로젝트의 팀원이 일할 수 있는 컴퓨터입니다", false, None, || {
                    if chips.is_empty() {
                        Label("등록된 컴퓨터가 없습니다", Fs::Md, Weight::Regular, Some(paint(p.text_2)), None);
                    }
                    // `.ps-chips` of `.ps-check`: a check box, the computer's icon, its name and
                    // the status dot, wrapping. Ticking assigns at once (FR-L4), as before. The
                    // icon is the server, a PC or a globe by what the node announced (FR-X10a).
                    // The toolkit's `FlowRow` breaks the lines at each chip's real width, 8 apart
                    // along a line and between lines (compose-rust#521); they were cut by an
                    // estimated width.
                    { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = SP[1], vertical_spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                        for c in chips.iter() {
                            ComputerCheck(c, b.computers.contains(&c.id), b.id.clone());
                        }
                    }) };
                });
                Section("새 팀원 기본값", "하네스, 모델, 권한 모드는 새 팀원에게만 적용됩니다", false, None, || {
                    let model_open = remember_with_key(b.id.clone(), || mutable_state_of(false));
                    let mode_open = remember_with_key(b.id.clone(), || mutable_state_of(false));
                    let model_choices = member_default_model_choices();
                    let model_label = member_default_model_label(&d.agent, &d.model);
                    let model_rows: Vec<PopRow> = model_choices
                        .iter()
                        .map(|c| PopRow {
                            icon: Some(ICON_SPARK_SVG),
                            title: c.label.clone(),
                            description: c.description.map(str::to_string),
                            chosen: c.agent == d.agent.trim() && c.model == d.model.trim(),
                            ..Default::default()
                        })
                        .collect();
                    let mode_choices = member_default_mode_choices();
                    let mode_label = member_default_mode_label(&d.mode);
                    let mode_rows: Vec<PopRow> = mode_choices
                        .iter()
                        .map(|(k, l)| PopRow {
                            icon: Some(super::session::ICON_SHIELD_SVG),
                            title: (*l).to_string(),
                            chosen: *k == d.mode.trim(),
                            danger: *k == "bypass",
                            ..Default::default()
                        })
                        .collect();
                    let model_is_open = model_open.get();
                    let mode_is_open = mode_open.get();
                    // `.ps-grid` of two `.ps-field.full` rows: 하네스 · 모델 with its account note
                    // under the chip, then 권한 모드, each label above its chip. The mockup's label
                    // adds 추론 강도; the saved default has no effort, so this one does not name it.
                    { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
                        FieldRow("하네스 \u{00b7} 모델", || {
                            let close_model = {
                                let o = model_open;
                                move || o.set(false)
                            };
                            let (dr_model, choices_for_pick, mo_anchor) = (draft, model_choices.clone(), model_open);
                            PopoverMenu(
                                model_is_open,
                                PopMenu {
                                    name: super::a11y::MODEL_PICKER,
                                    kind: PopKind::Mode,
                                    head: "하네스 \u{00b7} 모델",
                                    sub: None,
                                    rows: &model_rows,
                                    align: compose_rust::PopoverAlign::Start,
                                },
                                close_model,
                                move |i| {
                                    if let Some(c) = choices_for_pick.get(i) {
                                        dr_model.update(|s| {
                                            s.agent = c.agent.to_string();
                                            s.model = c.model.to_string();
                                        });
                                    }
                                },
                                move || {
                                    DefaultPickerChip(
                                        ICON_SPARK_SVG,
                                        &model_label,
                                        false,
                                        model_is_open,
                                        move || mo_anchor.set(!mo_anchor.get_untracked()),
                                    );
                                },
                                None,
                            );
                            Label("계정은 하네스의 프로필을 따릅니다.", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
                        });
                        FieldRow("권한 모드", || {
                            let close_mode = {
                                let o = mode_open;
                                move || o.set(false)
                            };
                            let (dr_mode, modes_for_pick, md_anchor) = (draft, mode_choices.clone(), mode_open);
                            let mode_warn = d.mode.trim() == "bypass";
                            PopoverMenu(
                                mode_is_open,
                                PopMenu {
                                    name: super::a11y::MODE_PICKER,
                                    kind: PopKind::Mode,
                                    head: "권한 모드",
                                    sub: None,
                                    rows: &mode_rows,
                                    align: compose_rust::PopoverAlign::Start,
                                },
                                close_mode,
                                move |i| {
                                    if let Some((k, _)) = modes_for_pick.get(i) {
                                        dr_mode.update(|s| s.mode = (*k).to_string());
                                    }
                                },
                                move || {
                                    DefaultPickerChip(
                                        super::session::ICON_SHIELD_SVG,
                                        mode_label,
                                        mode_warn,
                                        mode_is_open,
                                        move || md_anchor.set(!md_anchor.get_untracked()),
                                    );
                                },
                                None,
                            );
                        });
                    }) };
                });
                Section("프로필 덮어쓰기", "이 프로젝트에서만 하네스에 고정할 계정입니다. 팀원 정의에 고정 계정이 없을 때 새 세션에 쓰입니다", false, None, || {
                    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                        let accounts: Vec<(String, String, String)> = crate::app::services::try_services()
                            .map(|s| s.ui.live.accounts.get().iter().map(|a| (a.id.clone(), a.agent.clone(), a.label.clone())).collect())
                            .unwrap_or_default();
                        // `.ps-grid`: two harnesses a row, 16 apart; one column where the sheet's
                        // fields stack (560 px and below).
                        let harnesses = override_harnesses();
                        let cols = if new_project_fields_stacked(window.width_dp) { 1 } else { 2 };
                        for row in harnesses.chunks(cols) {
                            { use ::compose_rust::ui::Row; Row!(spacing = SP[3], modifier = Modifier::new().fill_max_width(), {
                                for &(kind, name) in row {
                                    let opts = override_options(kind, &accounts);
                                    let labels: Vec<String> = opts.iter().map(|(_, l)| l.clone()).collect();
                                    let at = d.overrides.get(kind).and_then(|id| opts.iter().position(|(i, _)| i == id)).unwrap_or(0);
                                    let shown = override_label(&server, &d, kind, &accounts, AccountsState::of(&accounts));
                                    { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                                        FieldRow(name, || {
                                            let (dr, opts, sv) = (draft, opts.clone(), server.clone());
                                            Select(&shown, &labels, at, 260.0, move |i| {
                                                if let Some((id, _)) = opts.get(i) {
                                                    dr.update(|s| pick_override(&sv, s, kind, id));
                                                }
                                            });
                                        });
                                    }) };
                                }
                                for _ in row.len()..cols {
                                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                                }
                            }) };
                        }
                    }) };
                });
                Section("팀 캐릭터", "팀원이 모두 고른 모양으로 보입니다. 저장하면 서버에 기록됩니다", false, None, || {
                    let dr = draft;
                    let shown = effective_style(Some(&d.style));
                    StylePicker(&b.name, shown, move |st| dr.update(|s| s.style = st.id().to_string()));
                    // The team character screen is no sidebar entry (D26, #503): this link is the way in.
                    // It leaves the sheet, so it waits for a clean draft instead of dropping edits.
                    let (u, closed, id) = (shared_ui().clone(), closed, b.id.clone());
                    AppButton("캐릭터 전체 보기", None, ButtonKind::Default, true, patch.is_empty() && !saving.get(), false, move || {
                        closed.set(None);
                        u.open_characters(&id);
                    });
                    if let Some(reason) = crate::app::ui::project::characters_link_reason(!patch.is_empty()) {
                        Label(reason, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
                    }
                });
                if leader_choice_visible(&b.id) {
                    // `.ps-leads`: one radio per member, clicking toggles `draft.leader_session`.
                    Section("리더 (오케스트레이터)", "프로젝트의 기존 세션 중에서 리더를 고릅니다. 다시 누르면 해제됩니다.", false, None, || {
                        if b.members.is_empty() {
                            Label("팀원이 없습니다", Fs::Md, Weight::Regular, Some(paint(p.text_2)), Some(1));
                        }
                        let cols = crate::app::ui::project::leader_cols(window.width_dp);
                        let review = crate::app::capture::env("EMBER_CR_LEADER");
                        { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                            for row in b.members.chunks(cols) {
                                { use ::compose_rust::ui::Row; Row!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                                    for m in row {
                                        let mut m = m.clone();
                                        m.leader = d.leader_session.as_deref() == Some(m.session_id.as_str());
                                        m.leader = review_leader(review.as_deref(), &b.members, &m);
                                        let (dr, sid) = (draft, m.session_id.clone());
                                        let on_toggle = move || {
                                            dr.update(|s| {
                                                if s.leader_session.as_deref() == Some(sid.as_str()) {
                                                    s.leader_session = None;
                                                } else {
                                                    s.leader_session = Some(sid.clone());
                                                }
                                            });
                                        };
                                        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), content = || LeaderOption(&m, &b.id, on_toggle)) };
                                    }
                                    for _ in row.len()..cols {
                                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                                    }
                                }) };
                            }
                        }) };
                    });
                } else {
                    Section("리더 (오케스트레이터)", "기본 프로젝트는 리더를 두지 않습니다", false, None, || {
                        Label("리더가 필요하면 프로젝트를 새로 만들어 옮기세요.", Fs::Md, Weight::Regular, Some(paint(p.text_2)), Some(1));
                    });
                }
                // 도구 접근 (FR-L38, FR-S14): this project's level for every tool, applied at once
                // (it is not part of 저장); the agent and session levels are on the Tools screen.
                let tools_scope = crate::app::ui::tools::Scope::Project(b.id.clone());
                Section(crate::app::ui::tools::SCOPE_TITLE, crate::app::ui::tools::PROJECT_SCOPE_HINT, false, None, || {
                    super::tools::ScopeAccessList(&tools_scope, tools_editable);
                });
                Section("연결", "이 프로젝트에 묶인 루틴, 채널, 버전 관리로 바로 이동합니다", false, None, || {
                    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                        let nav_enabled = patch.is_empty() && !saving.get();
                        { use ::compose_rust::ui::FlowRow; FlowRow!(horizontal_spacing = SP[1], vertical_spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                            let routine_label = links_now.routine_button_label();
                            let channel_label = links_now.channel_button_label();
                            let (u, closed_r, id) = (shared_ui().clone(), closed, b.id.clone());
                            AppButton(&routine_label, None, ButtonKind::Default, true, nav_enabled, false, move || {
                                closed_r.set(None);
                                u.set_selected_project(Some(id.clone()));
                                shell::choose(&u, NavMenu::Routines);
                            });
                            let (u, closed_c, id) = (shared_ui().clone(), closed, b.id.clone());
                            AppButton(&channel_label, None, ButtonKind::Default, true, nav_enabled, false, move || {
                                closed_c.set(None);
                                u.set_selected_project(Some(id.clone()));
                                shell::choose(&u, NavMenu::Channels);
                            });
                            let (u, closed_v, id) = (shared_ui().clone(), closed, b.id.clone());
                            AppButton("버전 관리", Some(crate::app::ui::cr::shell::ICON_CLOCK_SVG), ButtonKind::Default, true, nav_enabled, false, move || {
                                closed_v.set(None);
                                u.set_selected_project(Some(id.clone()));
                                shell::choose(&u, NavMenu::VersionControl);
                            });
                        }) };
                        Label(&links_now.summary_line(), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
                        if let Some(reason) = crate::app::ui::project::characters_link_reason(!patch.is_empty()) {
                            Label(reason, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
                        }
                    }) };
                });
                Section("위험 영역", danger_hint(&b.id), false, Some(paint(p.red.strong)), || {
                    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                        // 보관 is one tap (it can be undone); 삭제 asks twice (`delete_step`).
                        let armed = remember_with_key(b.id.clone(), || mutable_state_of(None::<i64>));
                        let (archived, now) = (server.archived, crate::app::demo::now_ms());
                        for row in danger_rows_for(&b.id, b.members.len(), archived, delete_armed(armed.get(), now)) {
                            let (project, closed, full, saving, failure, armed) = (b.id.clone(), closed, full, saving, failure, armed);
                            let part = row.part;
                            DangerRowView(&row, row.enabled && !saving.get(), move || {
                                if part == SettingsPart::Archive {
                                    save_settings(project.clone(), archive_patch(archived), closed, full, saving, failure);
                                    return;
                                }
                                let now = crate::app::demo::now_ms();
                                match delete_step(armed.get_untracked(), now) {
                                    DeleteStep::Arm => armed.set(Some(now)),
                                    DeleteStep::Wait => {}
                                    DeleteStep::Delete => {
                                        armed.set(None);
                                        delete_project_now(project.clone(), closed, full, saving, failure);
                                    }
                                }
                            });
                        }
                    }) };
                });
            }) };
        }) };
    });
    // The unsaved-changes question (FR-L26): 닫기 leaves, 계속 편집 goes back to the form.
    {
        let keep = {
            let c = confirm;
            move || c.set(false)
        };
        EmberSheetFooted("변경 사항", confirm.get(), keep, || {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
                Label(DISCARD_QUESTION, Fs::Md, Weight::Regular, None, Some(3));
            }) };
        }, || {
            AppButton("계속 편집", None, ButtonKind::Default, true, true, false, keep);
            let (c, mut leave) = (confirm, on_close.clone());
            AppButton("닫기", None, ButtonKind::Primary, true, true, false, move || {
                c.set(false);
                leave();
            });
        });
    }
}

/// `.ps-check`: a check box, the computer icon, the name and the status dot, ticked when the
/// computer is assigned. Ticking assigns or unassigns at once (FR-L4).
/// The `.ps-ic` icons of the settings' computer list (FR-X10a).
const ICON_SERVER_SVG: &str = include_str!("../../../../assets/nav/server.svg");
const ICON_PC_SVG: &str = include_str!("../../../../assets/nav/pc.svg");
const ICON_GLOBE_SVG: &str = include_str!("../../../../assets/nav/globe.svg");

/// Side of the box in a computer chip: the mockup's is the browser's own 13 px checkbox.
const COMPUTER_CHECK_SIDE: f32 = 13.0;
/// Its corner, which the browser draws smaller than any corner token.
const COMPUTER_CHECK_RADIUS: f32 = 2.5;

/// The box's outline: the fill's own blue when it is on, so no ring shows around it, and a
/// dark grey when it is off.
fn computer_check_outline(on: bool, p: &Palette) -> Paint {
    if on { Paint::Role(ColorRole::Primary) } else { paint(p.text_2) }
}

fn ComputerCheck(c: &ComputerChip, on: bool, project: String) {
    let p = ember_theme().palette;
    let (_, tone) = reach_pill(c.reachability);
    let dot = super::components::pill_colors(tone.into(), p).0;
    let (bg, edge) = if on { (p.sel, p.ink) } else { (p.surface, p.line) };
    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().height(H_CTL).background(paint(bg)).border(1.0, paint(edge)).squircle(CORNER_SM), {
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
            let id = c.id.clone();
            { use ::compose_rust::ui::Checkbox; Checkbox!(on, move |v| set_assignment(project.clone(), id.clone(), v), size = COMPUTER_CHECK_SIDE, outline_color = computer_check_outline(on, p), modifier = Modifier::new().size(16.0, 16.0).squircle(COMPUTER_CHECK_RADIUS)) };
            let icon = match crate::app::ui::project::computer_icon(c) {
                crate::app::ui::project::ComputerIcon::Server => ICON_SERVER_SVG,
                crate::app::ui::project::ComputerIcon::Pc => ICON_PC_SVG,
                crate::app::ui::project::ComputerIcon::Globe => ICON_GLOBE_SVG,
            };
            NavIcon(icon, p.text_2.to_argb(), 16.0);
            Label(&c.name, Fs::Sm, Weight::Regular, None, Some(1));
            super::home::Dot(dot);
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
        }) };
}

/// Review captures only (`EMBER_CR_LEADER`, review-capture builds): which card shows as chosen. Unset
/// keeps the server's leader; `first` marks the first member; any other value marks the member of
/// that name. It proves the chosen card's `sel` background, which the demo (no leader) never shows.
fn review_leader(value: Option<&str>, members: &[Member], m: &Member) -> bool {
    match value {
        None | Some("") => m.leader,
        Some("first") => members.first().is_some_and(|f| f.session_id == m.session_id),
        Some(name) => m.name == name,
    }
}

/// The member's character on a leader card (`bot(s,30)` in the mockup's `.ps-lead`).
pub const LEADER_AVATAR: f32 = 30.0;

/// The radio mark on a leader card: the toolkit's radio button in the mockup's colours and
/// size (compose-rust#545), named by its member. Pressing it toggles the member as leader.
pub fn LeaderMark(selected: bool, name: &str, mut on_toggle: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::RadioButton; RadioButton!(selected, move |_| on_toggle(), ring_color = paint(p.text_2), dot_color = paint(p.ink), size = 16.0, accessible_name = name) };
}

fn LeaderOption(m: &Member, project_id: &str, on_toggle: impl FnMut() + Clone + 'static) {
    let p = ember_theme().palette;
    // `.ps-lead:has(input:checked)`: the chosen card is on `sel` with an `ink` border.
    let card = Modifier::new().fill_max_width().padding(10.0).border(1.0, paint(if m.leader { p.ink } else { p.line })).squircle(CORNER_MD);
    let card = if m.leader { card.background(paint(p.sel)) } else { card };
    let card_toggle = on_toggle.clone();
    let mark_toggle = on_toggle;
    Clickable(Modifier::new().fill_max_width().squircle(CORNER_MD), Alignment::CenterStart, card_toggle, || {
        { use ::compose_rust::ui::Row; Row!(spacing = 10.0, alignment = Alignment::CenterStart, modifier = card, {
                LeaderMark(m.leader, &m.name, mark_toggle);
                // The member's character, 30 dp, between the mark and the name (review st F).
                Character(&m.agent, m.leader, LEADER_AVATAR, &m.name, project_id, CharState::from_status(m.status), None);
                { use ::compose_rust::ui::Column; Column!(spacing = 2.0, modifier = Modifier::new().weight(1.0), {
                    Label(&m.name, Fs::Sm, Weight::Semibold, None, Some(1));
                    Label(&m.task, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
                }) };
            }) };
    });
}

const ICON_SPARK_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24" fill="none" stroke="currentColor" stroke-width="1.5"><path stroke-linecap="round" stroke-linejoin="round" d="M9.813 15.904 9 18.75l-.813-2.846a4.5 4.5 0 0 0-3.09-3.09L2.25 12l2.846-.813a4.5 4.5 0 0 0 3.09-3.09L9 5.25l.813 2.846a4.5 4.5 0 0 0 3.09 3.09L15.75 12l-2.846.813a4.5 4.5 0 0 0-3.09 3.09ZM18.259 8.715 18 9.75l-.259-1.035a3.375 3.375 0 0 0-2.455-2.456L14.25 6l1.036-.259a3.375 3.375 0 0 0 2.455-2.456L18 2.25l.259 1.035a3.375 3.375 0 0 0 2.456 2.456L21.75 6l-1.035.259a3.375 3.375 0 0 0-2.456 2.456ZM16.894 20.567 16.5 21.75l-.394-1.183a2.25 2.25 0 0 0-1.423-1.423L13.5 18.75l1.183-.394a2.25 2.25 0 0 0 1.423-1.423l.394-1.183.394 1.183a2.25 2.25 0 0 0 1.423 1.423l1.183.394-1.183.394a2.25 2.25 0 0 0-1.423 1.423Z"/></svg>"#;

/// Compact `.pickchip` pill for `새 팀원 기본값`: 32 dp pill with leading glyph, label and chevron.
fn DefaultPickerChip(
    icon: &'static str,
    text: &str,
    warn: bool,
    expanded: bool,
    on_click: impl FnMut() + 'static,
) {
    let p = ember_theme().palette;
    let (fill, ink, chev) = if warn {
        (p.red.soft, p.red.strong, p.red.strong)
    } else if expanded {
        (p.hover, p.text, p.muted)
    } else {
        (p.surface_2, p.text_2, p.muted)
    };
    Clickable(
        Modifier::new()
            .height(H_CTL)
            .background(paint(fill))
            .shape_role(ShapeRole::Full)
            .expanded(expanded),
        Alignment::Center,
        on_click,
        || {
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, {
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[2])) };
                NavIcon(icon, ink.to_argb(), 16.0);
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
                Label(text, Fs::Sm, Weight::Medium, Some(paint(ink)), Some(1));
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
                NavIcon(shell::ICON_CHEVRON_DOWN_SVG, chev.to_argb(), 14.0);
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[2])) };
            }) };
        },
    );
}

/// The border of `.ps-danger` (`project.css`): `color-mix(in srgb, var(--c-red) 30%, var(--line))`.
/// Blends 30% `p.red.strong` with 70% `p.line` per sRGB channel so the red tint reads clearly in
/// both light and dark themes.
pub fn danger_card_border(p: &Palette) -> compose_rust::Color {
    let mix = |a: u32, b: u32| -> u32 { ((a * 30 + b * 70 + 50) / 100).min(255) };
    let r = p.red.strong.to_argb();
    let l = p.line.to_argb();
    let red = mix((r >> 16) & 0xff, (l >> 16) & 0xff);
    let green = mix((r >> 8) & 0xff, (l >> 8) & 0xff);
    let blue = mix(r & 0xff, l & 0xff);
    compose_rust::Color::rgb((red << 16) | (green << 8) | blue)
}

/// `.ps-danger`: the title and what it does at the left, the destructive button at the right.
fn DangerRowView(row: &crate::app::ui::project::DangerRow, enabled: bool, on_click: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().padding(SP[2]).border(1.0, paint(danger_card_border(p))).squircle(CORNER_MD), {
            { use ::compose_rust::ui::Column; Column!(spacing = 2.0, modifier = Modifier::new().weight(1.0), {
                Label(row.title, Fs::Sm, Weight::Semibold, None, Some(1));
                Label(&row.note, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
            }) };
            AppButton(row.button, None, ButtonKind::Destructive, true, enabled, false, on_click);
        }) };
}

#[cfg(test)]
mod tests {
    #[test]
    fn fr_l10_7_the_header_theme_button_shows_the_theme_in_use() {
        assert_eq!(super::theme_icon(false), super::shell::ICON_SUN_SVG);
        assert_eq!(super::theme_icon(true), super::shell::ICON_MOON_SVG);
        let src = include_str!("project.rs").split("#[cfg(test)]").next().unwrap();
        let button = &src[src.find("pub fn ThemeButton").unwrap()..];
        let button = &button[..button.find("\n}\n").unwrap()];
        assert!(button.contains("NavIcon(theme_icon(dark),"));
        // The sidebar's 테마 row makes the same choice.
        let shell_src = include_str!("shell.rs");
        assert!(shell_src.contains("if theme.scheme == Scheme::Dark { ICON_MOON_SVG } else { ICON_SUN_SVG }"));
    }

    use super::*;

    #[test]
    fn fr_l10_4_project_ide_chooser_hangs_from_the_ide_button() {
        let src = include_str!("project.rs").split("#[cfg(test)]").next().unwrap();
        let ide = src.split("fn IdeMenu(").nth(1).unwrap().split("\nfn ").next().unwrap();
        assert!(ide.contains("PopoverMenu(") && ide.contains("PopKind::Drop") && ide.contains("PopoverAlign::End"));
        assert!(ide.contains("IDE_MENU_HEAD") && ide.contains("ide_pop_rows(&choices, remembered)"));
        // The chevron stands as high as the 40 dp button, so the menu hangs 6 below both.
        assert!(ide.contains("IdeChevronSized(open, false, H_BTN)"));
        assert_eq!(H_BTN, 40.0);
        assert!(!src.contains("OptionSheet("), "no centred option sheet is left on the project screen");
    }
    use compose_rust::protocol::{decode_batch, HostEvent, Mutation, PropertyValue};
    use compose_rust::{Host, Recomposer};

    /// FR-S17: in demo mode the member rows show the demo's activity: an open approval's
    /// request line, a last message with its time, and a just-added member with none.
    #[test]
    fn fr_s17_demo_member_rows_show_their_activity() {
        let _guard = crate::app::services::test_guard();
        let s = crate::app::services::test_services();
        let now = crate::app::demo::now_ms();
        let data = tempfile::tempdir().unwrap();
        crate::app::demo::DemoSource::new(now, data.path().to_path_buf()).reset(&s.client, now);
        let members: Vec<Member> = s.client.read(|st| {
            crate::app::ui::project::project_boxes(st)
                .into_iter()
                .find(|b| b.id == "second-project")
                .expect("second project")
                .members
        });
        let row = |id: &str| -> String {
            let m = members.iter().find(|m| m.session_id == id).cloned().expect(id);
            let mut host = Host::new(move || {
                let m = m.clone();
                Box::new(Recomposer::new(move || MemberRow(&m, "second-project", &services().ui, false)))
            });
            let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
            batch.iter().map(|x| format!("{x:?}")).collect()
        };
        let waiting = row("demo-s6");
        assert!(waiting.contains("승인 요청: git status"), "{waiting}");
        let running = row("demo-s3");
        assert!(running.contains("스크립트를 확인하고 있습니다."), "{running}");
        let added = row("demo-s9");
        assert!(added.contains(crate::app::ui::project::NO_ACTIVITY), "{added}");
    }

    #[test]
    fn fr_c2_add_computer_chip_sub_is_short_enough_to_show_whole() {
        let c = ComputerChip {
            id: "a".into(),
            name: "a".into(),
            reachability: crate::core::state::Reachability::Online,
            running: 2,
            projects: vec!["p".into(); 3],
            ..Default::default()
        };
        assert_eq!(chip_sub(&c), "온라인 \u{b7} 실행 2");
        assert!(text_px(&chip_sub(&c), Fs::Xs.size()) <= 180.0);
    }

    fn member(id: &str, status: LauncherStatus) -> Member {
        Member {
            session_id: id.into(),
            name: format!("m-{id}"),
            task: "task".into(),
            agent: "claude-code".into(),
            status,
            leader: false,
            updated_at: 0,
        }
    }

    #[test]
    fn fr_l26_a_leader_card_carries_the_member_character() {
        // Review st F: the mockup's `.ps-lead` cards draw the member (`bot(s,30)`) between the
        // radio and the name; ours had none. The chosen card is on `sel`.
        let _guard = crate::app::services::test_guard();
        // (widget, node id, modifiers), the widget as its debug name.
        let sent = |leader: bool| -> Vec<(String, u32, Vec<String>)> {
            let mut host = Host::new(move || {
                Box::new(Recomposer::new(move || {
                    let mut m = member("a", LauncherStatus::Running);
                    m.leader = leader;
                    LeaderOption(&m, "p", || {});
                }))
            });
            let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
            let mut nodes: Vec<(String, u32, Vec<String>)> = Vec::new();
            for m in batch.iter() {
                match m {
                    Mutation::Create { node_id, widget } => nodes.push((format!("{widget:?}"), *node_id, Vec::new())),
                    Mutation::SetModifier { node_id, modifier, .. } => {
                        if let Some(n) = nodes.iter_mut().find(|n| n.1 == *node_id) {
                            n.2.push(format!("{modifier:?}"));
                        }
                    }
                    _ => {}
                }
            }
            nodes
        };
        let p = ember_theme().palette;
        let sel = format!("{:?}", compose_rust::schema::Modifier::Background(paint(p.sel)));
        for leader in [true, false] {
            let nodes = sent(leader);
            let radio = nodes.iter().position(|n| n.0 == "RadioButton").expect("radio");
            let image = nodes.iter().position(|n| n.0 == "Image").expect("the member's character");
            assert!(image > radio, "the character follows the radio");
            assert!(nodes[image].2.iter().any(|m| m.contains("30.0")), "30 dp: {:?}", nodes[image].2);
            let card_on_sel = nodes.iter().any(|n| n.0 == "Row" && n.2.contains(&sel));
            assert_eq!(card_on_sel, leader, "only the chosen card is on sel");
        }
        assert_eq!(LEADER_AVATAR, 30.0);
    }

    #[test]
    fn fr_l26_2_review_env_picks_the_chosen_leader_card() {
        let mut a = member("a", LauncherStatus::Running);
        a.leader = true;
        let b = member("b", LauncherStatus::Running);
        let all = vec![a.clone(), b.clone()];
        assert!(review_leader(None, &all, &a) && !review_leader(None, &all, &b), "unset keeps the server's leader");
        assert!(review_leader(Some("first"), &all, &a) && !review_leader(Some("first"), &all, &b));
        assert!(!review_leader(Some("m-b"), &all, &a) && review_leader(Some("m-b"), &all, &b), "by name");
        let production = include_str!("project.rs").split("#[cfg(test)]").next().unwrap();
        assert!(production.contains("crate::app::capture::env(\"EMBER_CR_LEADER\")"), "review-capture builds only");
    }

    #[test]
    fn the_leader_mark_is_the_toolkit_radio_and_the_opened_search_row_asks_for_focus() {
        // compose-rust#545 (#673): `.ps-lead` draws the toolkit `RadioButton` in the mockup's
        // colours and size, in place of a ring with a filled centre. The Host owns its value.
        let _guard = crate::app::services::test_guard();
        let sent = |leader: bool| -> Vec<String> {
            let mut host = Host::new(move || {
                Box::new(Recomposer::new(move || {
                    let mut m = member("a", LauncherStatus::Running);
                    m.leader = leader;
                    LeaderOption(&m, "p", || {});
                }))
            });
            let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
            let radio = batch
                .iter()
                .find_map(|m| match m {
                    Mutation::Create { node_id, widget: compose_rust::WidgetKind::RadioButton } => Some(*node_id),
                    _ => None,
                })
                .expect("a toolkit radio button");
            batch
                .iter()
                .filter_map(|m| match m {
                    Mutation::SetProp { node_id, property, value } if *node_id == radio => Some(format!("{property:?}={value:?}")),
                    _ => None,
                })
                .collect()
        };
        let (on, off) = (sent(true), sent(false));
        assert!(on.iter().any(|p| p == "Checked=Bool(true)"), "{on:?}");
        assert!(off.iter().any(|p| p == "Checked=Bool(false)"), "{off:?}");
        for props in [&on, &off] {
            assert!(props.iter().any(|p| p == "AccessibleName=String(\"m-a\")"), "named by its member: {props:?}");
            assert!(props.iter().any(|p| p.starts_with("ContainerColor=")), "the ring colour: {props:?}");
            assert!(props.iter().any(|p| p.starts_with("CheckColor=")), "the dot colour: {props:?}");
            assert!(props.iter().any(|p| p.starts_with("ControlSize=")), "16 dp: {props:?}");
        }
        let production = include_str!("project.rs").split("#[cfg(test)]").next().unwrap();
        let lead = production.split("fn LeaderOption(").nth(1).unwrap().split("\nfn ").next().unwrap();
        assert!(lead.contains("LeaderMark(m.leader, &m.name, "), "the card draws the interactive mark");
        assert!(!lead.contains(".border(1.5"), "no drawn ring is left");

        // compose-rust#410 (#673): the search row that the icon opens binds its field to a focus
        // handle and asks for the focus from an effect, once the field's node exists.
        let grid = production.split("fn Grid(").nth(1).unwrap().split("\nfn ").next().unwrap();
        assert!(grid.contains("let focus = cu::use_focus_handle();"));
        assert!(grid.contains("SearchFieldFocus(\"팀원 검색\", H_BTN, Some(field), move |v| q.set(v));"));
        assert!(grid.contains("launched_effect((), move || async move { focus.request() });"));
        let field = include_str!("components.rs").split("#[cfg(test)]").next().unwrap();
        assert!(field.contains("focus_handle = o.focus.as_ref(),"), "EmberField hands the handle to the toolkit field");
    }

    #[test]
    fn fr_l26_clicking_leader_option_toggles_selection_and_delete_waits_for_archive() {
        let _guard = crate::app::services::test_guard();
        use compose_rust::{EventPayload, PropertyKind};

        // Clicking a leader card toggles selection on and off.
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                let chosen = remember(|| mutable_state_of(None::<String>));
                let mut m = member("s1", LauncherStatus::Running);
                m.leader = chosen.get().as_deref() == Some("s1");
                let c = chosen;
                LeaderOption(&m, "p", move || {
                    c.update(|cur| {
                        if cur.as_deref() == Some("s1") {
                            *cur = None;
                        } else {
                            *cur = Some("s1".to_string());
                        }
                    });
                });
            }))
        });
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let radio = batch
            .iter()
            .find_map(|m| match m {
                Mutation::Create { node_id, widget: compose_rust::WidgetKind::RadioButton } => Some(*node_id),
                _ => None,
            })
            .expect("a toolkit radio button");
        let checked = |b: &[Mutation]| -> Vec<bool> {
            b.iter()
                .filter_map(|m| match m {
                    Mutation::SetProp { node_id, property: PropertyKind::Checked, value: PropertyValue::Bool(v) } if *node_id == radio => Some(*v),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(checked(&batch), vec![false]);
        let handler = batch
            .iter()
            .find_map(|m| match m {
                Mutation::SetProp { node_id, property: PropertyKind::OnValueChange, value: PropertyValue::Integer(h) } if *node_id == radio => Some(*h as u64),
                _ => None,
            })
            .expect("the radio's change handler");

        // First press selects the member as leader.
        let (bytes, _) = host
            .dispatch(HostEvent::new(radio, handler, EventPayload::ValueChanged(1.0)))
            .expect("dispatch select");
        let after_select = decode_batch(bytes).expect("decode");
        assert_eq!(checked(&after_select), vec![true]);

        // Second press clears the leader.
        let (bytes, _) = host
            .dispatch(HostEvent::new(radio, handler, EventPayload::ValueChanged(0.0)))
            .expect("dispatch clear");
        let after_clear = decode_batch(bytes).expect("decode");
        assert_eq!(checked(&after_clear), vec![false]);

        // Delete button is disabled until the project is archived.
        let delete_enabled_in_view = |archived: bool| -> bool {
            let mut h = Host::new(move || {
                Box::new(Recomposer::new(move || {
                    let [_, del] = danger_rows_for("ember", 2, archived, false);
                    DangerRowView(&del, del.enabled, || {});
                }))
            });
            let b = decode_batch(h.rebuild().expect("rebuild")).expect("decode");
            let btn = b
                .iter()
                .find_map(|m| match m {
                    Mutation::Create { node_id, widget: compose_rust::WidgetKind::Button } => Some(*node_id),
                    _ => None,
                })
                .expect("delete button");
            b.iter()
                .find_map(|m| match m {
                    Mutation::SetProp { node_id, property: PropertyKind::Enabled, value: PropertyValue::Bool(v) } if *node_id == btn => Some(*v),
                    _ => None,
                })
                .expect("enabled prop on delete button")
        };
        assert!(!delete_enabled_in_view(false), "delete must be disabled when not archived");
        assert!(delete_enabled_in_view(true), "delete must be enabled when archived");
    }

    #[test]
    fn the_settings_sheet_wraps_its_computer_checks_in_a_flow_row() {
        // compose-rust#521 (#673): no estimated chip width packs the lines.
        let production = include_str!("project.rs").split("#[cfg(test)]").next().unwrap();
        assert!(production.contains("FlowRow!(horizontal_spacing = SP[1], vertical_spacing = SP[1], modifier = Modifier::new().fill_max_width(), {\n                        for c in chips.iter() {\n                            ComputerCheck(c, b.computers.contains(&c.id), b.id.clone());"));
        assert!(!production.contains(&["computer_check", "_width"].concat()));
        assert!(!include_str!("../project.rs").contains(&["fn computer_check", "_width"].concat()), "the estimate is gone from the model too");
    }

    #[test]
    fn the_team_area_is_square_under_the_rule_and_round_at_the_cards_bottom() {
        // compose-rust#392 (#673): per-corner radii, `[top_start, top_end, bottom_end, bottom_start]`.
        let production = include_str!("project.rs").split("#[cfg(test)]").next().unwrap();
        let view = production.split("fn ProjectBoxView(").nth(1).unwrap().split("\nfn ").next().unwrap();
        assert!(view.contains(".background(paint(p.surface_2)).squircle_radii([0.0, 0.0, CORNER_XL, CORNER_XL]).padding(SP[3])"));
        assert!(!view.contains(".background(paint(p.surface_2)).corner_radius(CORNER_XL)"));
        assert_eq!(CORNER_XL, 24.0);
    }

    #[test]
    fn fr_l1_the_grid_follows_the_mockup_breakpoints() {
        assert_eq!((grid_cols(1440.0), grid_cols(1024.0), grid_cols(768.0), grid_cols(390.0)), (3, 2, 1, 1));
        assert_eq!((team_cols(768.0), team_cols(390.0)), (2, 1));
        assert!(full_two_columns(1024.0) && !full_two_columns(768.0));
    }

    #[test]
    fn fr_l2_the_team_segments_count_each_status_and_the_groups_put_waiting_first() {
        let ms = vec![
            member("a", LauncherStatus::Running),
            member("b", LauncherStatus::WaitingForApproval),
            member("c", LauncherStatus::Running),
            member("d", LauncherStatus::Failed),
        ];
        let segs = team_segments(&ms);
        assert_eq!(segs.iter().map(|s| s.2).collect::<Vec<_>>(), vec![2, 1, 0, 0, 1]);
        let g = grouped(&ms);
        assert_eq!(g[0].0, LauncherStatus::WaitingForApproval);
        assert_eq!(g[1].1.len(), 2);
    }

    #[test]
    fn fr_l1_stats_wrap_greedily_into_lines() {
        assert_eq!(wrap_lines(&[60.0, 60.0, 60.0], 14.0, 208.0), vec![vec![0, 1, 2]]);
        // Three 60 wide stats and two 14 gaps take 208.
        assert_eq!(wrap_lines(&[60.0, 60.0, 60.0], 14.0, 207.0), vec![vec![0, 1], vec![2]]);
        assert_eq!(wrap_lines(&[60.0, 60.0, 60.0], 14.0, 150.0), vec![vec![0, 1], vec![2]]);
        assert_eq!(wrap_lines(&[300.0, 20.0], 14.0, 100.0), vec![vec![0], vec![1]]);
        assert!(wrap_lines(&[], 14.0, 100.0).is_empty());
        assert!(stat_width(12, "승인 대기") > stat_width(1, "실행"));
    }

    #[test]
    fn fr_l1_a_box_matches_its_name_and_its_members() {
        let b = ProjectBox {
            id: "p".into(),
            name: "darkpyonix-ember".into(),
            members: vec![member("a", LauncherStatus::Running)],
            running: 1,
            waiting: 0,
            computers: vec![],
            top: None,
            repo: None,
            branch: None,
        };
        assert!(box_matches(&b, ""));
        assert!(box_matches(&b, "EMBER"));
        assert!(box_matches(&b, "m-a"));
        assert!(!box_matches(&b, "zzz"));
    }

    fn texts(batch: &[Mutation<'_>]) -> Vec<String> {
        batch
            .iter()
            .filter_map(|m| match m {
                Mutation::SetProp { value: PropertyValue::String(s), .. } => Some(s.to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn fr_l26_strip_arrows_are_named_for_assistive_technology() {
        // #671: `Modifier::label` sends the name as the node's accessible name.
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                let scroll = cu::remember_scroll_state();
                StripArrow(ICON_ARROW_LEFT_SVG, crate::app::ui::cr::a11y::SCROLL_LEFT, -1.0, &scroll);
                StripArrow(ICON_ARROW_RIGHT_SVG, crate::app::ui::cr::a11y::SCROLL_RIGHT, 1.0, &scroll);
            }))
        });
        let all = texts(&decode_batch(host.rebuild().expect("rebuild")).expect("decode"));
        for want in ["왼쪽으로 스크롤", "오른쪽으로 스크롤"] {
            assert!(all.iter().any(|t| t == want), "missing the name {want}: {all:?}");
        }
    }

    /// The scroll requests in `batch` for the scroller `row`: each target sent, and whether the
    /// last one is animated.
    fn scroll_requests(batch: &[Mutation<'_>], row: u32) -> (Vec<f32>, Option<bool>) {
        use compose_rust::schema::PropertyKind;
        let mut targets = Vec::new();
        let mut animated = None;
        for m in batch {
            match m {
                Mutation::SetProp { node_id, property: PropertyKind::Value, value: PropertyValue::Float(v) } if *node_id == row => targets.push(*v),
                Mutation::SetProp { node_id, property: PropertyKind::Determinate, value: PropertyValue::Bool(v) } if *node_id == row => animated = Some(*v),
                _ => {}
            }
        }
        (targets, animated)
    }

    /// The node and handler of the scroller in `batch` whose place the renderer reports.
    fn scroller(batch: &[Mutation<'_>]) -> (u32, u64) {
        use compose_rust::schema::PropertyKind;
        batch
            .iter()
            .find_map(|m| match m {
                Mutation::SetProp { node_id, property: PropertyKind::OnScrollChanged, value: PropertyValue::Integer(h) } => Some((*node_id, *h as u64)),
                _ => None,
            })
            .expect("a scroller with a scroll state")
    }

    /// The renderer's report: a scroller 300 wide at `x`, with 500 left to scroll at 0.
    fn scrolled_to(row: (u32, u64), x: f64) -> HostEvent<'static> {
        HostEvent::new(
            row.0,
            row.1,
            compose_rust::EventPayload::ScrollChanged {
                item: 0,
                settled: true,
                can_scroll_backward: x > 0.0,
                can_scroll_forward: x < 500.0,
                x_px: x,
                y_px: 0.0,
                max_x_px: 500.0,
                max_y_px: 0.0,
                viewport_width_px: 300.0,
                viewport_height_px: 64.0,
            },
        )
    }

    /// FR-L34.6: a press of a strip arrow asks for an animated scroll; the layout's own report of
    /// where the strip is asks for none.
    #[test]
    fn fr_l34_6_the_strip_arrows_glide() {
        use compose_rust::schema::PropertyKind;
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                let st = remember(|| Ui::new(&[], &[]));
                ComputerStrip(&[ComputerChip { id: "a".into(), name: "a".into(), ..Default::default() }], &st);
            }))
        });
        let row = scroller(&decode_batch(host.rebuild().expect("rebuild")).expect("decode"));
        // The strip overflows, so its arrows appear. It is in the middle, so both are enabled.
        let (bytes, _) = host.dispatch(scrolled_to(row, 250.0)).expect("report");
        let batch = decode_batch(bytes).expect("decode");
        assert_eq!(scroll_requests(&batch, row.0), (vec![], None), "a report moves nothing");
        let arrow = |name: &str| -> (u32, u64) {
            let node = batch
                .iter()
                .find_map(|m| match m {
                    Mutation::SetProp { node_id, value: PropertyValue::String(s), .. } if *s == name => Some(*node_id),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no arrow named {name}"));
            batch
                .iter()
                .find_map(|m| match m {
                    Mutation::SetProp { node_id, property: PropertyKind::OnClick, value: PropertyValue::Integer(h) } if *node_id == node => Some((node, *h as u64)),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{name} takes no press"))
        };
        let (right, left) = (arrow(super::super::a11y::SCROLL_RIGHT), arrow(super::super::a11y::SCROLL_LEFT));
        // One step is 80 % of the 300 wide strip.
        let (bytes, _) = host.dispatch(HostEvent::new(right.0, right.1, compose_rust::EventPayload::Clicked)).expect("press");
        assert_eq!(scroll_requests(&decode_batch(bytes).expect("decode"), row.0), (vec![490.0], Some(true)));
        let (bytes, _) = host.dispatch(HostEvent::new(left.0, left.1, compose_rust::EventPayload::Clicked)).expect("press");
        let (targets, animated) = scroll_requests(&decode_batch(bytes).expect("decode"), row.0);
        assert_eq!(targets, [10.0]);
        assert_ne!(animated, Some(false), "it stays animated");
    }

    /// FR-L34.6: a place the screen sets once it is laid out is reached at once.
    #[test]
    fn fr_l34_6_a_position_the_layout_sets_lands_at_once() {
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                let scroll = cu::remember_scroll_state();
                { use ::compose_rust::ui::ScrollRow; ScrollRow!(scroll_state = &scroll, {
                    Label("a", Fs::Sm, Weight::Regular, None, None);
                }) };
                ScrollToEnd(scroll.clone());
            }))
        });
        let row = scroller(&decode_batch(host.rebuild().expect("rebuild")).expect("decode"));
        let (bytes, _) = host.dispatch(scrolled_to(row, 0.0)).expect("report");
        let mut sent = scroll_requests(&decode_batch(bytes).expect("decode"), row.0);
        for frame in 1..=2_u64 {
            let bytes = host.render_frame(frame * 16_000_000).expect("render");
            let (targets, animated) = scroll_requests(&decode_batch(bytes).expect("decode"), row.0);
            sent.0.extend(targets);
            sent.1 = animated.or(sent.1);
        }
        assert_eq!(sent, (vec![500.0], Some(false)));
    }

    #[test]
    fn fr_l26_the_add_computer_chip_has_a_dashed_border() {
        // #671: `.cchip.add{border-style:dashed}`, a 1 px `line` border in 3 px dashes.
        for p in [&LIGHT, &DARK] {
            let frame = format!("{:?}", add_computer_chip_frame(p));
            assert!(frame.contains("border_dash: Some((3.0, 3.0))"), "{frame}");
            assert!(frame.contains("border_width: Some(1.0)"), "{frame}");
        }
        let src = include_str!("project.rs");
        let src = &src[..src.find("#[cfg(test)]").unwrap()];
        let strip = &src[src.find("fn ComputerStrip(").unwrap()..src.find("fn StripArrow(").unwrap()];
        assert!(strip.contains("let add = add_computer_chip_frame(p);"));
    }

    #[test]
    fn fr_l26_strip_arrow_state_comes_from_the_scroll_state() {
        let src = include_str!("project.rs");
        let src = &src[..src.find("#[cfg(test)]").unwrap()];
        let arrow = &src[src.find("fn StripArrow(").unwrap()..];
        let arrow = &arrow[..arrow.find("\n}\n").unwrap()];
        // The arrow reads the state itself, at composition and again at the press.
        assert!(arrow.contains("let enabled = strip_arrow_enabled(scroll.offset(), scroll.max_offset(), dir);"));
        assert!(arrow.contains("let (offset, max) = (s.offset(), s.max_offset());"));
        assert!(arrow.contains(".disabled(!enabled)"));
        let strip = &src[src.find("fn ComputerStrip(").unwrap()..src.find("fn StripArrow(").unwrap()];
        assert!(!strip.contains("scroll.offset()"), "the strip keeps no offset from composition");
        // compose-rust#818 landed after pin e52fbd39; no stale TODO(compose-rust#818) remains.
        assert!(!strip.contains("TODO(compose-rust#818)"), "compose-rust#818 is closed");
        // The step is the strip's viewport (compose-rust#818), read at the press, not the window.
        assert!(arrow.contains("let viewport = s.viewport_size();"), "{arrow}");
        assert!(!strip.contains("current_window_size()") && !arrow.contains("current_window_size()"));
        assert!(!strip.contains("TODO(compose-rust#817"), "the dash landed in v0.0.12");
        assert!(!strip.contains("TODO(compose-rust, #671)") && !arrow.contains("TODO("));
    }

    #[test]
    fn fr_l1_the_project_screen_shows_its_title_the_strip_and_the_boxes() {
        use compose_rust::{EventPayload, WindowHeightClass, WindowSizeClass};
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let mut host = Host::new(|| Box::new(Recomposer::new(ProjectScreen)));
        let mut all = texts(&decode_batch(host.rebuild().expect("rebuild")).expect("decode"));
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
        all.extend(texts(&decode_batch(bytes).expect("decode")));
        let has = |want: &str| all.iter().any(|t| t.contains(want));
        for want in ["프로젝트", "새 프로젝트", "새 팀원"] {
            assert!(has(want), "missing {want}: {all:?}");
        }
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l9_show_archived_includes_archived_sessions_in_project_boxes_and_side_sections() {
        use crate::core::wire::{SessionRecord, SessionStatus};
        use crate::core::Input;
        let mut state = crate::core::State::default();
        let active = SessionRecord {
            id: "s-active".into(),
            project: "ember".into(),
            title: "활성 작업".into(),
            agent: "claude-code".into(),
            agent_unknown: false,
            cwd: "/work".into(),
            model: None,
            native_id: None,
            status: SessionStatus::Running,
            created_at: 100,
            updated_at: 200,
            last_seq: 1,
            account_id: None,
            account_reason: None,
            pinned: false,
            archived: false,
            chat_mode: crate::core::wire::ChatMode::Agent,
            resumed: false,
        };
        let mut archived = active.clone();
        archived.id = "s-archived".into();
        archived.title = "보관된 작업".into();
        archived.archived = true;
        state.apply(Input::SessionsLoaded(vec![active, archived]));

        let hidden = project_boxes_with_archived(&state, false);
        assert_eq!(hidden.len(), 1);
        assert_eq!(hidden[0].members.len(), 1);
        assert_eq!(hidden[0].members[0].session_id, "s-active");

        let shown = project_boxes_with_archived(&state, true);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].members.len(), 2);
        assert!(shown[0].members.iter().any(|m| m.session_id == "s-archived"));

        let secs = crate::app::ui::session::side_sections(&shown, "ember", "");
        assert_eq!(secs.len(), 1);
        assert_eq!(secs[0].members.len(), 2);
    }

    #[test]
    fn fr_l26_wide_header_has_inline_search_and_no_icon_button() {
        use compose_rust::{EventPayload, WindowHeightClass, WindowSizeClass};
        let _guard = crate::app::services::test_guard();
        let ui = shared_ui();
        ui.go(crate::app::ui::Route::Projects);
        compose_rust::window::reset_window_size();
        let mut host = Host::new(|| Box::new(Recomposer::new(ProjectScreen)));
        let _ = host.rebuild().expect("rebuild");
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
        let batch = decode_batch(bytes).expect("decode");
        // Verify both the inline "팀원 검색" placeholder and the Search icon button exist at 1440dp.
        let has_placeholder = batch.iter().any(|m| {
            matches!(m, Mutation::SetProp { value: PropertyValue::String(s), .. } if *s == "팀원 검색")
        });
        let has_search_icon = batch.iter().any(|m| {
            matches!(m, Mutation::SetProp { property: compose_rust::schema::PropertyKind::Icon, .. }) && format!("{m:?}").contains("Search")
        });
        assert!(has_placeholder, "expected inline filter field at 1440dp");
        assert!(!has_search_icon, "no search icon button above 900dp");
        let has_search_button = batch.iter().any(|m| {
            matches!(m, Mutation::SetProp { value: PropertyValue::String(s), .. } if *s == crate::app::ui::cr::a11y::OPEN_MEMBER_SEARCH)
        });
        assert!(!has_search_button, "no named search button above 900dp");
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l26_header_search_icon_toggles_field_at_900_and_below() {
        assert!(search_icon_visible(900.0));
        assert!(search_icon_visible(390.0));
        assert!(!search_field_visible(800.0, false));
        assert!(search_field_visible(800.0, true));
        assert!(search_field_visible(1440.0, false));
    }

    #[test]
    fn fr_l26_the_header_search_button_is_named_and_says_whether_its_row_is_open() {
        // compose-rust#428, #429 (#673): Ember's SVG in the ring, a fixed Korean name and the
        // expanded state, in place of the unnamed toolkit glyph.
        let production = include_str!("project.rs").split("#[cfg(test)]").next().unwrap();
        let actions = production.split("fn ListActions(").nth(1).unwrap().split("\nfn ").next().unwrap();
        assert!(actions.contains("super::a11y::OPEN_MEMBER_SEARCH,"));
        assert!(actions.contains(".expanded(st.search_open.get()),"));
        assert!(actions.contains("NavIcon(shell::ICON_SEARCH_SVG, p.text_2.to_argb(), SEARCH_GLYPH)"));
        assert!(!actions.contains("IconRole::Search"), "no toolkit glyph is left");
        assert_eq!(crate::app::ui::cr::a11y::OPEN_MEMBER_SEARCH, "팀원 검색 열기");
        assert_eq!((H_BTN, SEARCH_GLYPH), (40.0, 18.0));
    }

    #[test]
    fn fr_l26_project_buttons_draw_heroicons_not_toolkit_glyphs() {
        // `docs/DESIGN.md` section 7: icons are Heroicons outline. The project screen's buttons
        // took the nearest `IconRole` glyph until `AppButton` drew an SVG in the toolkit
        // Button's content slot.
        let production = include_str!("project.rs").split("#[cfg(test)]").next().unwrap();
        assert!(!production.contains("IconRole"), "no toolkit glyph is left on the project screen");
        let model = include_str!("../project.rs");
        let header = model.split("\n\n").next().unwrap();
        assert!(!header.contains("workaround"), "the header lists no stand-in");
    }

    #[test]
    fn fr_l26_header_has_no_icon_above_900() {
        assert!(!search_icon_visible(901.0));
        assert!(!search_icon_visible(1440.0));
    }

    #[test]
    fn fr_l26_project_search_hook_is_debug_only() {
        assert!(search_hook_open(true, Some("open")));
        assert!(!search_hook_open(false, Some("open")));
        assert!(!search_hook_open(true, Some("1")));
        assert!(!search_hook_open(true, None));
    }

    #[test]
    fn fr_l26_closing_the_filter_clears_the_query() {
        assert_eq!(toggle_search(true, "abc"), (false, String::new()));
        assert_eq!(toggle_search(false, "abc"), (true, "abc".to_string()));
        assert_eq!(toggle_search(false, ""), (true, String::new()));
    }

    #[test]
    fn fr_l26_sheet_scroll_hook_reads_dp_or_end() {
        assert_eq!(sheet_scroll(None), None);
        assert_eq!(sheet_scroll(Some("120")), Some(SheetScroll::To(120.0)));
        assert_eq!(sheet_scroll(Some("junk")), None);
        assert_eq!(sheet_scroll(Some("0")), None);
        assert_eq!(sheet_scroll(Some("end")), Some(SheetScroll::End));
    }

    #[test]
    fn fr_l26_the_settings_sheet_scrolls_instead_of_leaving_sections_out() {
        // compose-rust#385: the review start scrolls the body with the toolkit's scroll state;
        // every section is composed, none is left out by an estimated height.
        let src = include_str!("project.rs");
        let production = src.split("#[cfg(test)]").next().unwrap();
        assert!(!production.contains(concat!("Sheet", "Skip")));
        assert!(!production.contains(concat!("EST_", "SEC_")));
        assert!(production.contains("ScrollColumn!(scroll_state = &sheet_scroll_state, modifier = Modifier::new().fill_max_width().height(body_height),"));
        assert!(production.contains("Some(SheetScroll::End) => ScrollToEnd(sheet_scroll_state.clone()),"));
        assert!(production.contains("Some(SheetScroll::To(dp)) => ScrollToOnce(sheet_scroll_state.clone(), dp),"));
    }

    #[test]
    fn fr_l38_project_sheet_hook_opens_settings_at_tool_access() {
        // `EMBER_CR_PROJECT_SHEET=tools` mirrors the mockup's `project.html#<id>/tools`: the
        // settings sheet, scrolled past the sections above 도구 접근.
        assert!(opens_settings(Some("settings")) && opens_settings(Some("tools")));
        assert!(!opens_settings(Some("computer")) && !opens_settings(None));
        assert_eq!(sheet_scroll_value(None, Some("tools")).as_deref(), Some("tools"));
        assert_eq!(sheet_scroll_value(Some("end"), Some("tools")).as_deref(), Some("end"));
        assert_eq!(sheet_scroll_value(None, Some("settings")), None);
        assert_eq!(sheet_scroll(Some("tools")), Some(SheetScroll::To(TOOLS_SECTION_OFFSET)));
    }

    /// The new-project sheet's body, from its `EmberSheetSized` call to the unsaved-changes question.
    fn new_project_sheet_source() -> &'static str {
        let src = include_str!("project.rs");
        let production = &src[..src.find("#[cfg(test)]").unwrap()];
        let body = &production[production.find("EmberSheetSized(\"새 프로젝트\"").unwrap()..];
        &body[..body.find("EmberSheetFooted(\"변경 사항\"").unwrap()]
    }

    #[test]
    fn fr_l32_1_new_project_buttons_are_in_the_header() {
        // #876 put 취소/만들기 in a footer that fell below the body at 390; the mockup has them
        // in the header (`project.js` projNew `.sheet-acts`), so the body leaves room for the
        // header only and the buttons are always on screen (review r6 item 7).
        // compose-rust#778 (v0.0.11): the body takes Modifier::max_height(new_body_height), so
        // new_project_body_estimate is gone.
        let src = include_str!("project.rs");
        let production = &src[..src.find("#[cfg(test)]").unwrap()];
        let sheet = &production[production.find("let new_body_height").unwrap()..production.find("EmberSheetSized(\"새 프로젝트\"").unwrap()];
        assert!(sheet.contains("super::components::SHEET_HEADER_CHROME_H,\n        )"), "{sheet}");
        assert!(!sheet.contains("SHEET_FOOTER_H"), "{sheet}");
        assert!(!production.contains(concat!("TODO(compose-rust#", "778")));
        assert!(!production.contains(&["new_project_body", "_estimate"].concat()));
        let body = new_project_sheet_source();
        assert!(body.starts_with("EmberSheetSized(\"새 프로젝트\", st.new_project.get(), SHEET_WIDTH_DEFAULT, false, request_close, Some(&mut new_actions),"), "{body}");
        assert!(!body.contains("SheetFooter("), "{body}");
        assert!(body.contains("ScrollColumn!(scroll_state = &new_scroll, modifier = Modifier::new().fill_max_width().max_height(new_body_height),"));

    }

    #[compose_rust::runtime::Composable]
    fn new_project_sheet_open() {
        let st = remember(|| {
            let u = Ui::new(&[], &[]);
            u.new_project.set(true);
            u
        });
        let ui = shared_ui().clone();
        Sheets(&[], &[], &st, &ui);
    }

    #[test]
    fn fr_l26_1_new_project_sheet_has_the_sections_and_header_buttons_of_the_mockup() {
        // Review r6 item 7: no 기본 header, no character hint, and the buttons in a footer.
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| Box::new(Recomposer::new(new_project_sheet_open)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let texts: Vec<String> = batch
            .iter()
            .filter_map(|m| match m {
                Mutation::SetProp { value: PropertyValue::String(t), .. } => Some(t.to_string()),
                _ => None,
            })
            .collect();
        let at = |want: &str| texts.iter().position(|t| t == want).unwrap_or_else(|| panic!("no {want}: {texts:?}"));
        assert_eq!(NEW_SEC_BASIC, ("기본", "프로젝트 이름과 저장소"));
        assert_eq!(NEW_SEC_STYLE.0, "팀 캐릭터");
        assert!(NEW_SEC_STYLE.1.contains("나중에 설정에서 바꿀 수 있습니다"));
        let (title, cancel, create) = (at("새 프로젝트"), at("취소"), at("만들기"));
        let (basic, basic_hint, style, style_hint) = (at("기본"), at(NEW_SEC_BASIC.1), at("팀 캐릭터"), at(NEW_SEC_STYLE.1));
        assert!(title < cancel && cancel < create, "the header: title, 취소, 만들기");
        assert!(create < basic, "the buttons come before the body, in the header");
        assert!(basic < basic_hint && basic_hint < at("이름") && at("이름") < style, "{texts:?}");
        assert!(style < style_hint, "{texts:?}");
    }

    /// Each node's widget and parent, and each text's node.
    type SheetTree = (std::collections::HashMap<u32, (String, Option<u32>)>, Vec<(String, u32)>);

    /// The new-project sheet at a window size: each node's widget and parent, and each text's node.
    fn new_project_tree(size: Option<(f32, f32)>) -> SheetTree {
        crate::app::ui::window_size::set_opened_for_test(size);
        let mut host = Host::new(|| Box::new(Recomposer::new(new_project_sheet_open)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        crate::app::ui::window_size::set_opened_for_test(None);
        let mut nodes = std::collections::HashMap::new();
        let mut texts = Vec::new();
        for m in batch.iter() {
            match m {
                Mutation::Create { node_id, widget } => {
                    nodes.insert(*node_id, (format!("{widget:?}"), None));
                }
                Mutation::Insert { parent_id, node_id, .. } => {
                    if let Some(n) = nodes.get_mut(node_id) {
                        n.1 = Some(*parent_id);
                    }
                }
                Mutation::SetProp { node_id, value: PropertyValue::String(t), .. } => texts.push((t.to_string(), *node_id)),
                _ => {}
            }
        }
        (nodes, texts)
    }

    /// The widget of the nearest node that holds both texts.
    fn nearest_shared(nodes: &std::collections::HashMap<u32, (String, Option<u32>)>, texts: &[(String, u32)], a: &str, b: &str) -> String {
        let chain = |want: &str| {
            let mut at = texts.iter().find(|(t, _)| t == want).map(|(_, id)| *id);
            assert!(at.is_some(), "no {want}: {texts:?}");
            let mut out = Vec::new();
            while let Some(id) = at {
                out.push(id);
                at = nodes.get(&id).and_then(|n| n.1);
            }
            out
        };
        let (ca, cb) = (chain(a), chain(b));
        let shared = ca.iter().find(|id| cb.contains(id)).expect("one tree");
        nodes[shared].0.clone()
    }

    fn project_grid_tree(size: (f32, f32)) -> SheetTree {
        crate::app::ui::window_size::set_opened_for_test(Some(size));
        let mut host = Host::new(|| Box::new(Recomposer::new(ProjectScreen)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        crate::app::ui::window_size::set_opened_for_test(None);
        let mut nodes = std::collections::HashMap::new();
        let mut texts = Vec::new();
        for m in batch.iter() {
            match m {
                Mutation::Create { node_id, widget } => {
                    nodes.insert(*node_id, (format!("{widget:?}"), None));
                }
                Mutation::Insert { parent_id, node_id, .. } => {
                    if let Some(n) = nodes.get_mut(node_id) {
                        n.1 = Some(*parent_id);
                    }
                }
                Mutation::SetProp { node_id, value: PropertyValue::String(t), .. } => texts.push((t.to_string(), *node_id)),
                _ => {}
            }
        }
        (nodes, texts)
    }

    #[test]
    fn fr_l28_7_project_box_actions_leave_the_title_row_at_360() {
        // Flip 4 review 2.2: at 360 the name was cut to about 85 dp beside the ring and the three
        // buttons. At 560 and below the buttons go to the stats row, as the mockup's "s a" area.
        assert!(box_actions_below(360.0));
        assert!(box_actions_below(560.0));
        assert!(!box_actions_below(561.0));
        assert!(!box_actions_below(0.0));
        assert_eq!(BOX_ACTIONS_W, 104.0);
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        // The demo's first project (the Flip 4 capture's "demo-pr...").
        let name = "demo-project".to_string();
        let (nodes, texts) = project_grid_tree((360.0, 880.0));
        assert_eq!(nearest_shared(&nodes, &texts, &name, super::super::a11y::VERSION_CONTROL), "Column", "not on the title row at 360");
        assert_eq!(nearest_shared(&nodes, &texts, super::super::a11y::VERSION_CONTROL, "컴퓨터"), "Row", "beside the stats");
        let (nodes, texts) = project_grid_tree((1440.0, 900.0));
        assert_eq!(nearest_shared(&nodes, &texts, &name, super::super::a11y::VERSION_CONTROL), "Row", "beside the name on a desktop");
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l26_1_new_project_fields_stack_at_560_and_below() {
        // `.ps-grid`: two columns, one at 560 px and below. At 390 the app kept 저장소 and
        // 기본 브랜치 side by side (r7 capture `project-sheet-new-390`), the mockup stacks them.
        assert!(!new_project_fields_stacked(1440.0));
        assert!(!new_project_fields_stacked(561.0));
        assert!(new_project_fields_stacked(560.0));
        assert!(new_project_fields_stacked(390.0));
        assert!(!new_project_fields_stacked(0.0), "an unreported width is not a phone");
        let _guard = crate::app::services::test_guard();
        let (nodes, texts) = new_project_tree(Some((1440.0, 900.0)));
        assert_eq!(nearest_shared(&nodes, &texts, "저장소", "기본 브랜치"), "Row", "side by side at 1440");
        assert_eq!(nearest_shared(&nodes, &texts, "이름", "저장소"), "Column");
        assert!(texts.iter().any(|(t, _)| t == NEW_NAME_HINT), "the mockup's name hint: {texts:?}");
        assert_eq!(NEW_NAME_HINT, "예: darkpyonix-docs");
        let (nodes, texts) = new_project_tree(Some((390.0, 844.0)));
        assert_eq!(nearest_shared(&nodes, &texts, "저장소", "기본 브랜치"), "Column", "stacked at 390");
        for want in ["이름", "저장소", "기본 브랜치", "github.com/...", "develop"] {
            assert!(texts.iter().any(|(t, _)| t == want), "{want}: {texts:?}");
        }
    }

    /// The settings sheet of a project with no members, as a tree, at a window size.
    fn settings_tree(size: (f32, f32)) -> SheetTree {
        crate::app::ui::window_size::set_opened_for_test(Some(size));
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                let b = ProjectBox {
                    id: "ember".into(),
                    name: "ember".into(),
                    members: vec![],
                    running: 0,
                    waiting: 0,
                    computers: vec![],
                    top: None,
                    repo: None,
                    branch: None,
                };
                let closed = remember(|| mutable_state_of(Some("ember".to_string())));
                let full = remember(|| mutable_state_of(None::<String>));
                SettingsSheet(&b, &[], closed, full, || {});
            }))
        });
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        crate::app::ui::window_size::set_opened_for_test(None);
        let mut nodes = std::collections::HashMap::new();
        let mut texts = Vec::new();
        for m in batch.iter() {
            match m {
                Mutation::Create { node_id, widget } => {
                    nodes.insert(*node_id, (format!("{widget:?}"), None));
                }
                Mutation::Insert { parent_id, node_id, .. } => {
                    if let Some(n) = nodes.get_mut(node_id) {
                        n.1 = Some(*parent_id);
                    }
                }
                Mutation::SetProp { node_id, value: PropertyValue::String(t), .. } => texts.push((t.to_string(), *node_id)),
                _ => {}
            }
        }
        (nodes, texts)
    }

    #[test]
    fn fr_l26_profile_overrides_are_two_a_row_and_stack_on_a_phone() {
        // `.ps-grid`: two columns, one at 560 px and below.
        let _guard = crate::app::services::test_guard();
        let names = override_harnesses().map(|(_, name)| name);
        let (nodes, texts) = settings_tree((1440.0, 900.0));
        assert_eq!(nearest_shared(&nodes, &texts, names[0], names[1]), "Row", "side by side at 1440");
        assert_eq!(nearest_shared(&nodes, &texts, names[0], names[2]), "Column", "the third is on the next row");
        let (nodes, texts) = settings_tree((390.0, 844.0));
        assert_eq!(nearest_shared(&nodes, &texts, names[0], names[1]), "Column", "stacked at 390");
    }

    #[test]
    fn fr_l26_the_settings_repository_fields_stack_on_a_phone() {
        let _guard = crate::app::services::test_guard();
        let (nodes, texts) = settings_tree((1440.0, 900.0));
        assert_eq!(nearest_shared(&nodes, &texts, "저장소", "기본 브랜치"), "Row", "side by side at 1440");
        let (nodes, texts) = settings_tree((390.0, 844.0));
        assert_eq!(nearest_shared(&nodes, &texts, "저장소", "기본 브랜치"), "Column", "stacked at 390");
    }

    #[test]
    fn fr_l26_member_defaults_have_a_label_above_each_picker() {
        // `.ps-field.full` twice: 하네스 · 모델 and its account note, then 권한 모드.
        let _guard = crate::app::services::test_guard();
        let (nodes, texts) = settings_tree((1440.0, 900.0));
        let at = |want: &str| texts.iter().position(|(t, _)| t == want).unwrap_or_else(|| panic!("no {want}: {texts:?}"));
        let (model, note, mode) = (at("하네스 \u{00b7} 모델"), at("계정은 하네스의 프로필을 따릅니다."), at("권한 모드"));
        assert!(at("새 팀원 기본값") < model && model < note && note < mode, "{texts:?}");
        assert_eq!(nearest_shared(&nodes, &texts, "하네스 \u{00b7} 모델", "권한 모드"), "Column", "one under the other");
        // The saved default has a harness and a model and no effort, so no label promises one.
        assert!(!texts.iter().any(|(t, _)| t.contains("추론 강도")), "{texts:?}");
    }

    #[test]
    fn fr_l4_the_computer_checkbox_is_square_as_in_the_mockup() {
        let _guard = crate::app::services::test_guard();
        let chip = ComputerChip { id: "mac-mini".into(), name: "mac-mini".into(), ..Default::default() };
        let mut host = Host::new(move || {
            let chip = chip.clone();
            Box::new(Recomposer::new(move || ComputerCheck(&chip, true, "ember".into())))
        });
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let check = batch
            .iter()
            .find_map(|m| match m {
                Mutation::Create { node_id, widget: compose_rust::WidgetKind::Checkbox } => Some(*node_id),
                _ => None,
            })
            .expect("a checkbox");
        let shapes: Vec<String> = batch
            .iter()
            .filter_map(|m| match m {
                Mutation::SetModifier { node_id, modifier, .. } if *node_id == check => Some(format!("{modifier:?}")),
                _ => None,
            })
            .collect();
        assert!(shapes.iter().any(|m| m.starts_with("Shape") && m.contains(&format!("{COMPUTER_CHECK_RADIUS:?}"))), "{shapes:?}");
        // On, the outline is the fill's colour: a grey one shows as a ring around the blue.
        let p = ember_theme().palette;
        assert_eq!(computer_check_outline(true, p), Paint::Role(ColorRole::Primary));
        assert_eq!(computer_check_outline(false, p), paint(p.text_2));
    }

    #[test]
    fn fr_l26_1_the_new_project_sheet_opens_with_the_caret_in_its_name() {
        // The mockup's `projNew` ends with `n.focus()` on the name field.
        let src = include_str!("project.rs").split("#[cfg(test)]").next().unwrap();
        let sheet = src.split("NEW_SEC_BASIC.0").next().unwrap().rsplit("let submit = {").next().unwrap();
        assert!(sheet.contains("launched_effect((), move || async move { take.request() })"));
        let name = src.split("FieldRow(\"이름\", || {").nth(1).unwrap().split("FieldRow(").next().unwrap();
        assert!(name.contains("placeholder: NEW_NAME_HINT.to_string()") && name.contains("focus: Some(name_focus.clone())"));
    }

    #[test]
    fn fr_l32_1_add_computer_caps_its_body_at_the_room() {
        // #876, compose-rust#778 (v0.0.11): the body takes Modifier::max_height(body_h) at every
        // size so it wraps its content when short and scrolls inside the cap when long.
        let src = include_str!("add_computer.rs");
        let production = src.split("#[cfg(test)]").next().unwrap();
        let sheet = &production[production.find("pub fn AddComputerSheet(").unwrap()..];
        let sheet = &sheet[..sheet.find("\n}\n").unwrap()];
        assert!(sheet.contains("ScrollColumn!(modifier = Modifier::new().fill_max_width().max_height(body_h), content ="), "{sheet}");
        assert!(!sheet.contains(".height(body_h)"), "{sheet}");
        assert!(sheet.contains("super::components::SHEET_HEADER_CHROME_H + super::components::SHEET_FOOTER_H"));
        assert!(!production.contains(concat!("TODO(compose-rust#", "778")));
    }

    #[test]
    fn fr_l32_1_sheet_scroll_end_reaches_the_new_project_sheet() {
        assert!(sheet_scroll_is_end(Some("end")));
        assert!(!sheet_scroll_is_end(Some("120")));
        assert!(!sheet_scroll_is_end(None));
        let body = new_project_sheet_source();
        assert!(body.contains("if review_end {\n                ScrollToEnd(new_scroll.clone());"), "{body}");
    }

    #[test]
    fn fr_l26_1_new_project_body_is_capped_at_the_room() {
        use super::super::components::{sheet_body_max_height, SHEET_HEADER_CHROME_H};
        let room = |w: f32, h: f32| sheet_body_max_height(w, h, false, SHEET_HEADER_CHROME_H).min(900.0);
        assert_eq!(room(1440.0, 900.0), 900.0 - 32.0 - 61.0);
        let _guard = crate::app::services::test_guard();
        crate::app::ui::window_size::set_opened_for_test(Some((1440.0, 900.0)));
        let mut host = Host::new(|| Box::new(Recomposer::new(new_project_sheet_open)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        crate::app::ui::window_size::set_opened_for_test(None);
        let max_h = format!("max_height: {:?}", room(1440.0, 900.0));
        assert!(
            batch.iter().any(|m| matches!(m, Mutation::SetModifier { modifier, .. } if format!("{modifier:?}").contains(&max_h))),
            "expected SizeIn with {max_h}"
        );
    }

    #[test]
    fn fr_l26_new_project_button_opens_sheet_outside_demo() {
        use compose_rust::{EventPayload, WindowHeightClass, WindowSizeClass};
        let src = include_str!("project.rs");
        let production = &src[..src.find("#[cfg(test)]").unwrap()];
        let list_actions = &production[production.find("fn ListActions(").unwrap()..];
        let list_actions = &list_actions[..list_actions.find("\n}\n").unwrap()];
        assert!(
            !list_actions.contains("demo.is_some()"),
            "ListActions must not gate 새 프로젝트 behind demo mode: {list_actions}"
        );
        assert!(
            !list_actions.contains("notice::post(SOON)"),
            "ListActions must not post SOON when clicking 새 프로젝트: {list_actions}"
        );
        assert!(
            list_actions.contains("AppButton(\"새 프로젝트\", Some(crate::app::ui::cr::session::ICON_FOLDER_SVG), ButtonKind::Default, false, true, false, open_new);"),
            "새 프로젝트 button must be enabled outside demo mode: {list_actions}"
        );

        let _guard = crate::app::services::test_guard();
        let ui = shared_ui();
        ui.go(crate::app::ui::Route::Projects);
        compose_rust::window::reset_window_size();
        let mut host = Host::new(|| Box::new(Recomposer::new(ProjectScreen)));
        let first_bytes = host.rebuild().expect("rebuild").to_vec();
        let first = decode_batch(&first_bytes).expect("decode");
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
        let batch = decode_batch(bytes).expect("decode");
        let mut parents = std::collections::HashMap::<u32, u32>::new();
        let mut clicks = std::collections::HashMap::<u32, u64>::new();
        let mut label_node = None;
        for m in first.iter().chain(batch.iter()) {
            match m {
                Mutation::Insert { parent_id, node_id, .. } => {
                    parents.insert(*node_id, *parent_id);
                }
                Mutation::SetProp {
                    node_id,
                    property: compose_rust::PropertyKind::OnClick,
                    value: PropertyValue::Integer(h),
                } => {
                    clicks.insert(*node_id, *h as u64);
                }
                Mutation::SetProp {
                    node_id,
                    value: PropertyValue::String(s),
                    ..
                } if *s == "새 프로젝트" => {
                    label_node = Some(*node_id);
                }
                _ => {}
            }
        }
        let mut cur = label_node.expect("새 프로젝트 button node");
        let click_target = loop {
            if let Some(&h) = clicks.get(&cur) {
                break (cur, h);
            }
            cur = *parents.get(&cur).expect("clickable ancestor for 새 프로젝트");
        };
        let after_bytes = host
            .dispatch(HostEvent::new(click_target.0, click_target.1, EventPayload::Clicked))
            .expect("click 새 프로젝트")
            .0
            .to_vec();
        let (resync_bytes, _) = host
            .dispatch(HostEvent::new(0, 0, EventPayload::Resync))
            .expect("resync after click");
        let mut after = texts(&decode_batch(&after_bytes).expect("decode after click"));
        after.extend(texts(&decode_batch(resync_bytes).expect("decode resync")));
        assert!(
            after.iter().any(|t| t == NEW_SEC_BASIC.1),
            "clicking 새 프로젝트 must open the create_project sheet: {after:?}"
        );
        assert_eq!(ui.notice.get_untracked(), None, "no SOON notice should be posted");
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l26_settings_sheet_prefills_fields_and_wires_live_links() {
        let src = include_str!("project.rs");
        let production = src.split("#[cfg(test)]").next().unwrap();
        let sheet = production.split("pub(super) fn SettingsSheet(").nth(1).unwrap().split("\nfn ").next().unwrap();
        assert!(sheet.contains("text: Some(if default_project { b.name.clone() } else { d.name.clone() })"));
        assert!(sheet.contains("text: Some(d.repo.clone())"));
        assert!(sheet.contains("text: Some(d.branch.clone())"));
        assert!(sheet.contains("member_default_model_label(&d.agent, &d.model)"));
        assert!(sheet.contains("member_default_mode_label(&d.mode)"));
        assert!(sheet.contains("load_project_links("));
        assert!(sheet.contains("NavMenu::Routines"));
        assert!(sheet.contains("NavMenu::Channels"));
        assert!(sheet.contains("NavMenu::VersionControl"));
        assert!(!sheet.contains("채널과 루틴 연결은 서버가 아직 알려 주지 않습니다"));

        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                let b = ProjectBox {
                    id: "ember".into(),
                    name: "ember".into(),
                    members: vec![],
                    running: 0,
                    waiting: 0,
                    computers: vec![],
                    top: None,
                    repo: Some("github.com/DarkPyonix/darkpyonix-ember".into()),
                    branch: Some("develop".into()),
                };
                let closed = remember(|| mutable_state_of(Some("ember".to_string())));
                let full = remember(|| mutable_state_of(None::<String>));
                SettingsSheet(&b, &[], closed, full, || {});
            }))
        });
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let all = texts(&batch);
        assert!(all.iter().any(|t| t == "ember"), "prefilled name text missing: {all:?}");
        assert!(all.iter().any(|t| t.starts_with("루틴 (")), "live routine link missing: {all:?}");
        assert!(all.iter().any(|t| t.starts_with("채널 (")), "live channel link missing: {all:?}");
        assert!(all.iter().any(|t| t == "버전 관리"), "vcs link missing: {all:?}");
    }

    #[test]
    fn fr_l26_full_project_tiles_wire_channels_and_navigate_to_routines_and_channels() {
        let src = include_str!("project.rs");
        let production = src.split("#[cfg(test)]").next().unwrap();
        let full = production.split("fn FullProject(").nth(1).unwrap().split("\n// --- IDE").next().unwrap();
        assert!(full.contains("load_project_channels("));
        assert!(full.contains("project_channel_tile("));
        assert!(full.contains("NavMenu::Routines"));
        assert!(full.contains("NavMenu::Channels"));
        assert!(!full.contains("{empty}. {SOON}"));
    }

    #[test]
    fn fr_l26_danger_section_heading_uses_red_title_color() {
        let _guard = crate::app::services::test_guard();
        let p = ember_theme().palette;
        let mut host = Host::new(move || {
            Box::new(Recomposer::new(move || {
                Section("기본", "설명", true, None, || {});
                Section("위험 영역", "되돌리기 어려운 작업", false, Some(paint(p.red.strong)), || {});
            }))
        });
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let node_for = |want: &str| -> u32 {
            batch
                .iter()
                .find_map(|m| match m {
                    Mutation::SetProp { node_id, value: PropertyValue::String(s), .. } if *s == want => Some(*node_id),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing heading {want}"))
        };
        let color_argbs = |id: u32| -> Vec<u32> {
            batch
                .iter()
                .filter_map(|m| match m {
                    Mutation::SetProp { node_id, value: PropertyValue::Integer(v), .. } if *node_id == id => Some(*v as u32),
                    _ => None,
                })
                .collect()
        };
        let danger_argbs = color_argbs(node_for("위험 영역"));
        let basic_argbs = color_argbs(node_for("기본"));
        assert!(danger_argbs.contains(&p.red.strong.to_argb()), "danger heading must use red.strong: {danger_argbs:x?}");
        assert!(basic_argbs.contains(&p.text.to_argb()), "default heading uses palette text: {basic_argbs:x?}");
        assert!(!basic_argbs.contains(&p.red.strong.to_argb()), "default heading must not be red: {basic_argbs:x?}");

        let src = include_str!("project.rs").split("#[cfg(test)]").next().unwrap();
        let sheet = src.split("pub(super) fn SettingsSheet(").nth(1).unwrap().split("\nfn ").next().unwrap();
        assert!(sheet.contains("\"위험 영역\", danger_hint(&b.id), false, Some(paint(p.red.strong))"));
    }

    #[test]
    fn fr_l26_danger_card_border_blends_red_30_percent_with_line() {
        // Exact sRGB 30% red.strong + 70% line (mockup: color-mix(in srgb, var(--c-red) 30%, var(--line))).
        assert_eq!(danger_card_border(&LIGHT), compose_rust::Color::rgb(0xe5beb6));
        assert_eq!(danger_card_border(&DARK), compose_rust::Color::rgb(0x64423c));

        let _guard = crate::app::services::test_guard();
        let p = ember_theme().palette;
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                let [archive, _] = danger_rows_for("ember", 2, false, false);
                DangerRowView(&archive, archive.enabled, || {});
            }))
        });
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let want_border = format!(
            "{:?}",
            compose_rust::schema::Modifier::Border { width: 1.0, paint: paint(danger_card_border(p)) }
        );
        let has_border = batch.iter().any(|m| {
            matches!(m, Mutation::SetModifier { modifier, .. } if format!("{modifier:?}") == want_border)
        });
        assert!(has_border, "DangerRowView must use danger_card_border(p): {want_border}");
    }

    #[test]
    fn fr_l26_member_defaults_render_as_compact_picker_chips() {
        let src = include_str!("project.rs").split("#[cfg(test)]").next().unwrap();
        let sheet = src.split("pub(super) fn SettingsSheet(").nth(1).unwrap().split("\nfn ").next().unwrap();
        let defaults_sec = sheet
            .split("\"새 팀원 기본값\"")
            .nth(1)
            .expect("defaults section")
            .split("\"프로필 덮어쓰기\"")
            .next()
            .expect("before profile section");
        assert!(defaults_sec.contains("PopoverMenu(") && defaults_sec.contains("PopKind::Mode"));
        assert!(defaults_sec.contains("DefaultPickerChip("));
        assert!(defaults_sec.contains("member_default_model_choices()"));
        assert!(defaults_sec.contains("member_default_mode_choices()"));
        assert!(!defaults_sec.contains("Select("), "no full-width Select dropdowns remain");
        assert!(!defaults_sec.contains("EmberField("), "no full-width model text field remains");

        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                DefaultPickerChip(ICON_SPARK_SVG, "Claude Code \u{00b7} Opus 5.5 \u{00b7} 높음", false, false, || {});
                DefaultPickerChip(super::super::session::ICON_SHIELD_SVG, "권한 묻지 않음", true, false, || {});
            }))
        });
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let all = texts(&batch);
        assert!(all.iter().any(|t| t == "Claude Code \u{00b7} Opus 5.5 \u{00b7} 높음"), "{all:?}");
        assert!(all.iter().any(|t| t == "권한 묻지 않음"), "{all:?}");
        let p = ember_theme().palette;
        let warn_bg = format!("{:?}", compose_rust::schema::Modifier::Background(paint(p.red.soft)));
        assert!(
            batch.iter().any(|m| matches!(m, Mutation::SetModifier { modifier, .. } if format!("{modifier:?}") == warn_bg)),
            "bypass mode chip must show red.soft warning fill"
        );
    }
}

/// Design review 2026-11-13 (B7, B8): the project screen against the mockup.
#[cfg(test)]
mod design_review_tests {
    use super::*;

    /// This file without this module, so a source check never finds its own literal.
    fn source() -> &'static str {
        let src = include_str!("project.rs");
        &src[..src.find("mod design_review_tests {").unwrap()]
    }

    #[test]
    fn design_b7_computer_chips_are_200_by_56_and_the_name_is_18_600() {
        assert_eq!(COMPUTER_CHIP, (200.0, 56.0));
        assert_eq!(COMPUTER_CHIP_TEXT_W, 120.0);
        assert_eq!(PROJECT_NAME, (Fs::Xl, Weight::Semibold));
        let src = source();
        assert!(src.contains("Modifier::new().size(COMPUTER_CHIP.0, COMPUTER_CHIP.1)"));
        assert!(src.contains("Label(&b.name, PROJECT_NAME.0, PROJECT_NAME.1, None, Some(1));"));
    }

    #[test]
    fn fr_l28_phone_header_subtitle_runs_the_full_width() {
        // #878: the menu room was beside the whole title column, so the subtitle wrapped at
        // x 284 of a 390 row that ends at x 374.
        let src = source();
        let head = &src[src.find("pub fn HeaderGap(").unwrap()..];
        let head = &head[..head.find("\n}\n").unwrap()];
        assert!(head.contains("let menu_room = if stacked && compact { PHONE_MENU_ROOM } else { 0.0 };"));
        // The spacer sits in the title's own row, before the subtitle.
        let room = head.find("Modifier::new().width(menu_room)").expect("menu room spacer");
        let sub = head.find("Label(sub, ").expect("subtitle");
        assert!(room < sub);
        assert!(head.contains("Row!(modifier = Modifier::new().fill_max_width(), content = titles)"));
        assert!(!head.contains("width(PHONE_MENU_ROOM)"), "no spacer beside the whole column");
    }

    #[test]
    fn fr_l27_7_phone_header_buttons_sit_at_the_right() {
        // Review row F6: mockup x 213..374 of a 390 window, the app drew them at x 16..144.
        let src = source();
        let head = &src[src.find("pub fn HeaderGap(").unwrap()..];
        let head = &head[..head.find("\n}\n").unwrap()];
        let at_end = head.find("if end {").expect("the end branch");
        let spacer = head[at_end..].find("Spacer!(modifier = Modifier::new().weight(1.0))").expect("a spacer before the actions");
        let actions = head[at_end..].find("trailing();").expect("the actions");
        assert!(spacer < actions, "the spacer comes first, so the actions end at the right edge");
        // Only the files screen on a phone asks for it; `Header` keeps the left.
        assert!(src.contains("HeaderGap(title, sub, compact, compact, 0.0, false, trailing)"));
        let files = include_str!("files.rs");
        assert!(files.contains("HeaderGap(\"파일\", subtitle, compact, compact, 6.0, compact, || {"));
    }

    /// The right-aligned form composes and sends the same texts as the left one. Where the
    /// actions land is a layout result, so a capture checks it (files, 390).
    #[test]
    fn fr_l27_7_end_header_still_sends_title_subtitle_and_actions() {
        use compose_rust::protocol::{decode_batch, Mutation, PropertyValue};
        use compose_rust::{Host, Recomposer};
        let _guard = crate::app::services::test_guard();
        let texts = |end: bool| -> Vec<String> {
            let mut host = Host::new(move || {
                Box::new(Recomposer::new(move || {
                    HeaderGap("파일", "설명", true, true, 6.0, end, || {
                        Label("ACTION", Fs::Sm, Weight::Medium, None, Some(1));
                    });
                }))
            });
            decode_batch(host.rebuild().expect("rebuild"))
                .expect("decode")
                .iter()
                .filter_map(|m| match m {
                    Mutation::SetProp { value: PropertyValue::String(s), .. } => Some(s.to_string()),
                    _ => None,
                })
                .collect()
        };
        // Both forms still send the title, the subtitle and the actions.
        for end in [false, true] {
            let all = texts(end);
            for want in ["파일", "설명", "ACTION"] {
                assert!(all.iter().any(|t| t == want), "end={end} lost {want}: {all:?}");
            }
        }
    }

    #[test]
    fn design_b8_page_titles_are_32_400() {
        assert_eq!(PAGE_TITLE_WEIGHT, Weight::Regular);
        assert!(source().contains("Label(title, if compact { Fs::Xl2 } else { Fs::Xl3 }, PAGE_TITLE_WEIGHT, None, Some(1));"));
        assert!(include_str!("vcs.rs").contains("Label(\"버전 관리\", Fs::Xl3, PAGE_TITLE_WEIGHT, None, None);"));
    }
}
