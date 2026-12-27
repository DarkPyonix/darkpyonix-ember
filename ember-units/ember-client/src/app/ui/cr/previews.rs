//! Screen previews (FR-L37, #222): one `#[Preview]` per row of the screen table
//! (`.github/scripts/preview/screens.tsv`), at the four capture sizes in light and dark.
//!
//! A preview opens its screen as the side-by-side capture does: demo data, the row's route and
//! review hooks, the theme of the preview's scheme. It holds the clock at the preview context's
//! fixed timestamp, so a screen's relative times ("5분", a day divider, a usage week) are the
//! same on every run. The hooks and the clock are set for the composing thread only.
//!
//! The rows on the `editor` route have no preview: they open the editor, a window of its own that
//! holds a Dioxus tree, and a preview draws one compose-rust function. The side-by-side capture
//! covers them.
//!
//! The module exists in the crate's unit tests only, which is what `compose-rust-preview` builds.
//! The test below fails when a row of the table has no preview, or a preview opens a route or
//! hooks other than its row's.

use compose_rust::{ColorScheme, Preview, PreviewContext};

use std::cell::Cell;

use crate::app::ui::coexist::shared_ui;
use crate::app::ui::shell::NavMenu;
use crate::app::ui::theme::ThemePref;
use crate::app::ui::Route;

/// One screen row and the preview that opens it.
pub struct ScreenPreview {
    /// The row's name, the first column of the table.
    pub name: &'static str,
    /// `EMBER_CR_ROUTE`, the second column.
    pub route: &'static str,
    /// The row's other review hooks, the third column.
    pub hooks: &'static [(&'static str, &'static str)],
    /// The `#[Preview]` function.
    pub render: fn(&PreviewContext),
}

/// The route whose rows are an editor window, not a screen of the shell.
const EDITOR_ROUTE: &str = "editor";

/// Every screen preview, in the table's order.
pub const SCREENS: &[ScreenPreview] = &[
    ScreenPreview { name: "home", route: "home", hooks: &[], render: home },
    ScreenPreview { name: "home-dash", route: "home", hooks: &[("EMBER_CR_DASH", "open")], render: home_dash },
    ScreenPreview { name: "home-pull", route: "home", hooks: &[("EMBER_CR_DASH", "pull")], render: home_pull },
    ScreenPreview { name: "account-setup", route: "home", hooks: &[("EMBER_CR_ACCOUNT_SHEET", "1")], render: account_setup },
    ScreenPreview { name: "project-list", route: "project", hooks: &[], render: project_list },
    ScreenPreview { name: "project-detail", route: "project-detail", hooks: &[], render: project_detail },
    ScreenPreview { name: "project-sheet-new", route: "project", hooks: &[("EMBER_CR_PROJECT_SHEET", "new")], render: project_sheet_new },
    ScreenPreview { name: "project-sheet-settings", route: "project", hooks: &[("EMBER_CR_PROJECT_SHEET", "settings")], render: project_sheet_settings },
    ScreenPreview { name: "sessions-multi", route: "session", hooks: &[("EMBER_CR_SESSION_VIEW", "multi")], render: sessions_multi },
    ScreenPreview { name: "sessions-single", route: "session", hooks: &[("EMBER_CR_SESSION_VIEW", "single")], render: sessions_single },
    ScreenPreview { name: "sessions-status", route: "session", hooks: &[("EMBER_CR_SESSION_VIEW", "status")], render: sessions_status },
    ScreenPreview { name: "conversation-single", route: "conversation", hooks: &[("EMBER_CR_SESSION_VIEW", "single")], render: conversation_single },
    ScreenPreview { name: "channels-list", route: "channels", hooks: &[], render: channels_list },
    ScreenPreview { name: "channels-room", route: "channels", hooks: &[("EMBER_CR_ROOM", "0")], render: channels_room },
    ScreenPreview { name: "vcs-changes", route: "vcs", hooks: &[("EMBER_CR_VCS_SECTION", "changes")], render: vcs_changes },
    ScreenPreview { name: "vcs-history", route: "vcs", hooks: &[("EMBER_CR_VCS_SECTION", "history")], render: vcs_history },
    ScreenPreview { name: "vcs-branches", route: "vcs", hooks: &[("EMBER_CR_VCS_SECTION", "branches")], render: vcs_branches },
    ScreenPreview { name: "vcs-prs", route: "vcs", hooks: &[("EMBER_CR_VCS_SECTION", "prs")], render: vcs_prs },
    ScreenPreview { name: "vcs-stash", route: "vcs", hooks: &[("EMBER_CR_VCS_SECTION", "stash")], render: vcs_stash },
    ScreenPreview { name: "vcs-conflict", route: "vcs", hooks: &[("EMBER_CR_VCS_SECTION", "conflict")], render: vcs_conflict },
    ScreenPreview { name: "vcs-team", route: "vcs", hooks: &[("EMBER_CR_VCS_SECTION", "team")], render: vcs_team },
    ScreenPreview { name: "vcs-pr-detail", route: "vcs", hooks: &[("EMBER_CR_VCS_SECTION", "prs"), ("EMBER_CR_VCS_PR", "412")], render: vcs_pr_detail },
    ScreenPreview { name: "agents-harness", route: "agents", hooks: &[("EMBER_CR_AGENTS_SECTION", "harness")], render: agents_harness },
    ScreenPreview { name: "agents-models", route: "agents", hooks: &[("EMBER_CR_AGENTS_SECTION", "models")], render: agents_models },
    ScreenPreview { name: "agents-profiles", route: "agents", hooks: &[("EMBER_CR_AGENTS_SECTION", "profiles")], render: agents_profiles },
    ScreenPreview { name: "agents-network", route: "agents", hooks: &[("EMBER_CR_AGENTS_SECTION", "network")], render: agents_network },
    ScreenPreview { name: "agents-usage", route: "agents", hooks: &[("EMBER_CR_AGENTS_SECTION", "usage")], render: agents_usage },
    ScreenPreview { name: "files", route: "files", hooks: &[], render: files },
    ScreenPreview { name: "files-share", route: "files", hooks: &[("EMBER_CR_FILES_SHEET", "share")], render: files_share },
    ScreenPreview { name: "routines", route: "routines", hooks: &[], render: routines },
    ScreenPreview { name: "routines-detail", route: "routines", hooks: &[("EMBER_CR_ROUTINE", "0")], render: routines_detail },
    ScreenPreview { name: "monitor", route: "monitor", hooks: &[], render: monitor },
    ScreenPreview { name: "characters", route: "characters", hooks: &[], render: characters },
    ScreenPreview { name: "search", route: "search", hooks: &[], render: search },
    ScreenPreview { name: "new-session", route: "new-session", hooks: &[], render: new_session },
    ScreenPreview { name: "tools", route: "tools", hooks: &[], render: tools },
    ScreenPreview { name: "tools-access", route: "tools", hooks: &[("EMBER_CR_TOOLS_SHEET", "cli:gh")], render: tools_access },
];

