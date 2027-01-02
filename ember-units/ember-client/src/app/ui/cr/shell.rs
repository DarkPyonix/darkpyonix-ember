//! compose-rust version of `ui::shell` (#220 phase 2): the sidebar, the rail, the floating bottom
//! tabs and the navigation between menus (FR-L10, FR-L28, `docs/DESIGN.md` section 4.7).
//!
//! The decisions (menu order and labels, the screen a menu shows, which bottom tab a menu
//! belongs to, which layout a window size gets, the badges) are the plain functions and enums of
//! `ui::shell`, re-exported here and tested there; this file draws them.
//!
//! The window controls' strip (macOS traffic lights, Windows caption buttons, a Linux desktop's
//! own) is reserved from the toolkit's reported safe area on every system (FR-L33,
//! `safe_area::top_reservation`).

#![allow(non_snake_case)]

use std::cell::RefCell;
use std::collections::HashMap;

use compose_rust::runtime::{Composable, mutable_state_of, remember};
use compose_rust::schema::Window;
use compose_rust::ui::Modifier;
use compose_rust::{
    Alignment, AssetKind, Paint, SpaceRole,
};

pub use crate::app::ui::shell::{
    active_menu, badge_text, brand_mark_argb, caption_reserved_width, nav_badge, nav_mode,
    screen_for, tab_badge, tab_for_menu, toggled_collapse, tinted_svg, BottomTab, NavBadge,
    NavCounts, NavMenu, Screen, ShellMode, BOTTOM_TABS, ICON_GEAR_SVG, ICON_MOON_SVG,
    ICON_MORE_SVG, ICON_SUN_SVG, MARK_SIMPLE_SVG, MORE_MENUS, ORG_NAME, WINDOWS_CAPTION_HEIGHT_DP,
};
use super::components::{Clickable, EmberSheet, Label, NamedClickable};
use super::theme::*;
pub const ICON_SEARCH_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" fill=\"none\" viewBox=\"0 0 24 24\" stroke-width=\"1.5\" stroke=\"currentColor\"><path stroke-linecap=\"round\" stroke-linejoin=\"round\" d=\"m21 21-5.197-5.197m0 0A7.5 7.5 0 1 0 5.196 5.196a7.5 7.5 0 0 0 10.607 10.607Z\"/></svg>";
pub const ICON_MENU_SVG: &str = include_str!("../../../../assets/nav/menu.svg");
pub const ICON_HASH_SVG: &str = include_str!("../../../../assets/nav/hash.svg");
pub const ICON_USERS_SVG: &str = include_str!("../../../../assets/nav/users.svg");
/// The person icon of the account button in demo (mockup `I("user")`, FR-L44.2).
pub const ICON_USER_SVG: &str = include_str!("../../../../assets/nav/user.svg");
pub const ICON_SMILE_SVG: &str = include_str!("../../../../assets/nav/smile.svg");
pub const ICON_PLUS_SVG: &str = include_str!("../../../../assets/nav/plus.svg");
pub const ICON_DATABASE_SVG: &str = include_str!("../../../../assets/nav/database.svg");
pub const ICON_CPU_SVG: &str = include_str!("../../../../assets/nav/cpu.svg");
pub const ICON_GPU_SVG: &str = include_str!("../../../../assets/nav/gpu.svg");
pub const ICON_MEMORY_SVG: &str = include_str!("../../../../assets/nav/memory.svg");
pub const ICON_THERMO_SVG: &str = include_str!("../../../../assets/nav/thermo.svg");
pub const ICON_DISK_SVG: &str = include_str!("../../../../assets/nav/disk.svg");
pub const ICON_NETWORK_SVG: &str = include_str!("../../../../assets/nav/network.svg");
pub const ICON_FAN_SVG: &str = include_str!("../../../../assets/nav/fan.svg");
pub const ICON_GAUGE_SVG: &str = include_str!("../../../../assets/nav/gauge.svg");
pub const ICON_CLOSE_SVG: &str = include_str!("../../../../assets/nav/close.svg");
/// Heroicons pencil-square, the 새 세션 action.
pub const ICON_EDIT_SVG: &str = include_str!("../../../../assets/nav/edit.svg");
pub const ICON_INFO_SVG: &str = include_str!("../../../../assets/nav/info.svg");
pub const ICON_CHEVRON_DOWN_SVG: &str = include_str!("../../../../assets/nav/chevron-down.svg");
/// The mockup's `back` (Heroicons arrow-left, `icons.js`).
pub const ICON_BACK_SVG: &str = include_str!("../../../../assets/nav/back.svg");
/// Heroicons arrow-right, the forward action of a button (세션 열기, IDE 열기).
pub const ICON_FORWARD_SVG: &str = include_str!("../../../../assets/nav/arrow-right.svg");
/// Heroicons clock, the history action of a button (버전 관리).
pub const ICON_CLOCK_SVG: &str = include_str!("../../../../assets/nav/clock.svg");
/// Heroicons arrow-path, the refresh action of a button.
pub const ICON_REFRESH_SVG: &str = include_str!("../../../../assets/nav/refresh.svg");

use crate::app::model;
use crate::app::ui::coexist::{shared_ui, SharedUi};
use crate::app::ui::dash_pull::DashPull;
use crate::app::ui::Route;

fn transparent() -> Paint {
    Paint::Literal(compose_rust::Color::argb(0))
}

// ---------------------------------------------------------------------------------------------
// Navigation
// ---------------------------------------------------------------------------------------------

/// Go to a menu. Projects and a conversation are real screens; the rest only change the menu.
/// When the 루틴 screen's form is open and dirty, leaving 루틴 for another menu asks the discard
/// question first (FR-L25, #596).
pub fn choose(ui: &SharedUi, menu: NavMenu) {
    let route = ui.route.get_untracked();
    if active_menu(&route, ui.menu.get_untracked()) == NavMenu::Routines
        && menu != NavMenu::Routines
        && ui.routine_form_dirty.get_untracked()
    {
        ui.routine_pending_leave.set(Some(crate::app::ui::routines::Leave::NavMenu(menu)));
        return;
    }
    let in_conversation = matches!(route, Route::Conversation(_));
    match menu {
        NavMenu::Projects => ui.go(Route::Projects),
        NavMenu::Sessions => {
            if !in_conversation {
                let recent = ui.with_rows_no_previews(|s, cx| model::recent_sessions(s, cx, 1));
                if let Some(row) = recent.first() {
                    ui.open_conversation(&row.id);
                }
            }
        }
        _ => {
            if in_conversation {
                ui.go(Route::Projects);
            }
        }
    }
    ui.detail_open.set(false);
    ui.set_menu(menu);
    // Every menu choice, 홈 included, leaves the Home dashboard closed (FR-L39); the mark opens
    // it again ([`press_logo`]).
    if ui.dash.get_untracked() != DashPull::Closed {
        ui.dash.set(DashPull::Closed);
    }
}

/// Open the global search screen, asking the discard question first when leaving a dirty routine
/// form on 루틴 (FR-L25, #596).
pub fn open_search(ui: &SharedUi) {
    if active_menu(&ui.route.get_untracked(), ui.menu.get_untracked()) == NavMenu::Routines
        && ui.routine_form_dirty.get_untracked()
    {
        ui.routine_pending_leave.set(Some(crate::app::ui::routines::Leave::Search));
        return;
    }
    ui.go(Route::Search);
}

// ---------------------------------------------------------------------------------------------
// Pieces
// ---------------------------------------------------------------------------------------------

/// Leaked tinted icon bytes keyed by (icon, size, colour).
type IconCache = HashMap<(usize, u32), &'static [u8]>;

thread_local! {
    /// Tinted icon documents by (icon, colour). The toolkit takes `'static` bytes, so each
    /// distinct icon is leaked once and then reused.
    static ICONS: RefCell<IconCache> = RefCell::new(HashMap::new());
}

/// Whether an icon may be drawn in `argb`: a colour of either palette or its warning text, the
/// mark's, or white (on an avatar). Each icon is kept per colour, so the colours must be few (NFR-L5).
fn is_icon_colour(argb: u32) -> bool {
    let of = |p: &Palette| {
        let (_, warning) = super::compat::tone_colors(model::Tone::Warning, p);
        p.colours().iter().chain([&warning]).any(|c| c.to_argb() == argb)
    };
    of(&LIGHT)
        || of(&DARK)
        || [brand_mark_argb(false), brand_mark_argb(true), 0xffff_ffff].contains(&argb)
}

fn icon_bytes(svg: &'static str, argb: u32) -> &'static [u8] {
    debug_assert!(is_icon_colour(argb), "an icon in {argb:#010x}, which is no colour of the theme");
    ICONS.with(|cache| {
        *cache
            .borrow_mut()
            .entry((svg.as_ptr() as usize, argb))
            .or_insert_with(|| {
                Box::leak(tinted_svg(svg, argb).into_bytes().into_boxed_slice())
            })
    })
}

/// A stroke icon from the app's own SVG set, tinted to `argb` (the toolkit's `IconRole` set has
/// no such glyphs).
pub fn NavIcon(svg: &'static str, argb: u32, size: f32) {
    let id = compose_rust::asset(AssetKind::Svg, icon_bytes(svg, argb));
    { use ::compose_rust::ui::Image; Image!(id, modifier = Modifier::new().size(size, size)) };
}

/// The 18 px red count badge (`.redbadge`): white 11 px number on `red`.
pub fn RedBadge(n: usize) {
    let p = ember_theme().palette;
    let text = badge_text(n);
    let narrow = text.chars().count() <= 1;
    let width = if narrow { Some(18.0) } else { None };
    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new()
                .width_if(width)
                .height(18.0)
                .background(paint(p.red.strong))
                .corner_radius(9.0), alignment = Alignment::Center, {
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::Center, {
                if !narrow {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(5.0)) };
                }
                Label(&text, Fs::Xs2, Weight::Semibold, Some(paint(compose_rust::Color::rgb(0xffffff))), None);
                if !narrow {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(5.0)) };
                }
            }) };
        }) };
}

/// Whether the rail is the automatic one: the window is 1279 dp wide or less, so the width alone
/// decided it. FR-L10.6's width-only collapse (icons keep their place) applies to the desktop
/// collapse at 1280 dp and wider only; the automatic rail below keeps its centred layout.
pub fn auto_rail() -> bool {
    crate::app::ui::window_size::current_window_size().width_dp <= crate::app::ui::shell::RAIL_MAX_DP
}

/// The sidebar's side padding, the same expanded and collapsed (mockup `.side` 12, FR-L10.6).
pub const SIDE_PAD: f32 = SP[2];
/// The left padding inside a nav row, tool row and the user row, in both widths.
pub const ROW_PAD: f32 = SP[2];
/// The user row's own padding (mockup `.me`, 8 dp).
pub const ME_PAD: f32 = SP[1];

/// Where the icon of a nav row, a tool row or the avatar starts, from the sidebar's left edge.
/// It does not depend on `rail`: collapsing changes only the width and hides the labels, so no
/// icon moves (FR-L10.6, mockup `.app.collapsed`).
pub fn sidebar_icon_x(row: SideRow, _rail: bool) -> f32 {
    match row {
        SideRow::Nav | SideRow::Tool => SIDE_PAD + ROW_PAD,
        SideRow::Me => SIDE_PAD + ME_PAD,
        SideRow::Brand => SIDE_PAD + 6.0,
    }
}

/// The kinds of row the sidebar stacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideRow {
    Brand,
    Nav,
    Tool,
    Me,
}

/// One sidebar row: 38 px pill, icon, label, then a muted count or a red badge at the right.
/// Collapsed (`rail`) the row keeps its padding and icon; the label and count are hidden and
/// the red badge sits on the icon (`top 2, left 30`).
pub fn NavRow(menu: NavMenu, active: bool, badge: NavBadge, rail: bool, on_click: impl FnMut() + 'static) {
    if rail && auto_rail() {
        RailItem(menu, active, badge, on_click);
        return;
    }
    let p = ember_theme().palette;
    let fg = if active { p.ink_text } else { p.text_2 };
    let bg = if active { paint(p.ink) } else { transparent() };
    let tip = menu.label().to_string();
    NamedClickable(
        menu.label(),
        Modifier::new()
            .fill_max_width()
            .height(H_NAV_ITEM)
            .background(bg)
            .corner_radius(H_NAV_ITEM / 2.0),
        Alignment::CenterStart,
        on_click,
        move || {
            { use ::compose_rust::ui::Tooltip; Tooltip!(tip, content = move || {
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(ROW_PAD)) };
                NavIcon(menu.svg(), fg.to_argb(), 18.0);
                if !rail {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[2])) };
                    Label(menu.label(), Fs::Md, Weight::Medium, Some(paint(fg)), Some(1));
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                    match badge {
                        NavBadge::None => {}
                        NavBadge::Count(n) => {
                            let ink = if active { p.ink_text } else { p.muted };
                            Label(&n.to_string(), Fs::Xs, Weight::Regular, Some(paint(ink)), None);
                        }
                        NavBadge::Alert(n) => RedBadge(n),
                    }
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[2])) };
                }
            }) };
            if rail
                && let NavBadge::Alert(n) = badge {
                    // `.app.collapsed .nav .redbadge`: top 2, left 30, on the icon.
                    { use ::compose_rust::ui::Column; Column!({
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(2.0)) };
                        { use ::compose_rust::ui::Row; Row!({
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(30.0)) };
                            RedBadge(n);
                        }) };
                    }) };
                }
            }) };
        },
    );
}

/// One rail item: a 44 px rounded square with the icon centred and the red badge at its top
/// right corner. Its accessible name is `menu.label()`, matching the visible tooltip (`core.js`,
/// FR-L10, #501).
pub fn RailItem(menu: NavMenu, active: bool, badge: NavBadge, on_click: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    let fg = if active { p.ink_text } else { p.text_2 };
    let bg = if active { paint(p.ink) } else { transparent() };
    let tip = menu.label().to_string();
    NamedClickable(
        menu.label(),
        Modifier::new().size(44.0, 44.0).background(bg).squircle(12.0),
        Alignment::Center,
        on_click,
        move || {
            { use ::compose_rust::ui::Tooltip; Tooltip!(tip, content = move || {
                NavIcon(menu.svg(), fg.to_argb(), 20.0);
                if let NavBadge::Alert(n) = badge {
                    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().fill_max_width().fill_max_height(), alignment = Alignment::TopEnd, {
                            // `.nav .redbadge`: top 2, right 0.
                            { use ::compose_rust::ui::Column; Column!({
                                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(2.0)) };
                                RedBadge(n);
                            }) };
                        }) };
                }
            }) };
        },
    );
}

/// The Korean accessible name and tooltip of a rail footer tool button (`core.js` `.sidetools`,
/// FR-L10, #501).
pub fn rail_tool_label(label: &str) -> &'static str {
    match label {
        "검색" => super::a11y::SEARCH,
        "설정" => super::a11y::SETTINGS,
        "데모 초기화" => super::a11y::DEMO_RESET,
        s if s.starts_with("테마") => super::a11y::THEME,
        s if s.starts_with("플랫폼") => super::a11y::PLATFORM,
        _ => super::a11y::SETTINGS,
    }
}

/// A footer tool row (theme, settings): icon and label in the sidebar, icon alone in the rail.
/// `.tool`: 34 px high (44 x 40 in the rail), 12 px side padding and gap, 13 px medium `--muted`.
pub fn ToolRow(svg: &'static str, label: &str, rail: bool, on_click: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    if rail && auto_rail() {
        let a11y = rail_tool_label(label);
        let tip = a11y.to_string();
        NamedClickable(
            a11y,
            Modifier::new().size(44.0, 40.0).squircle(CORNER_SM),
            Alignment::Center,
            on_click,
            move || {
                { use ::compose_rust::ui::Tooltip; Tooltip!(tip, {
                    NavIcon(svg, p.muted.to_argb(), 20.0);
                }) };
            },
        );
        return;
    }
    let a11y = rail_tool_label(label);
    let tip = a11y.to_string();
    // The same row collapsed and expanded: only the label goes (FR-L10.6).
    NamedClickable(
        a11y,
        Modifier::new().fill_max_width().height(34.0).squircle(CORNER_SM),
        Alignment::CenterStart,
        on_click,
        move || {
            { use ::compose_rust::ui::Tooltip; Tooltip!(tip, content = move || {
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, {
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(ROW_PAD)) };
                NavIcon(svg, p.muted.to_argb(), 18.0);
                if !rail {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[2])) };
                    Label(label, Fs::Sm, Weight::Medium, Some(paint(p.muted)), Some(1));
                }
            }) };
            }) };
        },
    );
}

