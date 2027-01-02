//! Shared UI and live state for the `compose-rust` UI (#220, INTENT D9).
//!
//! [`SharedUi`] and [`SharedLive`] hold the route, prefs, theme and live revisions in
//! `compose-rust` `MutableState`s written from tokio worker threads and read by `compose-rust`
//! composables.

use compose_rust::runtime::{mutable_state_of, MutableState};
use crate::core::api::UsageSummary;
use crate::core::wire::{DailyUsage, DetectedAgent};

use crate::app::model::{self, RowContext};
use crate::app::prefs::Prefs;
use crate::core::api::{Account, ChatGptAccount};
use crate::app::services::{save_prefs, services, try_services};
use crate::app::open_editors::{self, OpenEditor};
use crate::app::ui::editor::EditorTarget;
use crate::app::ui::shell::NavMenu;
use crate::app::ui::theme::ThemePref;
use crate::app::ui::{initial_menu, Route};

// ---------------------------------------------------------------------------------------------
// Shared live and UI state (`compose-rust` MutableState)
// ---------------------------------------------------------------------------------------------

/// Live client and server state observed by `compose-rust` composables (#220).
///
/// Every field is a [`MutableState`], so it is `Clone + Send + Sync + 'static` and can be
/// written from `tokio` worker threads in [`crate::app::bridge`] or read inside any
/// `#[Composable]` function.
#[derive(Clone)]
pub struct SharedLive {
    /// Projects, session records/status, computers, connection.
    pub launcher: MutableState<u64>,
    /// Any transcript.
    pub transcripts: MutableState<u64>,
    /// The message outbox (queued-message indicator).
    pub outbox: MutableState<u64>,
    /// Any team (members, tasks: FR-T7).
    pub teams: MutableState<u64>,
    /// A channel got a message, or push reconnected (PR-1, FR-L12, #1049): the channels screen
    /// reads the open room after its last seq and the list's unread counts again.
    pub channels: MutableState<u64>,
    /// A schedule or a run changed, or push reconnected (PR-1, FR-L25, #1049): the routines
    /// screen reads the schedules again.
    pub schedules: MutableState<u64>,
    pub accounts: MutableState<Vec<Account>>,
    /// ChatGPT plan accounts (FR-U4); empty when sign-in is off.
    pub chatgpt: MutableState<Vec<ChatGptAccount>>,
    pub agents: MutableState<Vec<DetectedAgent>>,
    /// The 다시 찾기 state of the 에이전트 screen (FR-L21).
    pub agents_rescan: MutableState<crate::app::ui::agents::Rescan>,
    /// When the agent detection last answered (ms since epoch); `None` before the first answer.
    pub agents_checked_ms: MutableState<Option<u64>>,
    /// Global new-member defaults (`GET /api/agents/defaults`, FR-L20, #481, #670).
    pub agent_defaults: MutableState<crate::core::api::AgentDefaults>,
    /// Revision counter incremented when server-stored agent defaults or settings change.
    pub agent_store_rev: MutableState<u64>,
    /// Tokens per account per UTC day, last 14 days (FR-U7); empty until loaded.
    pub usage: MutableState<Vec<DailyUsage>>,
    /// The owner's name (FR-L44.7): the main server's (`GET /api/owner/profile`), or the demo
    /// source's on demo data. `None` while it is not known.
    pub owner_name: MutableState<Option<String>>,
    /// Tokens per UTC day over the last 14 days, all harnesses (FR-U7, #332).
    pub usage_summary: MutableState<crate::app::ui::usage::Load<UsageSummary>>,
    /// Each member's turns and tokens over the last 7 local days (FR-L23.2): the Home 팀원별
    /// 효율 tile and the 성공률 KPI.
    pub members_usage: MutableState<crate::app::ui::usage::Load<crate::core::api::MembersUsage>>,
    /// The GitHub card's last answer (FR-L35), drawn on the Tools screen (FR-L38).
    pub github: MutableState<crate::app::ui::github_card::GithubFetch>,
    /// Today's tokens per project, keyed by project name (the Session status tile, FR-L18).
    pub project_day: MutableState<std::collections::HashMap<String, crate::app::ui::usage::Load<UsageSummary>>>,
    /// Every computer's CPU and memory load (FR-X7a), read while Home or a session shows it.
    pub computer_load: MutableState<crate::app::ui::usage::Load<Vec<crate::core::api::ComputerLoad>>>,
    /// Sub-agent threads per session id (FR-S16), read while the session's tree is shown.
    pub subagents: MutableState<std::collections::HashMap<String, crate::app::ui::usage::Load<crate::core::api::SubAgents>>>,
    /// The open pull requests per project, keyed by project name (the PR과 CI card, FR-L18.4).
    pub project_prs: MutableState<std::collections::HashMap<String, crate::app::ui::session::PrList>>,
    /// The agent communication timeline per project, keyed by project name (FR-L18.5).
    pub project_timeline: MutableState<std::collections::HashMap<String, crate::app::ui::usage::Load<crate::core::api::ProjectTimeline>>>,
}