/// A screen's name, whether it is dark, the size it is drawn at, and the root that draws it.
type Prepared = (&'static str, bool, (u32, u32), fn());

thread_local! {
    /// The screen, scheme and size this thread's shared UI was last moved to, and the root that
    /// draws it, so a recomposition of the same preview does not move it again. The export draws
    /// a preview's sizes one after the other on one thread, and each starts as a fresh launch.
    static PREPARED: Cell<Option<Prepared>> = const { Cell::new(None) };
}

/// Opens the screen row `name` for `ctx` and composes it.
fn show(name: &'static str, ctx: &PreviewContext) {
    let Some(screen) = SCREENS.iter().find(|s| s.name == name) else {
        panic!("{name} is not a row of the screen table");
    };
    let dark = ctx.scheme() == ColorScheme::Dark;
    crate::app::clock::pin(Some(ctx.now_unix_ms()));
    // The preview tool composes in the design system's own theme. The app launches in its own, with
    // its fonts and colours (`shell::launch_parts`), so the picture is drawn in that one.
    let theme = crate::app::ui::fonts::app_theme(ctx.scheme());
    if compose_rust::theme::current_theme() != theme {
        compose_rust::theme::set_theme(theme);
    }
    let size = (ctx.width_dp(), ctx.height_dp());
    let root = match PREPARED.with(Cell::get) {
        Some((n, d, s, root)) if n == name && d == dark && s == size => root,
        _ => {
            let root = prepare(screen, ctx, dark);
            PREPARED.with(|p| p.set(Some((name, dark, size, root))));
            root
        }
    };
    root();
}

/// Moves the shared UI to `screen` as a fresh launch with the row's hooks would find it, and
/// returns the root that draws it.
fn prepare(screen: &ScreenPreview, ctx: &PreviewContext, dark: bool) -> fn() {
    let size = format!("{}x{}", ctx.width_dp(), ctx.height_dp());
    let theme = if dark { "dark" } else { "light" };
    let mut hooks: Vec<(&str, &str)> = vec![
        ("EMBER_CR_ROUTE", screen.route),
        ("EMBER_CR_SHELL", theme),
        ("EMBER_CR_SIZE", size.as_str()),
    ];
    hooks.extend_from_slice(screen.hooks);
    crate::app::capture::set(Some(&hooks));
    seed();
    let ui = shared_ui();
    ui.account_open.set(crate::app::capture::is("EMBER_CR_ACCOUNT_SHEET", "1"));
    ui.dash.set(crate::app::ui::dash_pull::initial_from_env());
    ui.theme_pref.set(if dark { ThemePref::Dark } else { ThemePref::Light });
    crate::app::ui::cr::shell::open_route(Some(screen.route))
}

/// Puts the demo data back to its start at the clock's time, and the shared UI to a fresh launch.
fn seed() {
    let s = crate::app::services::test_services();
    if let Some(demo) = &s.demo {
        demo.reset(&s.client, crate::app::clock::now_ms());
    }
    let ui = shared_ui();
    ui.new_session.set(None);
    ui.notice.set(None);
    ui.characters.set(None);
    ui.detail_open.set(false);
    ui.selected_project.set(None);
    ui.project_full.set(None);
    ui.account_open.set(false);
    ui.dash.set(Default::default());
    ui.theme_pref.set(ThemePref::System);
    ui.go(Route::Projects);
    ui.set_menu(NavMenu::Home);
}

/// Lets this thread's clock run and its hooks fall back to the environment again, and forgets
/// the screen it was moved to.
pub fn reset() {
    crate::app::clock::pin(None);
    crate::app::capture::set(None);
    PREPARED.with(|p| p.set(None));
    seed();
}

#[Preview(name = "home", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn home(ctx: &PreviewContext) {
    show("home", ctx);
}