/// The mockup's `sidebar-close` and `sidebar-open` (`icons.js`): the fold control's two faces.
pub const ICON_SIDEBAR_CLOSE_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" fill=\"none\" viewBox=\"0 0 24 24\" stroke-width=\"1.5\" stroke=\"currentColor\"><path stroke-linecap=\"round\" stroke-linejoin=\"round\" d=\"m18.75 4.5-7.5 7.5 7.5 7.5m-6-15L5.25 12l7.5 7.5\"/></svg>";
pub const ICON_SIDEBAR_OPEN_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" fill=\"none\" viewBox=\"0 0 24 24\" stroke-width=\"1.5\" stroke=\"currentColor\"><path stroke-linecap=\"round\" stroke-linejoin=\"round\" d=\"m5.25 4.5 7.5 7.5-7.5 7.5m6-15 7.5 7.5-7.5 7.5\"/></svg>";

/// The DarkPyonix mark's press (FR-L39, FR-L40, #1179). On Home it opens the dashboard, or
/// closes it when it is open; on another screen it goes to Home and opens it (the mockup's
/// `location.href="home.html#dash"`). A navigation the 루틴 form holds back (#596) opens nothing.
pub fn press_logo(ui: &SharedUi) {
    let on_home = || active_menu(&ui.route.get_untracked(), ui.menu.get_untracked()) == NavMenu::Home;
    if on_home() {
        ui.dash.set(ui.dash.get_untracked().on_logo());
        return;
    }
    choose(ui, NavMenu::Home);
    if on_home() {
        ui.dash.set(DashPull::Open);
    }
}

/// The brand block (FR-L40, FR-L39): the simplified mark, which opens the Home dashboard
/// (`.logobtn`, `data-act="dash"`, [`press_logo`]), "Ember" 15 px semibold over the org line
/// 12 px muted, and the fold control (`.sidetoggle`, 30 px, `sidebar-close`) at the row's end.
/// In the automatic rail the mark sits over the fold control (`sidebar-open`); desktop-collapsed
/// the fold control takes the mark's place (FR-L10.6). Until #1179 the whole
/// block folded the sidebar; the mockup gives the mark to the dashboard and folding its own
/// control, so both keep working. Below 1280 dp the width decides the rail and the fold control
/// changes nothing, as the mark did before (`toggled_collapse`, #218).
pub fn Brand(compact: bool, on_dash: impl FnMut() + 'static, on_fold: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    let size = 32.0;
    // FR-L40 (#1177): the app bar draws the simplified mark, 28 px in the 32 px slot (the
    // mockup's `BRAND.mark`), in `--brand-mark`. The full logo stays in the editor's top left.
    let mark_size = 28.0;
    if compact {
        if auto_rail() {
            // The automatic rail (below 1280 dp) keeps its centred layout.
            { use ::compose_rust::ui::Column; Column!(spacing = 2.0, alignment = Alignment::TopCenter, {
                LogoButton(size, mark_size, on_dash);
                FoldButton(true, on_fold);
            }) };
            return;
        }
        // The desktop collapse: the expand control takes the mark's place, at the same x
        // (`sidebar_icon_x(Brand)`) in a row of the expanded height, so nothing below moves.
        // The mark is not shown: the toolkit has no hover state to reveal it.
        { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().height(BRAND_ROW_H), {
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(6.0)) };
            FoldButton(true, on_fold);
        }) };
        return;
    }
    { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().height(BRAND_ROW_H), {
        // 6 side padding, the 32 px mark, then the 10 px gap.
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(6.0)) };
        LogoButton(size, mark_size, on_dash);
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(10.0)) };
        { use ::compose_rust::ui::Column; Column!(spacing = 6.0, modifier = Modifier::new().weight(1.0), {
            Label("Ember", Fs::Lg, Weight::Semibold, None, None);
            Label(ORG_NAME, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
        }) };
        FoldButton(false, on_fold);
    }) };
}

/// The brand row's height, expanded and desktop-collapsed alike: "Ember" over the org line with
/// their 6 dp gap, so collapsing moves no row vertically (FR-L10.6).
pub const BRAND_ROW_H: f32 = Fs::Lg.line_height() + 6.0 + Fs::Xs.line_height();

/// `.logobtn`: the mark as a 32 px button named "대시보드 열기" (FR-L39).
fn LogoButton(slot: f32, size: f32, on_dash: impl FnMut() + 'static) {
    let tip = super::a11y::DASH_OPEN.to_string();
    NamedClickable(
        super::a11y::DASH_OPEN,
        Modifier::new().size(slot, slot).corner_radius(CORNER_SM),
        Alignment::Center,
        on_dash,
        move || {
            { use ::compose_rust::ui::Tooltip; Tooltip!(tip, {
                BrandMark(slot, size);
            }) };
        },
    );
}

/// `.sidetoggle`: the 30 px fold control, `--muted`, named "사이드바 접기/펼치기" (#501). The
/// sidebar shows `sidebar-close`, the rail `sidebar-open`.
fn FoldButton(rail: bool, on_fold: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    let tip = super::a11y::SIDEBAR_TOGGLE.to_string();
    let svg = if rail { ICON_SIDEBAR_OPEN_SVG } else { ICON_SIDEBAR_CLOSE_SVG };
    NamedClickable(
        super::a11y::SIDEBAR_TOGGLE,
        Modifier::new().size(30.0, 30.0).corner_radius(CORNER_SM),
        Alignment::Center,
        on_fold,
        move || {
            { use ::compose_rust::ui::Tooltip; Tooltip!(tip, {
                { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().size(30.0, 30.0), alignment = Alignment::Center, {
                    NavIcon(svg, p.muted.to_argb(), 18.0);
                }) };
            }) };
        },
    );
}

/// The simplified mark centred in its `slot` (FR-L40).
pub fn BrandMark(slot: f32, size: f32) {
    let argb = brand_mark_argb(ember_theme().scheme == Scheme::Dark);
    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().size(slot, slot), alignment = Alignment::Center, {
        NavIcon(MARK_SIMPLE_SVG, argb, size);
    }) };
}

/// The text of the footer's server line and whether it is lit: `<server> · 연결됨`, from the
/// app's connection state (FR-L10.6). `host` is the server's address; the off states say what
/// they are rather than "연결됨".
pub fn server_line(host: &str, state: &crate::core::state::ConnectionState) -> (String, bool) {
    use crate::core::state::ConnectionState as C;
    let status = match state {
        C::Connected => return (format!("{host} \u{b7} 연결됨"), true),
        C::Offline => "연결 안 됨",
        C::Connecting { .. } => "연결 중",
        C::Reconnecting { .. } => "다시 연결 중",
        C::Unauthorized { .. } => "인증 필요",
    };
    (format!("{host} \u{b7} {status}"), false)
}

/// The main server's name as the footer shows it: its host, without the scheme.
fn server_host() -> String {
    match crate::app::services::try_services() {
        Some(s) if s.demo.is_none() => crate::core::api::host_port(s.client.api().base_url()),
        _ => "demo".to_string(),
    }
}

/// The footer's server line and whether it is lit, for the server this run uses (FR-L10.6).
pub fn account_server_line() -> (String, bool) {
    match crate::app::services::try_services() {
        Some(s) => {
            let (host, state) = (server_host(), s.client.read(|st| st.connection().clone()));
            server_line(&host, &state)
        }
        None => server_line("demo", &crate::core::state::ConnectionState::Offline),
    }
}

/// The account button at the foot of the sidebar (FR-L44.2, FR-L10.6; mockup `meRow`). With a
/// main server chosen: blue round avatar, name, and the server line (a dot and
/// `<server> · 연결됨`). In demo: a dashed round avatar with the person icon, 계정 설정, and a
/// grey dot with 데모로 실행 중. Collapsed only the avatar stays, at the same position
/// (`.me div { opacity: 0 }`). `.me`: 8 padding, 12 gap; the two text lines at 1.25. Pressing it
/// opens the account sheet (`super::account::AccountSheets`).
pub fn UserRow(rail: bool) {
    let p = ember_theme().palette;
    let demo = crate::app::demo::is_active();
    // The owner's name is the main server's (FR-L44.7); 이름 없음 while it is not known.
    let owner = crate::app::ui::coexist::shared_ui().live.owner_name.get();
    let (server, lit) = account_server_line();
    let (name, line, lit) = if demo {
        (crate::app::account::DEMO_NAME.to_string(), crate::app::account::DEMO_LINE.to_string(), false)
    } else {
        (crate::app::account::shown_name(owner.as_deref()).to_string(), server, lit)
    };
    let letter = crate::app::account::avatar_letter(owner.as_deref());
    let a11y = crate::app::account::button_name(demo, owner.as_deref(), &line);
    let tip = a11y.clone();
    NamedClickable(
        &a11y,
        Modifier::new().fill_max_width().squircle(CORNER_SM),
        Alignment::CenterStart,
        crate::app::open_account_sheet,
        move || {
        let body = move || {
    { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
            let centred = rail && auto_rail();
            if centred {
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
            } else {
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(ME_PAD)) };
            }
            if demo {
                // `.av.me-demo`: no fill, a 1 px dashed `muted` ring, the 16 px person icon.
                { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new()
                            .size(28.0, 28.0)
                            .border_dashed(1.0, paint(p.muted), 3.0, 3.0)
                            .corner_radius(14.0), alignment = Alignment::Center, {
                        NavIcon(ICON_USER_SVG, p.muted.to_argb(), 16.0);
                    }) };
            } else {
                { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new()
                            .size(28.0, 28.0)
                            .background(paint(p.blue.strong))
                            .corner_radius(14.0), alignment = Alignment::Center, {
                        // The name's first letter, or the person glyph while there is no name.
                        match &letter {
                            Some(l) => Label(l, Fs::Sm, Weight::Semibold, Some(paint(compose_rust::Color::rgb(0xffffff))), None),
                            None => NavIcon(ICON_USER_SVG, 0xffff_ffff, 16.0),
                        }
                    }) };
            }
            if centred {
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
            } else if !rail {
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[2])) };
                { use ::compose_rust::ui::Column; Column!({
                    Label(&name, Fs::Sm, Weight::Semibold, None, Some(1));
                    { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, {
                        let dot = if lit { p.green.strong } else { p.muted };
                        { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().size(6.0, 6.0).background(paint(dot)).corner_radius(3.0), {}) };
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(5.0)) };
                        Label(&line, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                    }) };
                }) };
            }
        }) };
        };
        // The rail shows the avatar alone, so its name is the tooltip, as for the rail's tools.
        if rail {
            { use ::compose_rust::ui::Tooltip; Tooltip!(tip, content = body) };
        } else {
            body();
        }
        },
    );
}

/// Whether the demo-only sidebar/phone-menu rows (`플랫폼: 기타`, `데모 초기화`) are shown.
pub fn show_demo_tools() -> bool {
    crate::app::demo::is_active()
}

/// The sidebar's width: [`SIDE_W`] expanded, [`COLLAPSED_W`] desktop-collapsed (1280 dp and
/// wider), [`RAIL_W`] for the automatic rail below 1280 dp (FR-L10.6).
pub fn sidebar_width(rail: bool, auto: bool) -> f32 {
    match (rail, auto) {
        (false, _) => SIDE_W,
        (true, false) => COLLAPSED_W,
        (true, true) => RAIL_W,
    }
}

/// The sidebar, or the rail when `rail`. `.side`: 20 12 padding (16 0 in the rail), 2 gap.
pub fn Sidebar(rail: bool, active: NavMenu, counts: NavCounts, on_collapse: impl FnMut() + 'static, on_settings: impl FnMut() + 'static) {
    let ui = shared_ui().clone();
    let theme = ember_theme();
    let p = theme.palette;
    let pref = ui.theme_pref.get();
    let width = sidebar_width(rail, auto_rail());
    let theme_svg = if theme.scheme == Scheme::Dark { ICON_MOON_SVG } else { ICON_SUN_SVG };
    // The automatic rail (below 1280 dp) keeps its centred layout (FR-L10.6).
    let centred_rail = rail && auto_rail();
    let side = if centred_rail { 0.0 } else { SIDE_PAD };
    // Spacers include the column's 2 px gap on either side.
    let top = if centred_rail { 14.0 } else { SP[4] };
    // macOS: the traffic lights float over the sidebar's top-left, so the first row starts below them.
    let top = top + crate::app::ui::safe_area::sidebar_top_inset(crate::app::ui::safe_area::safe_area());
    let below_brand = if centred_rail { 10.0 } else { 20.0 };
    // `.side` bottom padding 8 dp (was 20); the column's 2 dp gap is part of it.
    let bottom = if centred_rail { 26.0 } else { SP[1] - 2.0 };
    let demo_tools = show_demo_tools();
    let plat_ios = remember(|| mutable_state_of(false));
    let plat_label = if plat_ios.get() { "플랫폼: iOS" } else { "플랫폼: 기타" };
    { use ::compose_rust::ui::Row; Row!(modifier = Modifier::new().fill_max_height(), {
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().width(width - 1.0).fill_max_height().background(paint(p.bg)), {
                { use ::compose_rust::ui::Row; Row!(modifier = Modifier::new().fill_max_width().fill_max_height(), {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(side)) };
                    { use ::compose_rust::ui::Column; Column!(spacing = 2.0, alignment = if centred_rail { Alignment::TopCenter } else { Alignment::TopStart }, modifier = Modifier::new().weight(1.0).fill_max_height(), {
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(top)) };
                            let ud = ui.clone();
                            Brand(rail, move || press_logo(&ud), on_collapse);
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(below_brand)) };
                            for menu in NavMenu::ALL {
                                let u = ui.clone();
                                let badge = nav_badge(menu, &counts);
                                NavRow(menu, menu == active, badge, rail, move || choose(&u, menu));
                            }
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                            // `.sidetools`: 8 margin, a 1 px `--line` border, 8 padding.
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(SP[1])) };
                            // In the rail the border spans the 44 px tool width only.
                            let divider = Modifier::new().height(1.0).background(paint(p.line));
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = if centred_rail { divider.width(44.0) } else { divider.fill_max_width() }) };
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(4.0)) };
                            let u = ui.clone();
                            ToolRow(theme_svg, &format!("테마: {}", pref.label()), rail, move || {
                                u.set_theme_pref(u.theme_pref.get_untracked().next());
                            });
                            let us = ui.clone();
                            ToolRow(ICON_SEARCH_SVG, "검색", rail, move || open_search(&us));
                            ToolRow(ICON_GEAR_SVG, "설정", rail, on_settings);
                            if demo_tools {
                                let pl = plat_ios;
                                ToolRow(ICON_CPU_SVG, plat_label, rail, move || {
                                    pl.set(!pl.get_untracked());
                                });
                                ToolRow(NavMenu::Routines.svg(), "데모 초기화", rail, || {
                                    if let Some(s) = crate::app::services::try_services()
                                        && s.reset_demo() {
                                            super::notice::post("데모를 초기 상태로 되돌렸습니다");
                                        }
                                });
                            }
                            // `.me`: 8 margin and 8 padding above the avatar.
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(if centred_rail { 16.0 } else { ME_PAD + ME_PAD })) };
                            UserRow(rail);
                            if !centred_rail {
                                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(ME_PAD)) };
                            }
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(bottom)) };
                        }) };
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(side)) };
                }) };
            }) };
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(1.0).fill_max_height().background(paint(p.line))) };
    }) };
}

/// The corner of a tab in the bottom tab bar, in dp: the pill behind the chosen tab, and the
/// shape every tab presses in.
pub const TAB_PILL_R: f32 = 20.0;