impl Default for SharedLive {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedLive {
    pub fn new() -> Self {
        Self {
            launcher: mutable_state_of(0),
            transcripts: mutable_state_of(0),
            outbox: mutable_state_of(0),
            teams: mutable_state_of(0),
            channels: mutable_state_of(0),
            schedules: mutable_state_of(0),
            accounts: mutable_state_of(Vec::new()),
            chatgpt: mutable_state_of(Vec::new()),
            agents: mutable_state_of(Vec::new()),
            agents_rescan: mutable_state_of(Default::default()),
            agents_checked_ms: mutable_state_of(None),
            agent_defaults: mutable_state_of(Default::default()),
            agent_store_rev: mutable_state_of(0),
            usage: mutable_state_of(Vec::new()),
            owner_name: mutable_state_of(None),
            usage_summary: mutable_state_of(Default::default()),
            members_usage: mutable_state_of(Default::default()),
            github: mutable_state_of(Default::default()),
            project_day: mutable_state_of(Default::default()),
            computer_load: mutable_state_of(Default::default()),
            subagents: mutable_state_of(Default::default()),
            project_prs: mutable_state_of(Default::default()),
            project_timeline: mutable_state_of(Default::default()),
        }
    }

    pub fn bump(state: &MutableState<u64>) {
        state.update(|v| *v += 1);
    }

