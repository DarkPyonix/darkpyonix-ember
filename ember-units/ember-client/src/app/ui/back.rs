//! The app's back (FR-L36): what the system back gesture or button does.
//!
//! The order is the same on every screen size: an open sheet or overlay held in the shared
//! state closes first, then a detail view returns to its list, then any menu returns to 홈, then
//! the open dashboard closes, and on 홈 with nothing open the press is not handled, so the system
//! leaves the app.
//!
//! The press arrives as the toolkit's `BackRequested` (compose-rust#302: Android back, Escape,
//! mouse button 4, the iOS edge swipe) on the shell's root ([`on_back_requested`]). An open
//! toolkit `Sheet` or `Dialog`, or the phone's tool menu, hears it before the root, so every sheet closes first, the ones a
//! screen keeps in its own composable state (settings, project settings) included.

use compose_rust::BackRequested;

use crate::app::ui::coexist::SharedUi;
use crate::app::ui::shell::{screen_for, NavMenu, Screen};

/// What one back press does. Pure, so the order is tested without a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackStep {
    /// Close the 새 세션 sheet.
    CloseNewSession,
    /// Close the team character screen (it replaces the content with its own back button).
    CloseCharacters,
    /// A phone screen shows a detail view (an open room, a routine): show its list again.
    CloseDetail,
    /// The 프로젝트 screen shows a project's full view: show the project list again.
    CloseProject,
    /// Any menu other than 홈, an open conversation included: go to 홈.
    Home,
    /// 홈 with the dashboard open over it (FR-L39): close the dashboard.
    CloseDashboard,
    /// 홈 with nothing open: not handled, the system leaves the app.
    Leave,
}

/// The step for the current state.
pub fn back_step(
    new_session_open: bool,
    characters_open: bool,
    detail_open: bool,
    project_open: bool,
    menu: NavMenu,
    dash_open: bool,
) -> BackStep {
    if new_session_open {
        BackStep::CloseNewSession
    } else if characters_open {
        BackStep::CloseCharacters
    } else if detail_open {
        BackStep::CloseDetail
    } else if project_open {
        BackStep::CloseProject
    } else if menu != NavMenu::Home {
        BackStep::Home
    } else if dash_open {
        BackStep::CloseDashboard
    } else {
        BackStep::Leave
    }
}

/// Take one back step. Returns `false` when the press was not handled.
pub fn back(ui: &SharedUi) -> bool {
    let menu = ui.menu.get_untracked();
    // The full view counts only while the 프로젝트 screen is the one shown: the state outlives
    // the screen when another menu replaces it.
    let project_open = ui.project_full.get_untracked().is_some()
        && screen_for(&ui.route.get_untracked(), menu) == Screen::Launcher;
    let step = back_step(
        ui.new_session.get_untracked().is_some(),
        ui.characters.get_untracked().is_some(),
        ui.detail_open.get_untracked(),
        project_open,
        menu,
        ui.dash.get_untracked().is_open(),
    );
    match step {
        BackStep::CloseNewSession => ui.close_new_session(),
        BackStep::CloseCharacters => ui.close_characters(),
        BackStep::CloseDetail => ui.detail_open.set(false),
        BackStep::CloseProject => ui.project_full.set(None),
        BackStep::Home => crate::app::ui::cr::shell::choose(ui, NavMenu::Home),
        BackStep::CloseDashboard => ui.dash.set(ui.dash.get_untracked().on_close()),
        BackStep::Leave => return false,
    }
    true
}