/// The floating bottom bar: five equal-width tabs, icon above an 11 px label, red badges. It
/// floats [`TABBAR_BOTTOM_GAP`] above the window's bottom safe area (`.side{bottom:calc(
/// var(--tabbar-gap) + env(safe-area-inset-bottom))}`), which the toolkit reports in
/// `WindowSize::safe_area` (compose-rust#300, #311). On iOS the bar is Liquid Glass (D25,
/// FR-L28; `:root[data-platform=ios] .side`): `surface` at 52 % over a 24 px blur at 1.9
/// saturation (`Modifier::backdrop`, which paints the tint opaque where the Renderer cannot blur
/// or the reader asked for reduced transparency). Everywhere else it is opaque `surface`.
pub fn BottomBar(active: NavMenu, counts: NavCounts, on_choose: impl FnMut(BottomTab) + Clone + 'static) {
    let theme = ember_theme();
    let p = theme.palette;
    let marked = tab_for_menu(active);
    { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Row; Row!(modifier = Modifier::new().fill_max_width(), {
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(TABBAR_SIDE_GAP)) };
            let bar = with_shadows(Modifier::new(), theme.shadow_md()).weight(1.0).height(TABBAR_H);
            let platform = crate::app::services::try_services().map(|s| s.config.platform).unwrap_or_default();
            let bar = if tabbar_is_glass(platform) {
                bar.backdrop(TABBAR_GLASS_BLUR, TABBAR_GLASS_SATURATION, paint(glass_tint(p.surface)))
            } else {
                bar.background(paint(p.surface))
            };
            { use ::compose_rust::ui::Box; Box!(modifier = bar
                        .border(1.0, paint(p.line))
                        .corner_radius(TABBAR_RADIUS), alignment = Alignment::Center, {
                    { use ::compose_rust::ui::Row; Row!(alignment = Alignment::Center, modifier = Modifier::new().fill_max_width().fill_max_height(), {
                        // `.side` padding 6 4: the tabs sit 4 px inside the border.
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
                        for tab in BOTTOM_TABS {
                            let mut choose_tab = on_choose.clone();
                            let ink = if tab == marked { p.text } else { p.muted };
                            // The selected tab sits on a `--sel` pill, 52 px high.
                            let bg = if tab == marked { paint(p.sel) } else { transparent() };
                            // The pill is the tab itself, so the press tint and the focus ring
                            // take its 20 dp corner (FR-L34.2). It fills its cell
                            // (`.nav.tab{flex:1 1 0;min-width:0}` at 560 and below): a fixed 70 dp
                            // pill overflowed a 360 window (FR-L28.1).
                            Clickable(
                                Modifier::new().weight(1.0).height(52.0).background(bg).corner_radius(TAB_PILL_R),
                                Alignment::Center,
                                move || choose_tab(tab),
                                || {
                                    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().fill_max_width().fill_max_height(), alignment = Alignment::Center, {
                                        { use ::compose_rust::ui::Column; Column!(alignment = Alignment::TopCenter, spacing = 2.0, {
                                            NavIcon(tab.svg(), ink.to_argb(), 18.0);
                                            Label(tab.label(), Fs::Xs2, Weight::Medium, Some(paint(ink)), Some(1));
                                        }) };
                                        // `.nav.tab .redbadge`: top 0, right 4, on the tab itself.
                                        if let Some(n) = tab_badge(tab, &counts) {
                                            { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().fill_max_width().fill_max_height(), alignment = Alignment::TopEnd, {
                                                    { use ::compose_rust::ui::Row; Row!({
                                                        RedBadge(n);
                                                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
                                                    }) };
                                                }) };
                                        }
                                    }) };
                                },
                            );
                        }
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
                    }) };
                }) };
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(TABBAR_SIDE_GAP)) };
        }) };
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(tabbar_bottom_room(compose_rust::runtime::current_window_size().safe_area.bottom))) };
    }) };
}

/// `backdrop-filter: blur(24px) saturate(1.9)` on the iOS bar.
pub const TABBAR_GLASS_BLUR: f32 = 24.0;
pub const TABBAR_GLASS_SATURATION: f32 = 1.9;

/// Whether the floating bar is Liquid Glass: on iOS only (D25, FR-L28). The platform is the one
/// the entry point put in the app config (`AppConfig::platform`).
pub fn tabbar_is_glass(platform: crate::app::config::AppPlatform) -> bool {
    platform == crate::app::config::AppPlatform::Ios
}

/// `color-mix(in srgb, var(--surface) 52%, transparent)`: the colour at 52 % opacity.
pub fn glass_tint(surface: compose_rust::Color) -> compose_rust::Color {
    let alpha = (0.52_f32 * 255.0).round() as u32;
    compose_rust::Color::argb((alpha << 24) | (surface.to_argb() & 0x00ff_ffff))
}

/// The room under the floating bar: its 10 px gap above the bottom safe area (the home
/// indicator or gesture bar), never less than the gap.
pub fn tabbar_bottom_room(safe_area_bottom: f32) -> f32 {
    TABBAR_BOTTOM_GAP + safe_area_bottom.max(0.0)
}

/// Whether the phone layout draws its floating bottom bar. A detail view (an open conversation
/// in the 싱글 view, an open room, a routine) is full screen, its composer at the bottom edge:
/// `body.view-detail .side{display:none}` (`style.css`, FR-L28, #885, review SE13 and CH8).
pub fn bottom_bar_shown(detail_open: bool) -> bool {
    !detail_open
}

/// The phone's top-right tool menu (`.phonemenu`): a 32 px round button at top 10 / right 12 that
/// opens a popover with the theme switch, settings, and (in demo mode) platform toggle and demo reset.
/// The toolkit's `Popover` (#1451): it opens and closes with the toolkit's motion, and the app's
/// back (FR-L36), Escape and a press outside close it.
pub fn PhoneMenu(open: compose_rust::runtime::MutableState<bool>, on_settings: impl FnMut() + Clone + 'static) {
    let theme = ember_theme();
    let p = theme.palette;
    let ui = shared_ui().clone();
    let theme_svg = if ember_theme().scheme == Scheme::Dark { ICON_MOON_SVG } else { ICON_SUN_SVG };
    let demo_tools = show_demo_tools();
    let plat_ios = remember(|| mutable_state_of(false));
    let plat_label = if plat_ios.get() { "플랫폼: iOS" } else { "플랫폼: 기타" };
    { use ::compose_rust::ui::Row; Row!(modifier = Modifier::new().fill_max_width(), alignment = Alignment::TopStart, {
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
        { use ::compose_rust::ui::Column; Column!(alignment = Alignment::TopEnd, {
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(10.0)) };
            let (dismiss, toggle) = (open, open);
            let anchor = move || {
                NamedClickable(
                    super::a11y::MENU,
                    with_shadows(Modifier::new(), theme.shadow_sm())
                        .size(H_CTL, H_CTL)
                        .background(paint(p.surface))
                        .border(1.0, paint(p.line))
                        .shape_role(compose_rust::ShapeRole::Full),
                    Alignment::Center,
                    move || toggle.set(!toggle.get_untracked()),
                    || NavIcon(ICON_MENU_SVG, p.text_2.to_argb(), 16.0),
                );
            };
            // `elevation(0)`: the box casts its own shadow (as `PopoverMenu`).
            let modifier = with_shadows(Modifier::new(), theme.shadow_lg())
                .elevation(0.0)
                .width(168.0)
                .background(paint(p.surface))
                .border(1.0, paint(p.line))
                .squircle(CORNER_MD)
                .padding(4.0)
                .role(compose_rust::ui::Role::Menu)
                .label(super::a11y::MENU);
            { use ::compose_rust::ui::Popover; Popover!(open.get(), move || dismiss.set(false), placement = compose_rust::PopoverPlacement::Bottom, align = compose_rust::PopoverAlign::End, offset = 4.0, modifier = modifier, anchor = Some(anchor), {
                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width(), {
                    // The account button of a phone (FR-L44.2; mockup `.pmenu-pop`).
                    let o = open;
                    menu_item(ICON_USER_SVG, &account_menu_label(), move || {
                        o.set(false);
                        crate::app::open_account_sheet();
                    });
                    let (u, o) = (ui.clone(), open);
                    menu_item(theme_svg, "테마 전환", move || {
                        u.set_theme_pref(u.theme_pref.get_untracked().next());
                        o.set(false);
                    });
                    let (u, o) = (ui.clone(), open);
                    menu_item(ICON_SEARCH_SVG, "검색", move || {
                        o.set(false);
                        open_search(&u);
                    });
                    let (o, mut s) = (open, on_settings.clone());
                    menu_item(ICON_GEAR_SVG, "설정", move || {
                        o.set(false);
                        s();
                    });
                    if demo_tools {
                        let (pl, o) = (plat_ios, open);
                        menu_item(ICON_CPU_SVG, plat_label, move || {
                            pl.set(!pl.get_untracked());
                            o.set(false);
                        });
                        let o = open;
                        menu_item(NavMenu::Routines.svg(), "데모 초기화", move || {
                            o.set(false);
                            if let Some(s) = crate::app::services::try_services()
                                && s.reset_demo() {
                                    super::notice::post("데모를 초기 상태로 되돌렸습니다");
                                }
                        });
                    }
                }) };
            }) };
        }) };
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[2])) };
    }) };
}

/// The phone menu's account row: 계정 설정 (데모로 실행 중), or the user and the server
/// (FR-L44.2).
pub fn account_menu_label() -> String {
    let owner = crate::app::ui::coexist::shared_ui().live.owner_name.get();
    crate::app::account::menu_label(crate::app::demo::is_active(), owner.as_deref(), &server_host())
}

/// `.pmenu-pop button`: 38 px high, 10 px side padding, 8 px gap.
fn menu_item(svg: &'static str, label: &str, on_click: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    Clickable(
        Modifier::new().fill_max_width().height(38.0).squircle(CORNER_SM).role(compose_rust::ui::Role::MenuItem),
        Alignment::CenterStart,
        on_click,
        || {
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, {
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(10.0)) };
                NavIcon(svg, p.text.to_argb(), 18.0);
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0] * 2.0)) };
                Label(label, Fs::Sm, Weight::Regular, Some(paint(p.text)), Some(1));
            }) };
        },
    );
}

// ---------------------------------------------------------------------------------------------
// Root
// ---------------------------------------------------------------------------------------------

/// The layout the window's width asks for. `current_window_size` is read through the
/// composition's own state, so the shell recomposes when the renderer reports a new size
/// class. Before the first report a desktop window reads the size it was opened with, not
/// zero, so it never starts in the bottom tabs (FR-L10.3).
pub fn current_mode(collapsed: bool) -> ShellMode {
    nav_mode(crate::app::ui::window_size::current_window_size().width_dp, collapsed)
}

/// The root layout: navigation around the content area.
#[Composable]
pub fn shell() {
    let ui = shared_ui().clone();
    super::notice::NoticeHost(super::notice::SHELL_WINDOW);
    let theme = ember_theme();
    let collapsed = remember(|| mutable_state_of(false));
    let more_open = remember(|| mutable_state_of(false));
    let settings_open = remember(|| mutable_state_of(false));
    let phone_menu = remember(|| mutable_state_of(false));

    let route = ui.route.get();
    let active = active_menu(&route, ui.menu.get());
    let screen = screen_for(&route, active);
    let mode = current_mode(collapsed.get());
    let strip = crate::app::ui::safe_area::top_reservation(crate::app::ui::safe_area::safe_area(), mode);
    let counts = ui.with_rows_no_previews(|st, _| {
        let cards = model::project_cards(st);
        NavCounts {
            projects: Some(cards.len()),
            waiting: cards.iter().map(|c| c.summary.waiting).sum(),
            ..NavCounts::default()
        }
    });

    let content = || {
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0).fill_max_width().fill_max_height(), {
            // The strip the reported window controls cover above the content (FR-L33): a
            // leading set where the content touches the left edge (bottom tabs), a trailing set
            // (Windows caption, a Linux desktop's own) always, its width kept clear at the right.
            // Computed in `shell`, beside `mode`, so one read of the window size drives both.
            if strip.content_strip > 0.0 {
                { use ::compose_rust::ui::Row; Row!(modifier = Modifier::new().fill_max_width().height(strip.content_strip), {
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                        if strip.trailing > 0.0 {
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(strip.trailing)) };
                        }
                    }) };
            }
            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0).fill_max_width(), {
                if ui.characters.get().is_some() {
                    super::characters_screen::CharactersScreen();
                } else {
                    match &screen {
                        Screen::Search => super::search::SearchScreen(),
                        Screen::Channels => super::channels::ChannelsScreen(),
                        Screen::Launcher => super::project::ProjectScreen(),
                        Screen::Files => super::files::FilesScreen(),
                        Screen::Home => super::home::HomeScreen(),
                        Screen::VersionControl => super::vcs::VcsScreen(),
                        Screen::Agents => super::agents::AgentsScreen(),
                        Screen::Tools => super::tools::ToolsScreen(),
                        Screen::Routines => super::routines::RoutinesScreen(),
                        Screen::Sessions => super::session::SessionScreen(None),
                        Screen::Conversation(id) => super::session::SessionScreen(Some(id.clone())),
                    }
                }
            }) };
        }) };
    };

    // The app's back (FR-L36): an open sheet hears it first, then this root takes one step.
    let back_ui = ui.clone();
    let on_back = move |event: compose_rust::BackRequested| crate::app::ui::back::on_back_requested(&back_ui, &event);
    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().fill_max_width().fill_max_height().background(paint(theme.palette.bg)), on_back_requested = Some(on_back), {
            if mode == ShellMode::BottomTabs {
                let detail = ui.detail_open.get();
                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width().fill_max_height(), {
                    content();
                    if bottom_bar_shown(detail) {
                        let u = ui.clone();
                        let more = more_open;
                        BottomBar(active, counts, move |tab: BottomTab| match tab {
                            BottomTab::NavMenu(m) => choose(&u, m),
                            BottomTab::More => more.set(true),
                        });
                    }
                }) };
                let s = settings_open;
                // The mockup hides the menu while a detail view (an open room) is shown.
                if !detail {
                    PhoneMenu(phone_menu, move || s.set(true));
                }
            } else {
                { use ::compose_rust::ui::Row; Row!(modifier = Modifier::new().fill_max_width().fill_max_height(), {
                    let c = collapsed;
                    let s = settings_open;
                    Sidebar(
                        mode == ShellMode::Rail,
                        active,
                        counts,
                        move || c.set(toggled_collapse(crate::app::ui::window_size::window_size_untracked().width_dp, c.get_untracked())),
                        move || s.set(true),
                    );
                    content();
                }) };
            }

            let close = more_open;
            EmberSheet("더보기", more_open.get(), move || close.set(false), None, || {
                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width().padding_role(SpaceRole::Md), space_role = SpaceRole::Sm, {
                    for menu in MORE_MENUS {
                        let (u, more) = (ui.clone(), more_open);
                        NavRow(menu, menu == active, NavBadge::None, false, move || {
                            more.set(false);
                            choose(&u, menu);
                        });
                    }
                    // The mockup's mobile more sheet also lists the theme and settings (#218).
                    let svg = if theme.scheme == Scheme::Dark { ICON_MOON_SVG } else { ICON_SUN_SVG };
                    let u = ui.clone();
                    ToolRow(svg, &format!("테마: {}", ui.theme_pref.get().label()), false, move || {
                        u.set_theme_pref(u.theme_pref.get_untracked().next());
                    });
                    let (more, u) = (more_open, ui.clone());
                    ToolRow(ICON_SEARCH_SVG, "검색", false, move || {
                        more.set(false);
                        open_search(&u);
                    });
                    let (more, settings) = (more_open, settings_open);
                    ToolRow(ICON_GEAR_SVG, "설정", false, move || {
                        more.set(false);
                        settings.set(true);
                    });
                }) };
            });
            let close = settings_open;
            super::settings::SettingsSheet(settings_open.get(), move || close.set(false));
            super::new_session::NewSessionDialog();
            // The owner claim's code entry and requests (FR-S12, #842).
            super::owner_claim::OwnerClaimSheet();
            // A profile's model proxy that does not answer (FR-U6, #1668).
            super::proxy_down::ProxyDownSheet();
            // The account button's sheet: 메인 서버 설정 in demo, 계정 otherwise (FR-L44.2).
            super::account::AccountSheets();
        }) };
}

// ---------------------------------------------------------------------------------------------
// Review window
// ---------------------------------------------------------------------------------------------

/// The scheme asked for by `EMBER_CR_SHELL` (`light`, `dark`, or `1`), or `None` when off.
pub fn requested() -> Option<ThemePref> {
    match crate::app::capture::env("EMBER_CR_SHELL")?.as_str() {
        "" | "0" => None,
        "dark" => Some(ThemePref::Dark),
        _ => Some(ThemePref::Light),
    }
}

/// `EMBER_CR_SIZE=1440x900`: the window's opening size, for capturing at 1440, 1024, 768, 390.
fn requested_size() -> (u16, u16) {
    crate::app::capture::env("EMBER_CR_SIZE")
        .and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
        })
        .unwrap_or((1440, 900))
}

/// The app icon (FR-L40) as the toolkit takes a window icon: a PNG asset. The renderer puts it
/// on every window the application opens, so the taskbar and the dock show it.
const APP_ICON_PNG: &[u8] = include_bytes!("../../../../assets/brand/app-icon.png");

/// Every Ember window takes the same chrome (FR-L33, `safe_area::chrome_for`): on a desktop
/// `FullSize`, content from the top edge with the system's own controls over it, and the app
/// icon (FR-L40). Every window asks for a size report on each whole-dp change (compose-rust
/// v0.0.7, #479), because the screens lay out from `width_dp` and `height_dp`, not only from
/// the size class.
pub fn window_chrome(window: Window) -> Window {
    window_chrome_for(window, crate::app::ui::safe_area::current_platform())
}

/// [`window_chrome`] for a named platform.
pub fn window_chrome_for(window: Window, platform: crate::app::ui::safe_area::Platform) -> Window {
    let window = window.with_report_size(true);
    let window = if crate::app::ui::safe_area::has_window_icon(platform) {
        window.with_icon(compose_rust::asset(compose_rust::schema::AssetKind::Png, APP_ICON_PNG))
    } else {
        window
    };
    match crate::app::ui::safe_area::chrome_for(platform) {
        Some(chrome) => window.with_chrome(chrome),
        None => window,
    }
}