    pub fn bump_all(&self) {
        Self::bump(&self.launcher);
        Self::bump(&self.transcripts);
        Self::bump(&self.outbox);
        Self::bump(&self.teams);
        Self::bump(&self.channels);
        Self::bump(&self.schedules);
    }
}

/// UI-wide navigation, preference and dialog state observed by `compose-rust` composables (#220).
#[derive(Clone)]
pub struct SharedUi {
    pub live: SharedLive,
    pub route: MutableState<Route>,
    pub prefs: MutableState<Prefs>,
    /// The project selected on the main screen.
    pub selected_project: MutableState<Option<String>>,
    /// `Some(project)` while the new-session dialog is open (empty: no preset).
    pub new_session: MutableState<Option<String>>,
    pub show_archived: MutableState<bool>,
    /// The menu chosen in the shell (FR-L10). A cold start lands on Home (D26).
    pub menu: MutableState<NavMenu>,
    /// The open Ember 에디터 windows, oldest first (FR-L31): the shell composes one window per
    /// editor, in this process.
    pub editors: MutableState<Vec<OpenEditor>>,
    /// System / Light / Dark choice (FR-L28).
    pub theme_pref: MutableState<ThemePref>,
    /// The latest message for the user in the shell's window, posted from any thread (see
    /// `cr::notice`).
    pub notice: MutableState<Option<(u64, String)>>,
    /// Goes up when the shell's window is to come forward (FR-L41.4 (5)).
    pub shell_focus: MutableState<u32>,
    /// The latest message of each editor window, by window id: a notice an editor posts shows in
    /// that editor's window (see `cr::notice`).
    pub editor_notices: MutableState<std::collections::HashMap<u32, (u64, String)>>,
    /// A phone screen shows a detail view (an open room): the shell hides its top-right menu
    /// there (`body.view-detail .phonemenu { display: none }`).
    pub detail_open: MutableState<bool>,
    /// The message a search result opens its conversation at (FR-S4): the session and the
    /// message's sequence number, until the conversation is on its way there.
    pub jump: MutableState<Option<(String, i64)>>,
    /// `Some(project)` while the team character screen is open (FR-L22); empty means the
    /// screen picks the project. Not a menu: it opens from the project settings sheet and
    /// replaces the content with a back button (INTENT D26, #503).
    pub characters: MutableState<Option<String>>,
    /// The owner claim (FR-S12, #842), written by the claim driver from a worker. Holds no key.
    pub owner_claim: MutableState<crate::app::owner_claim::ClaimView>,
    /// The claim prompt the user dismissed (`owner_claim::prompt_key`); a new attempt, a new
    /// pending claim or a 403 `owner_required` opens the sheet again.
    pub owner_claim_dismissed: MutableState<Option<String>>,
    /// The profiles whose model proxy the server cannot reach, as last asked (FR-U6).
    pub proxy_down: MutableState<Vec<crate::core::api::DownProxy>>,
    /// Those the user put off; one that answers again, or gets another address, is asked anew.
    pub proxy_down_later: MutableState<Vec<crate::core::api::DownProxy>>,
    /// The account button's sheet is open (FR-L44.2): 메인 서버 설정 in demo, 계정 otherwise.
    pub account_open: MutableState<bool>,
    /// Whether a main server runs on this computer, as last asked (FR-L44.3); written by
    /// `crate::app::check_local_server` from a worker.
    pub local_server: MutableState<crate::app::account::LocalServer>,
    /// The app is starting again into a new main server choice (FR-L44.4): the shell composes
    /// no window, so the window loop ends and the exit path runs.
    pub restarting: MutableState<bool>,
    /// The update check (NFR-R2, #880), written by `self_update` from a worker.
    pub self_update: MutableState<crate::app::self_update::UpdateState>,
    /// `true` while the 루틴 screen's create or edit form is open and holds unsaved changes
    /// (FR-L25, #596), so a shell navigation away from 루틴 asks the discard question first.
    pub routine_form_dirty: MutableState<bool>,
    /// A shell navigation (another menu or global search) intercepted while [`routine_form_dirty`]
    /// is true; the 루틴 screen shows the discard confirmation sheet for it (FR-L25, #596).
    pub routine_pending_leave: MutableState<Option<crate::app::ui::routines::Leave>>,
    /// Where the Home dashboard is (FR-L39, #1179): pulled down from the top of Home, or opened
    /// by the app bar's DarkPyonix mark, which lives in the shell, not in Home.
    pub dash: MutableState<crate::app::ui::dash_pull::DashPull>,
    /// `Some(project)` while the 프로젝트 screen shows that project's full view instead of the
    /// list, so the system back returns to the list rather than to 홈 (FR-L36).
    pub project_full: MutableState<Option<String>>,
}

impl SharedUi {
    pub fn new(initial_prefs: Prefs) -> Self {
        let last_project = initial_prefs.last_project.clone();
        let theme = initial_prefs.theme;
        Self {
            live: SharedLive::new(),
            route: mutable_state_of(Route::Projects),
            prefs: mutable_state_of(initial_prefs),
            selected_project: mutable_state_of(last_project),
            new_session: mutable_state_of(None),
            show_archived: mutable_state_of(false),
            menu: mutable_state_of(initial_menu()),
            editors: mutable_state_of(Vec::new()),
            theme_pref: mutable_state_of(theme),
            notice: mutable_state_of(None),
            shell_focus: mutable_state_of(0),
            editor_notices: mutable_state_of(Default::default()),
            detail_open: mutable_state_of(false),
            jump: mutable_state_of(None),
            characters: mutable_state_of(None),
            owner_claim: mutable_state_of(Default::default()),
            owner_claim_dismissed: mutable_state_of(None),
            proxy_down: mutable_state_of(Vec::new()),
            proxy_down_later: mutable_state_of(Vec::new()),
            account_open: mutable_state_of(account_sheet_hook(
                crate::app::capture::ON,
                crate::app::capture::env("EMBER_CR_ACCOUNT_SHEET").as_deref(),
            )),
            local_server: mutable_state_of(Default::default()),
            restarting: mutable_state_of(false),
            self_update: mutable_state_of(crate::app::self_update::UpdateState::NotInstalled),
            routine_form_dirty: mutable_state_of(false),
            routine_pending_leave: mutable_state_of(None),
            dash: mutable_state_of(crate::app::ui::dash_pull::initial_from_env()),
            project_full: mutable_state_of(None),
        }
    }