/// The shell root's `on_back_requested`: one back step, consumed when the app handled it, so an
/// unhandled press on 홈 falls through to the platform (the system leaves the app).
pub fn on_back_requested(ui: &SharedUi, event: &BackRequested) {
    if back(ui) {
        event.consume();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::prefs::Prefs;
    use crate::app::ui::Route;
    use compose_rust::BackSource;

    #[test]
    fn fr_l36_back_order_is_sheet_then_detail_then_home_then_leave() {
        assert_eq!(back_step(true, true, true, true, NavMenu::Sessions, true), BackStep::CloseNewSession);
        assert_eq!(back_step(false, true, true, true, NavMenu::Projects, true), BackStep::CloseCharacters);
        assert_eq!(back_step(false, false, true, true, NavMenu::Channels, true), BackStep::CloseDetail);
        assert_eq!(back_step(false, false, false, true, NavMenu::Projects, true), BackStep::CloseProject);
        assert_eq!(back_step(false, false, false, false, NavMenu::Sessions, false), BackStep::Home);
        assert_eq!(back_step(false, false, false, false, NavMenu::Home, true), BackStep::CloseDashboard);
        assert_eq!(back_step(false, false, false, false, NavMenu::Home, false), BackStep::Leave);
    }

    #[test]
    fn fr_l36_back_walks_from_a_sheet_over_a_conversation_to_leaving_the_app() {
        let ui = SharedUi::new(Prefs::default());
        ui.open_conversation("s1");
        ui.open_new_session(None);
        assert!(back(&ui));
        assert_eq!(ui.new_session.get_untracked(), None);
        assert_eq!(ui.route.get_untracked(), Route::Conversation("s1".into()));
        assert!(back(&ui));
        assert_eq!(ui.menu.get_untracked(), NavMenu::Home);
        assert_eq!(ui.route.get_untracked(), Route::Projects);
        assert!(!back(&ui), "홈 with nothing open leaves the app");
    }

    #[test]
    fn fr_l36_back_closes_the_open_dashboard_before_leaving_the_app() {
        use crate::app::ui::dash_pull::DashPull;
        let ui = SharedUi::new(Prefs::default());
        ui.set_menu(NavMenu::Home);
        ui.dash.set(DashPull::Open);
        assert!(back(&ui), "the dashboard takes the press");
        assert_eq!(ui.dash.get_untracked(), DashPull::Closed);
        assert_eq!(ui.menu.get_untracked(), NavMenu::Home);
        assert!(!back(&ui), "then 홈 leaves the app");
    }

    #[test]
    fn fr_l36_back_closes_the_character_screen_and_a_detail_view_before_the_menu() {
        let ui = SharedUi::new(Prefs::default());
        ui.set_menu(NavMenu::Projects);
        ui.open_characters("ember");
        assert!(back(&ui));
        assert_eq!(ui.characters.get_untracked(), None);
        assert_eq!(ui.menu.get_untracked(), NavMenu::Projects);
        ui.set_menu(NavMenu::Channels);
        ui.detail_open.set(true);
        assert!(back(&ui));
        assert!(!ui.detail_open.get_untracked());
        assert_eq!(ui.menu.get_untracked(), NavMenu::Channels);
        assert!(back(&ui));
        assert_eq!(ui.menu.get_untracked(), NavMenu::Home);
    }

    #[test]
    fn fr_l36_back_from_a_project_full_view_returns_to_the_project_list() {
        let ui = SharedUi::new(Prefs::default());
        // The menu row, as a user opens 프로젝트: a fresh state already has the project route, so
        // `go(Route::Projects)` alone would leave the menu on 홈.
        crate::app::ui::cr::shell::choose(&ui, NavMenu::Projects);
        ui.project_full.set(Some("demo".into()));
        assert!(back(&ui));
        assert_eq!(ui.project_full.get_untracked(), None, "back shows the project list");
        assert_eq!(ui.menu.get_untracked(), NavMenu::Projects);
        assert!(back(&ui));
        assert_eq!(ui.menu.get_untracked(), NavMenu::Home);
    }

    #[test]
    fn fr_l36_a_project_full_view_left_behind_by_another_menu_does_not_hold_back() {
        let ui = SharedUi::new(Prefs::default());
        // The menu row, as a user opens 프로젝트: a fresh state already has the project route, so
        // `go(Route::Projects)` alone would leave the menu on 홈.
        crate::app::ui::cr::shell::choose(&ui, NavMenu::Projects);
        ui.project_full.set(Some("demo".into()));
        ui.set_menu(NavMenu::Channels);
        assert!(back(&ui));
        assert_eq!(ui.menu.get_untracked(), NavMenu::Home);
    }

    #[test]
    fn fr_l36_a_back_request_is_consumed_only_when_the_app_took_a_step() {
        let ui = SharedUi::new(Prefs::default());
        ui.open_conversation("s1");
        let event = BackRequested::new(BackSource::SystemBack);
        on_back_requested(&ui, &event);
        assert!(event.consumed(), "leaving a conversation is the app's own step");
        assert_eq!(ui.menu.get_untracked(), NavMenu::Home);
        let event = BackRequested::new(BackSource::SystemBack);
        on_back_requested(&ui, &event);
        assert!(!event.consumed(), "홈 with nothing open is left to the platform");
    }

    #[test]
    fn fr_l36_the_shell_root_hears_back_and_the_activity_keeps_no_back_of_its_own() {
        let shell = include_str!("cr/shell.rs");
        assert!(shell.contains("on_back_requested = Some("), "the shell root takes BackRequested");
        assert!(shell.contains("back::on_back_requested("));
        let activity = include_str!("../../../android/MainActivity.kt");
        assert!(!activity.contains("emberBack"), "back is the toolkit's event, not a JNI call");
        assert!(!activity.contains("OnBackPressedCallback"));
        let android = include_str!("../android.rs");
        assert!(!android.contains("emberBack"));
        assert!(!android.contains(concat!("compose-rust#", "302")));
    }
}