/// Opens the compose-rust shell and returns when its last window is closed.
/// `services` must be installed.
pub fn launch(pref: ThemePref) {
    let (builder, root) = launch_parts(pref);
    builder.launch_runtime(dioxus_compose::composition_runtime(root));
}

/// What the main window shows: the shell, or a preview root `EMBER_CR_ROUTE` asked for.
static SCREEN: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// The builder and the root every entry point opens the shell with, so the Android entry
/// (FR-L36) draws what the desktop binary draws. The root is a composition holding Dioxus trees
/// (the editor windows), so it is launched with `dioxus_compose::composition_runtime`.
pub fn launch_parts(pref: ThemePref) -> (compose_rust::LaunchBuilder, fn()) {
    shared_ui().theme_pref.set(pref);
    let scheme = pref.color_scheme();
    let (w, h) = requested_size();
    // Until the renderer reports the window's size, a desktop window lays out at this size, not
    // at the phone layout (FR-L10.3). Android's window is the screen, so it records nothing.
    if ember_platform::os::current() != ember_platform::os::Os::Android {
        crate::app::ui::window_size::record_opened(f32::from(w), f32::from(h));
    }
    // `EMBER_CR_ROUTE` opens a screen directly, for review captures (`app::capture`).
    let content = open_route(crate::app::capture::env("EMBER_CR_ROUTE").as_deref());
    let _ = SCREEN.set(content);
    let builder = compose_rust::LaunchBuilder::new()
        .with_theme(crate::app::ui::fonts::app_theme(scheme))
        .with_window(crate::app::ui::cr::shell::window_chrome(Window::new().with_title("Ember").with_size(w, h)));
    // The editors are windows of this process beside the shell's (FR-L31). Android has one
    // window, the screen, and shows an open editor in it instead.
    let builder = if MULTI_WINDOW {
        // The process ends with its last window on every system, macOS included, so the exit
        // path (prefs, cache, the editors' backups) runs as it did with one window.
        builder.windows().on_last_window_closed(compose_rust::schema::LastWindowClosed::Exit)
    } else {
        builder
    };
    (builder, ShellRoot)
}

/// The main window's screen for a route name of `EMBER_CR_ROUTE` (`home`, `vcs`, `channels`, ...),
/// with the shared UI moved to it: a screen of its own for `monitor` and `launcher-row`, the shell
/// for every other name. The review captures open it at launch, a preview for its screen row.
pub fn open_route(route: Option<&str>) -> fn() {
    let ui = shared_ui();
    match route {
        Some("search") => {
            ui.go(Route::Search);
            shell
        }
        Some("new-session") => {
            ui.open_new_session(None);
            shell
        }
        #[cfg(any(test, feature = "review-capture"))]
        Some("launcher-row") => super::launcher::rows_preview,
        #[cfg(any(test, feature = "review-capture"))]
        Some("monitor") => super::monitor::preview,
        Some("channels") => {
            ui.set_menu(NavMenu::Channels);
            shell
        }
        Some("project") | Some("project-detail") => {
            ui.set_menu(NavMenu::Projects);
            shell
        }
        Some("files") => {
            ui.set_menu(NavMenu::Files);
            shell
        }
        Some("vcs") => {
            ui.set_menu(NavMenu::VersionControl);
            shell
        }
        Some("agents") => {
            ui.set_menu(NavMenu::Agents);
            shell
        }
        // FR-L38: `EMBER_CR_TOOLS_FILTER`, `EMBER_CR_TOOLS_SHEET` and `EMBER_CR_TOOLS_READONLY`
        // pick the kind, the open access sheet and the read-only view (`ui::cr::tools`).
        Some("tools") => {
            ui.set_menu(NavMenu::Tools);
            shell
        }
        Some("routines") => {
            ui.set_menu(NavMenu::Routines);
            shell
        }
        Some("home") => {
            ui.set_menu(NavMenu::Home);
            shell
        }
        Some("session") | Some("sessions") => {
            ui.set_menu(NavMenu::Sessions);
            shell
        }
        Some("characters") => {
            ui.set_menu(NavMenu::Projects);
            ui.open_characters("");
            shell
        }
        // FR-L37 (#477): the editor window alone, on the demo's sample project, for captures
        // beside `editor.html`. Review-capture builds with demo data only.
        Some("editor") => {
            if let Some(c) = preview_editor_connection(Some("editor"), crate::app::capture::ON, preview_demo_session(), crate::app::capture::env("EMBER_CR_OSE")) {
                // Trust granted as the prompt's 신뢰 stores it, and the mockup's tabs (FR-L37 (a), (b)).
                ui.update_prefs(|p| preview_trust(&mut p.workspace_trust, &c));
                *PREVIEW.lock().unwrap() = Some(crate::app::demo::preview_editor(&c.folder));
                ui.open_editor_connection(c);
                EDITOR_ONLY.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            shell
        }
        Some("conversation") => {
            let sid = crate::app::capture::env("EMBER_CR_SESSION")
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| "demo-s1".to_string());
            ui.open_conversation(&sid);
            shell
        }
        _ => shell,
    }
}

/// The demo session whose project folder the `editor` review route opens (FR-L37).
const PREVIEW_EDITOR_SESSION: &str = "demo-s1";

/// Set by the `editor` review route: the shell's window is not composed, so the editor's window
/// is the process's only one and a capture by pid finds it (FR-L37).
static EDITOR_ONLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The editor the `EMBER_CR_ROUTE=editor` review route opens (FR-L37, #477): the connection the
/// demo's Ember 에디터 button builds for `demo_session` (its project and folder). `None` in a
/// release build, without demo data, or for any other route. `ose` is the `EMBER_CR_OSE` hook: the
/// loopback `host:port` of an editor server on this computer, which the window then connects to.
/// Any other address is left out. Pure, for tests.
pub fn preview_editor_connection(
    route: Option<&str>,
    debug: bool,
    demo_session: Option<(String, String)>,
    ose: Option<String>,
) -> Option<crate::app::ide::EditorConnection> {
    if !debug || route != Some("editor") {
        return None;
    }
    let (project, folder) = demo_session?;
    let ose = ose
        .filter(|addr| addr.parse::<std::net::SocketAddr>().is_ok_and(|a| a.ip().is_loopback()))
        .map(|endpoint| crate::core::wire::EmberOseConnection {
            endpoint,
            relay: None,
            path: String::new(),
            ticket: String::new(),
            ose_commit: None,
        });
    let launch = crate::app::demo::ide_launch_with(PREVIEW_EDITOR_SESSION, &project, &folder, ose);
    Some(crate::app::ide::editor_connection(Some(&Ok(launch))))
}

/// Grants trust to the preview editor's folder the way the trust prompt's 신뢰 stores it
/// (`workspace_trust::remember`, FR-L31.18 (2)), so the window opens trusted (FR-L37 (a)). Pure.
pub fn preview_trust(saved: &mut std::collections::BTreeMap<String, bool>, c: &crate::app::ide::EditorConnection) {
    let computer = c.computer.as_deref().unwrap_or_default();
    crate::app::ui::workspace_trust::remember(saved, computer, &c.folder, true);
}

/// What the `editor` review route opens once its window is drawn (FR-L37 (b), (d)); `None` for
/// every other start.
static PREVIEW: std::sync::Mutex<Option<crate::app::demo::PreviewEditor>> = std::sync::Mutex::new(None);

/// Takes what the `editor` review route asked for; the second call gets nothing (FR-L37).
pub fn take_preview() -> Option<crate::app::demo::PreviewEditor> {
    PREVIEW.lock().unwrap().take()
}

/// The project and folder of the demo session the `editor` route opens; `None` without demo data.
/// The preview project and its folder, prepared with the mockup's state (FR-L37 (d)).
fn preview_demo_session() -> Option<(String, String)> {
    let s = crate::app::services::try_services()?;
    s.demo.as_ref()?;
    let data_dir = s.config.data_dir.as_deref()?;
    match crate::app::demo::prepare_preview(data_dir) {
        Ok(folder) => Some((crate::app::demo::PREVIEW_PROJECT.to_string(), folder.to_string_lossy().into_owned())),
        Err(error) => {
            tracing::warn!(%error, "preparing the editor preview failed");
            None
        }
    }
}

/// Whether the app runs several platform windows: every desktop. Android has the one window.
pub const MULTI_WINDOW: bool = !matches!(ember_platform::os::CURRENT, ember_platform::os::Os::Android);

/// The main window's screen chosen at launch, the shell when nothing was chosen (tests).
fn screen() {
    (SCREEN.get().copied().unwrap_or(shell as fn()))();
}

/// The application's root: on a desktop the shell's window and one window per open editor, all
/// in this process (FR-L31); on Android the shell, or the newest editor in its place.
#[Composable]
pub fn ShellRoot() {
    // Push pauses in the background and the transport saves power with the device (FR-L36).
    crate::app::lifecycle::LifecycleEffects();
    FollowTheme();
    let editor: fn() -> dioxus_compose::Element = crate::app::ui::editor_workbench::view::EditorRoot;
    if MULTI_WINDOW {
        ShellWindows(screen, editor);
    } else {
        SingleWindowRoot(screen, editor);
    }
}

/// The toolkit's theme follows the chosen one (NFR-L3, #1541): the colours its own widgets take
/// (a field's text and frame, a separator's line) change with Ember's palette while the app runs.
#[Composable]
pub fn FollowTheme() {
    let scheme = shared_ui().theme_pref.get().color_scheme();
    let theme = compose_rust::theme::current_theme();
    if theme.color_scheme != scheme {
        compose_rust::theme::set_theme(theme.with_color_scheme(scheme));
    }
}

/// The desktop windows: the shell's, while it is open, and each editor's, holding `editor_app`
/// (the editor's root; a test gives a smaller one).
///
/// Closing the shell's window leaves the editors open, as it did when each editor was a process
/// of its own; the process ends with the last window.
#[Composable]
pub fn ShellWindows(main_screen: fn(), editor_app: fn() -> dioxus_compose::Element) {
    use compose_rust::ui::Window;
    let shell_open = remember(|| mutable_state_of(!EDITOR_ONLY.load(std::sync::atomic::Ordering::Relaxed)));
    // Starting again into a new main server (FR-L44.4): no window is composed, so the last one
    // closes, the window loop ends and the exit path runs before the new process starts.
    if shared_ui().restarting.get() {
        return;
    }
    let editors = shared_ui().editors.get();
    if shell_open.get() {
        let (w, h) = requested_size();
        let chrome = crate::app::ui::safe_area::chrome_for(crate::app::ui::safe_area::current_platform());
        let close = shell_open;
        Window!(
            move || close.set(false),
            title = "Ember",
            size = (f32::from(w), f32::from(h)),
            report_size = true,
            chrome = chrome,
            {
                ShellFocus();
                main_screen();
            }
        );
    }
    for editor in editors {
        compose_rust::runtime::key(editor.key, || EditorWindow(editor.clone(), editor_app));
    }
}

/// Brings the shell's window forward each time [`crate::app::ui::coexist::SharedUi::shell_focus`]
/// goes up. Composed inside that window.
#[Composable]
fn ShellFocus() {
    let handle = compose_rust::windows::current_window();
    let focus = shared_ui().shell_focus.get();
    let first = remember(|| focus);
    compose_rust::runtime::disposable_effect(focus, move || {
        if focus != first
            && let Some(handle) = handle
        {
            handle.focus();
        }
        compose_rust::runtime::on_dispose(|| {})
    });
}

/// The opening size of an editor window: `EMBER_CR_SIZE=1100x400` opens a check window of that
/// size beside the owner's, else 1280 x 820.
pub fn editor_size() -> (f32, f32) {
    let (w, h): (u16, u16) = crate::app::capture::env("EMBER_CR_SIZE")
        .and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
        })
        .unwrap_or((1280, 820));
    (f32::from(w), f32::from(h))
}

/// The opening size of a torn-off window (FR-B5): it holds one tab, with no tool windows.
const TORN_OFF_SIZE: (f32, f32) = (820.0, 620.0);

/// The title of an editor's window.
pub fn editor_title(editor: &crate::app::open_editors::OpenEditor) -> String {
    format!("{} - Ember", editor.target.project)
}

/// One editor's window (FR-L31): the editor's theme over the app's, the chrome every Ember window
/// takes, and the editor's Dioxus tree inside. Its close button closes this editor only.
#[Composable]
pub fn EditorWindow(editor: crate::app::open_editors::OpenEditor, editor_app: fn() -> dioxus_compose::Element) {
    use compose_rust::ui::Window;
    let key = editor.key;
    let title = editor_title(&editor);
    let torn = editor.auxiliary.is_some();
    let (w, h) = if torn { TORN_OFF_SIZE } else { editor_size() };
    let drag = editor.auxiliary.as_ref().and_then(|a| a.drag);
    let scheme = shared_ui().theme_pref.get().color_scheme();
    let chrome = crate::app::ui::safe_area::chrome_for(crate::app::ui::safe_area::current_platform());
    Window!(
        move || shared_ui().close_editor_key(key),
        title = title.as_str(),
        size = (w, h),
        report_size = true,
        chrome = chrome,
        drag_from_pointer = drag,
        theme = crate::app::ui::fonts::editor_theme(scheme),
        // The platform could not open a torn-off window: its tab goes back to the main one.
        on_unavailable = Some(move || {
            if torn {
                if let Some(window) = crate::app::open_editors::window_of(key) {
                    crate::app::ui::editor_torn::give_back(window, true);
                }
                shared_ui().close_editor_key(key);
            }
        }),
        on_focus_changed = Some(move |active: bool| crate::app::open_editors::set_active(key, active)),
        {
            EditorPane(editor.clone(), (w, h), editor_app);
        }
    );
}

/// The editor inside a window (or Android's one window): the window is registered with its
/// editor before the editor's tree is built, so the page finds its target, and forgotten with
/// everything kept for it when the window goes. Notices the editor posts show here.
#[Composable]
pub fn EditorPane(editor: crate::app::open_editors::OpenEditor, opened: (f32, f32), editor_app: fn() -> dioxus_compose::Element) {
    use crate::app::open_editors;
    let handle = compose_rust::windows::current_window();
    let window = handle.map_or(0, |w| w.id());
    let registered = editor.clone();
    let _ = remember(move || {
        open_editors::register(window, registered);
        // The opened size stands in for a size the renderer has not reported yet (FR-L10.3,
        // FR-L31.41).
        if MULTI_WINDOW {
            crate::app::ui::window_size::record_opened_in(window, opened.0, opened.1);
        }
        window
    });
    compose_rust::runtime::disposable_effect(window, move || {
        compose_rust::runtime::on_dispose(move || {
            open_editors::unregister(window);
            crate::app::ui::window_size::forget_window(window);
            shared_ui().editor_notices.update(|notices| {
                notices.remove(&window);
            });
        })
    });
    // The page is a Dioxus tree, which does not follow the app's theme by itself (NFR-L3).
    let theme = shared_ui().theme_pref.get();
    let scheme = theme.resolve(followed_system_scheme());
    compose_rust::runtime::disposable_effect((theme, scheme), move || {
        open_editors::look_changed(window);
        compose_rust::runtime::on_dispose(|| {})
    });
    // Opening the same editor again brings its window to the front.
    let focus = editor.focus;
    compose_rust::runtime::disposable_effect(focus, move || {
        if focus > 0 {
            if let Some(handle) = handle {
                handle.focus();
            }
        }
        compose_rust::runtime::on_dispose(|| {})
    });
    super::notice::NoticeHost(window);
    // The page fills the window, so a place in this box is the same place in the page.
    {
        use compose_rust::ui::Box;
        Box!(
            modifier = Modifier::new().fill_max_width().fill_max_height(),
            on_window_drag_over = Some(move |over: compose_rust::windows::WindowDragOver| crate::app::ui::editor_torn::dragged_over(window, over)),
            {
                dioxus_compose::DioxusView(editor_app, Modifier::new().fill_max_width().fill_max_height());
            }
        );
    }
}

/// Android's one window: the newest open editor fills it; closing it shows the shell again.
#[Composable]
pub fn SingleWindowRoot(main_screen: fn(), editor_app: fn() -> dioxus_compose::Element) {
    let editors = shared_ui().editors.get();
    match editors.last() {
        Some(editor) => {
            let editor = editor.clone();
            compose_rust::runtime::key(editor.key, || EditorPane(editor.clone(), (0.0, 0.0), editor_app));
        }
        None => main_screen(),
    }
}

#[cfg(test)]
mod tests {
    /// FR-L37 (#477): `EMBER_CR_ROUTE=editor` opens the demo session's editor on its sample
    /// folder, in a review-capture build with demo data only.
    #[test]
    fn fr_l37_editor_route_opens_the_demo_editor_in_capture_builds_only() {
        let demo = || Some(("demo-project".to_string(), "/data/demo/demo-project".to_string()));
        let c = super::preview_editor_connection(Some("editor"), true, demo(), None).expect("the demo editor");
        assert_eq!(c.endpoint, None, "the demo has no editor server");
        assert_eq!(
            (c.project.as_str(), c.folder.as_str(), c.session.as_str()),
            ("demo-project", "/data/demo/demo-project", "demo-s1")
        );
        assert!(super::preview_editor_connection(Some("editor"), false, demo(), None).is_none(), "release builds ignore the hook");
        assert!(super::preview_editor_connection(Some("editor"), true, None, None).is_none(), "only with demo data");
        assert!(super::preview_editor_connection(Some("home"), true, demo(), None).is_none());
        assert!(super::preview_editor_connection(None, true, demo(), None).is_none());
    }