#[Preview(name = "home-dash", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn home_dash(ctx: &PreviewContext) {
    show("home-dash", ctx);
}

#[Preview(name = "home-pull", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn home_pull(ctx: &PreviewContext) {
    show("home-pull", ctx);
}

#[Preview(name = "account-setup", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn account_setup(ctx: &PreviewContext) {
    show("account-setup", ctx);
}

#[Preview(name = "project-list", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn project_list(ctx: &PreviewContext) {
    show("project-list", ctx);
}

#[Preview(name = "project-detail", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn project_detail(ctx: &PreviewContext) {
    show("project-detail", ctx);
}

#[Preview(name = "project-sheet-new", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn project_sheet_new(ctx: &PreviewContext) {
    show("project-sheet-new", ctx);
}

#[Preview(name = "project-sheet-settings", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn project_sheet_settings(ctx: &PreviewContext) {
    show("project-sheet-settings", ctx);
}

#[Preview(name = "sessions-multi", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn sessions_multi(ctx: &PreviewContext) {
    show("sessions-multi", ctx);
}

#[Preview(name = "sessions-single", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn sessions_single(ctx: &PreviewContext) {
    show("sessions-single", ctx);
}

#[Preview(name = "sessions-status", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn sessions_status(ctx: &PreviewContext) {
    show("sessions-status", ctx);
}

#[Preview(name = "conversation-single", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn conversation_single(ctx: &PreviewContext) {
    show("conversation-single", ctx);
}

#[Preview(name = "channels-list", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn channels_list(ctx: &PreviewContext) {
    show("channels-list", ctx);
}

#[Preview(name = "channels-room", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn channels_room(ctx: &PreviewContext) {
    show("channels-room", ctx);
}

#[Preview(name = "vcs-changes", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn vcs_changes(ctx: &PreviewContext) {
    show("vcs-changes", ctx);
}

#[Preview(name = "vcs-history", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn vcs_history(ctx: &PreviewContext) {
    show("vcs-history", ctx);
}

#[Preview(name = "vcs-branches", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn vcs_branches(ctx: &PreviewContext) {
    show("vcs-branches", ctx);
}

#[Preview(name = "vcs-prs", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn vcs_prs(ctx: &PreviewContext) {
    show("vcs-prs", ctx);
}

#[Preview(name = "vcs-stash", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn vcs_stash(ctx: &PreviewContext) {
    show("vcs-stash", ctx);
}

#[Preview(name = "vcs-conflict", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn vcs_conflict(ctx: &PreviewContext) {
    show("vcs-conflict", ctx);
}

#[Preview(name = "vcs-team", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn vcs_team(ctx: &PreviewContext) {
    show("vcs-team", ctx);
}