    /// Navigate, opening/closing the conversation in the client as the route enters/leaves it
    /// (FR-S6, FR-L2).
    pub fn go(&self, to: Route) {
        let from = self.route.get_untracked();
        if from == to {
            return;
        }
        if let Some(s) = try_services() {
            if let Route::Conversation(old) = &from {
                s.close_session(old);
            }
            if let Route::Conversation(id) = &to {
                s.open_session(id);
                let project = s
                    .client
                    .read(|st| st.session(id).map(|v| v.record.project.clone()));
                if let Some(p) = project {
                    self.set_selected_project(Some(p));
                }
            }
        }
        let next_menu = match &to {
            Route::Projects | Route::Search => NavMenu::Projects,
            Route::Conversation(_) => NavMenu::Sessions,
        };
        self.set_menu(next_menu);
        self.route.set(to);
    }

    pub fn open_conversation(&self, id: &str) {
        self.jump.set(None);
        self.go(Route::Conversation(id.to_string()));
    }

    /// Opens a conversation at one of its messages (FR-S4).
    pub fn open_message(&self, id: &str, seq: i64) {
        self.open_conversation(id);
        self.jump.set(Some((id.to_string(), seq)));
    }

    /// Opens a conversation and brings the shell's window forward (FR-L41.4 (5)).
    pub fn bring_conversation(&self, id: &str) {
        self.open_conversation(id);
        self.shell_focus.update(|n| *n += 1);
    }

    pub fn set_menu(&self, menu: NavMenu) {
        let prev = self.menu.get_untracked();
        self.menu.set(menu);
        // The GitHub card is on the Tools screen (FR-L35 moved by FR-L38, #1181).
        if menu == NavMenu::Tools && prev != NavMenu::Tools && try_services().is_some() {
            crate::app::bridge::request_github_summary();
        }
    }

    pub fn set_selected_project(&self, project: Option<String>) {
        self.selected_project.set(project);
    }

    pub fn set_show_archived(&self, show: bool) {
        self.show_archived.set(show);
    }

    pub fn set_theme_pref(&self, pref: ThemePref) {
        self.theme_pref.set(pref);
        self.update_prefs(|p| p.theme = pref);
    }

    /// Change per-device prefs and persist them when `Services` is installed.
    pub fn update_prefs(&self, f: impl FnOnce(&mut Prefs)) {
        let mut snapshot = self.prefs.get_untracked();
        f(&mut snapshot);
        self.prefs.set(snapshot.clone());
        if try_services().is_some() {
            save_prefs(snapshot);
        }
    }

    /// Open the Ember 에디터 for a project in a window of its own, in this process (FR-L7,
    /// FR-L31).
    pub fn open_editor(&self, project: String, folder: String) {
        self.open_editor_connection(crate::app::ide::EditorConnection { project, folder, ..Default::default() });
    }

    /// Open an editor with the remote connection when one is available: the relay route, the
    /// DarkPyonix manager's path and ticket (FR-W4c (1), INTENT D55), or the demo's endpoint.
    /// The shell composes a window for it. An editor already open on the same project, folder
    /// and computer is brought forward instead of opening a second window.
    pub fn open_editor_connection(&self, c: crate::app::ide::EditorConnection) {
        // The VS Code target travels as a flag on the session whose launch the button asks for
        // (SPEC FR-E10, FR-W4c (1c)).
        let target = EditorTarget {
            project: c.project,
            folder: c.folder,
            endpoint: c.endpoint.unwrap_or_default(),
            ose_path: c.ose_path.unwrap_or_default(),
            ticket: c.ticket.unwrap_or_default(),
            server_url: c.server_url.unwrap_or_default(),
            computer: c.computer.unwrap_or_default(),
            relay: c.relay.unwrap_or_default(),
            session: c.session,
            vscode: c.vscode.is_some(),
        };
        self.open_editor_target(target);
    }

    /// Adds an editor for `target`, or raises the one already showing it. Returns its key. A new
    /// window is recorded, so it opens again at the next start (FR-P8 (3)).
    pub fn open_editor_target(&self, target: EditorTarget) -> u64 {
        let mut editors = self.editors.get_untracked();
        if let Some(open) = editors.iter_mut().find(|e| e.shows(&target)) {
            open.focus += 1;
            let key = open.key;
            self.editors.set(editors);
            return key;
        }
        crate::app::open_windows::record(crate::app::open_windows::WindowEntry::of_editor(&target, crate::app::open_windows::now_ms()));
        let editor = OpenEditor::new(target);
        let key = editor.key;
        editors.push(editor);
        self.editors.set(editors);
        key
    }

