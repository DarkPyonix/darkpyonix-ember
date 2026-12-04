//! Screen previews (FR-L37, #222): one `#[Preview]` per row of the screen table
//! (`.github/scripts/preview/screens.tsv`), at the four capture sizes in light and dark.
//!
//! A preview opens its screen as the side-by-side capture does: the test and preview fixtures, the row's
//! route and review hooks, the theme of the preview's scheme. It holds the clock at the preview
//! context's fixed timestamp, so a screen's relative times ("5분", a day divider, a usage week)
//! are the same on every run. The hooks and the clock are set for the composing thread only.
//!
//! `compose-rust-preview list -p ember-client` lists them; the test below fails when a row of the
//! table has no preview, or a preview opens a route or hooks other than its row's.

use compose_rust::{ColorScheme, Preview, PreviewContext};

use std::cell::Cell;

use crate::app::ui::coexist::shared_ui;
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

/// Every screen preview, in the table's order.
pub const SCREENS: &[ScreenPreview] = &[
    ScreenPreview { name: "home", route: "home", hooks: &[], render: home },
    ScreenPreview { name: "project-list", route: "project", hooks: &[], render: project_list },
    ScreenPreview { name: "project-detail", route: "project-detail", hooks: &[], render: project_detail },
    ScreenPreview { name: "project-sheet-new", route: "project", hooks: &[("EMBER_CR_PROJECT_SHEET", "new")], render: project_sheet_new },
    ScreenPreview { name: "project-sheet-settings", route: "project", hooks: &[("EMBER_CR_PROJECT_SHEET", "settings")], render: project_sheet_settings },
    ScreenPreview { name: "sessions-multi", route: "session", hooks: &[("EMBER_CR_SESSION_VIEW", "multi")], render: sessions_multi },
    ScreenPreview { name: "sessions-single", route: "session", hooks: &[("EMBER_CR_SESSION_VIEW", "single")], render: sessions_single },
    ScreenPreview { name: "sessions-status", route: "session", hooks: &[("EMBER_CR_SESSION_VIEW", "status")], render: sessions_status },
    ScreenPreview { name: "conversation-single", route: "conversation", hooks: &[("EMBER_CR_SESSION_VIEW", "single"), ("EMBER_CR_SESSION", "demo-s1")], render: conversation_single },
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

thread_local! {
    /// The screen and scheme this thread's shared UI was last moved to, and the root that
    /// draws it, so a recomposition of the same preview does not move it again.
    static PREPARED: Cell<Option<(&'static str, bool, fn())>> = const { Cell::new(None) };
}

/// The data directory of the previews' fixture services, inside this repository.
fn preview_data_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/preview-data")
}

/// Opens the screen row `name` for `ctx` and composes it.
fn show(name: &'static str, ctx: &PreviewContext) {
    let Some(screen) = SCREENS.iter().find(|s| s.name == name) else {
        panic!("{name} is not a row of the screen table");
    };
    let dark = ctx.scheme() == ColorScheme::Dark;
    crate::app::clock::pin(Some(ctx.now_unix_ms()));
    let root = match PREPARED.with(Cell::get) {
        Some((n, d, root)) if n == name && d == dark => root,
        _ => {
            let root = prepare(screen, ctx, dark);
            PREPARED.with(|p| p.set(Some((name, dark, root))));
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
    crate::app::ui::review::set(Some(&hooks));
    crate::app::services::fixture_services(preview_data_dir()).reset_fixtures();
    let ui = shared_ui();
    ui.new_session.set(None);
    ui.notice.set(None);
    ui.characters.set(None);
    ui.detail_open.set(false);
    ui.selected_project.set(None);
    ui.go(Route::Projects);
    ui.theme_pref.set(if dark { ThemePref::Dark } else { ThemePref::Light });
    crate::app::ui::cr::shell::open_route(Some(screen.route))
}

/// Lets this thread's clock run and its hooks fall back to the environment again, and forgets
/// the screen it was moved to.
pub fn reset() {
    crate::app::clock::pin(None);
    crate::app::ui::review::set(None);
    PREPARED.with(|p| p.set(None));
}

#[Preview(name = "home", sizes = [Desktop, "1024x800", "768x900", Phone], schemes = [Light, Dark], fixture = "demo")]
pub fn home(ctx: &PreviewContext) {
    show("home", ctx);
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

    /// The rows of the screen table: name, route, hooks.
    fn table() -> Vec<(String, String, Vec<(String, String)>)> {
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
        for (name, route, hooks) in &rows {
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
                assert_eq!(crate::app::ui::review::var("EMBER_CR_ROUTE").as_deref(), Ok(p.route), "{}", p.name);
                for (k, v) in p.hooks {
                    assert_eq!(crate::app::ui::review::var(k).as_deref(), Ok(*v), "{}: {k}", p.name);
                }
            }
        }
        reset();
        assert!(crate::app::clock::now_ms() > PreviewContext::new(PreviewSize::Desktop, ColorScheme::Light, system, 1.0, None).now_unix_ms());
        compose_rust::window::reset_window_size();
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
        compose_rust::window::reset_window_size();
    }

    /// The previews' fixture services and fixtures, pinned clock and hooks are built only for tests and the
    /// preview build, so the shipping app cannot reach them: each item carries the gate, and no
    /// other source file names them.
    #[test]
    fn fr_l37_preview_code_is_not_in_the_shipping_app() {
        const GATE: &str = "#[cfg(any(test, compose_rust_preview))]";
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let read = |rel: &str| std::fs::read_to_string(src.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"));
        for (file, item) in [
            ("app/services.rs", "pub fn fixture_services("),
            ("app/services.rs", "impl Services {\n    /// Puts the client's state"),
            ("app/mod.rs", "pub mod demo;"),
            ("app/ui/cr/mod.rs", "pub mod previews;"),
            ("app/clock.rs", "pub fn pin("),
            ("app/ui/review.rs", "pub fn set("),
        ] {
            let text = read(file);
            let at = text.find(item).unwrap_or_else(|| panic!("{file}: {item} not found"));
            let before: Vec<&str> = text[..at].lines().rev().take_while(|l| l.trim_start().starts_with("///") || l.trim_start().starts_with("#[")).collect();
            assert!(before.iter().any(|l| l.trim() == GATE), "{file}: {item} is not behind {GATE}");
        }
        // Outside these files and test modules, nothing calls them.
        let mut stack = vec![src.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().is_none_or(|x| x != "rs") {
                    continue;
                }
                let rel = path.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
                if ["app/services.rs", "app/clock.rs", "app/ui/review.rs", "app/ui/cr/previews.rs"].contains(&rel.as_str()) {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                let shipping = text.split("#[cfg(test)]").next().unwrap_or_default();
                for name in ["fixture_services(", "clock::pin(", "review::set(", "previews::"] {
                    assert!(!shipping.contains(name), "{rel} reaches preview-only {name} outside tests");
                }
            }
        }
    }
}