#[Preview(name = "vcs-pr-detail", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn vcs_pr_detail(ctx: &PreviewContext) {
    show("vcs-pr-detail", ctx);
}

#[Preview(name = "agents-harness", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn agents_harness(ctx: &PreviewContext) {
    show("agents-harness", ctx);
}

#[Preview(name = "agents-models", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn agents_models(ctx: &PreviewContext) {
    show("agents-models", ctx);
}

#[Preview(name = "agents-profiles", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn agents_profiles(ctx: &PreviewContext) {
    show("agents-profiles", ctx);
}

#[Preview(name = "agents-network", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn agents_network(ctx: &PreviewContext) {
    show("agents-network", ctx);
}

#[Preview(name = "agents-usage", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn agents_usage(ctx: &PreviewContext) {
    show("agents-usage", ctx);
}

#[Preview(name = "files", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn files(ctx: &PreviewContext) {
    show("files", ctx);
}

#[Preview(name = "files-share", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn files_share(ctx: &PreviewContext) {
    show("files-share", ctx);
}

#[Preview(name = "routines", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn routines(ctx: &PreviewContext) {
    show("routines", ctx);
}

#[Preview(name = "routines-detail", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn routines_detail(ctx: &PreviewContext) {
    show("routines-detail", ctx);
}

#[Preview(name = "monitor", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn monitor(ctx: &PreviewContext) {
    show("monitor", ctx);
}

#[Preview(name = "characters", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn characters(ctx: &PreviewContext) {
    show("characters", ctx);
}

#[Preview(name = "search", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn search(ctx: &PreviewContext) {
    show("search", ctx);
}

#[Preview(name = "new-session", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn new_session(ctx: &PreviewContext) {
    show("new-session", ctx);
}

#[Preview(name = "tools", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn tools(ctx: &PreviewContext) {
    show("tools", ctx);
}