    /// Opens a window torn off the editor in `from` (FR-B5). Returns its key. It is not recorded for
    /// the next start: its tabs belong to the editor.
    pub fn open_torn_off(&self, from: &OpenEditor, drag: Option<compose_rust::windows::DragFromPointer>) -> u64 {
        let editor = from.torn_off(drag);
        let key = editor.key;
        self.editors.update(|editors| editors.push(editor));
        key
    }

    /// Brings the editor window `window` to the front.
    pub fn raise_editor(&self, window: u32) {
        let Some(editor) = open_editors::editor_in(window) else { return };
        self.editors.update(|editors| {
            if let Some(open) = editors.iter_mut().find(|e| e.key == editor.key) {
                open.focus += 1;
            }
        });
    }

    /// Close the editor in `window` (the window an editor page runs in,
    /// [`open_editors::current`]). Only that editor goes; the shell and the other editors stay.
    pub fn close_editor(&self, window: u32) {
        match open_editors::editor_in(window) {
            Some(editor) => self.close_editor_key(editor.key),
            // A window the shell never composed (Android's one window, a test without a
            // renderer): the newest editor is the one on screen.
            None => {
                if let Some(key) = self.editors.get_untracked().last().map(|e| e.key) {
                    self.close_editor_key(key);
                }
            }
        }
    }

    /// Close the editor `key`: its unsaved buffers are written to its backup first (hot exit,
    /// FR-L31.6a), then the shell stops composing its window, which drops its tree. Never ends
    /// the process. Every caller is a close by the user (the window's close button, 에디터 닫기),
    /// so the window is forgotten and does not open again at the next start (FR-P8 (3)); a quit
    /// never comes here and keeps the record.
    ///
    /// A torn-off window gives its unsaved tabs back to the main one first; the main window takes
    /// its torn-off windows with it, since its backup holds their unsaved text too (FR-B5).
    pub fn close_editor_key(&self, key: u64) {
        if let Some(window) = open_editors::window_of(key) {
            crate::app::ui::editor_torn::give_back(window, false);
            crate::app::editor_backup::flush_window(window);
        }
        let mut editors = self.editors.get_untracked();
        if let Some(closed) = editors.iter().find(|e| e.key == key && e.auxiliary.is_none()) {
            crate::app::open_windows::forget(&crate::app::open_windows::WindowEntry::of_editor(&closed.target, 0).key());
        }
        let before = editors.len();
        editors.retain(|e| e.key != key && e.main_key() != key);
        if editors.len() != before {
            self.editors.set(editors);
        }
    }

    pub fn open_characters(&self, project: &str) {
        self.characters.set(Some(project.to_string()));
    }

    pub fn close_characters(&self) {
        self.characters.set(None);
    }

    pub fn open_new_session(&self, project: Option<String>) {
        self.new_session.set(Some(project.unwrap_or_default()));
    }

    pub fn close_new_session(&self) {
        self.new_session.set(None);
    }