    /// FR-L37 (e), #477: `EMBER_CR_OSE` connects the captured editor to an editor server of this
    /// computer, and to no other address.
    #[test]
    fn fr_l37_the_captured_editor_connects_to_a_loopback_editor_server_only() {
        let open = |ose: &str| {
            let demo = Some(("darkpyonix-ember".to_string(), "/data/demo/darkpyonix-ember".to_string()));
            super::preview_editor_connection(Some("editor"), true, demo, Some(ose.to_string())).unwrap()
        };
        let c = open("127.0.0.1:47711");
        assert_eq!(c.endpoint.as_deref(), Some("127.0.0.1:47711"));
        assert_eq!((c.folder.as_str(), c.relay, c.ticket), ("/data/demo/darkpyonix-ember", None, None));
        for other in ["192.168.0.10:47711", "example.com:80", "47711", ""] {
            assert_eq!(open(other).endpoint, None, "{other:?}");
        }
    }

    /// FR-L37 (#477): the route trusts the demo folder as the prompt's 신뢰 would, so the window
    /// opens without the prompt and outside restricted mode.
    #[test]
    fn fr_l37_editor_route_trusts_the_demo_folder_as_a_user_grant() {
        use crate::app::ui::workspace_trust::{decision, remember, TrustState};
        let demo = Some(("demo-project".to_string(), "/data/demo/demo-project".to_string()));
        let c = super::preview_editor_connection(Some("editor"), true, demo, None).unwrap();
        let mut saved = std::collections::BTreeMap::new();
        super::preview_trust(&mut saved, &c);
        let mut by_user = std::collections::BTreeMap::new();
        remember(&mut by_user, "", "/data/demo/demo-project", true);
        assert_eq!(saved, by_user, "stored as a user grant");
        let state = TrustState::at_open(decision(&saved, c.computer.as_deref().unwrap_or_default(), &c.folder));
        assert!(state.trusted && !state.prompt && !state.banner_shown());
        assert_eq!(decision(&saved, "", "/data/demo/other"), None, "other folders still ask");
    }

    /// FR-L37 (#477): the route opens the mockup's three tabs as full tabs, the first current.
    #[test]
    fn fr_l37_editor_route_opens_the_mockup_tabs() {
        let paths = crate::app::demo::preview_tab_paths("/data/demo/demo-project/");
        assert_eq!(
            paths,
            vec![
                "/data/demo/demo-project/ember-units/ember-server/src/session_shim.rs",
                "/data/demo/demo-project/ember-units/ember-server/src/session.rs",
                "/data/demo/demo-project/ember-units/ember-server/Cargo.toml",
            ]
        );
        let mut tabs = crate::app::ui::editor::EditorTabs::default();
        crate::app::ui::editor_workbench::open_preview_tabs_in(&mut tabs, &paths);
        assert_eq!(tabs.paths(), paths.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(tabs.current_path(), Some(paths[0].as_str()));
        assert!(!tabs.is_preview(&paths[2]), "full tabs, not the preview tab");
        let preview = crate::app::demo::preview_editor("/data/demo/demo-project/");
        assert_eq!(preview.tabs, paths);
        *super::PREVIEW.lock().unwrap() = Some(preview.clone());
        assert_eq!(super::take_preview(), Some(preview));
        assert!(super::take_preview().is_none());
    }

    /// FR-L37 (d): the explorer opens the mockup's folders and selects the current file; the caret
    /// is at line 15, column 22.
    #[test]
    fn fr_l37_preview_explorer_and_caret_match_the_mockup() {
        let p = crate::app::demo::preview_editor("/d/darkpyonix-ember");
        assert_eq!(
            p.expanded,
            vec!["/d/darkpyonix-ember/docs", "/d/darkpyonix-ember/ember-units", "/d/darkpyonix-ember/ember-units/ember-server", "/d/darkpyonix-ember/ember-units/ember-server/src"]
        );
        assert_eq!(p.selected, "/d/darkpyonix-ember/ember-units/ember-server/src/session_shim.rs");
        assert_eq!(p.selected, p.tabs[0], "the selected row is the current tab");
        assert_eq!((p.caret.0 + 1, p.caret.1 + 1), (15, 22));
        let line = crate::app::demo::MOCKUP_FILES.iter().find(|(n, _)| *n == crate::app::demo::PREVIEW_CURRENT).unwrap().1.lines().nth(14).unwrap();
        assert!(line.len() >= 21, "column 22 is on line 15: {line}");
    }

    /// FR-L10.6: collapsing changes only the width. Every icon (nav rows, tool rows, the
    /// avatar, the brand mark) starts at the same x collapsed and expanded, and the two share
    /// the one row layout: the rows have no rail-only branch for the icon.
    #[test]
    fn fr_l10_6_icons_do_not_move_when_the_sidebar_collapses() {
        for row in [SideRow::Brand, SideRow::Nav, SideRow::Tool, SideRow::Me] {
            assert_eq!(sidebar_icon_x(row, true), sidebar_icon_x(row, false), "{row:?}");
        }
        // The desktop-collapsed rail is 66 dp and the icon column (24 to 42) sits on its center.
        assert_eq!(COLLAPSED_W, 66.0);
        assert_eq!(sidebar_width(true, false), COLLAPSED_W);
        assert_eq!((sidebar_width(true, true), sidebar_width(false, false)), (RAIL_W, SIDE_W));
        let x = sidebar_icon_x(SideRow::Nav, true);
        assert_eq!((x, x + 18.0), (24.0, 42.0));
        assert_eq!(x + 9.0, COLLAPSED_W / 2.0);
        assert_eq!(sidebar_icon_x(SideRow::Brand, true), 6.0 + SIDE_PAD, "the expand control sits at the mark's x");
        let brand = prod_src().split("pub fn Brand(").nth(1).unwrap().split("\n}\n").next().unwrap();
        let desk = brand.split("The desktop collapse").nth(1).unwrap().split("return;").next().unwrap();
        assert!(desk.contains("height(BRAND_ROW_H)") && desk.contains("width(6.0)") && desk.contains("FoldButton(true"), "{desk}");
        assert!(!desk.contains("LogoButton") && !desk.contains("Column!"), "the control takes the mark's place, no stack");
        let side = prod_src().split("pub fn Sidebar(").nth(1).unwrap().split("\n}\n").next().unwrap();
        assert!(side.contains("let top = if centred_rail {") && side.contains("let below_brand = if centred_rail {"), "no vertical change on the desktop collapse");
        let prod = include_str!("shell.rs").split("#[cfg(test)]").next().unwrap();
        let row = prod.split("pub fn NavRow(").nth(1).unwrap().split("\n}\n").next().unwrap();
        let auto_rail_end = row.find("return;").unwrap();
        let icon = row.find("NavIcon(menu.svg()").unwrap();
        assert!(row[..auto_rail_end].contains("rail && auto_rail()"), "only the automatic rail keeps the centred layout");
        assert!(row[auto_rail_end..icon].contains("ROW_PAD") && !row[auto_rail_end..icon].contains("if rail"), "the icon's x ignores `rail`");
    }

    /// FR-L10.6: the footer is tight and the server line is real: green and `<server> · 연결됨`
    /// when connected, and its own words when not.
    #[test]
    fn fr_l10_6_the_footer_server_line_follows_the_connection() {
        use crate::core::state::ConnectionState as C;
        assert_eq!(server_line("mac-mini", &C::Connected), ("mac-mini \u{b7} 연결됨".to_string(), true));
        let (t, lit) = server_line("mac-mini", &C::Reconnecting { attempt: 1, retry_in_ms: 500, error: String::new() });
        assert!(!lit && t.ends_with("다시 연결 중"), "{t}");
        assert!(!server_line("h", &C::Offline).1 && server_line("h", &C::Offline).0.ends_with("연결 안 됨"));
        assert!(server_line("h", &C::Unauthorized { error: String::new(), looked_in: vec![] }).0.ends_with("인증 필요"));
        assert_eq!((SIDE_PAD, ROW_PAD, ME_PAD), (12.0, 12.0, 8.0), "padding unchanged, `.me` 8 dp");
        let prod = include_str!("shell.rs").split("#[cfg(test)]").next().unwrap();
        assert!(prod.contains("SP[1] - 2.0 };"), "bottom padding 8 dp");
        assert!(prod.contains("pub fn auto_rail"), "the automatic rail below 1280 dp keeps its layout");
    }

    use super::*;
    use crate::app::ui::cr::a11y;

    fn prod_src() -> &'static str {
        include_str!("shell.rs").split("#[cfg(test)]").next().unwrap()
    }

    #[test]
    fn fr_l28_the_floating_bar_sits_above_the_safe_area_and_is_glass_on_ios_only() {
        use crate::app::config::AppPlatform as Platform;
        // `.side{bottom:calc(var(--tabbar-gap) + env(safe-area-inset-bottom))}`.
        assert_eq!(tabbar_bottom_room(0.0), TABBAR_BOTTOM_GAP);
        assert_eq!(tabbar_bottom_room(34.0), TABBAR_BOTTOM_GAP + 34.0);
        assert_eq!(tabbar_bottom_room(-1.0), TABBAR_BOTTOM_GAP);
        assert!(tabbar_is_glass(Platform::Ios));
        for other in [Platform::Desktop, Platform::Android] {
            assert!(!tabbar_is_glass(other), "{other:?}");
        }
        // 52 % of `surface`, the colour itself unchanged.
        let tint = glass_tint(compose_rust::Color::argb(0xff_fbfaf7));
        assert_eq!(tint.to_argb(), 0x85_fbfaf7);
        let production = include_str!("shell.rs").split("#[cfg(test)]").next().unwrap();
        assert!(production.contains("bar.backdrop(TABBAR_GLASS_BLUR, TABBAR_GLASS_SATURATION, paint(glass_tint(p.surface)))"));
        assert!(!production.contains(concat!("TODO(compose-rust#", "300)")));
        assert!(!production.contains("storage::Platform"), "no hidden toolkit API");
    }

    #[test]
    fn fr_l10_choosing_a_menu_changes_the_menu_and_leaves_a_conversation() {
        let ui = SharedUi::new(crate::app::prefs::Prefs::default());
        ui.open_conversation("s1");
        assert_eq!(ui.menu.get_untracked(), NavMenu::Sessions);
        choose(&ui, NavMenu::Routines);
        assert_eq!(ui.menu.get_untracked(), NavMenu::Routines);
        assert_eq!(ui.route.get_untracked(), Route::Projects);
        choose(&ui, NavMenu::Projects);
        assert_eq!(ui.menu.get_untracked(), NavMenu::Projects);
    }

    #[test]
    fn fr_l28_icon_documents_are_cached_per_icon_size_and_colour() {
        let a = icon_bytes(NavMenu::Home.svg(), LIGHT.text.to_argb());
        let b = icon_bytes(NavMenu::Home.svg(), LIGHT.text.to_argb());
        assert!(std::ptr::eq(a, b));
        let c = icon_bytes(NavMenu::Home.svg(), DARK.text.to_argb());
        assert!(!std::ptr::eq(a, c));
    }

    /// #1627: an icon is kept once per theme, however often the theme changes.
    #[test]
    fn nfr_l5_100_theme_changes_leave_an_icon_once_per_theme() {
        fn icon(n: usize) {
            let p = if n % 2 == 0 { LIGHT } else { DARK };
            NavIcon(NavMenu::Home.svg(), p.text.to_argb(), 18.0);
        }
        assert_eq!(super::super::picture_count::over_100_steps(icon), (1, 2));
    }

    #[test]
    #[should_panic(expected = "no colour of the theme")]
    fn nfr_l5_an_icon_takes_no_colour_outside_the_theme() {
        icon_bytes(NavMenu::Home.svg(), 0xff11_2233);
    }

    #[Composable]
    fn mode_probe() {
        Label(&format!("{:?}", current_mode(false)), Fs::Md, Weight::Regular, None, None);
    }