#[Preview(name = "tools-access", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn tools_access(ctx: &PreviewContext) {
    show("tools-access", ctx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use compose_rust::preview::{platform_default_system, render_to_batch};
    use compose_rust::protocol::{decode_batch, Mutation, PropertyValue};
    use compose_rust::PreviewSize;

    /// One row of the screen table: name, route, hooks.
    type Row = (String, String, Vec<(String, String)>);

    /// The rows of the screen table.
    fn table() -> Vec<Row> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/scripts/preview/screens.tsv");
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        text.lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .map(|l| {
                let cols: Vec<&str> = l.split('\t').collect();
                assert!(cols.len() >= 3, "a screen row has name, route and hooks: {l}");
                let hooks = if cols[2] == "-" {
                    Vec::new()
                } else {
                    cols[2]
                        .split(' ')
                        .map(|kv| {
                            let (k, v) = kv.split_once('=').unwrap_or_else(|| panic!("a hook is NAME=value: {kv}"));
                            (k.to_string(), v.to_string())
                        })
                        .collect()
                };
                (cols[0].to_string(), cols[1].to_string(), hooks)
            })
            .collect()
    }

    #[test]
    fn fr_l37_every_screen_row_has_a_preview() {
        let rows = table();
        assert!(!rows.is_empty(), "the screen table has rows");
        let source = include_str!("previews.rs");
        assert!(rows.iter().any(|(_, r, _)| r == EDITOR_ROUTE), "the editor rows are captured, not previewed");
        for (name, route, hooks) in rows.iter().filter(|(_, r, _)| r != EDITOR_ROUTE) {
            let Some(p) = SCREENS.iter().find(|s| s.name == name) else {
                panic!("the screen {name} has no preview: add a #[Preview] for it to SCREENS");
            };
            assert_eq!(p.route, route, "{name}: the preview opens another route than its row");
            let mine: Vec<(String, String)> = p.hooks.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            assert_eq!(&mine, hooks, "{name}: the preview sets other hooks than its row");
            // The entry is a #[Preview] function, so the preview tool lists it.
            let ident = name.replace('-', "_");
            let decl = format!("fixture = \"demo\")]\npub fn {ident}(ctx: &PreviewContext) {{\n    show(\"{name}\", ctx);");
            assert!(source.contains(&decl), "{name}: no #[Preview] function {ident} that shows it");
        }
        for p in SCREENS {
            assert!(rows.iter().any(|(n, _, _)| n == p.name), "the preview {} has no row in the screen table", p.name);
        }
    }

    fn texts(bytes: &[u8]) -> Vec<String> {
        decode_batch(bytes)
            .expect("decode")
            .iter()
            .filter_map(|m| match m {
                Mutation::SetProp { value: PropertyValue::String(t), .. } => Some(t.to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn fr_l37_every_preview_composes_its_screen_at_a_fixed_time() {
        let _guard = crate::app::services::test_guard();
        let system = platform_default_system();
        for (size, scheme) in [(PreviewSize::Desktop, ColorScheme::Light), (PreviewSize::Phone, ColorScheme::Dark)] {
            for p in SCREENS {
                reset();
                let ctx = PreviewContext::new(size, scheme, system, 1.0, Some("demo"));
                let now = ctx.now_unix_ms();
                let bytes = render_to_batch(ctx, p.render).unwrap_or_else(|e| panic!("{}: {e}", p.name));
                assert!(!texts(&bytes).is_empty(), "{}: the preview drew no text", p.name);
                // The clock stays at the context's time and the hooks at the row's until reset.
                assert_eq!(crate::app::clock::now_ms(), now, "{}", p.name);
                assert_eq!(crate::app::capture::env("EMBER_CR_ROUTE").as_deref(), Some(p.route), "{}", p.name);
                for (k, v) in p.hooks {
                    assert_eq!(crate::app::capture::env(k).as_deref(), Some(*v), "{}: {k}", p.name);
                }
            }
        }
        reset();
        assert!(crate::app::clock::now_ms() > PreviewContext::new(PreviewSize::Desktop, ColorScheme::Light, system, 1.0, None).now_unix_ms());
    }

    #[test]
    fn fr_l37_a_preview_draws_the_same_batch_twice() {
        let _guard = crate::app::services::test_guard();
        let system = platform_default_system();
        let draw = || {
            reset();
            let ctx = PreviewContext::new(PreviewSize::Desktop, ColorScheme::Light, system, 1.0, Some("demo"));
            render_to_batch(ctx, home).expect("home preview")
        };
        assert_eq!(texts(&draw()), texts(&draw()));
        reset();
    }

    #[test]
    fn fr_l37_a_preview_is_drawn_in_the_apps_own_theme() {
        let _guard = crate::app::services::test_guard();
        for scheme in [ColorScheme::Light, ColorScheme::Dark] {
            reset();
            let ctx = PreviewContext::new(PreviewSize::Desktop, scheme, platform_default_system(), 1.0, Some("demo"));
            let bytes = render_to_batch(ctx, home).expect("home preview");
            let last = decode_batch(&bytes)
                .expect("decode")
                .into_iter()
                .filter_map(|m| match m {
                    Mutation::SetTheme(theme) => Some(theme),
                    _ => None,
                })
                .last()
                .expect("the batch sets a theme");
            let app = crate::app::ui::fonts::app_theme(scheme);
            assert_eq!(last.color_scheme, scheme);
            assert_eq!(last.design_system, app.design_system);
            assert_eq!(last.palette, app.palette, "the app's colours");
            assert_eq!(last.fonts, app.fonts, "the app's fonts");
        }
        reset();
    }

    #[test]
    fn fr_l37_each_size_of_a_preview_starts_as_a_fresh_launch() {
        let _guard = crate::app::services::test_guard();
        reset();
        let draw = |size| {
            let ctx = PreviewContext::new(size, ColorScheme::Light, platform_default_system(), 1.0, Some("demo"));
            render_to_batch(ctx, home).expect("home preview");
        };
        draw(PreviewSize::Desktop);
        assert_eq!(crate::app::capture::env("EMBER_CR_SIZE").as_deref(), Some("1440x900"));
        // What an earlier picture left open is not in the next size's.
        shared_ui().account_open.set(true);
        draw(PreviewSize::Phone);
        assert_eq!(crate::app::capture::env("EMBER_CR_SIZE").as_deref(), Some("390x844"));
        assert!(!shared_ui().account_open.get_untracked());
        reset();
    }

    /// The previews, the pinned clock and the set hooks are built for unit tests only, so the
    /// shipping app cannot reach them.
    #[test]
    fn fr_l37_preview_code_is_not_in_the_shipping_app() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app");
        for (file, item) in [
            ("ui/cr/mod.rs", "pub mod previews;"),
            ("clock.rs", "pub fn pin("),
            ("capture.rs", "pub fn set("),
        ] {
            let text = std::fs::read_to_string(src.join(file)).unwrap_or_else(|e| panic!("{file}: {e}"));
            assert!(text.contains(&format!("#[cfg(test)]\n{item}")), "{file}: {item} is not behind #[cfg(test)]");
        }
    }
}