    /// Read the live data a session row needs (subscribing the calling composable to it,
    /// previews included) and build rows with `f`.
    pub fn with_rows<R>(&self, f: impl FnOnce(&crate::core::State, &RowContext<'_>) -> R) -> R {
        let _ = self.live.transcripts.get();
        self.with_rows_no_previews(f)
    }

    /// Like [`SharedUi::with_rows`], without redrawing on transcript changes.
    pub fn with_rows_no_previews<R>(
        &self,
        f: impl FnOnce(&crate::core::State, &RowContext<'_>) -> R,
    ) -> R {
        let _ = self.live.launcher.get();
        let accounts = self.live.accounts.get();
        let labels = model::account_labels(&accounts);
        let cx = RowContext {
            account_labels: &labels,
        };
        services().client.read(|s| f(s, &cx))
    }
}

/// Reach the shared UI state from any `compose-rust` composable or handler.
pub fn shared_ui() -> &'static SharedUi {
    &services().ui
}

/// `EMBER_CR_ACCOUNT_SHEET=1` starts with the account button's sheet open, for the review
/// captures of `FR-L37` (메인 서버 설정 on demo data, 계정 with a server). Review-capture builds only.
fn account_sheet_hook(debug: bool, value: Option<&str>) -> bool {
    debug && value == Some("1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l37_the_account_sheet_hook_is_for_debug_builds_only() {
        assert!(account_sheet_hook(true, Some("1")));
        assert!(!account_sheet_hook(false, Some("1")), "a release build ignores it");
        assert!(!account_sheet_hook(true, None) && !account_sheet_hook(true, Some("0")));
    }
    use compose_rust::protocol::{decode_batch, Mutation};
    use compose_rust::schema::PropertyKind;
    use compose_rust::{Host, Recomposer};

    #[test]
    fn editor_connection_is_retained_in_target() {
        let ui = SharedUi::new(Prefs::default());
        ui.open_editor_connection(crate::app::ide::EditorConnection {
            project: "project".into(),
            folder: "/work".into(),
            endpoint: None,
            ose_path: Some("/ide/ose/".into()),
            ticket: Some("secret".into()),
            server_url: Some("http://srv:1".into()),
            computer: Some("node-a".into()),
            relay: Some("/api/computers/node-a/ide/relay/l1".into()),
            session: "s1".into(),
            vscode: Some(crate::app::ide::VsCodeFallback::Start { session: "s1".into() }),
        });
        let target = ui.editors.get_untracked().last().expect("an editor").target.clone();
        assert_eq!((target.session.as_str(), target.vscode), ("s1", true));
        assert_eq!(target.relay, "/api/computers/node-a/ide/relay/l1");
        assert_eq!((target.server_url.as_str(), target.computer.as_str()), ("http://srv:1", "node-a"));
        assert_eq!(target.endpoint, "");
        assert_eq!((target.ose_path.as_str(), target.ticket.as_str()), ("/ide/ose/", "secret"));
    }

    #[test]
    fn shared_ui_tracks_route_editor_and_theme_transitions() {
        let ui = SharedUi::new(Prefs::default());
        assert_eq!(ui.menu.get_untracked(), NavMenu::Home);
        assert_eq!(ui.route.get_untracked(), Route::Projects);
        assert!(ui.editors.get_untracked().is_empty());
        assert_eq!(ui.theme_pref.get_untracked(), ThemePref::System);

        ui.open_conversation("sess-42");
        assert_eq!(
            ui.route.get_untracked(),
            Route::Conversation("sess-42".to_string())
        );
        assert_eq!(ui.menu.get_untracked(), NavMenu::Sessions);

        ui.go(Route::Search);
        assert_eq!(ui.route.get_untracked(), Route::Search);
        assert_eq!(ui.menu.get_untracked(), NavMenu::Projects);

        ui.open_editor("ember".to_string(), "/workspace/ember".to_string());
        let editors = ui.editors.get_untracked();
        assert_eq!(editors.len(), 1);
        assert!(
            editors[0].target
                == EditorTarget {
                    project: "ember".to_string(),
                    folder: "/workspace/ember".to_string(),
                    ..Default::default()
                }
        );
        ui.close_editor_key(editors[0].key);
        assert!(ui.editors.get_untracked().is_empty());

        ui.set_theme_pref(ThemePref::Dark);
        assert_eq!(ui.theme_pref.get_untracked(), ThemePref::Dark);
        assert_eq!(ui.prefs.get_untracked().theme, ThemePref::Dark);
    }

    fn connection(project: &str, folder: &str, computer: &str) -> crate::app::ide::EditorConnection {
        crate::app::ide::EditorConnection {
            project: project.into(),
            folder: folder.into(),
            computer: Some(computer.into()),
            ..Default::default()
        }
    }

    /// Opening an editor adds a window to this process's shell and starts no process: nothing
    /// spawns and no "새 창에서 여는 중" notice is posted (FR-L31).
    #[test]
    fn fr_l31_editor_opens_a_window_in_the_shell_process() {
        let _guard = crate::app::services::test_guard();
        let ui = shared_ui();
        ui.open_editor_connection(connection("demo-project", "/work/demo", "node-a"));
        let editors = ui.editors.get_untracked();
        assert_eq!(editors.len(), 1);
        assert_eq!(editors[0].target.project, "demo-project");
        assert_eq!(editors[0].focus, 0);
        assert_eq!(ui.notice.get_untracked(), None, "opening an editor says nothing: its window is the answer");
        // No code path is left that starts the app again for an editor.
        let source = include_str!("coexist.rs").split("#[cfg(test)]").next().unwrap();
        assert!(!source.contains("current_exe"));
        assert!(!source.contains(concat!("spawn_", "editor")));
    }

    /// Two projects are two editors, each its own window; the same project, folder and computer
    /// again raises the one already open (FR-L31).
    #[test]
    fn fr_l31_two_editors_are_two_windows() {
        let ui = SharedUi::new(Prefs::default());
        ui.open_editor_connection(connection("a", "/w/a", "node-a"));
        ui.open_editor_connection(connection("b", "/w/b", "node-a"));
        let editors = ui.editors.get_untracked();
        assert_eq!(editors.len(), 2);
        assert_ne!(editors[0].key, editors[1].key);
        // The same folder on another computer is another editor.
        ui.open_editor_connection(connection("a", "/w/a", "node-b"));
        assert_eq!(ui.editors.get_untracked().len(), 3);
        // The same one again: no second window, the first is brought forward.
        ui.open_editor_connection(connection("a", "/w/a", "node-a"));
        let again = ui.editors.get_untracked();
        assert_eq!(again.len(), 3);
        assert_eq!(again[0].key, editors[0].key);
        assert_eq!(again[0].focus, 1);
        assert_eq!(again[1].focus, 0);
    }

    /// Closing one editor removes only its window; the shell and the other editors stay, and the
    /// process goes on (FR-L31, FR-L31.1).
    #[test]
    fn fr_l31_closing_an_editor_closes_only_its_window() {
        let ui = SharedUi::new(Prefs::default());
        let a = ui.open_editor_target(EditorTarget { project: "a".into(), folder: "/a".into(), ..Default::default() });
        let b = ui.open_editor_target(EditorTarget { project: "b".into(), folder: "/b".into(), ..Default::default() });
        let c = ui.open_editor_target(EditorTarget { project: "c".into(), folder: "/c".into(), ..Default::default() });
        // The window an editor page runs in names the editor its close path closes.
        crate::app::open_editors::register(9_301, ui.editors.get_untracked()[1].clone());
        ui.close_editor(9_301);
        let left: Vec<u64> = ui.editors.get_untracked().iter().map(|e| e.key).collect();
        assert_eq!(left, vec![a, c]);
        // The window's own close request closes by key.
        ui.close_editor_key(a);
        let left: Vec<u64> = ui.editors.get_untracked().iter().map(|e| e.key).collect();
        assert_eq!(left, vec![c]);
        // Closing an editor that is already gone changes nothing.
        ui.close_editor_key(b);
        assert_eq!(ui.editors.get_untracked().len(), 1);
        crate::app::open_editors::unregister(9_301);
        // Still running: this test would not get here if a close ended the process.
        ui.close_editor_key(c);
        assert!(ui.editors.get_untracked().is_empty());
    }

    fn has_text(mutations: &[Mutation<'_>], expected: &str) -> bool {
        mutations.iter().any(|m| {
            matches!(
                m,
                Mutation::SetProp {
                    property: PropertyKind::Text,
                    value: compose_rust::protocol::PropertyValue::String(s),
                    ..
                } if *s == expected
            ) || matches!(m, Mutation::SetText { text, .. } if *text == expected)
                || matches!(m, Mutation::AppendText { text, .. } if *text == expected)
        })
    }

    #[test]
    fn shared_live_bumps_recompose_compose_rust_tree() {
        let live = SharedLive::new();
        let launcher = live.launcher;

        let mut host = Host::new(move || {
            let launcher = launcher;
            Box::new(Recomposer::new(move || {
                let rev = launcher.get();
                { use ::compose_rust::ui::Text; Text!(format!("rev:{rev}")) };
            }))
        });

        let initial = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        assert!(has_text(&initial, "rev:0"), "initial batch: {initial:?}");

        SharedLive::bump(&live.launcher);
        let updated = decode_batch(host.render_frame(16_000_000).expect("render")).expect("decode");
        assert!(
            has_text(&updated, "rev:1") || has_text(&updated, "1"),
            "updated batch: {updated:?}"
        );
    }
}