    fn has_text(batch: &[compose_rust::protocol::Mutation<'_>], want: &str) -> bool {
        use compose_rust::protocol::{Mutation, PropertyValue};
        batch.iter().any(|m| {
            matches!(m, Mutation::SetProp { value: PropertyValue::String(t), .. } if *t == want)
        })
    }

    #[test]
    fn fr_l28_the_shell_mode_follows_the_window_size_events() {
        use compose_rust::protocol::{decode_batch, HostEvent};
        use compose_rust::{EventPayload, Host, Recomposer, WindowHeightClass, WindowSizeClass};
        compose_rust::window::reset_window_size();
        let mut host = Host::new(|| Box::new(Recomposer::new(mode_probe)));
        let first = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        // Nothing reported yet: the phone layout.
        assert!(has_text(&first, "BottomTabs"));
        let mut report = |width: f32, class: WindowSizeClass| {
            let event = HostEvent::new(0, 0, EventPayload::WindowSizeChanged {
                    width_dp: width,
                    height_dp: 900.0,
                    class,
                    height_class: WindowHeightClass::Medium,
                    safe_area_top: 0.0,
                    safe_area_leading: 0.0,
                    safe_area_trailing: 0.0,
                    safe_area_bottom: 0.0,
                });
            let (bytes, _) = host.dispatch(event).expect("dispatch");
            decode_batch(bytes).expect("decode").iter().map(|m| format!("{m:?}")).collect::<String>()
        };
        assert!(report(1440.0, WindowSizeClass::Expanded).contains("Sidebar"));
        assert!(report(1024.0, WindowSizeClass::Medium).contains("Rail"));
        assert!(report(390.0, WindowSizeClass::Compact).contains("BottomTabs"));
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l10_3_a_desktop_window_starts_at_its_opened_size_not_the_bottom_tabs() {
        use compose_rust::protocol::{decode_batch, HostEvent};
        use compose_rust::{EventPayload, Host, Recomposer, WindowHeightClass, WindowSizeClass};
        compose_rust::window::reset_window_size();
        // What `launch_parts` records for `EMBER_CR_SIZE=1440x900`.
        crate::app::ui::window_size::set_opened_for_test(Some((1440.0, 900.0)));
        let mut host = Host::new(|| Box::new(Recomposer::new(mode_probe)));
        let first = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        // Nothing reported yet: the sidebar of the opened 1440 window, not the phone layout.
        assert!(has_text(&first, "Sidebar"));
        assert!(!has_text(&first, "BottomTabs"));
        let mut report = |width: f32, height: f32, class: WindowSizeClass| {
            let event = HostEvent::new(0, 0, EventPayload::WindowSizeChanged {
                    width_dp: width,
                    height_dp: height,
                    class,
                    height_class: WindowHeightClass::Medium,
                    safe_area_top: 0.0,
                    safe_area_leading: 0.0,
                    safe_area_trailing: 0.0,
                    safe_area_bottom: 0.0,
                });
            let (bytes, _) = host.dispatch(event).expect("dispatch");
            decode_batch(bytes).expect("decode").iter().map(|m| format!("{m:?}")).collect::<String>()
        };
        // A report still moves the layout.
        assert!(report(390.0, 844.0, WindowSizeClass::Compact).contains("BottomTabs"));
        assert!(report(1440.0, 900.0, WindowSizeClass::Expanded).contains("Sidebar"));
        // A 0 x 0 report after a real one keeps the last real size.
        assert!(!report(0.0, 0.0, WindowSizeClass::Compact).contains("BottomTabs"));
        crate::app::ui::window_size::set_opened_for_test(None);
        compose_rust::window::reset_window_size();
    }

    /// What the shell reserves for the traffic lights, read as the shell reads it: the toolkit's
    /// safe area through the composition and the layout from the window's width. The platform is
    /// named so the macOS table is checked on every system the tests run on.
    #[Composable]
    fn reservation_probe() {
        use crate::app::ui::safe_area::{safe_area_for, toolkit_safe_area, top_reservation, Platform};
        let r = top_reservation(safe_area_for(Platform::MacOs, toolkit_safe_area()), current_mode(false));
        Label(&format!("inset {} strip {}", r.sidebar_inset, r.content_strip), Fs::Md, Weight::Regular, None, None);
    }

    #[test]
    fn fr_l33_every_desktop_window_is_full_size_with_the_app_icon() {
        use crate::app::ui::safe_area::Platform;
        use compose_rust::schema::{Chrome, Window};
        for desktop in [Platform::MacOs, Platform::Windows, Platform::Linux] {
            let w = window_chrome_for(Window::new(), desktop);
            assert_eq!(w.chrome, Chrome::FullSize, "{desktop:?}: the default chrome adds its own caption strip (#1448)");
            assert_ne!(w.icon, 0, "{desktop:?}: 0 is the toolkit's default icon (FR-L40)");
            assert!(w.report_size);
        }
        let phone = window_chrome_for(Window::new(), Platform::Other);
        assert_eq!(phone.chrome, Window::new().chrome);
        assert_eq!(phone.icon, 0);
        assert!(phone.report_size);
        // The icon is a PNG, as `Window::with_icon` asks.
        assert_eq!(&APP_ICON_PNG[..8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn fr_l33_2_the_reservation_follows_a_safe_area_that_goes_to_zero_and_comes_back() {
        // #409: entering macOS full screen hides the lights and the renderer reports a zero safe
        // area; leaving it reports the footprint again. Each report changes what is composed.
        use compose_rust::protocol::{decode_batch, HostEvent};
        use compose_rust::{EventPayload, Host, Recomposer, WindowHeightClass, WindowSizeClass};
        compose_rust::window::reset_window_size();
        crate::app::ui::window_size::set_opened_for_test(None);
        let mut host = Host::new(|| Box::new(Recomposer::new(reservation_probe)));
        let first = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        assert!(has_text(&first, "inset 0 strip 0"), "nothing reported yet");
        let mut report = |width: f32, top: f32, leading: f32| {
            let event = HostEvent::new(0, 0, EventPayload::WindowSizeChanged {
                    width_dp: width,
                    height_dp: 900.0,
                    class: WindowSizeClass::from_width_dp(width),
                    height_class: WindowHeightClass::from_height_dp(900.0),
                    safe_area_top: top,
                    safe_area_leading: leading,
                    safe_area_trailing: 0.0,
                    safe_area_bottom: 0.0,
                });
            let (bytes, _) = host.dispatch(event).expect("dispatch");
            decode_batch(bytes).expect("decode").iter().map(|m| format!("{m:?}")).collect::<String>()
        };
        // Windowed at 1440: the sidebar starts below the lights.
        assert!(report(1440.0, 28.0, 78.0).contains("inset 28 strip 0"));
        // Full screen: the same size class, a zero safe area alone.
        assert!(report(1440.0, 0.0, 0.0).contains("inset 0 strip 0"));
        // Back to a window.
        assert!(report(1440.0, 28.0, 78.0).contains("inset 28 strip 0"));
        // The bottom-tabs layout: a strip above the content, gone in full screen.
        assert!(report(390.0, 28.0, 78.0).contains("inset 0 strip 28"));
        assert!(report(390.0, 0.0, 0.0).contains("inset 0 strip 0"));
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l12_the_shell_content_column_has_fill_max_width_in_the_bottom_tabs_layout() {
        // In the 390 bottom-tabs layout width is the cross axis of the content column, which a
        // weight does not fill: without `fill_max_width` the page was sized to its content (about
        // 230 dp, #496). The decoded modifier batch does not expose weight and fill together, so
        // this checks the production source of the shell: the content column and the screen
        // column inside it both carry `fill_max_width`.
        let src = include_str!("shell.rs");
        let production = src.split("#[cfg(test)]").next().unwrap();
        assert!(
            production.contains("Column!(modifier = Modifier::new().weight(1.0).fill_max_width().fill_max_height(), {"),
            "the shell content column must fill the width"
        );
        assert!(
            production.contains("Column!(modifier = Modifier::new().weight(1.0).fill_max_width(), {"
),
            "the screen column inside it must fill the width"
        );
    }

    #[Composable]
    fn sidebar_probe() {
        Sidebar(false, NavMenu::Sessions, NavCounts::default(), || {}, || {});
    }

    #[Composable]
    fn rail_probe() {
        Sidebar(true, NavMenu::Sessions, NavCounts::default(), || {}, || {});
    }

    #[test]
    fn fr_l10_sidebar_and_rail_search_clicks_open_search() {
        use compose_rust::protocol::{decode_batch, HostEvent, Mutation, PropertyValue};
        use compose_rust::{EventPayload, Host, PropertyKind, Recomposer};
        use std::collections::HashMap;

        let _guard = crate::app::services::test_guard();
        // Locate the labelled sidebar row, then use its position among the sidebar click
        // handlers for the icon-only rail, whose search icon has no text node.
        let mut sidebar = Host::new(|| Box::new(Recomposer::new(sidebar_probe)));
        let batch = decode_batch(sidebar.rebuild().expect("rebuild sidebar")).expect("decode sidebar");
        let mut parents = HashMap::new();
        let mut handlers = Vec::new();
        let mut label = None;
        for mutation in &batch {
            match mutation {
                Mutation::Insert { parent_id, node_id, .. } => { parents.insert(*node_id, *parent_id); }
                Mutation::SetProp { node_id, property: PropertyKind::OnClick, value: PropertyValue::Integer(h) } => {
                    handlers.push((*node_id, *h as u64));
                }
                Mutation::SetProp { node_id, property: PropertyKind::Text, value: PropertyValue::String(s) } if *s == "검색" => {
                    label = Some(*node_id);
                }
                _ => {}
            }
        }
        let mut node = label.expect("sidebar search label");
        let index = loop {
            if let Some(index) = handlers.iter().position(|(id, _)| *id == node) { break index; }
            node = *parents.get(&node).expect("search label has a clickable ancestor");
        };
        let ui = shared_ui();
        ui.go(Route::Projects);
        let (node_id, handler_id) = handlers[index];
        sidebar.dispatch(HostEvent::new(node_id, handler_id, EventPayload::Clicked)).expect("click sidebar search");
        assert_eq!(ui.route.get_untracked(), Route::Search);

        let mut rail = Host::new(|| Box::new(Recomposer::new(rail_probe)));
        let rail_batch = decode_batch(rail.rebuild().expect("rebuild rail")).expect("decode rail");
        let rail_handlers: Vec<_> = rail_batch.iter().filter_map(|m| match m {
            Mutation::SetProp { node_id, property: PropertyKind::OnClick, value: PropertyValue::Integer(h) } => Some((*node_id, *h as u64)),
            _ => None,
        }).collect();
        assert_eq!(rail_handlers.len(), handlers.len());
        ui.go(Route::Projects);
        let (node_id, handler_id) = rail_handlers[index];
        rail.dispatch(HostEvent::new(node_id, handler_id, EventPayload::Clicked)).expect("click rail search");
        assert_eq!(ui.route.get_untracked(), Route::Search);
        ui.go(Route::Projects);
    }

    thread_local! {
        static FOLDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    #[Composable]
    fn fold_probe() {
        Sidebar(false, NavMenu::Home, NavCounts::default(), || FOLDS.with(|f| f.set(f.get() + 1)), || {});
    }

    #[test]
    fn fr_l39_the_app_bar_mark_opens_the_dashboard_and_the_fold_control_folds() {
        // FR-L39 test (3), #1179: the mark is "대시보드 열기" and toggles the dashboard; from
        // another menu it goes to Home and opens it; folding moved to its own control.
        use compose_rust::protocol::{decode_batch, HostEvent, Mutation, PropertyValue};
        use compose_rust::{EventPayload, Host, PropertyKind, Recomposer};
        use std::collections::HashMap;

        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| Box::new(Recomposer::new(fold_probe)));
        let (clicks, names) = {
            let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
            let mut clicks: HashMap<u32, u64> = HashMap::new();
            let mut names: HashMap<u32, String> = HashMap::new();
            for m in &batch {
                match m {
                    Mutation::SetProp { node_id, property: PropertyKind::OnClick, value: PropertyValue::Integer(h) } => {
                        clicks.insert(*node_id, *h as u64);
                    }
                    Mutation::SetProp { node_id, property: PropertyKind::AccessibleName, value: PropertyValue::String(s) } => {
                        names.insert(*node_id, s.to_string());
                    }
                    _ => {}
                }
            }
            (clicks, names)
        };
        let target = |name: &str| -> (u32, u64) {
            let node = *names.iter().find(|(id, n)| n.as_str() == name && clicks.contains_key(id)).unwrap_or_else(|| panic!("no button {name}: {names:?}")).0;
            (node, clicks[&node])
        };
        let (mark, mark_h) = target(a11y::DASH_OPEN);
        let (fold, fold_h) = target(a11y::SIDEBAR_TOGGLE);
        assert_ne!(mark, fold, "the mark and the fold control are two buttons");

        let ui = shared_ui();
        ui.go(Route::Projects);
        ui.set_menu(NavMenu::Home);
        ui.dash.set(DashPull::Closed);
        host.dispatch(HostEvent::new(mark, mark_h, EventPayload::Clicked)).expect("press the mark");
        assert_eq!(ui.dash.get_untracked(), DashPull::Open, "the mark opens the dashboard");
        host.dispatch(HostEvent::new(mark, mark_h, EventPayload::Clicked)).expect("press the mark again");
        assert_eq!(ui.dash.get_untracked(), DashPull::Closed, "pressed again it closes");

        ui.set_menu(NavMenu::Agents);
        host.dispatch(HostEvent::new(mark, mark_h, EventPayload::Clicked)).expect("press the mark elsewhere");
        assert_eq!(ui.menu.get_untracked(), NavMenu::Home, "from another screen it goes Home");
        assert_eq!(ui.dash.get_untracked(), DashPull::Open, "and opens the dashboard there");
        choose(ui, NavMenu::Projects);
        assert_eq!(ui.dash.get_untracked(), DashPull::Closed, "a menu choice leaves it closed");

        let before = FOLDS.with(|f| f.get());
        host.dispatch(HostEvent::new(fold, fold_h, EventPayload::Clicked)).expect("press the fold control");
        assert_eq!(FOLDS.with(|f| f.get()), before + 1, "the fold control still folds the sidebar");
        assert_eq!(ui.dash.get_untracked(), DashPull::Closed, "and leaves the dashboard alone");
        ui.go(Route::Projects);
    }

    #[Composable]
    fn phone_menu_probe() {
        let open = remember(|| mutable_state_of(true));
        PhoneMenu(open, || {});
    }

    /// FR-L36, #1451: the menu is the toolkit's `Popover`, whose dismissal is what the app's back,
    /// Escape and a press outside send, before the shell's root hears anything. It closes the menu,
    /// and the box is not taken away at once, so the toolkit can play its closing motion.
    #[test]
    fn fr_l36_back_closes_the_open_phone_menu() {
        use compose_rust::protocol::{HostEvent, Mutation, PropertyValue, decode_batch};
        use compose_rust::{EventPayload, Host, PropertyKind, Recomposer};

        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| Box::new(Recomposer::new(phone_menu_probe)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let (node, handler) = batch
            .iter()
            .find_map(|m| match m {
                Mutation::SetProp { node_id, property: PropertyKind::OnDismiss, value: PropertyValue::Integer(h) } => {
                    Some((*node_id, *h as u64))
                }
                _ => None,
            })
            .expect("the open menu can be dismissed");
        let is_open = |batch: &[Mutation<'_>]| {
            batch.iter().rev().find_map(|m| match m {
                Mutation::SetProp { node_id, property: PropertyKind::Open, value: PropertyValue::Bool(open) } if *node_id == node => Some(*open),
                _ => None,
            })
        };
        assert_eq!(is_open(&batch), Some(true));
        let (bytes, _) = host.dispatch(HostEvent::new(node, handler, EventPayload::Clicked)).expect("dismiss");
        let after = decode_batch(bytes).expect("decode");
        assert_eq!(is_open(&after), Some(false), "the menu closes: {after:?}");
        assert!(!after.iter().any(|m| matches!(m, Mutation::Remove { .. })), "nothing is removed: {after:?}");
    }

    /// The click handlers a batch sets, in the order the composition sent them.
    fn click_handlers(batch: &[compose_rust::protocol::Mutation<'_>]) -> Vec<(u32, u64)> {
        use compose_rust::protocol::{Mutation, PropertyValue};
        use compose_rust::PropertyKind;
        batch
            .iter()
            .filter_map(|m| match m {
                Mutation::SetProp { node_id, property: PropertyKind::OnClick, value: PropertyValue::Integer(h) } => {
                    Some((*node_id, *h as u64))
                }
                _ => None,
            })
            .collect()
    }

    /// The position in `handlers` of the clickable container the text `want` sits in.
    fn handler_index_of_text(
        batch: &[compose_rust::protocol::Mutation<'_>],
        handlers: &[(u32, u64)],
        want: &str,
    ) -> Option<usize> {
        use compose_rust::protocol::{Mutation, PropertyValue};
        use compose_rust::PropertyKind;
        use std::collections::HashMap;
        let mut parents = HashMap::new();
        let mut labels = Vec::new();
        for mutation in batch {
            match mutation {
                Mutation::Insert { parent_id, node_id, .. } => {
                    parents.insert(*node_id, *parent_id);
                }
                Mutation::SetProp { node_id, property: PropertyKind::Text, value: PropertyValue::String(s) } if *s == want => {
                    labels.push(*node_id);
                }
                _ => {}
            }
        }
        labels.into_iter().find_map(|label| {
            let mut node = label;
            loop {
                if let Some(index) = handlers.iter().position(|(id, _)| *id == node) {
                    return Some(index);
                }
                node = *parents.get(&node)?;
            }
        })
    }

    #[test]
    fn fr_l10_5_every_sidebar_and_rail_nav_row_click_changes_the_menu() {
        // #242: the rows were dead while they were built on a pointer subscription. Each menu's
        // row is clicked as the renderer clicks it, in the sidebar and in the icon-only rail
        // (located by the row's position among the sidebar's handlers).
        use compose_rust::protocol::{decode_batch, HostEvent};
        use compose_rust::{EventPayload, Host, Recomposer};

        let _guard = crate::app::services::test_guard();
        let ui = shared_ui();
        let menu_before = ui.menu.get_untracked();
        for menu in NavMenu::ALL {
            let other = if menu == NavMenu::Home { NavMenu::Files } else { NavMenu::Home };

            let mut sidebar = Host::new(|| Box::new(Recomposer::new(sidebar_probe)));
            let (handlers, index) = {
                let batch = decode_batch(sidebar.rebuild().expect("rebuild sidebar")).expect("decode sidebar");
                let handlers = click_handlers(&batch);
                let index = handler_index_of_text(&batch, &handlers, menu.label());
                (handlers, index)
            };
            let index = index.unwrap_or_else(|| panic!("the sidebar row {} is clickable", menu.label()));
            ui.go(Route::Projects);
            ui.set_menu(other);
            let (node_id, handler_id) = handlers[index];
            sidebar.dispatch(HostEvent::new(node_id, handler_id, EventPayload::Clicked)).expect("click sidebar row");
            assert_eq!(ui.menu.get_untracked(), menu, "the sidebar row {} changes the menu", menu.label());

            let mut rail = Host::new(|| Box::new(Recomposer::new(rail_probe)));
            let rail_handlers = {
                let batch = decode_batch(rail.rebuild().expect("rebuild rail")).expect("decode rail");
                click_handlers(&batch)
            };
            assert_eq!(rail_handlers.len(), handlers.len(), "the rail has the sidebar's rows");
            ui.go(Route::Projects);
            ui.set_menu(other);
            let (node_id, handler_id) = rail_handlers[index];
            rail.dispatch(HostEvent::new(node_id, handler_id, EventPayload::Clicked)).expect("click rail item");
            assert_eq!(ui.menu.get_untracked(), menu, "the rail item {} changes the menu", menu.label());
        }
        // 프로젝트 also leaves a conversation for the project list (the issue's completion check).
        ui.open_conversation("demo-s1");
        let mut sidebar = Host::new(|| Box::new(Recomposer::new(sidebar_probe)));
        let (handlers, index) = {
            let batch = decode_batch(sidebar.rebuild().expect("rebuild sidebar")).expect("decode sidebar");
            let handlers = click_handlers(&batch);
            let index = handler_index_of_text(&batch, &handlers, NavMenu::Projects.label());
            (handlers, index)
        };
        let (node_id, handler_id) = handlers[index.expect("the 프로젝트 row")];
        sidebar.dispatch(HostEvent::new(node_id, handler_id, EventPayload::Clicked)).expect("click 프로젝트");
        assert_eq!(ui.route.get_untracked(), Route::Projects);
        assert_eq!(ui.menu.get_untracked(), NavMenu::Projects);
        ui.go(Route::Projects);
        ui.set_menu(menu_before);
    }

    #[test]
    fn fr_l10_5_the_phone_menu_search_row_click_opens_search() {
        use compose_rust::protocol::{decode_batch, HostEvent};
        use compose_rust::{EventPayload, Host, Recomposer};

        let _guard = crate::app::services::test_guard();
        let ui = shared_ui();
        let mut host = Host::new(|| Box::new(Recomposer::new(phone_menu_probe)));
        let (handlers, index) = {
            let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
            let handlers = click_handlers(&batch);
            let index = handler_index_of_text(&batch, &handlers, "검색");
            (handlers, index)
        };
        ui.go(Route::Projects);
        let (node_id, handler_id) = handlers[index.expect("the phone menu 검색 row is clickable")];
        host.dispatch(HostEvent::new(node_id, handler_id, EventPayload::Clicked)).expect("click 검색");
        assert_eq!(ui.route.get_untracked(), Route::Search);
        ui.go(Route::Projects);
    }

    #[test]
    fn fr_l10_5_no_cr_screen_subscribes_a_click_to_pointer_events() {
        // The shell's rows go through `Clickable` (the container's `on_click`), never through a
        // pointer subscription, which compose-rust v0.0.4 did not deliver (#242).
        let src = include_str!("shell.rs");
        let production = src.split("#[cfg(test)]").next().unwrap();
        assert!(!production.contains(".on_pointer("), "a shell row must not be built on on_pointer");
        assert!(!production.contains(".on_click("), "shell rows go through components::Clickable");
        assert!(production.contains("Clickable("));
    }

    #[test]
    fn fr_l10_sidebar_has_a_search_row() {
        use compose_rust::protocol::decode_batch;
        use compose_rust::{Host, Recomposer};
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| Box::new(Recomposer::new(sidebar_probe)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        assert!(has_text(&batch, "검색"));
        let mut host_p = Host::new(|| Box::new(Recomposer::new(phone_menu_probe)));
        let batch_p = decode_batch(host_p.rebuild().expect("rebuild")).expect("decode");
        assert!(has_text(&batch_p, "검색"));
    }

    #[test]
    fn fr_l28_demo_sidebar_tools_show_in_demo_and_reset_works() {
        use compose_rust::protocol::decode_batch;
        use compose_rust::{Host, Recomposer};

        let _guard = crate::app::services::test_guard();
        // The test services run on the demo source (FR-L44.1), so the sidebar and the phone menu
        // show the demo-only rows ("플랫폼: 기타", "데모 초기화") beside 설정.
        assert!(show_demo_tools());
        let mut host_s = Host::new(|| Box::new(Recomposer::new(sidebar_probe)));
        let batch_s = decode_batch(host_s.rebuild().expect("rebuild")).expect("decode");
        assert!(has_text(&batch_s, "설정"));
        assert!(has_text(&batch_s, "데모 초기화"));

        let mut host_p = Host::new(|| Box::new(Recomposer::new(phone_menu_probe)));
        let batch_p = decode_batch(host_p.rebuild().expect("rebuild")).expect("decode");
        assert!(has_text(&batch_p, "설정"));
        assert!(has_text(&batch_p, "데모 초기화"));

        // Verify `services().reset_demo()` genuinely restores demo state after a mutation.
        let s = crate::app::services::services();
        let d = s.demo.as_ref().expect("test_services installs DemoSource");
        let initial = d.events_for("demo-s1").len();
        d.send_message(&s.client, "demo-s1", "mutated message");
        let len_after_send = d.events_for("demo-s1").len();
        assert!(len_after_send > initial);
        assert!(s.reset_demo());
        assert_eq!(d.events_for("demo-s1").len(), initial);
    }

    /// FR-L44.2: on demo data the account button reads 계정 설정 and 데모로 실행 중 in the
    /// sidebar, keeps its accessible name in the rail (the avatar alone), and is the phone
    /// menu's first row.
    #[test]
    fn fr_l44_2_the_account_button_shows_the_demo_state() {
        use compose_rust::protocol::decode_batch;
        use compose_rust::{Host, Recomposer};
        use crate::app::account::{menu_label, DEMO_A11Y, DEMO_LINE, DEMO_NAME};

        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| Box::new(Recomposer::new(sidebar_probe)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        assert!(has_text(&batch, DEMO_NAME) && has_text(&batch, DEMO_LINE));
        assert!(!has_text(&batch, crate::app::account::NO_NAME), "no user row before the account is set up");
        let all: String = batch.iter().map(|m| format!("{m:?}")).collect();
        assert!(all.contains(DEMO_A11Y), "the button's accessible name: {all}");

        let mut host = Host::new(|| Box::new(Recomposer::new(rail_probe)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        assert!(!has_text(&batch, DEMO_NAME), "the rail keeps the avatar alone");
        let all: String = batch.iter().map(|m| format!("{m:?}")).collect();
        assert!(all.contains(DEMO_A11Y), "the rail's button keeps its name: {all}");

        let mut host = Host::new(|| Box::new(Recomposer::new(phone_menu_probe)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        assert!(has_text(&batch, &menu_label(true, None, "")), "the phone menu's account row");
        assert_eq!(account_menu_label(), "계정 설정 (데모로 실행 중)");
    }

    /// FR-L44.2, FR-L44.5: with a main server chosen the button shows the user, and the
    /// demo-only rows (플랫폼, 데모 초기화) are gone from the sidebar and the phone menu.
    #[test]
    fn fr_l44_2_the_account_button_shows_the_user_with_a_server() {
        use compose_rust::protocol::decode_batch;
        use compose_rust::{Host, Recomposer};
        use crate::app::account::{DEMO_LINE, DEMO_NAME};

        let _guard = crate::app::services::test_guard();
        let _server = crate::app::demo::test_state::with_server();
        crate::app::ui::coexist::shared_ui().live.owner_name.set(Some("octocat".into()));
        assert!(!show_demo_tools());
        let mut host = Host::new(|| Box::new(Recomposer::new(sidebar_probe)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        assert!(has_text(&batch, "octocat"), "the user's name");
        assert!(!has_text(&batch, DEMO_NAME) && !has_text(&batch, DEMO_LINE));
        assert!(has_text(&batch, "설정") && !has_text(&batch, "데모 초기화"));
        let all: String = batch.iter().map(|m| format!("{m:?}")).collect();
        assert!(all.contains("계정 octocat, 메인 서버 "), "the button's accessible name: {all}");

        let mut host = Host::new(|| Box::new(Recomposer::new(phone_menu_probe)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        assert!(has_text(&batch, &account_menu_label()), "the phone menu's account row");
        assert!(account_menu_label().starts_with("octocat \u{b7} "));
        assert!(has_text(&batch, "설정") && !has_text(&batch, "데모 초기화"));
    }

    /// FR-L44.7: the account row, its avatar and the phone menu show the server's owner name.
    #[test]
    fn fr_l44_7_the_account_row_and_the_greeting_show_the_owner_name() {
        use compose_rust::protocol::decode_batch;
        use compose_rust::{Host, Recomposer};

        let _guard = crate::app::services::test_guard();
        let _server = crate::app::demo::test_state::with_server();
        crate::app::ui::coexist::shared_ui().live.owner_name.set(Some("이름".into()));
        let mut host = Host::new(|| Box::new(Recomposer::new(sidebar_probe)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        assert!(has_text(&batch, "이름"), "the name");
        assert!(has_text(&batch, "이"), "the avatar's letter");
        assert!(!has_text(&batch, crate::app::account::NO_NAME));
        assert_eq!(account_menu_label(), format!("이름 \u{b7} {}", server_host()));
        // 홈 greets by the same state.
        let home = include_str!("home.rs").split("#[cfg(test)]").next().unwrap();
        assert!(home.contains("crate::app::account::greeting(ui.live.owner_name.get().as_deref(), GREETING)"), "the greeting reads the owner name");
    }

    /// FR-L44.7: while the name is not known the row says so, the avatar has no letter, and
    /// the greeting is the question alone.
    #[test]
    fn fr_l44_7_without_a_name_the_row_says_so_and_the_greeting_is_the_question() {
        use compose_rust::protocol::decode_batch;
        use compose_rust::{Host, Recomposer};
        use crate::app::account::{greeting, NO_NAME};

        let _guard = crate::app::services::test_guard();
        let _server = crate::app::demo::test_state::with_server();
        let mut host = Host::new(|| Box::new(Recomposer::new(sidebar_probe)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        assert!(has_text(&batch, NO_NAME), "the row says there is no name");
        let all: String = batch.iter().map(|m| format!("{m:?}")).collect();
        assert!(all.contains(&format!("계정 {NO_NAME}, 메인 서버 ")), "the button's accessible name: {all}");
        assert_eq!(account_menu_label(), format!("{NO_NAME} \u{b7} {}", server_host()));
        assert_eq!(greeting(None, crate::app::ui::home::GREETING), "무엇을 도와줄까요?");
    }

    /// FR-L44.7: no name is written into the shell.
    #[test]
    fn fr_l44_7_no_name_constant_in_the_shell() {
        let needle = ["DEMO", "USER"].join("_");
        for (file, src) in [
            ("app/ui/shell.rs", include_str!("../shell.rs")),
            ("app/ui/cr/shell.rs", include_str!("shell.rs")),
            ("app/ui/cr/home.rs", include_str!("home.rs")),
            ("app/ui/cr/account.rs", include_str!("account.rs")),
        ] {
            assert!(!src.contains(&needle), "{file} still has the name constant");
        }
    }

    /// FR-L34.2 (#1444): a tab of the bottom bar carries its pill (fill and 20 dp corner) on the
    /// node that takes the click, so the press tint and the focus ring are the pill, not a
    /// square over it.
    #[test]
    fn fr_l34_2_a_bottom_tab_presses_in_its_pill() {
        use compose_rust::protocol::{decode_batch, Mutation};
        use compose_rust::{Host, Recomposer};
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| Box::new(Recomposer::new(|| BottomBar(NavMenu::Home, NavCounts::default(), |_| {}))));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let mut clicked: Vec<u32> = Vec::new();
        let mut mods: std::collections::HashMap<u32, Vec<String>> = std::collections::HashMap::new();
        for m in batch.iter() {
            match m {
                Mutation::SetProp { node_id, property, .. } if format!("{property:?}") == "OnClick" => clicked.push(*node_id),
                Mutation::SetModifier { node_id, modifier, .. } => mods.entry(*node_id).or_default().push(format!("{modifier:?}")),
                _ => {}
            }
        }
        assert_eq!(clicked.len(), BOTTOM_TABS.len(), "one pressed node per tab");
        let corner = format!("Shape {{ top_start: {TAB_PILL_R:?}");
        for id in clicked {
            let m = &mods[&id];
            assert!(m.iter().any(|x| x.starts_with(&corner)), "the tab's corner is on the pressed node: {m:?}");
            assert!(m.iter().any(|x| x.starts_with("Background")), "and so is its fill: {m:?}");
            assert!(m.iter().any(|x| x.starts_with("PressFeedback")), "{m:?}");
        }
    }

    /// Every `SetModifier` one composition sends, as debug text.
    fn sent_modifiers(content: fn()) -> Vec<String> {
        use compose_rust::protocol::{decode_batch, Mutation};
        use compose_rust::{Host, Recomposer};
        let mut host = Host::new(move || Box::new(Recomposer::new(content)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        batch
            .iter()
            .filter_map(|m| match m {
                Mutation::SetModifier { modifier, .. } => Some(format!("{modifier:?}")),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn fr_l28_1_the_tab_bar_fits_a_360_window_with_12_on_both_sides() {
        // Flip 4 review 3.1: five fixed 70 dp pills (350) plus the 4 dp insides and the 12 dp
        // sides (32) asked for 382 dp in a 360 window, so the card ran to the right edge. The
        // mockup's tab is `flex:1 1 0; min-width:0` (`style.css`), so the pill takes its cell.
        crate::app::ui::window_size::set_opened_for_test(Some((360.0, 880.0)));
        let mods = sent_modifiers(|| BottomBar(NavMenu::Home, NavCounts::default(), |_| {}));
        crate::app::ui::window_size::set_opened_for_test(None);
        let fixed: f32 = mods
            .iter()
            .filter_map(|m| m.strip_prefix("Width(").and_then(|r| r.strip_suffix(')')).and_then(|v| v.parse::<f32>().ok()))
            .sum();
        assert!(fixed <= 360.0 - 2.0 * TABBAR_SIDE_GAP, "fixed widths {fixed} dp leave no room at 360: {mods:?}");
        assert_eq!(mods.iter().filter(|m| *m == "Width(12.0)").count(), 2, "12 dp on both sides: {mods:?}");
        assert!(!mods.iter().any(|m| m == "Width(70.0)"), "no fixed 70 dp pill: {mods:?}");
    }

    fn count_text(batch: &[compose_rust::protocol::Mutation<'_>], want: &str) -> usize {
        use compose_rust::protocol::{Mutation, PropertyValue};
        batch
            .iter()
            .filter(|m| matches!(m, Mutation::SetProp { value: PropertyValue::String(t), .. } if *t == want))
            .count()
    }

    #[test]
    fn fr_l28_a_detail_view_hides_the_phone_bottom_bar() {
        // Review SE13, CH8: inside a conversation and a room the mockup has no tab bar
        // (`body.view-detail .side{display:none}`); the app kept it and put the composer above it.
        use compose_rust::protocol::decode_batch;
        use compose_rust::{Host, Recomposer};
        assert!(bottom_bar_shown(false));
        assert!(!bottom_bar_shown(true));
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        crate::app::ui::window_size::set_opened_for_test(None);
        let ui = shared_ui();
        let tab_labels = |detail: bool| {
            ui.detail_open.set(detail);
            let mut host = Host::new(|| Box::new(Recomposer::new(shell)));
            let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
            // 더보기 is the bar's last tab; the closed 더보기 sheet sends no title.
            (count_text(&batch, "더보기"), count_text(&batch, "채널"))
        };
        let (more_list, ch_list) = tab_labels(false);
        let (more_detail, ch_detail) = tab_labels(true);
        ui.detail_open.set(false);
        assert!(more_list > more_detail, "the bar's 더보기 tab goes with the detail view: {more_list} {more_detail}");
        assert!(ch_list > ch_detail, "the bar's 채널 tab goes with the detail view: {ch_list} {ch_detail}");
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l28_shell_composes_settings_sheet_and_every_screen() {
        use compose_rust::protocol::{decode_batch, HostEvent, Mutation, PropertyValue};
        use compose_rust::{EventPayload, Host, PropertyKind, Recomposer};

        let _guard = crate::app::services::test_guard();
        crate::app::ui::window_size::set_opened_for_test(Some((1440.0, 900.0)));
        let mut host = Host::new(|| Box::new(Recomposer::new(shell)));
        let (button, handler) = {
            let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
            // The sheet reads its lists at each opening, so nothing of it is there before (#1549).
            assert!(!has_text(&batch, "화면 테마"));
            batch
                .iter()
                .find_map(|m| match m {
                    Mutation::SetProp { node_id, property: PropertyKind::OnClick, value: PropertyValue::Integer(h) } => batch
                        .iter()
                        .any(|n| matches!(n, Mutation::SetProp { node_id: named, property: PropertyKind::AccessibleName, value: PropertyValue::String(name) } if named == node_id && *name == a11y::SETTINGS))
                        .then_some((*node_id, *h as u64)),
                    _ => None,
                })
                .expect("the sidebar's 설정 button")
        };
        let (bytes, _) = host.dispatch(HostEvent::new(button, handler, EventPayload::Clicked)).expect("press 설정");
        let batch = decode_batch(bytes).expect("decode");
        // The shell mounts SettingsSheet (with theme, keymap and archived toggle) instead of the
        // old "준비 중입니다" placeholder. No device-wide default IDE (FR-W7b: per project).
        assert!(has_text(&batch, "화면 테마"));
        assert!(has_text(&batch, "에디터 단축키"));
        assert!(!has_text(&batch, "기본 IDE"));
        assert!(has_text(&batch, "보관된 세션 표시"));
        crate::app::ui::window_size::set_opened_for_test(None);
    }

    #[Composable]
    fn rail_with_demo_probe() {
        let theme = ember_theme();
        let theme_svg = if theme.scheme == Scheme::Dark { ICON_MOON_SVG } else { ICON_SUN_SVG };
        { use ::compose_rust::ui::Column; Column!({
            Sidebar(true, NavMenu::Sessions, NavCounts::default(), || {}, || {});
            ToolRow(ICON_CPU_SVG, "플랫폼: 기타", true, || {});
            ToolRow(NavMenu::Routines.svg(), "데모 초기화", true, || {});
            ToolRow(theme_svg, "테마: 시스템", false, || {});
        }) };
    }

    #[test]
    fn fr_l10_every_rail_icon_button_carries_its_korean_accessible_label_and_tooltip() {
        // #501: every icon-only button in the rail (the compact logo button, the eight nav items,
        // and the footer tool buttons) and the phone menu icon button must carry a Korean
        // accessible label (`Modifier::label`, `Role::Button`, `click_action`) that matches its
        // visible tooltip (`core.js`).
        use compose_rust::protocol::{decode_batch, Mutation, PropertyValue};
        use compose_rust::{Host, PropertyKind, Recomposer};
        use std::collections::HashMap;

        let _guard = crate::app::services::test_guard();

        let extract_buttons = |content: fn()| {
            let mut host = Host::new(move || Box::new(Recomposer::new(content)));
            let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
            let mut click_nodes = Vec::new();
            let mut mods: HashMap<u32, Vec<String>> = HashMap::new();
            let mut widgets: HashMap<u32, String> = HashMap::new();
            let mut parents: HashMap<u32, u32> = HashMap::new();
            let mut texts: HashMap<u32, String> = HashMap::new();
            let mut names: HashMap<u32, String> = HashMap::new();
            for m in &batch {
                match m {
                    Mutation::Create { node_id, widget } => {
                        widgets.insert(*node_id, format!("{widget:?}"));
                    }
                    Mutation::Insert { parent_id, node_id, .. } => {
                        parents.insert(*node_id, *parent_id);
                    }
                    Mutation::SetProp { node_id, property: PropertyKind::OnClick, .. } => {
                        click_nodes.push(*node_id);
                    }
                    Mutation::SetProp { node_id, property: PropertyKind::Text, value: PropertyValue::String(s) } => {
                        texts.insert(*node_id, s.to_string());
                    }
                    Mutation::SetProp { node_id, property: PropertyKind::AccessibleName, value: PropertyValue::String(s) } => {
                        names.insert(*node_id, s.to_string());
                    }
                    Mutation::SetModifier { node_id, modifier, .. } => {
                        mods.entry(*node_id).or_default().push(format!("{modifier:?}"));
                    }
                    _ => {}
                }
            }
            (click_nodes, mods, widgets, parents, texts, names)
        };

        // 1. The rail (`Sidebar(true, ...)`) on demo data, as the test services are: the mark
        // (opens the dashboard, FR-L39), the fold control, the nav items, the three footer
        // tools, the two demo tools and the account button (FR-L44.2).
        let (rail_clicks, rail_mods, rail_widgets, rail_parents, rail_texts, rail_names) = extract_buttons(rail_probe);
        let expected_standard: Vec<&str> = [a11y::DASH_OPEN, a11y::SIDEBAR_TOGGLE]
            .into_iter()
            .chain(NavMenu::ALL.iter().map(|m| m.label()))
            .chain([a11y::THEME, a11y::SEARCH, a11y::SETTINGS, a11y::PLATFORM, a11y::DEMO_RESET])
            .chain([crate::app::account::DEMO_A11Y])
            .collect();
        assert_eq!(rail_clicks.len(), expected_standard.len(), "standard rail button count");

        for (&node_id, &want_label) in rail_clicks.iter().zip(expected_standard.iter()) {
            let m = rail_mods.get(&node_id).unwrap_or_else(|| panic!("no modifiers on rail button {want_label}"));
            let sem = m
                .iter()
                .find(|s| s.starts_with("Semantics"))
                .unwrap_or_else(|| panic!("rail button {want_label} (node {node_id}) has no Semantics modifier: {m:?}"));
            assert_eq!(
                rail_names.get(&node_id).map(String::as_str),
                Some(want_label),
                "rail button {want_label} missing AccessibleName: {rail_names:?}"
            );
            assert!(
                sem.contains("Button"),
                "rail button {want_label} semantics missing Role::Button: {sem}"
            );
            // Check that a Tooltip child under this button carries the matching Korean tooltip text.
            let has_matching_tooltip = rail_widgets.iter().any(|(&wid, wname)| {
                if wname != "Tooltip" {
                    return false;
                }
                let mut cur = Some(wid);
                let mut under = false;
                while let Some(c) = cur {
                    if c == node_id {
                        under = true;
                        break;
                    }
                    cur = rail_parents.get(&c).copied();
                }
                under && rail_texts.get(&wid).map(String::as_str) == Some(want_label)
            });
            assert!(
                has_matching_tooltip,
                "rail button {want_label} (node {node_id}) has no matching Tooltip({want_label:?})"
            );
        }

        // 2. Demo rail tool buttons ("플랫폼 미리보기 전환", "데모 초기화") also carry their Korean labels and tooltips.
        let (demo_clicks, demo_mods, _, _, _, demo_names) = extract_buttons(rail_with_demo_probe);
        for want_label in [a11y::PLATFORM, a11y::DEMO_RESET] {
            let found = demo_clicks.iter().any(|nid| {
                demo_names.get(nid).map(String::as_str) == Some(want_label)
                    && demo_mods
                        .get(nid)
                        .map(|ms| ms.iter().any(|s| s.starts_with("Semantics") && s.contains("Button")))
                        .unwrap_or(false)
            });
            assert!(found, "demo rail tool button {want_label} carries AccessibleName and Role::Button");
        }

        // 3. PhoneMenu trigger button carries `a11y::MENU` ("메뉴").
        let (pm_clicks, pm_mods, _, _, _, pm_names) = extract_buttons(phone_menu_probe);
        let trigger = pm_clicks.first().expect("phone menu trigger button");
        let trigger_mods = pm_mods.get(trigger).expect("phone menu trigger modifiers");
        assert_eq!(
            pm_names.get(trigger).map(String::as_str),
            Some(a11y::MENU),
            "phone menu trigger carries AccessibleName 메뉴: {pm_names:?}"
        );
        assert!(
            trigger_mods.iter().any(|s| s.starts_with("Semantics") && s.contains("Button")),
            "phone menu trigger carries Role::Button: {trigger_mods:?}"
        );
    }

    // -----------------------------------------------------------------------------------------
    // The editor windows (FR-L31): one composition, one Window node and one Dioxus tree each.
    // -----------------------------------------------------------------------------------------

    /// The main window's screen in these tests: nothing in it.
    fn blank_screen() {}

    /// An editor's Dioxus tree in these tests: one text naming the window it is in.
    fn window_probe() -> dioxus_compose::Element {
        use dioxus_compose::prelude::*;
        let window = crate::app::open_editors::current();
        let project = crate::app::open_editors::editor_in(window).map(|e| e.target.project).unwrap_or_default();
        rsx! { Text { text: "editor {project} in {window}" } }
    }

    /// The desktop root with the test's screen and editor.
    fn windows_root() {
        ShellWindows(blank_screen, window_probe);
    }

    /// The `Window` nodes a batch creates.
    fn created_windows(batch: &[compose_rust::protocol::Mutation<'_>]) -> Vec<u32> {
        use compose_rust::protocol::Mutation;
        batch
            .iter()
            .filter_map(|m| match m {
                Mutation::Create { node_id, widget: compose_rust::schema::WidgetKind::Window } => Some(*node_id),
                _ => None,
            })
            .collect()
    }

    /// The texts a batch sets.
    fn batch_texts(batch: &[compose_rust::protocol::Mutation<'_>]) -> String {
        batch.iter().map(|m| format!("{m:?}")).collect()
    }

    /// Two open editors are two `Window` nodes of the shell's composition, each holding its own
    /// Dioxus tree that knows its window; closing one removes only its window and forgets it
    /// (FR-L31).
    #[test]
    fn fr_l31_two_editors_are_two_windows_with_a_tree_each() {
        use compose_rust::protocol::{decode_batch, Mutation};
        // No renderer is installed: the probe tree is a Text, which the Host never measures.
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let ui = shared_ui();
        let mut host = compose_rust::Host::new(dioxus_compose::composition_runtime(windows_root));
        host.set_window(Window::new().with_windows());
        let first = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        assert_eq!(created_windows(&first).len(), 1, "the shell's window alone at start");

        let a = ui.open_editor_target(crate::app::ui::editor::EditorTarget { project: "alpha".into(), folder: "/a".into(), ..Default::default() });
        let b = ui.open_editor_target(crate::app::ui::editor::EditorTarget { project: "beta".into(), folder: "/b".into(), ..Default::default() });
        let opened = decode_batch(host.render_frame(16_000_000).expect("render")).expect("decode");
        let windows = created_windows(&opened);
        assert_eq!(windows.len(), 2, "one window per editor: {opened:?}");
        let (wa, wb) = (
            crate::app::open_editors::window_of(a).expect("the first editor's window is registered"),
            crate::app::open_editors::window_of(b).expect("the second editor's window is registered"),
        );
        assert_ne!(wa, wb);
        assert!(windows.contains(&wa) && windows.contains(&wb));
        // Each window holds a Dioxus tree of its own, and the tree reads its own window.
        let text = batch_texts(&opened);
        assert!(text.contains(&format!("editor alpha in {wa}")), "{text}");
        assert!(text.contains(&format!("editor beta in {wb}")), "{text}");
        let tree_roots = opened
            .iter()
            .filter(|m| matches!(m, Mutation::Insert { node_id, .. } if (0x2000_0000..0x4000_0000).contains(node_id)))
            .count();
        assert_eq!(tree_roots, 2, "two trees hung in the batch: {opened:?}");

        // Opening the first again opens nothing new.
        ui.open_editor_target(crate::app::ui::editor::EditorTarget { project: "alpha".into(), folder: "/a".into(), ..Default::default() });
        let again = decode_batch(host.render_frame(32_000_000).expect("render")).expect("decode");
        assert!(created_windows(&again).is_empty(), "no second window for the same editor");

        // Closing the first removes its window only.
        ui.close_editor(wa);
        let closed = decode_batch(host.render_frame(48_000_000).expect("render")).expect("decode");
        assert!(closed.iter().any(|m| matches!(m, Mutation::Remove { node_id } if *node_id == wa)), "{closed:?}");
        assert!(!closed.iter().any(|m| matches!(m, Mutation::Remove { node_id } if *node_id == wb)), "{closed:?}");
        assert_eq!(crate::app::open_editors::window_of(a), None, "the closed window is forgotten");
        assert_eq!(crate::app::open_editors::window_of(b), Some(wb));
        ui.close_editor_key(b);
        let _ = host.render_frame(64_000_000).expect("render");
        assert_eq!(crate::app::open_editors::window_of(b), None);
        compose_rust::window::reset_window_size();
    }

    thread_local! {
        /// The windows whose page was asked to draw again.
        static DRAWN: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// An editor's tree that notes when its window is asked to draw again.
    fn drawing_probe() -> dioxus_compose::Element {
        use dioxus_compose::prelude::*;
        let window = crate::app::open_editors::current();
        use_hook(|| crate::app::open_editors::on_window_change(move || DRAWN.with_borrow_mut(|d| d.push(window))));
        rsx! { Text { text: "editor" } }
    }

    /// A change of the theme draws the page of every open editor window again, wherever it was made,
    /// and so does a change of the system's appearance while the theme is 시스템 (#1585).
    #[test]
    fn nfr_l3_a_theme_change_reaches_every_open_editor_window() {
        use compose_rust::protocol::HostEvent;
        use compose_rust::{EventPayload, SystemColorScheme};
        fn root() {
            ShellWindows(blank_screen, drawing_probe);
        }
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        compose_rust::theme::reset_system_color_scheme();
        let ui = shared_ui();
        let before = ui.theme_pref.get_untracked();
        ui.theme_pref.set(ThemePref::Light);
        let mut host = compose_rust::Host::new(dioxus_compose::composition_runtime(root));
        host.set_window(Window::new().with_windows());
        host.rebuild().expect("rebuild");
        let keys = ["alpha", "beta"].map(|project| {
            ui.open_editor_target(crate::app::ui::editor::EditorTarget { project: project.into(), folder: format!("/{project}"), ..Default::default() })
        });
        host.render_frame(16_000_000).expect("render");
        let mut all = keys.map(|key| crate::app::open_editors::window_of(key).expect("the window is registered")).to_vec();
        all.sort_unstable();
        let mut at = 16_000_000;
        let mut drawn = |host: &mut compose_rust::Host| {
            at += 16_000_000;
            host.render_frame(at).expect("render");
            let mut drawn = DRAWN.with_borrow_mut(std::mem::take);
            drawn.sort_unstable();
            drawn
        };
        let report = |host: &mut compose_rust::Host, scheme| {
            host.dispatch(HostEvent::new(0, 0, EventPayload::ColorSchemeChanged(scheme))).expect("report");
        };
        drawn(&mut host);
        assert!(drawn(&mut host).is_empty(), "nothing changed");
        for theme in [ThemePref::Dark, ThemePref::Light, ThemePref::System] {
            ui.set_theme_pref(theme);
            assert_eq!(drawn(&mut host), all, "{theme:?}");
        }
        report(&mut host, SystemColorScheme::Dark);
        assert_eq!(drawn(&mut host), all, "the system turned dark");
        ui.set_theme_pref(ThemePref::Light);
        drawn(&mut host);
        report(&mut host, SystemColorScheme::Light);
        assert!(drawn(&mut host).is_empty(), "a chosen theme does not follow the system");
        for key in keys {
            ui.close_editor_key(key);
        }
        host.render_frame(at + 16_000_000).expect("render");
        ui.set_theme_pref(before);
        compose_rust::theme::reset_system_color_scheme();
        compose_rust::window::reset_window_size();
    }

    /// Changing the theme while the app runs tells the toolkit too, both ways and once, with the
    /// app's palette kept (#1541).
    #[test]
    fn nfr_l3_the_toolkit_theme_follows_a_switch_while_running() {
        use compose_rust::protocol::{decode_batch, Mutation};
        use compose_rust::schema::ColorScheme;
        let _guard = crate::app::services::test_guard();
        let ui = shared_ui();
        let before = ui.theme_pref.get_untracked();
        ui.theme_pref.set(ThemePref::Light);
        let mut host = compose_rust::Host::with_theme(
            || Box::new(compose_rust::Recomposer::new(FollowTheme)),
            crate::app::ui::fonts::app_theme(ColorScheme::Light),
        );
        host.rebuild().expect("rebuild");
        let mut at = 0;
        let mut sent = |host: &mut compose_rust::Host| -> Vec<(ColorScheme, bool)> {
            at += 16_000_000;
            decode_batch(host.render_frame(at).expect("render"))
                .expect("decode")
                .iter()
                .filter_map(|m| match m {
                    Mutation::SetTheme(theme) => Some((theme.color_scheme, theme.palette.is_some())),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(sent(&mut host), [], "nothing to say at the theme it started with");
        for (pref, scheme) in [
            (ThemePref::Dark, ColorScheme::Dark),
            (ThemePref::Light, ColorScheme::Light),
            (ThemePref::System, ColorScheme::FollowSystem),
        ] {
            ui.theme_pref.set(pref);
            assert_eq!(sent(&mut host), [(scheme, true)], "{pref:?}");
            assert_eq!(sent(&mut host), [], "{pref:?}: said once");
        }
        ui.theme_pref.set(before);
    }

    /// Closing the shell's window while an editor is open closes the shell's window only: the
    /// editor's window stays, as it did when each editor was a process of its own. The process
    /// then ends with whichever window closes last (`LastWindowClosed::Exit`, which runs the
    /// FR-L31.1 shutdown; `fr_l31_1_closing_an_editor_keeps_the_app_and_the_last_window_runs_shutdown`).
    #[test]
    fn fr_l31_1_closing_the_shell_window_keeps_open_editors() {
        use compose_rust::protocol::{decode_batch, HostEvent, Mutation, PropertyValue};
        use compose_rust::schema::{EventPayload, PropertyKind};
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let ui = shared_ui();
        let mut host = compose_rust::Host::new(dioxus_compose::composition_runtime(windows_root));
        host.set_window(Window::new().with_windows());
        let first = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let shell = created_windows(&first)[0];
        let close_shell = first
            .iter()
            .find_map(|m| match m {
                Mutation::SetProp { node_id, property: PropertyKind::OnWindowCloseRequested, value: PropertyValue::Integer(h) }
                    if *node_id == shell => Some(*h as u64),
                _ => None,
            })
            .expect("the shell's window takes close requests");

        let a = ui.open_editor_target(crate::app::ui::editor::EditorTarget { project: "alpha".into(), folder: "/a".into(), ..Default::default() });
        let _ = host.render_frame(16_000_000).expect("render");
        let editor = crate::app::open_editors::window_of(a).expect("the editor's window is registered");

        // The close request's own batch carries the recomposition; a frame after it has the rest.
        let (batch, _) = host.dispatch(HostEvent::new(shell, close_shell, EventPayload::WindowCloseRequested)).expect("close request");
        let mut closed: Vec<String> = decode_batch(batch).expect("decode").iter().map(|m| format!("{m:?}")).collect();
        closed.extend(decode_batch(host.render_frame(32_000_000).expect("render")).expect("decode").iter().map(|m| format!("{m:?}")));
        let removed = |id: u32| closed.iter().any(|m| *m == format!("{:?}", Mutation::Remove { node_id: id }));
        assert!(removed(shell), "the shell's window did not close: {closed:?}");
        assert!(!removed(editor), "the editor closed with the shell: {closed:?}");
        assert_eq!(crate::app::open_editors::window_of(a), Some(editor), "the editor is still open");
        assert_eq!(ui.editors.get_untracked().len(), 1);

        ui.close_editor_key(a);
        let _ = host.render_frame(48_000_000).expect("render");
        assert_eq!(crate::app::open_editors::window_of(a), None);
        compose_rust::window::reset_window_size();
    }
}
