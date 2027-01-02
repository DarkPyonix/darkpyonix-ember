//! Remote editor workbench.
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use dioxus_compose::html::prelude::dioxus_elements::{MountedData, ScrollBehavior};
use dioxus_compose::prelude::*;
use crate::editor::{BridgeAction, WidgetBridge, WidgetEvent, WidgetPos, WidgetRange};
use crate::editor::widget::HoverPhase as EditorHoverPhase;
use crate::app::editor_host::{EditorHost, HostCommand};
use super::{editor::{EditorTarget, EditorTabs, Stripes, base_name, position_text}, keymap::Keymap};

/// The find bar's state: whether it is open, what is typed, the options, which match the reader is on,
/// and the command the editor pane carries out next (a selection to show, or replacements to make).
#[derive(Clone, Copy)]
pub struct FindState {
    pub open: Signal<bool>,
    pub query: Signal<String>,
    pub replacement: Signal<String>,
    pub case_sensitive: Signal<bool>,
    pub whole_word: Signal<bool>,
    /// 정규식, 대소문자 보존 and 선택 영역에서 찾기 (FR-L31.12).
    pub regex: Signal<bool>,
    pub preserve_case: Signal<bool>,
    pub scope: Signal<Option<crate::app::ui::find::Scope>>,
    pub in_selection: Signal<bool>,
    /// The editor's last selection, anchor and active end, each (line, UTF-16 column).
    pub selection: Signal<((u32, u32), (u32, u32))>,
    pub current: Signal<Option<usize>>,
    pub cmd: Signal<Option<FindCmd>>,
    pub next_id: Signal<u64>,
}

impl FindState {
    fn new_in(root: dioxus_compose::html::prelude::dioxus_core::ScopeId) -> Self {
        Self {
            open: Signal::new_in_scope(false, root),
            query: Signal::new_in_scope(String::new(), root),
            replacement: Signal::new_in_scope(String::new(), root),
            case_sensitive: Signal::new_in_scope(false, root),
            whole_word: Signal::new_in_scope(false, root),
            regex: Signal::new_in_scope(false, root),
            preserve_case: Signal::new_in_scope(false, root),
            scope: Signal::new_in_scope(None, root),
            in_selection: Signal::new_in_scope(false, root),
            selection: Signal::new_in_scope(((0, 0), (0, 0)), root),
            current: Signal::new_in_scope(None, root),
            cmd: Signal::new_in_scope(None, root),
            next_id: Signal::new_in_scope(1, root),
        }
    }
}

/// One thing asked of the editor by the find bar. `id` is new for every request, so the pane does each once.
#[derive(Clone, Debug, PartialEq)]
pub struct FindCmd {
    pub id: u64,
    /// The match to select and bring into view.
    pub goto: Option<crate::app::ui::find::Match>,
    /// Replacements, last first, each written against the same document version.
    pub replacements: Vec<(crate::app::ui::find::Match, String)>,
}

/// A pending cursor / caret move target requested by the problems list or a goto command.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingGoto {
    pub id: u64,
    pub path: String,
    pub line: u32,
    pub col: u32,
}

#[derive(Default)]
struct PickerScroll {
    rows: HashMap<usize, Rc<MountedData>>,
    mode: Option<crate::app::ui::palette::Mode>,
    selected: Option<usize>,
}

impl PickerScroll {
    fn select(&mut self, mode: crate::app::ui::palette::Mode, count: usize, row: usize) {
        if self.mode != Some(mode) {
            *self = Self { mode: Some(mode), ..Self::default() };
        }
        self.rows.retain(|&index, _| index < count);
        let selected = (count > 0).then_some(row);
        if self.selected != selected {
            self.selected = selected;
            if let Some(data) = selected.and_then(|index| self.rows.get(&index)) {
                drop(data.scroll_to(ScrollBehavior::Instant));
            }
        }
    }

    fn mounted(&mut self, row: usize, data: Rc<MountedData>) {
        if self.selected == Some(row) {
            drop(data.scroll_to(ScrollBehavior::Instant));
        }
        self.rows.insert(row, data);
    }
}

/// The open tab menu: whose it is, where it stands in the page's dp, and whether a key opened it.
#[derive(Clone, Debug, PartialEq)]
pub struct TabMenu {
    pub path: String,
    pub x: f64,
    pub y: f64,
    pub by_key: bool,
}

#[derive(Clone)]
pub struct Shared {
    /// The window this is the state of.
    pub window: u32,
    /// Raised by the main window's page after it applied session updates: the torn-off windows
    /// draw again from what it applied (FR-B5).
    pub applied: Signal<u64>,
    pub host: EditorHost,
    pub bridge: Rc<RefCell<WidgetBridge>>,
    pub revision: SyncSignal<u64>,
    pub(crate) debug: Signal<super::editor_debug::DebugControls>,
    /// Run and Debug and the debug console (FR-L31.42).
    pub(crate) debug_view: Signal<super::editor_debug_view::DebugView>,
    pub tabs: Signal<EditorTabs>,
    pub directory: Signal<String>,
    pub expanded: Signal<std::collections::HashSet<String>>,
    pub bottom_max: Signal<bool>,
    pub tree_sel: Signal<Option<(String, bool)>>,
    pub tree_multi_sel: Signal<Vec<(String, bool)>>,
    pub tree_clipboard: Signal<Option<crate::app::ui::editor::TreeClipboard>>,
    pub tree_drag_src: Signal<Option<String>>,
    pub prompt: Signal<Option<crate::app::ui::editor::TreePrompt>>,
    pub prompt_text: Signal<String>,
    pub prompt_at: Signal<u64>,
    pub palette_open: Signal<bool>,
    pub find: FindState,
    pub palette_mode: Signal<crate::app::ui::palette::Mode>,
    pub palette_query: Signal<String>,
    pub palette_sel: Signal<usize>,
    picker_scroll: Rc<RefCell<PickerScroll>>,
    pub recent_files: Signal<Vec<String>>,
    pub position: Signal<(usize, usize)>,
    pub stripes: Signal<Stripes>,
    pub menu_open: Signal<bool>,
    /// The tab whose context menu is open, and where (client x, y) (FR-L31.5).
    pub tab_menu: Signal<Option<TabMenu>>,
    /// Where the dragged tab would land, as [`editor_windows::drop_mark`](super::editor_windows::drop_mark)
    /// counts it (FR-L31.5).
    pub tab_drop: Signal<Option<usize>>,
    /// The unsaved-changes question on a close, while it is open (FR-L31.5).
    pub close_confirm: Signal<Option<crate::app::ui::editor::CloseRequest>>,
    /// Pending multi-line paste waiting for confirmation in the editor terminal (FR-L31.21).
    pub term_paste_confirm: Signal<crate::app::terminal_input::PendingPaste>,
    pub keymap: Signal<Keymap>,
    pub folder: String,
    pub server_url: String,
    pub computer: String,
    /// What `VS Code에서 열기` opens on a fallback (SPEC FR-E10): the VS Code target's relay
    /// launch, or an old server's URL. `None` when the target offers neither.
    pub vscode: Option<crate::app::ide::VsCodeFallback>,
    pub project: String,
    pub project_name: String,
    pub uris: Rc<RefCell<HashMap<String, crate::editor_conn::uri::UriComponents>>>,
    /// Why a file could not be opened, by path: the pane says so instead of looking like nothing is open.
    pub open_errors: Rc<RefCell<HashMap<String, String>>>,
    pub editor_versions: Rc<RefCell<HashMap<u64, u32>>>,
    pub last_find_cmd: Rc<RefCell<u64>>,
    pub pending_goto: Signal<Option<PendingGoto>>,
    pub next_goto_id: Signal<u64>,
    pub last_goto_id: Rc<RefCell<u64>>,
    /// The file whose editor takes the keyboard once it is on screen (FR-L31.29).
    pub pending_focus: Rc<RefCell<Option<String>>>,
    pub problems_limit: Signal<usize>,
    pub selected_output_channel: Signal<String>,
    pub workbench_logs: Signal<Vec<String>>,
    /// Source control of the 커밋 and Git windows (FR-L31.2).
    pub scm: crate::app::ui::editor_scm::Scm,
    /// Extension notifications: toasts, the center and modal dialogs (FR-L31.16).
    pub notifications: Rc<RefCell<crate::editor::notifications::Notifications>>,
    /// The 확장 window: search, install, uninstall, enable and disable (FR-L31.14).
    pub extensions: crate::app::ui::editor_extensions::Extensions,
    /// The 에이전트 tool window and 에이전트에게 묻기 (FR-L31.25, #766).
    pub agent: crate::app::ui::editor_agent::AgentTool,
}

impl Shared {
    /// The document of this window's current tab. Each window of an editor has tabs of its own
    /// over the one set of documents in the bridge (FR-B5).
    pub(crate) fn current_document<'b>(&self, bridge: &'b WidgetBridge) -> Option<&'b crate::editor::bridge::DocumentWidgetState> {
        let tabs = self.tabs.peek();
        let uris = self.uris.borrow();
        bridge.document(uris.get(tabs.current_path()?)?)
    }

    /// The state of every window of this editor, the main one first (FR-B5).
    pub(crate) fn windows(&self) -> Vec<Shared> {
        crate::app::open_editors::windows_of_editor(self.window).into_iter().filter_map(shared_in).collect()
    }

    /// The window that has the tab of `path`, or the main one when none has.
    pub(crate) fn window_of(&self, path: &str) -> Shared {
        let windows = self.windows();
        let holds = |w: &&Shared| w.tabs.peek().paths().contains(&path);
        windows.iter().find(holds).or(windows.first()).unwrap_or(self).clone()
    }

    /// The window to show `path` in: the one that has its tab, brought to the front, else this one.
    /// A file has one tab in the whole editor (FR-B5).
    pub(crate) fn window_for(&self, path: &str) -> Shared {
        let holds = |w: &Shared| w.window != self.window && w.tabs.peek().paths().contains(&path);
        match self.windows().into_iter().find(holds) {
            Some(other) => {
                crate::app::ui::coexist::shared_ui().raise_editor(other.window);
                other
            }
            None => self.clone(),
        }
    }

    /// Puts the caret of this window's editor at the 0-based place once it shows `path`.
    pub(crate) fn go_to(&self, path: &str, line: u32, col: u32) {
        let (mut pending_goto, mut next_goto_id) = (self.pending_goto, self.next_goto_id);
        let id = *next_goto_id.peek();
        next_goto_id.set(id + 1);
        pending_goto.set(Some(PendingGoto { id, path: path.to_owned(), line, col }));
    }
}

// WidgetView accepts a function without props and owns a separate tree. Share signals between
// the trees until WidgetView supports props and flex stretch sizing (dioxus-compose #160).
static DOUBLE_SHIFT: crate::app::open_editors::PerWindow<RefCell<super::editor::DoubleShift>> = crate::app::open_editors::PerWindow::new(|| RefCell::new(super::editor::DoubleShift::default()));

/// Milliseconds on a clock that only moves forward, for telling two Shift presses apart.
pub(crate) fn now_ms() -> u64 {
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

static ICON_DARK: crate::app::open_editors::PerWindow<std::cell::Cell<bool>> = crate::app::open_editors::PerWindow::new(|| std::cell::Cell::new(false));
static MODIFIER_CLICK: crate::app::open_editors::PerWindow<std::cell::Cell<bool>> = crate::app::open_editors::PerWindow::new(|| std::cell::Cell::new(false));
/// A mounted code editor: (view, document key, generation).
type MountedKey = (&'static str, String, u64);
/// The hover card's anchor (SPEC FR-E3, #32 phase A step 7): the hover it was asked for (document
/// generation, line, column) and the rectangle the editor answered for that position, in the
/// window's dp. Asked once per hover; the card is drawn only while the answer matches the hover.
/// The code editor last drawn, as (view, document key, generation): a draw of any other editor is a mount.
/// The view tells the tab's pane from the compare view's editable side: both key their editor by the
/// document's generation, but each is its own widget with its own version count.
static MOUNTED: crate::app::open_editors::PerWindow<RefCell<Option<MountedKey>>> = crate::app::open_editors::PerWindow::new(|| RefCell::new(None));
/// The editor pane's name in `MOUNTED`.
const PANE_VIEW: &str = "pane";
/// The pane drew the code editor of `uri` with node key `generation`. Tells the bridge once per mount:
/// a new editor counts versions from 0 while the session keeps its own count. A re-render of the same
/// editor is not a mount. Returns whether it was reported.
fn report_mount(s: &Shared, uri: &crate::editor_conn::uri::UriComponents, generation: u64) -> bool {
    report_view_mount(s, uri, generation, PANE_VIEW)
}
/// `report_mount` for the editor of `view` (the pane, or the compare view's editable side).
pub(crate) fn report_view_mount(s: &Shared, uri: &crate::editor_conn::uri::UriComponents, generation: u64, view: &'static str) -> bool {
    let now = (view, uri.key(), generation);
    if MOUNTED.with(|m| m.borrow().as_ref() == Some(&now)) {
        return false;
    }
    MOUNTED.with(|m| *m.borrow_mut() = Some(now));
    s.bridge.borrow_mut().on_widget_mounted(uri, generation);
    true
}
/// The pane has no editor on screen, so the next one it draws is a mount.
fn forget_mount() {
    forget_view_mount(PANE_VIEW);
}
/// `view` has no editor on screen. Another view's mount stays recorded: that editor is still the one on
/// screen, and reporting it again would reset its version count under it.
pub(crate) fn forget_view_mount(view: &'static str) {
    MOUNTED.with(|m| {
        let mut m = m.borrow_mut();
        if m.as_ref().is_some_and(|(v, _, _)| *v == view) {
            *m = None;
        }
    });
}
/// Held by a view's scope: when the view goes (a compare view or another kind of tab covers the pane) its
/// editor goes with it, so the next one is a mount even for the same document.
pub(crate) struct MountGuard(pub(crate) &'static str);
impl Drop for MountGuard {
    fn drop(&mut self) { forget_view_mount(self.0); }
}
static HOVER_ASKED: crate::app::open_editors::PerWindow<std::cell::Cell<Option<(u64, u32, u32)>>> = crate::app::open_editors::PerWindow::new(|| std::cell::Cell::new(None));
/// A hover request key (generation, line, column) and the rect it was shown for.
type HoverRect = ((u64, u32, u32), compose_rust::code::CodeRect);
static HOVER_RECT: crate::app::open_editors::PerWindow<std::cell::Cell<Option<HoverRect>>> = crate::app::open_editors::PerWindow::new(|| std::cell::Cell::new(None));

/// Record where the editor draws the hovered position (the answer to `query_position_rect`).
pub(crate) fn set_hover_rect(key: (u64, u32, u32), rect: Option<compose_rust::code::CodeRect>) {
    HOVER_RECT.with(|cell| cell.set(rect.map(|r| (key, r))));
}

static SHARED: crate::app::open_editors::PerWindow<RefCell<Option<Shared>>> = crate::app::open_editors::PerWindow::new(|| RefCell::new(None));
pub(crate) fn shared() -> Shared { SHARED.with(|s| s.borrow().as_ref().expect("workbench initialized").clone()) }

/// Sets up the shared state for the page. Called first by the root page.
fn init(target: EditorTarget) {
    // Signals live in the root scope: the page and the editor pane are separate trees that read them.
    let root = dioxus_compose::html::prelude::dioxus_core::ScopeId::ROOT;
    let revision = use_hook(|| SyncSignal::<u64>::new_maybe_sync_in_scope(0, root));
    let host = use_hook(|| EditorHost::start(target.clone(), revision));
    let debug = use_hook(|| Signal::new_in_scope(super::editor_debug::DebugControls::default(), root));
    // The watch expressions the workspace kept when it last closed (FR-L31.42, Code-OSS `DebugStorage`).
    let debug_view = use_hook(|| {
        let kept = crate::app::services::services().ui.prefs.get_untracked().debug_store(&target.computer, &target.folder);
        Signal::new_in_scope(super::editor_debug_view::DebugView::with_watches(&kept.watch_expressions), root)
    });
    let tabs = use_hook(|| Signal::new_in_scope(EditorTabs::default(), root));
    let directory = use_hook(|| Signal::new_in_scope(target.folder.clone(), root));
    let expanded = use_hook(|| Signal::new_in_scope(std::collections::HashSet::<String>::new(), root));
    let tree_sel = use_hook(|| Signal::new_in_scope(None::<(String, bool)>, root));
    let tree_multi_sel = use_hook(|| Signal::new_in_scope(Vec::<(String, bool)>::new(), root));
    let tree_clipboard = use_hook(|| Signal::new_in_scope(None::<crate::app::ui::editor::TreeClipboard>, root));
    let tree_drag_src = use_hook(|| Signal::new_in_scope(None::<String>, root));
    let prompt = use_hook(|| Signal::new_in_scope(None::<crate::app::ui::editor::TreePrompt>, root));
    let palette_open = use_hook(|| Signal::new_in_scope(false, root));
    let find = use_hook(|| FindState::new_in(root));
    let palette_mode = use_hook(|| Signal::new_in_scope(crate::app::ui::palette::Mode::Commands, root));
    let palette_query = use_hook(|| Signal::new_in_scope(String::new(), root));
    let palette_sel = use_hook(|| Signal::new_in_scope(0usize, root));
    let picker_scroll = use_hook(|| Rc::new(RefCell::new(PickerScroll::default())));
    let recent_files = use_hook(|| Signal::new_in_scope(Vec::<String>::new(), root));
    let prompt_at = use_hook(|| Signal::new_in_scope(0u64, root));
    let prompt_text = use_hook(|| Signal::new_in_scope(String::new(), root));
    let bottom_max = use_hook(|| Signal::new_in_scope(false, root));
    let position = use_hook(|| Signal::new_in_scope((1, 1), root));
    let stripes = use_hook(|| {
        // FR-L31.41: a window 900 px wide or less opens with the left tool window closed.
        let mut initial = Stripes::opening(crate::app::ui::window_size::window_size_untracked().width_dp);
        // Debug capture hook: start with the 확장 window showing (FR-L31.14).
        if crate::app::ui::editor_extensions::capture_hook().is_some() {
            initial.toggle(crate::app::ui::editor::ToolWindow::Extensions);
        }
        // Capture hook: a sample screen in the terminal panel (FR-L31.21).
        if crate::app::terminal_cursor::capture_sample().is_some() {
            initial.show(crate::app::ui::editor::ToolWindow::Terminal);
        }
        Signal::new_in_scope(initial, root)
    });
    let menu_open = use_hook(|| Signal::new_in_scope(false, root));
    let tab_menu = use_hook(|| Signal::new_in_scope(None::<TabMenu>, root));
    let applied = use_hook(|| Signal::new_in_scope(0u64, root));
    let tab_drop = use_hook(|| Signal::new_in_scope(None::<usize>, root));
    let close_confirm = use_hook(|| Signal::new_in_scope(None::<crate::app::ui::editor::CloseRequest>, root));
    let term_paste_confirm = use_hook(|| {
        let mut pending = crate::app::terminal_input::PendingPaste::default();
        if let Some(question) = crate::app::terminal_cursor::capture_sample().and_then(|sample| sample.question) {
            pending.ask(question.into());
        }
        Signal::new_in_scope(pending, root)
    });
    // The terminal's cursor is an outline while the window is not the active one (FR-L31.21), and the
    // page takes the theme the app shows (NFR-L3).
    use_hook(|| crate::app::open_editors::on_window_change(move || crate::app::editor_host::redraw(revision)));
    let keymap = use_hook(|| Signal::new_in_scope(crate::app::services::services().ui.prefs.get_untracked().keymap, root));
    // The saved zoom (Code-OSS's window.zoomLevel) applies when the window opens (FR-L31.15).
    use_hook(|| dioxus_compose::current_window().set_zoom_level(crate::app::services::services().ui.prefs.get_untracked().editor_zoom_level));
    let bridge = use_hook(|| Rc::new(RefCell::new(WidgetBridge::new())));
    let uris = use_hook(|| Rc::new(RefCell::new(HashMap::new())));
    let open_errors = use_hook(|| Rc::new(RefCell::new(HashMap::new())));
    let editor_versions = use_hook(|| Rc::new(RefCell::new(HashMap::new())));
    let last_find_cmd = use_hook(|| Rc::new(RefCell::new(0u64)));
    let pending_goto = use_hook(|| Signal::new_in_scope(None::<PendingGoto>, root));
    let next_goto_id = use_hook(|| Signal::new_in_scope(1u64, root));
    let last_goto_id = use_hook(|| Rc::new(RefCell::new(0u64)));
    let pending_focus = use_hook(|| Rc::new(RefCell::new(None)));
    let problems_limit = use_hook(|| Signal::new_in_scope(crate::app::ui::editor::MAX_VISIBLE_PROBLEMS, root));
    let selected_output_channel = use_hook(|| Signal::new_in_scope("ember-workbench".to_string(), root));
    let workbench_logs = use_hook(|| Signal::new_in_scope(Vec::<String>::new(), root));
    // The branch in the bars comes from the first status read, so it starts with the window.
    let scm = use_hook(|| { let scm = crate::app::ui::editor_scm::Scm::new(&target.project, revision); scm.refresh(); scm });
    let notifications = use_hook(|| {
        let mut n = crate::editor::notifications::Notifications::new();
        // Review-capture hook (FR-L31.16): seeds toasts and a modal so a builder can capture them
        // without an extension that calls `$showMessage`. Ids above 1<<40 never match a real call.
        if crate::app::capture::is("EMBER_EDITOR_DEMO_NOTIFICATIONS", "1") {
            use crate::editor::{ExtensionMessage, MessageAction, MessageSeverity};
            let act = |t: &str, h: i64, c: bool| MessageAction { title: t.into(), handle: h, is_close_affordance: c };
            let base = 1u64 << 40;
            let demo = [
                (MessageSeverity::Info, "Git 저장소를 찾았습니다.", vec![], false),
                (MessageSeverity::Warning, "rust-analyzer가 Cargo.toml을 다시 읽어야 합니다.", vec![act("다시 읽기", 0, false), act("나중에", 1, false)], false),
                (MessageSeverity::Error, "언어 서버가 종료되었습니다.", vec![act("다시 시작", 0, false)], false),
            ];
            for (i, (severity, message, actions, modal)) in demo.into_iter().enumerate() {
                n.push(ExtensionMessage { id: base + i as u64, severity, message: message.into(), source: Some("rust-analyzer".into()), actions, modal, detail: None }, now_ms());
            }
            if crate::app::capture::is("EMBER_EDITOR_DEMO_MODAL", "1") {
                n.push(ExtensionMessage { id: base + 9, severity: MessageSeverity::Warning, message: "변경 내용을 버리시겠습니까?".into(), source: Some("Git".into()), actions: vec![act("버리기", 0, false), act("유지", 1, true)], modal: true, detail: Some("이 작업은 되돌릴 수 없습니다.".into()) }, now_ms());
            }
        }
        Rc::new(RefCell::new(n))
    });
    let extensions = use_hook(|| crate::app::ui::editor_extensions::Extensions::new(&target.computer, revision));
    let agent = use_hook(|| crate::app::ui::editor_agent::AgentTool::new(&target.project, &target.folder, revision));
    let vscode = crate::app::ide::VsCodeFallback::for_editor(&target);
    SHARED.with(|s| *s.borrow_mut() = Some(Shared { window: crate::app::open_editors::current(), applied, extensions, agent, host, bridge, revision, debug, debug_view, tabs, directory, expanded, bottom_max, tree_sel, tree_multi_sel, tree_clipboard, tree_drag_src, prompt, prompt_text, prompt_at, palette_open, find, palette_mode, palette_query, palette_sel, picker_scroll, recent_files, position, stripes, menu_open, tab_menu, tab_drop, close_confirm, term_paste_confirm, keymap, project_name: crate::app::ui::project::display_name(&target.project), project: target.project, folder: target.folder, vscode, server_url: target.server_url, computer: target.computer, uris, open_errors, editor_versions, last_find_cmd, pending_goto, next_goto_id, last_goto_id, pending_focus, problems_limit, selected_output_channel, workbench_logs, scm, notifications }));
    // The `editor` review route (FR-L37 (b), (d)): its tabs opened as a double click opens a file,
    // its folders expanded and its row selected as 열린 파일 찾기 does, and the caret placed as a
    // problem row's go-to places it.
    if crate::app::capture::ON
        && let Some(p) = crate::app::ui::cr::shell::take_preview()
        && let Some(first) = p.tabs.first()
    {
        let s = shared();
        let mut tabs = s.tabs;
        open_preview_tabs_in(&mut tabs.write(), &p.tabs);
        for path in &p.tabs {
            s.host.send(HostCommand::Open(path.clone()));
        }
        s.host.send(HostCommand::Focus(first.clone()));
        let (mut expanded, mut tree_sel, mut tree_multi_sel) = (s.expanded, s.tree_sel, s.tree_multi_sel);
        for dir in &p.expanded {
            expanded.write().insert(dir.clone());
            s.host.send(HostCommand::List(dir.clone()));
        }
        tree_multi_sel.set(vec![(p.selected.clone(), false)]);
        tree_sel.set(Some((p.selected.clone(), false)));
        let (mut pending_goto, mut next_goto_id) = (s.pending_goto, s.next_goto_id);
        let id = *next_goto_id.read();
        *next_goto_id.write() += 1;
        pending_goto.set(Some(PendingGoto { id, path: first.clone(), line: p.caret.0, col: p.caret.1 }));
    }
}

/// Sets up a torn-off window (FR-B5): the main window's state, with tabs, a find bar, a palette, menus
/// and a caret of its own. `None` when the main window is gone, which closes this one with it.
fn init_torn_off(editor: &crate::app::open_editors::OpenEditor) -> bool {
    let own = use_hook(|| {
        let main = crate::app::open_editors::window_of(editor.main_key()).and_then(shared_in)?;
        let root = dioxus_compose::html::prelude::dioxus_core::ScopeId::ROOT;
        dioxus_compose::current_window().set_zoom_level(crate::app::services::services().ui.prefs.get_untracked().editor_zoom_level);
        // Leaving the window is an auto-save moment (FR-L31.6), and the main page acts on it.
        let revision = main.revision;
        crate::app::open_editors::on_window_change(move || crate::app::editor_host::redraw(revision));
        let (mut tabs, mut goto, mut focus) = (EditorTabs::default(), None, None);
        if let Some(handed) = super::editor_torn::take_handed(editor.key) {
            goto = handed.caret.map(|(line, col)| PendingGoto { id: 1, path: handed.tab.path().to_owned(), line, col });
            // The keyboard goes with the tab (FR-L31.29).
            focus = Some(handed.tab.path().to_owned());
            tabs.put(handed.tab, 0);
        }
        Some(Shared {
            window: crate::app::open_editors::current(),
            tabs: Signal::new_in_scope(tabs, root),
            find: FindState::new_in(root),
            palette_open: Signal::new_in_scope(false, root),
            palette_mode: Signal::new_in_scope(crate::app::ui::palette::Mode::Commands, root),
            palette_query: Signal::new_in_scope(String::new(), root),
            palette_sel: Signal::new_in_scope(0, root),
            picker_scroll: Rc::new(RefCell::new(PickerScroll::default())),
            position: Signal::new_in_scope((1, 1), root),
            menu_open: Signal::new_in_scope(false, root),
            tab_menu: Signal::new_in_scope(None, root),
            tab_drop: Signal::new_in_scope(None, root),
            close_confirm: Signal::new_in_scope(None, root),
            // The terminal and its paste question are the main window's; this one has no panel for them.
            term_paste_confirm: Signal::new_in_scope(Default::default(), root),
            pending_goto: Signal::new_in_scope(goto, root),
            pending_focus: Rc::new(RefCell::new(focus)),
            next_goto_id: Signal::new_in_scope(2, root),
            last_goto_id: Rc::new(RefCell::new(0)),
            last_find_cmd: Rc::new(RefCell::new(0)),
            ..main
        })
    });
    let ready = own.is_some();
    SHARED.with(|s| *s.borrow_mut() = own);
    ready
}

/// The state of `window`'s page, once it was drawn.
pub(crate) fn shared_in(window: u32) -> Option<Shared> {
    if SHARED.has(window) { SHARED.with_in(window, |s| s.borrow().clone()) } else { None }
}

/// Opens `paths` as full tabs in order and makes the first one current: the tabs the `editor`
/// review route asks for (FR-L37 (b)). Pure, for tests.
pub fn open_preview_tabs_in(tabs: &mut EditorTabs, paths: &[String]) {
    for path in paths {
        tabs.open(path);
    }
    if let Some(first) = paths.first() {
        tabs.activate(first);
    }
}

pub(crate) fn join_path(dir: &str, name: &str) -> String {
    if dir == "/" { format!("/{name}") } else if dir.is_empty() { name.to_string() } else { format!("{}/{name}", dir.trim_end_matches('/')) }
}

/// The open files whose edits are not saved.
fn unsaved_open_paths(s: &Shared) -> Vec<String> {
    let bridge = s.bridge.borrow();
    let uris = s.uris.borrow();
    let mut paths: Vec<String> = s.windows().iter().flat_map(|w| w.tabs.read().paths().into_iter().map(str::to_owned).collect::<Vec<_>>()).collect();
    // A file edited in a diff without a tab of its own counts too (FR-L31.10).
    if let Some(rel) = s.scm.working_diff_path() {
        let abs = join_path(&s.folder, &rel);
        if !paths.contains(&abs) {
            paths.push(abs);
        }
    }
    paths.retain(|p| uris.get(p).and_then(|u| bridge.document(u)).is_some_and(|d| d.dirty));
    paths
}

/// An edit makes a preview tab permanent, as in Code-OSS (FR-L31.5). The tab signal is written only when the
/// tab is a preview, so typing does not redraw the strip on every key.
fn keep_edited_tab(s: &Shared, path: &str) {
    let preview = s.tabs.read().is_preview(path);
    if preview {
        let mut tabs = s.tabs;
        tabs.write().keep_open(path);
    }
}

pub const WEBVIEW_TAB_PREFIX: &str = "ember-webview:";

pub fn webview_tab_path(handle: &str) -> String {
    format!("{WEBVIEW_TAB_PREFIX}{handle}")
}

pub fn is_webview_tab(path: &str) -> bool {
    path.starts_with(WEBVIEW_TAB_PREFIX)
}

pub fn webview_handle_from_tab(path: &str) -> Option<&str> {
    path.strip_prefix(WEBVIEW_TAB_PREFIX)
}

pub fn webview_pane_for_tab(s: &Shared, path: &str) -> Option<crate::editor::webview::WebviewPane> {
    let handle = webview_handle_from_tab(path)?;
    s.bridge.borrow().webview_panes().get(handle).cloned()
}

pub fn post_webview_message(s: &Shared, handle: &str, message: crate::editor_conn::webview::WebviewMessage) {
    s.host.send(HostCommand::Webview(crate::editor::webview::WebviewEvent::Message {
        handle: handle.to_string(),
        message,
    }));
}

pub fn set_webview_state(s: &Shared, handle: &str, state: &str) {
    s.host.send(HostCommand::Webview(crate::editor::webview::WebviewEvent::State {
        handle: handle.to_string(),
        state: state.to_string(),
    }));
}

pub fn set_webview_ready(s: &Shared, handle: &str) {
    s.host.send(HostCommand::Webview(crate::editor::webview::WebviewEvent::Ready {
        handle: handle.to_string(),
    }));
}

fn pos(p: compose_rust::code::Position) -> WidgetPos { WidgetPos::new(p.line, p.column) }
fn send(s: &Shared, event: Option<(crate::editor_conn::uri::UriComponents, u64, crate::editor::WidgetEvent)>) {
    if let Some((uri, generation, event)) = event { s.host.send(HostCommand::Widget(uri, generation, event)); }
}
fn editor_pane() -> Element {
    let s = shared();
    // The editor fills the box the page's layout gave this tree. Until the first layout the
    // box is empty, and a CodeEditor measured without a limit would abort the renderer.
    let (box_w, box_h) = dioxus_compose::use_widget_box();
    let _mounts = use_hook(|| std::rc::Rc::new(MountGuard(PANE_VIEW)));
    if box_w <= 0.0 || box_h <= 0.0 {
        forget_mount();
        return rsx! {};
    }
    let _ = *s.revision.read();
    let _ = s.tabs.read();
    let active = s.current_document(&s.bridge.borrow()).map(|d| (d.uri.clone(), d.generation));
    match &active {
        Some((uri, generation)) => { report_mount(&s, uri, *generation); }
        None => forget_mount(),
    }
    // After the mount is reported, so the copy carries the widget's numbering.
    let doc = s.current_document(&s.bridge.borrow()).cloned();
    let Some(doc) = doc else { return rsx! {}; };
    let generation = doc.generation;
    let uri = doc.uri.clone();
    let handle = dioxus_compose::use_code_editor();
    // SPEC FR-E3 (#32 phase A step 7): a new hover asks the editor where its position is drawn;
    // the answer places the card ([`hover_card`]).
    if let Some(hover) = doc.hover.as_ref() {
        let key = crate::app::ui::editor::hover_key(generation, hover);
        if HOVER_ASKED.with(|cell| cell.get()) != Some(key) {
            HOVER_ASKED.with(|cell| cell.set(Some(key)));
            let revision = s.revision;
            handle.query_position_rect(compose_rust::code::Position::new(key.1, key.2), move |rect| {
                set_hover_rect(key, rect);
                crate::app::editor_host::redraw(revision);
            });
        }
    } else {
        HOVER_ASKED.with(|cell| cell.set(None));
    }
    // FR-L31.42: the debug hover's card is placed the same way.
    super::editor_debug_hover::view::place(&s, &uri, &handle);
    super::editor_debug::place_breakpoint_editor(&s, &uri, &handle);
    let version = {
        let mut map = s.editor_versions.borrow_mut();
        let current = map.entry(generation).or_insert(doc.version);
        *current = (*current).max(doc.version);
        // The widget counts from its own base after a remount; every version handed to it is in that numbering.
        doc.widget_version_of(*current)
    };
    if let Some(cmd) = s.find.cmd.read().clone() {
        let mut last_cmd = s.last_find_cmd.borrow_mut();
        if *last_cmd != cmd.id {
            *last_cmd = cmd.id;
            use compose_rust::code::{CodeRange, Position};
            if let Some(m) = cmd.goto {
                handle.select(version, Position::new(m.line, m.start), Position::new(m.line, m.end));
                handle.reveal(version, CodeRange::of(m.line, m.start, m.line, m.end), compose_rust::schema::RevealAlign::Center);
            }
            for (i, (m, text)) in cmd.replacements.iter().enumerate() {
                handle.edit(i as u32 + 1, version, CodeRange::of(m.line, m.start, m.line, m.end), text.clone());
            }
        }
    }
    if let Some(goto) = s.pending_goto.read().clone()
        && goto.path == doc.uri.path {
            let mut last_goto = s.last_goto_id.borrow_mut();
            if *last_goto != goto.id {
                *last_goto = goto.id;
                use compose_rust::code::{CodeRange, Position};
                let pos = Position::new(goto.line, goto.col);
                handle.select(version, pos, pos);
                handle.reveal(version, CodeRange::of(goto.line, goto.col, goto.line, goto.col), compose_rust::schema::RevealAlign::Center);
                let mut pos_sig = s.position;
                pos_sig.set((goto.line as usize + 1, goto.col as usize + 1));
                // The preview script captures a connected editor after this line (FR-L37 (e)).
                if crate::app::capture::ON {
                    tracing::info!("the editor shows the asked line");
                }
            }
        }
    // FR-L31.29: a file chosen to be edited has the keyboard as soon as its editor is on screen.
    if s.pending_focus.borrow_mut().take_if(|path| *path == doc.uri.path).is_some() {
        handle.focus();
    }
    // #895: a completion or code actions list asked for with the caret scrolled away has the
    // editor reveal the caret first (Code-OSS's `revealPosition`), then opens at its new rectangle.
    if crate::app::ui::editor_language::view::take_caret_reveal() {
        let (line, col) = *s.position.peek();
        handle.reveal(version, crate::app::ui::editor_language::caret_reveal_range(line, col), compose_rust::schema::RevealAlign::Nearest);
    }
    // Edits the session asks for (an accepted completion, formatting, a rename, a code action) go to
    // the widget, which applies them as the reader's own and reports them back as changes.
    for command in s.bridge.borrow_mut().take_pending_edits(&doc.uri) {
        use compose_rust::code::CodeRange;
        match command {
            crate::editor::WidgetCommand::EditCode { request_id, base_version, range, text } => {
                handle.edit(request_id, base_version, CodeRange::of(range.start.line, range.start.col, range.end.line, range.end.col), text);
            }
            crate::editor::WidgetCommand::InsertSnippet { base_version, range, snippet } => {
                handle.insert_snippet(base_version, CodeRange::of(range.start.line, range.start.col, range.end.line, range.end.col), snippet);
            }
            crate::editor::WidgetCommand::SetText { .. } => {}
        }
    }
    let gutter_decorations = {
        let current_path = s.tabs.read().current_path().map(str::to_string);
        if let Some(abs_path) = current_path {
            s.scm.gutter_decorations(&s.folder, &abs_path, &doc.text, version)
        } else {
            compose_rust::code::GutterDecorations::default()
        }
    };
    let gutter_decorations = super::editor_debug::gutter(&s, &uri, &doc.text, version, gutter_decorations);
    // FR-L31.42: the line a thread is stopped at is tinted over the document's own decorations.
    let decorations = super::editor_debug::decorations(&s, &uri, version, compose_rust::code::Decorations::from_bytes(doc.decoration_bytes.clone()));
    let document_key = crate::app::ui::editor::document_key(&s.computer, &s.folder, &uri);
    // FR-L31.17: `editor.wordWrap`, for the document's language.
    let word_wrap = crate::app::ui::editor_settings::word_wrap(&s.host.state.lock().unwrap().settings.editor(Some(&doc.language_id)));
    let change_s = s.clone(); let change_uri = uri.clone();
    let save_s = s.clone(); let save_uri = uri.clone();
    let hover_s = s.clone(); let hover_uri = uri.clone();
    let click_s = s.clone(); let click_uri = uri.clone();
    let fold_s = s.clone(); let fold_uri = uri.clone();
    let pointer_uri = uri.clone();
    let selection_s = s.clone(); let selection_uri = uri;
    let key_s = s.clone(); let pointer_s = s.clone(); let caret_s = s.clone();
    let syntax_spans = crate::app::ui::editor::syntax_spans_at(&doc.syntax, doc.widget_version_of(doc.syntax.version));
    rsx! { CodeEditor {
        key: "{generation}", width: Some(box_w), height: Some(box_h), handle,
        text: doc.text, decorations, syntax_spans, folds: crate::app::ui::editor::folds_from(&doc.folds, doc.widget_base), tab_width: Some(doc.tab_width),
        gutter_decorations,
        // FR-B5: the undo history follows the document to another window (compose-rust#1296).
        document_key: Some(document_key),
        // FR-L31.27: the mockup's code type, row pitch and line number column (`editor.css:2`, `:71`).
        font_size: Some(crate::app::ui::fonts::CODE_FONT_SIZE), line_height: Some(crate::app::ui::fonts::CODE_LINE_HEIGHT),
        gutter_min_width: Some(crate::app::ui::fonts::CODE_GUTTER_MIN_WIDTH), gutter_padding: Some(crate::app::ui::fonts::CODE_GUTTER_PADDING), text_inset: Some(crate::app::ui::fonts::CODE_TEXT_INSET),
        // FR-L31.27 (#477): the fold and change columns stay on every file, so the text starts at
        // one column, and the mockup's 8px above the first line and below the last scrolls with it.
        fixed_gutter_columns: crate::app::ui::fonts::CODE_FIXED_GUTTER_COLUMNS,
        content_padding_dp: Some(crate::app::ui::fonts::CODE_CONTENT_PADDING),
        // FR-L31.27 (compose-rust#1078): `->` and `=>` as separate glyphs, as the mockup and Code-OSS draw them.
        font_feature_settings: crate::app::ui::fonts::CODE_FONT_FEATURES, word_wrap,
        colors: crate::app::ui::fonts::CODE_EDITOR_COLORS,
        // FR-L31.13: the language chords from the focused code (compose-rust#554), Cmd/Ctrl+click to a
        // definition (compose-rust#555) and the caret a list opens under (compose-rust#553).
        on_key_preview: move |e: compose_rust::KeyEvent| crate::app::ui::editor_language::view::code_key(&key_s, &e),
        // FR-L31.42: a menu request over the gutter opens the breakpoint menu (compose-rust#1169).
        pointer_kinds: Some(compose_rust::PointerKinds::DOWN | compose_rust::PointerKinds::CONTEXT_MENU),
        on_code_pointer: move |e: compose_rust::code::CodePointer| {
            if !super::editor_debug::gutter_pointer(&pointer_s, &pointer_uri, &e) {
                crate::app::ui::editor_language::view::code_pointer(&pointer_s, &e);
            }
        },
        on_caret_rect: move |e: compose_rust::code::CaretRect| crate::app::ui::editor_language::view::set_caret_rect(&caret_s, e.rect),
        on_change: move |e: compose_rust::code::CodeChange| { keep_edited_tab(&change_s, &change_uri.path); let event = change_s.bridge.borrow_mut().on_code_changed(&change_uri, e.version, WidgetRange::new(pos(e.range.start), pos(e.range.end)), e.text); if let Some((_, _, WidgetEvent::CodeChanged { version, .. })) = &event { change_s.editor_versions.borrow_mut().insert(generation, *version); } send(&change_s, event); crate::app::ui::editor_states::view::edited(&change_s, &change_uri.path); },
        on_save: move |e: compose_rust::code::SaveRequest| { if !crate::app::ui::editor_states::view::manual_save_allowed(&save_s, &save_uri.path) { return; } let event = save_s.bridge.borrow().on_save_requested(&save_uri, e.version); send(&save_s, event); save_s.scm.refresh(); },
        // FR-L31.42: while a thread is stopped the debug hover takes the rest first (Code-OSS shows it
        // instead of the language hover).
        on_hover: move |e: compose_rust::code::CodeHover| { let phase = match e.phase { compose_rust::schema::HoverPhase::Rest => EditorHoverPhase::Rest, _ => EditorHoverPhase::Leave }; if super::editor_debug_hover::view::code_hover(&hover_s, &hover_uri, e.decoration.unwrap_or(0), pos(e.position), phase, e.modifiers.alt()) { return; } let event = hover_s.bridge.borrow().on_code_hovered(&hover_uri, e.decoration.unwrap_or(0), pos(e.position), phase); send(&hover_s, event); },
        on_decoration_click: move |id| {
            if !super::editor_debug::activate_gutter(&click_s, &click_uri, id) {
                let event = click_s.bridge.borrow().on_decoration_activated(&click_uri, id);
                send(&click_s, event);
            }
        },
        on_fold_change: move |e: compose_rust::code::FoldChange| { let event = fold_s.bridge.borrow_mut().on_fold_changed(&fold_uri, e.start_line, e.collapsed); send(&fold_s, event); let mut rev = fold_s.revision; *rev.write() += 1; },
        on_selection_change: move |e: compose_rust::code::SelectionChange| { crate::app::ui::editor_language::view::caret_moved(); let mut position = selection_s.position; position.set((e.active.line as usize + 1, e.active.column as usize + 1)); let mut find_sel = selection_s.find.selection; find_sel.set(((e.anchor.line, e.anchor.column), (e.active.line, e.active.column))); let event = selection_s.bridge.borrow().on_selection_changed(&selection_uri, e.version, pos(e.anchor), pos(e.active)); send(&selection_s, event); },
    } }
}

/// The Compose side of the editor window (#301): the root fills the window and holds the HTML
/// page in an `HtmlView`, as the workbench chrome does.
pub mod view {
    use dioxus_compose::prelude::*;

    #[component]
    pub fn EditorRoot() -> Element {
        root_with(super::page::app)
    }

    /// The root around `page`: the editor's stylesheets, filling the window.
    pub(crate) fn root_with(page: fn() -> Element) -> Element {
        rsx! {
            HtmlView { app: page, config: Some(super::page::config as fn() -> dioxus_compose::html::HtmlConfig), fill_max_height: true }
        }
    }
}

pub mod page {
    use dioxus_compose::html::prelude::dioxus_elements::input_data::MouseButton;
    use dioxus_compose::html::prelude::dioxus_elements::point_interaction::{InteractionLocation, ModifiersInteraction, PointerInteraction};
    use dioxus_compose::html::prelude::dioxus_elements::{Key, Modifiers, ScrollBehavior};
    use dioxus_compose::html::prelude::dioxus_signals::{ReadableExt, WritableExt};
    use dioxus_compose::html::prelude::*;
    use std::collections::HashMap;
    use std::sync::Arc;
    use crate::app::terminal_stream::{self, ChangeCallback, TerminalHandle, TerminalState};
    use crate::app::ui::editor_terminals as terms;
    use super::{
        base_name, editor_pane, is_webview_tab, join_path, now_ms, position_text, send, shared,
        webview_handle_from_tab, webview_pane_for_tab, webview_tab_path, BridgeAction, TabMenu,
        HostCommand, Shared, DOUBLE_SHIFT,
    };
    use crate::app::ui::editor::{
        action_for_key, agent_status_text, apply_action, tooltip_text, Side, Stripes, ToolWindow,
    };
    use crate::app::ui::editor_windows::{drop_mark, DetachGesture, GestureOutcome, Point as DragPoint, Rect as DragRect};
    use crate::app::ui::keymap::{Action, Chord, Keymap, Os};

    use crate::app::ui::project::{project_boxes, status_pill, SOON};

    /// The mockup's tokens and editor screen styles.
    pub fn config() -> HtmlConfig {
        HtmlConfig {
            stylesheets: vec![
                // The mockup's dark tokens hang on `:root[data-theme=dark]`; here the page's own container
                // carries the attribute, so the selector is the attribute alone.
                include_str!("../../../assets/editor/style.css").replace(":root[data-theme=dark]", "[data-theme=dark]"),
                include_str!("../../../assets/editor/editor.css").to_string(),
                include_str!("../../../assets/editor/page.css").to_string(),
            ],
            resources: Some(Box::new(crate::app::ui::editor_icons::IconResolver::default())),
            ..HtmlConfig::default()
        }
    }

    /// The page of the editor window it runs in: the shell registered the window with its editor
    /// before building this tree (FR-L31).
    pub fn app() -> Element {
        let window = crate::app::open_editors::current();
        let editor = crate::app::open_editors::editor_in(window).expect("the shell registers an editor window before its tree is built");
        if editor.auxiliary.is_some() {
            return if super::init_torn_off(&editor) { torn_off_page() } else { rsx! {} };
        }
        super::init(editor.target);
        workbench_page()
    }

    /// The key's name as the keymap table writes it.
    pub(crate) fn key_name(key: &Key) -> String {
        match key {
            Key::Character(c) => c.clone(),
            Key::Escape => "Esc".to_string(),
            other => format!("{other:?}"),
        }
    }

    /// What a key does on the page: the keymap's action, with the user's `keybindings.json` read on
    /// top of it (FR-L31.17). `Default` here means the key runs nothing. The page's key handler and the
    /// terminal's (which asks whether a key goes on to the page, #1133) both read it.
    pub(crate) fn page_key_resolution(s: &Shared, keymap: Keymap, name: &str, m: Modifiers) -> crate::app::ui::editor_settings::KeyResolution {
        use crate::app::ui::editor_settings::KeyResolution;
        let (ctrl, shift, alt, meta) = (m.contains(Modifiers::CONTROL), m.contains(Modifiers::SHIFT), m.contains(Modifiers::ALT), m.contains(Modifiers::META));
        let default_action = action_for_key(keymap, Os::current(), name, ctrl, shift, alt, meta);
        let user_rules = s.host.state.lock().unwrap().settings.keybindings.clone();
        let resolution = if user_rules.is_empty() {
            KeyResolution::Default
        } else {
            let chord = crate::app::ui::editor::chord_from_key(name, ctrl, shift, alt, meta);
            crate::app::ui::editor_settings::resolve_key(&user_rules, &chord, default_action)
        };
        match (resolution, default_action) {
            (KeyResolution::Default, Some(action)) => KeyResolution::Action(action),
            (resolution, _) => resolution,
        }
    }

    /// What a key pressed in the integrated terminal would do on the page, for
    /// [`crate::app::ui::keymap::terminal_keeps_key`] (#1133): the chord, the keymap and what it runs.
    pub(crate) fn terminal_page_key(s: &Shared, name: &str, m: Modifiers) -> (Keymap, Chord, crate::app::ui::keymap::PageKey) {
        use crate::app::ui::editor_settings::KeyResolution;
        use crate::app::ui::keymap::PageKey;
        let (ctrl, shift, alt, meta) = (m.contains(Modifiers::CONTROL), m.contains(Modifiers::SHIFT), m.contains(Modifiers::ALT), m.contains(Modifiers::META));
        let keymap = *s.keymap.peek();
        let page = match page_key_resolution(s, keymap, name, m) {
            KeyResolution::Action(action) => PageKey::Action(action),
            KeyResolution::Command(id) => PageKey::Command(id),
            KeyResolution::Default | KeyResolution::Unbound => {
                if crate::app::ui::editor_language::action_for_key(name, ctrl, shift, alt, meta).is_some() {
                    PageKey::Editor
                } else {
                    PageKey::Nothing
                }
            }
        };
        (keymap, crate::app::ui::editor::chord_from_key(name, ctrl, shift, alt, meta), page)
    }

    fn notice(text: impl Into<String>) {
        crate::app::ui::cr::notice::post(text);
    }

    /// Open the find bar, or refocus the query field when already open.
    pub fn open_find_bar(s: &Shared) -> bool {
        if s.current_document(&s.bridge.borrow()).is_none() {
            notice("찾을 파일이 열려 있지 않습니다");
            return false;
        }
        let mut open = s.find.open;
        let shown = *open.peek();
        open.set(true);
        focus_field(s, "find", shown);
        true
    }

    /// Do a keymap action. Closing a tab also tells the host; an action the editor cannot do
    /// says it is not ready.
    fn run_action(s: &Shared, action: Action) {
        if action == Action::FindInFile {
            open_find_bar(s);
            return;
        }
        if matches!(action, Action::FindInFiles | Action::ReplaceInFiles) {
            crate::app::ui::editor_search::view::open(s, action == Action::ReplaceInFiles);
            return;
        }
        if action == Action::Save {
            save_current(s);
            return;
        }
        if action == Action::Format {
            crate::app::ui::editor_language::view::run(s, crate::app::ui::editor_language::LangAction::Format);
            return;
        }
        // FR-L31.42: F5 and Shift+F5 (Code-OSS's debug start/continue and stop).
        if action == Action::Debug {
            crate::app::ui::editor_debug::start_or_continue(s);
            return;
        }
        if action == Action::Stop {
            crate::app::ui::editor_debug::stop(s);
            return;
        }
        // Ctrl+F5: Run Without Debugging (`workbench.action.debug.run`).
        if action == Action::RunConfig {
            crate::app::ui::editor_debug::run_without_debugging(s);
            return;
        }
        // F9: Toggle Breakpoint (`editor.debug.action.toggleBreakpoint`).
        if action == Action::ToggleBreakpoint {
            crate::app::ui::editor_debug::toggle_at_caret(s);
            return;
        }
        if action == Action::Ask {
            let mut stripes = s.stripes;
            if !stripes.read().is_selected(ToolWindow::Agent) {
                stripes.write().show(ToolWindow::Agent);
            }
            if let Some(path) = s.tabs.read().current_path().map(str::to_owned) {
                let (anchor, active) = *s.find.selection.read();
                let context = if anchor != active {
                    let start = (anchor.0.min(active.0) + 1) as usize;
                    let end = (anchor.0.max(active.0) + 1) as usize;
                    crate::app::ui::editor_agent::format_selection_context(&path, &s.folder, start, end)
                } else {
                    crate::app::ui::editor_agent::format_file_context(&path, &s.folder)
                };
                s.agent.attach_context(context);
            }
            return;
        }
        // Settings (FR-L31.17): the view is a tab, the two files open as documents.
        match action {
            Action::Settings => return crate::app::ui::editor_settings::view::open(s),
            Action::SettingsJson => return crate::app::ui::editor_settings::view::open_file(s, crate::app::ui::editor_settings::SettingsFile::User),
            Action::KeybindingsJson => return crate::app::ui::editor_settings::view::open_file(s, crate::app::ui::editor_settings::SettingsFile::Keybindings),
            _ => {}
        }
        if let Some(mode) = crate::app::ui::palette::mode_for(action, *s.keymap.read()) {
            open_palette(s, mode);
            return;
        }
        let saved_zoom = crate::app::services::services().ui.prefs.get_untracked().editor_zoom_level;
        if let Some(level) = crate::app::ui::editor_actions::zoom_level_after(action, saved_zoom) {
            dioxus_compose::current_window().set_zoom_level(level);
            crate::app::services::services().ui.update_prefs(|p| p.editor_zoom_level = level);
            return;
        }
        if action == Action::NewTerminal {
            let mut stripes = s.stripes;
            stripes.write().show(ToolWindow::Terminal);
            return;
        }
        if action == Action::MaximizeTool {
            let mut bottom_max = s.bottom_max;
            let max = *bottom_max.read();
            let mut stripes = s.stripes;
            let next = crate::app::ui::editor_actions::toggle_maximized_panel(&mut stripes.write(), max);
            bottom_max.set(next);
            return;
        }
        if action == Action::ReopenClosed {
            let mut tabs = s.tabs;
            let reopened = tabs.write().reopen_closed();
            match reopened {
                Some(path) => {
                    open_tab_file(s, &path);
                }
                None => notice("다시 열 편집기가 없습니다"),
            }
            return;
        }
        if matches!(action, Action::NextTab | Action::PrevTab) {
            let next = {
                let mut tabs = s.tabs;
                if action == Action::NextTab { tabs.write().next_tab() } else { tabs.write().prev_tab() }
            };
            if let Some(path) = next {
                s.scm.close_diff();
                let mut recent = s.recent_files;
                record_recent_file(&mut recent, &path);
                if let Some(handle) = webview_handle_from_tab(&path) {
                    s.host.send(HostCommand::Webview(crate::editor::webview::WebviewEvent::ViewState {
                        handle: handle.to_string(),
                        visible: true,
                        active: true,
                        position: 1,
                    }));
                } else {
                    s.host.send(HostCommand::Focus(path));
                }
            }
            return;
        }
        if action == Action::Close {
            // Bound first: the read guard must be gone before `sync_dirty` writes the tabs.
            let current = s.tabs.read().current_path().map(str::to_owned);
            if let Some(path) = current {
                sync_dirty(s);
                let request = s.tabs.read().close_request(&path);
                request_close(s, request);
                return;
            }
        }
        let mut tabs = s.tabs;
        let mut stripes = s.stripes;
        let closing = if action == Action::Close { tabs.read().current_path().map(str::to_owned) } else { None };
        let handled = {
            let mut t = tabs.write();
            let mut st = stripes.write();
            apply_action(action, &mut t, &mut st)
        };
        if let Some(path) = closing.filter(|_| handled) {
            s.host.send(HostCommand::Close(path));
            let next = tabs.read().current_path().map(str::to_owned);
            if let Some(next) = next { s.host.send(HostCommand::Focus(next)); }
        }
        if !handled {
            notice(crate::app::ui::editor_actions::not_ready_notice(action));
        }
        if handled && matches!(action, Action::Commit | Action::Git) && stripes.read().selected(Side::Left).is_some() {
            s.scm.refresh();
        }
    }

    /// Saves the document in the active tab: the same request the editor widget sends for its own Cmd+S, for
    /// when the key reaches the page instead of the widget. The session saves the text it holds, so the
    /// request carries no version.
    fn save_current(s: &Shared) {
        let current = s.tabs.read().current_path().map(str::to_owned);
        // The working tree of a diff being edited is saved instead, while it covers the editor area (FR-L31.10).
        let editing = s.scm.editable_diff_path(current.as_deref()).map(|rel| join_path(&s.folder, &rel));
        let current = crate::app::ui::editor_scm::save_target(current.as_deref(), editing);
        let uri = current.and_then(|p| s.uris.borrow().get(&p).cloned());
        match uri {
            Some(uri) if !crate::app::ui::editor_states::view::manual_save_allowed(s, &uri.path) => {}
            Some(uri) => send(s, s.bridge.borrow().on_save_requested(&uri, 0)),
            None => notice("저장할 파일이 열려 있지 않습니다"),
        }
    }

    /// Copies the unsaved marks of the open documents into the tab model, so a close request knows which
    /// tabs are dirty (the session reports them to the bridge).
    pub(crate) fn sync_dirty(s: &Shared) {
        let flags: Vec<(String, bool)> = {
            let bridge = s.bridge.borrow();
            let uris = s.uris.borrow();
            s.tabs
                .read()
                .paths()
                .into_iter()
                .map(|p| (p.to_owned(), uris.get(p).and_then(|u| bridge.document(u)).is_some_and(|d| d.dirty)))
                .collect()
        };
        let stale = { let tabs = s.tabs.read(); flags.iter().any(|(p, d)| tabs.is_dirty(p) != *d) };
        if stale {
            let mut tabs = s.tabs;
            let mut t = tabs.write();
            for (p, d) in flags {
                t.set_dirty(&p, d);
            }
        }
    }

    /// Closes the tabs of `request` at once, or asks first when one of them has unsaved edits (FR-L31.5).
    pub(crate) fn request_close(s: &Shared, request: crate::app::ui::editor::CloseRequest) {
        if request.is_empty() {
            return;
        }
        if request.needs_confirm() {
            let mut confirm = s.close_confirm;
            confirm.set(Some(request));
        } else {
            finish_close(s, &request.paths, request.anchor.as_deref());
        }
    }

    /// Closes `paths`, tells the session, and focuses the tab that is current afterwards.
    pub(crate) fn finish_close(s: &Shared, paths: &[String], anchor: Option<&str>) {
        if paths.is_empty() {
            return;
        }
        let mut tabs = s.tabs;
        tabs.write().close_many(paths, anchor);
        for p in paths {
            if let Some(handle) = webview_handle_from_tab(p) {
                s.host.send(HostCommand::Webview(crate::editor::webview::WebviewEvent::Closed {
                    handle: handle.to_string(),
                }));
            } else {
                s.host.send(HostCommand::Close(p.clone()));
            }
        }
        settle_tabs(s);
    }

    /// After tabs left a window: the session hears which file is current now, and a torn-off window
    /// with no tab left closes (FR-B5).
    pub(crate) fn settle_tabs(s: &Shared) {
        let next = s.tabs.peek().current_path().map(str::to_owned);
        if next.is_none() {
            crate::app::ui::editor_torn::close_if_torn_off(s.window);
        }
        if let Some(next) = next {
            if let Some(handle) = webview_handle_from_tab(&next) {
                s.host.send(HostCommand::Webview(crate::editor::webview::WebviewEvent::ViewState {
                    handle: handle.to_string(),
                    visible: true,
                    active: true,
                    position: 1,
                }));
            } else {
                s.host.send(HostCommand::Focus(next));
            }
        }
    }

    /// The answer to the unsaved-changes question. 저장 sends the saves and closes the clean tabs now; each
    /// dirty tab closes when its save succeeds (`save_result`) and stays open and dirty when it fails, as in
    /// Code-OSS. 저장 안 함 closes them all; 취소 none.
    fn answer_close(s: &Shared, choice: crate::app::ui::editor::DirtyChoice) {
        let mut confirm = s.close_confirm;
        let Some(request) = confirm.read().clone() else { return };
        confirm.set(None);
        // The version each save is asked at: an edit after it keeps the tab open (`save_result`).
        let versions: HashMap<String, u32> = {
            let bridge = s.bridge.borrow();
            let uris = s.uris.borrow();
            request.dirty.iter().filter_map(|p| uris.get(p).and_then(|u| bridge.document(u)).map(|d| (p.clone(), d.version))).collect()
        };
        let now = { let mut tabs = s.tabs; tabs.write().begin_close(&request, choice, |p| versions.get(p).copied()) };
        if choice == crate::app::ui::editor::DirtyChoice::Save {
            for p in &request.dirty {
                let uri = s.uris.borrow().get(p).cloned();
                let event = uri.and_then(|uri| s.bridge.borrow().on_save_requested(&uri, 0));
                match event {
                    Some(event) => send(s, Some(event)),
                    // No document to save: the tab stays open, as after a failed save.
                    None => { let mut tabs = s.tabs; tabs.write().save_finished(p, crate::app::ui::editor::SaveOutcome { ok: false, version: None, dirty: true }); }
                }
            }
        }
        finish_close(s, &now, request.anchor.as_deref());
    }

    /// A save finished: a tab that waited on it to close closes on success when its document is still at
    /// the saved version and clean, and stays open otherwise. Called after the session's updates of the
    /// same batch are applied, so the unsaved mark that follows `Saved` is already in the bridge.
    fn save_result(s: &Shared, path: &str, ok: bool) {
        let (version, dirty) = {
            let bridge = s.bridge.borrow();
            let uris = s.uris.borrow();
            match uris.get(path).and_then(|u| bridge.document(u)) {
                Some(d) => (Some(d.version), d.dirty),
                None => (None, true),
            }
        };
        let outcome = crate::app::ui::editor::SaveOutcome { ok, version, dirty };
        let close = { let mut tabs = s.tabs; tabs.write().save_finished(path, outcome) };
        if close {
            finish_close(s, &[path.to_string()], None);
        }
    }

    /// Opens a file as the preview tab (a single click in the explorer or the search results); the
    /// preview it replaces is closed in the session.
    /// Returns the window that shows it.
    pub(crate) fn open_preview(s: &Shared, path: &str) -> Shared {
        let s = s.window_for(path);
        let mut tabs = s.tabs;
        // The reader stays in the list, and an earlier file's editor no longer takes the keyboard.
        s.pending_focus.borrow_mut().take();
        let replaced = tabs.write().open_preview(path);
        if let Some(old) = replaced {
            s.host.send(HostCommand::Close(old));
        }
        s.open_errors.borrow_mut().remove(path);
        s.host.send(HostCommand::Open(path.to_string()));
        s
    }

    /// Opens a file in a full tab and focuses it (double click, recent or palette selection).
    /// Returns the window that shows it.
    pub(crate) fn open_tab_file(s: &Shared, path: &str) -> Shared {
        let s = s.window_for(path);
        let mut tabs = s.tabs;
        tabs.write().open(path);
        s.open_errors.borrow_mut().remove(path);
        s.host.send(HostCommand::Open(path.to_string()));
        s.host.send(HostCommand::Focus(path.to_string()));
        let mut recent = s.recent_files;
        record_recent_file(&mut recent, path);
        focus_editor(&s, path);
        s
    }

    /// What can hold the keyboard beside the editor. When one of them goes, the keyboard goes with it.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(super) struct Parts {
        left: Option<ToolWindow>,
        bottom: Option<ToolWindow>,
        find: bool,
        palette: bool,
        /// The rename field, or a list of the language features that is typed in.
        sheet: bool,
        /// A tab's menu or one of the file tree's.
        menu: bool,
        /// The question about unsaved changes.
        question: bool,
    }

    impl Parts {
        /// Whether something shown in `before` is gone, with nothing in its place.
        fn closed_since(&self, before: &Parts) -> bool {
            (before.left.is_some() && self.left.is_none())
                || (before.bottom.is_some() && self.bottom.is_none())
                || (before.find && !self.find)
                || (before.palette && !self.palette)
                || (before.sheet && !self.sheet)
                || (before.menu && !self.menu)
                || (before.question && !self.question)
        }
    }

    /// Gives the keyboard back when a tool window, the find bar, the quick open list, a sheet, a menu of
    /// a tab or of the file tree, or the question about unsaved changes has closed (FR-L31.29), whichever button, key or command closed it: to the code editor, as
    /// Code-OSS's `setPanelHidden`, `setSideBarHidden` and `closeFindWidget` do, or to the page when
    /// it shows none (`editor_shown`), so the window's shortcuts keep working. Something that asked
    /// for the keyboard in the same step keeps it. Called by the page on every render.
    fn keyboard_after_closing(s: &Shared, editor_shown: bool) {
        let sel = *s.stripes.read();
        let now = Parts {
            left: sel.selected(Side::Left),
            bottom: sel.selected(Side::Bottom),
            find: *s.find.open.read(),
            palette: *s.palette_open.read(),
            sheet: crate::app::ui::editor_language::view::typed_sheet_up(s),
            menu: s.tab_menu.read().is_some() || crate::app::ui::editor_tree_menu::open_menu().is_some(),
            question: s.close_confirm.read().is_some(),
        };
        // The tree's name field and its question about a deletion take the keyboard themselves.
        let tree_asks = s.prompt.read().is_some();
        let before = SHOWN_PARTS.with(|parts| parts.replace(now));
        let asked = KEYBOARD_ASKED.with(|asked| asked.replace(false));
        if !now.closed_since(&before) || asked || now.palette || now.sheet || now.menu || tree_asks || modal_up(s) || s.pending_focus.borrow().is_some() {
            return;
        }
        // Code-OSS's quick input gives the keyboard to what had it before, while that is on screen
        // (`quickInputController.ts` `hide`).
        let from_terminal = before.palette && PALETTE_FROM_TERMINAL.with(|from| from.replace(false));
        if from_terminal && now.bottom == Some(ToolWindow::Terminal) {
            focus_terminal();
            return;
        }
        let path = s.current_document(&s.bridge.borrow()).map(|d| d.uri.path.clone());
        match path {
            Some(path) if editor_shown => focus_editor(s, &path),
            _ => focus_mount(&FIELD_MOUNTS, "page"),
        }
    }

    /// The `onmounted` of a field [`focus_field`] names, and of the page itself (`"page"`).
    pub(crate) fn remember_field(name: &str, data: std::rc::Rc<dioxus_elements::MountedData>) {
        remember_mount(&FIELD_MOUNTS, name.to_string(), data);
    }

    /// Puts the keyboard in the field `name`. `shown`: it is on screen already. One that is made by
    /// the next render takes the keyboard itself (`autofocus`).
    pub(crate) fn focus_field(s: &Shared, name: &str, shown: bool) {
        KEYBOARD_ASKED.with(|asked| asked.set(true));
        s.pending_focus.borrow_mut().take();
        if shown {
            focus_mount(&FIELD_MOUNTS, name);
            crate::app::editor_host::redraw(s.revision);
        }
    }

    /// Gives the editor of `path` the keyboard, now or once the file is open (FR-L31.29).
    pub(crate) fn focus_editor(s: &Shared, path: &str) {
        *s.pending_focus.borrow_mut() = Some(path.to_string());
        crate::app::editor_host::redraw(s.revision);
    }

    fn record_recent_file(recent: &mut super::Signal<Vec<String>>, path: &str) {
        let mut list = recent.read().clone();
        crate::app::ui::palette::record_recent_path(&mut list, path);
        recent.set(list);
    }

    fn open_palette(s: &Shared, mode: crate::app::ui::palette::Mode) {
        let (mut open, mut query, mut sel, mut palette_mode) = (s.palette_open, s.palette_query, s.palette_sel, s.palette_mode);
        // Another list in the place of an open one goes back to where the first was asked from.
        if !*open.read() {
            PALETTE_FROM_TERMINAL.with(|from| from.set(terminal_has_focus()));
        }
        palette_mode.set(mode);
        // The list has the keyboard now, also when a file asked for earlier opens after it.
        s.pending_focus.borrow_mut().take();
        if mode != crate::app::ui::palette::Mode::Commands && mode != crate::app::ui::palette::Mode::GotoLine {
            s.host.send(HostCommand::IndexFiles);
        }
        if mode == crate::app::ui::palette::Mode::GotoLine {
            query.set(":".to_string());
        } else {
            query.set(String::new());
        }
        sel.set(0);
        open.set(true);
    }

    fn close_palette(s: &Shared) {
        let mut open = s.palette_open;
        if *open.read() {
            open.set(false);
            *s.picker_scroll.borrow_mut() = super::PickerScroll::default();
            s.host.send(HostCommand::CancelIndexFiles);
        }
    }

    /// Does what a chosen palette item says: runs the action, or opens the file in a tab.
    fn choose_palette_item(s: &Shared, payload: crate::app::ui::palette::Payload) {
        match payload {
            crate::app::ui::palette::Payload::Action(action) => run_action(s, action),
            crate::app::ui::palette::Payload::File(path) => {
                open_tab_file(s, &path);
            }
            crate::app::ui::palette::Payload::FileAt { path, line, column } => {
                let shown = open_tab_file(s, &path);
                let line0 = line.saturating_sub(1) as u32;
                let col0 = column.unwrap_or(1).saturating_sub(1) as u32;
                if shown.window != s.window {
                    shown.go_to(&path, line0, col0);
                    return;
                }
                let target = crate::app::ui::find::Match { line: line0, start: col0, end: col0 };
                if s.current_document(&s.bridge.borrow()).is_some_and(|d| d.uri.path == path) {
                    find_send(s, Some(target), Vec::new());
                } else {
                    crate::app::ui::editor_search::view::schedule_reveal(&path, target);
                }
                let mut pos_sig = s.position;
                pos_sig.set((line, column.unwrap_or(1)));
            }
            crate::app::ui::palette::Payload::GotoLine { line, column } => {
                let line0 = line.saturating_sub(1) as u32;
                let col0 = column.unwrap_or(1).saturating_sub(1) as u32;
                find_send(s, Some(crate::app::ui::find::Match { line: line0, start: col0, end: col0 }), Vec::new());
                let mut pos_sig = s.position;
                pos_sig.set((line, column.unwrap_or(1)));
                let active = s.current_document(&s.bridge.borrow()).map(|d| d.uri.path.clone());
                if let Some(path) = active {
                    focus_editor(s, &path);
                }
            }
            crate::app::ui::palette::Payload::ExtensionCommand(id) => {
                s.host.send(HostCommand::ExecuteCommand(id));
            }
            // The ⋯ menu's own rows (FR-L31.38) are the window's, not an extension's.
            crate::app::ui::palette::Payload::EditorMenu(cmd) => run_menu_command(s, cmd),
            payload @ (crate::app::ui::palette::Payload::SetEol(_)
            | crate::app::ui::palette::Payload::EncodingAction(_)
            | crate::app::ui::palette::Payload::SetEncoding { .. }
            | crate::app::ui::palette::Payload::SetLanguage(_)
            | crate::app::ui::palette::Payload::IndentationSize(_)
            | crate::app::ui::palette::Payload::SetIndentation(_)
            | crate::app::ui::palette::Payload::Cancel) => choose_format_item(s, payload),
        }
    }

    /// Does a ⋯ menu row chosen in the palette, as the menu's own item does (FR-L31.38).
    fn run_menu_command(s: &Shared, cmd: crate::app::ui::editor_menu::MenuCommand) {
        use crate::app::ui::editor_menu::MenuCommand;
        match cmd {
            MenuCommand::Keymap(k) => {
                let mut keymap_sig = s.keymap;
                keymap_sig.set(k);
                crate::app::services::services().ui.update_prefs(|p| p.keymap = k);
            }
            MenuCommand::AutoSave(mode) => crate::app::ui::editor_states::view::set_auto_save(s, mode),
            MenuCommand::CloseEditor => crate::app::services::services().ui.close_editor(crate::app::open_editors::current()),
        }
    }

    /// The active document's path and its status bar state (format, dirty), for the pickers (FR-L31.7).
    fn active_format(s: &Shared) -> Option<(String, Option<crate::editor::DocumentFormat>, bool)> {
        let path = s.tabs.read().current_path().map(str::to_owned)?;
        let uri = s.uris.borrow().get(&path).cloned()?;
        let bridge = s.bridge.borrow();
        let doc = bridge.document(&uri)?;
        Some((path, doc.format.clone(), doc.dirty))
    }

    /// The active document's own indentation options and the tab size its settings give it, for the
    /// indentation pick.
    fn active_indentation(s: &Shared) -> Option<(crate::editor::Indentation, u32)> {
        let path = s.tabs.read().current_path().map(str::to_owned)?;
        let uri = s.uris.borrow().get(&path).cloned()?;
        let current = s.bridge.borrow().document(&uri)?.effective_indentation();
        let language = s.bridge.borrow().document(&uri).map(|d| d.language_id.clone());
        let configured = s.host.state.lock().unwrap().settings.editor(language.as_deref()).tab_size;
        Some((current, configured))
    }

    /// Open one of the status bar's pickers in the palette sheet, on the current item (FR-L31.7).
    fn open_picker(s: &Shared, mode: crate::app::ui::palette::Mode) {
        if active_format(s).is_none() {
            notice("열린 파일이 없습니다");
            return;
        }
        let (mut open, mut query, mut sel, mut palette_mode) = (s.palette_open, s.palette_query, s.palette_sel, s.palette_mode);
        palette_mode.set(mode);
        query.set(String::new());
        // Follow the current entry until the person moves: the rows may still grow (FR-L31.7).
        sel.set(crate::app::ui::editor_status::FOLLOW_CURRENT);
        open.set(true);
    }

    /// What a picker row does: the next picker, or the change sent to the session (FR-L31.7).
    fn choose_format_item(s: &Shared, payload: crate::app::ui::palette::Payload) {
        use crate::app::ui::palette::{Mode, Payload};
        let Some((path, format, dirty)) = active_format(s) else { return };
        match payload {
            Payload::SetEol(eol) => { s.host.send(HostCommand::SetEol { path, eol }); }
            Payload::EncodingAction(mode) => open_picker(s, Mode::Encoding(mode)),
            Payload::SetEncoding { mode: crate::editor::EncodingMode::Reopen, encoding }
                if *s.palette_mode.read() != Mode::ConfirmReopen(encoding)
                    && crate::app::ui::editor_status::reopen_needs_confirmation(dirty, format.as_ref(), encoding) =>
            {
                open_picker(s, Mode::ConfirmReopen(encoding));
            }
            Payload::SetEncoding { mode, encoding } => { s.host.send(HostCommand::SetEncoding { path, encoding, mode }); }
            Payload::SetLanguage(language_id) => { s.host.send(HostCommand::SetLanguage { path, language_id }); }
            Payload::IndentationSize(kind) => open_picker(s, Mode::IndentationSize(kind)),
            Payload::SetIndentation(action) => { s.host.send(HostCommand::SetIndentation { path, action }); }
            _ => {}
        }
    }

    /// The palette sheet: a search field over the editor's actions, ranked as the query is typed.
    /// Enter does the highlighted one, Escape or a click outside closes it. The design follows the
    /// app's sheet rules in the mockup's tokens (the mockup has no palette).
    fn palette_sheet(s: &Shared, keymap: Keymap) -> Element {
        use crate::app::ui::palette::{
            apply_line_suffix, effective_mode, goto_line_item, highlight_segments, items_for_workbench,
            move_selection, parse_path_line_suffix, placeholder, rank,
        };
        let (_open, mut query, mut sel) = (s.palette_open, s.palette_query, s.palette_sel);
        let base_mode = *s.palette_mode.read();
        let raw_text = query.read().clone();
        let (mode, effective_query) = effective_mode(base_mode, &raw_text);
        let (files, index_running, index_capped, ext_commands) = {
            let state = s.host.state.lock().unwrap();
            (state.file_items.clone(), state.index_running, state.index_capped, state.extension_commands.clone())
        };
        let recent = s.recent_files.read().clone();
        let (items, ranked, line_suffix) = if mode == crate::app::ui::palette::Mode::GotoLine {
            let item = goto_line_item(&effective_query);
            let items = vec![item];
            let ranked = vec![crate::app::ui::palette::Ranked { index: 0, score: 100, matched: Vec::new() }];
            (std::borrow::Cow::Owned(items), ranked, None)
        } else {
            let (file_q, suffix) = parse_path_line_suffix(&effective_query);
            if crate::app::ui::editor_status::is_picker(mode) {
                let format = active_format(s).and_then(|(_, f, _)| f);
                let languages = s.host.state.lock().unwrap().languages.clone();
                let items = match active_indentation(s) {
                    Some((current, configured)) if crate::app::ui::editor_status::is_indentation_pick(mode) => {
                        crate::app::ui::editor_status::indentation_items(mode, current, configured)
                    }
                    _ => crate::app::ui::editor_status::picker_items(mode, format.as_ref(), &languages),
                };
                let ranked = rank(&effective_query, &items);
                (std::borrow::Cow::Owned(items), ranked, None)
            } else {
                let mut items = items_for_workbench(mode, keymap, Os::current(), &s.folder, &files, &ext_commands, &recent);
                if matches!(mode, crate::app::ui::palette::Mode::Commands | crate::app::ui::palette::Mode::Everything) {
                    items.to_mut().extend(crate::app::ui::editor_menu::palette_items(keymap, crate::app::ui::editor_states::view::auto_save(s)));
                }
                let ranked = rank(file_q, &items);
                (items, ranked, suffix)
            }
        };
        let hint_text = placeholder(mode, keymap);
        // A picker renders all rows and asks the renderer to reveal the highlighted row.
        let picker = crate::app::ui::editor_status::is_picker(mode);
        let shown: Vec<_> = ranked.iter().take(if picker { usize::MAX } else { 50 }).cloned().collect();
        let chosen = if picker {
            let format = active_format(s).and_then(|(_, f, _)| f);
            let languages = s.host.state.lock().unwrap().languages.clone();
            match active_indentation(s) {
                Some((current, _)) if crate::app::ui::editor_status::is_indentation_pick(mode) => {
                    let row = if *sel.read() == crate::app::ui::editor_status::FOLLOW_CURRENT {
                        crate::app::ui::editor_status::indentation_initial_selection(mode, current)
                    } else {
                        *sel.read()
                    };
                    row.min(shown.len().saturating_sub(1))
                }
                _ => crate::app::ui::editor_status::resolve_selection(*sel.read(), mode, format.as_ref(), &languages, shown.len()),
            }
        } else {
            (*sel.read()).min(shown.len().saturating_sub(1))
        };
        if picker {
            s.picker_scroll.borrow_mut().select(mode, shown.len(), chosen);
        }
        // A command the editor cannot do yet is listed but does nothing: Enter on it leaves the sheet open.
        let enter_payload = shown
            .get(chosen)
            .filter(|r| items[r.index].enabled)
            .map(|r| apply_line_suffix(items[r.index].payload.clone(), line_suffix));
        let count = shown.len();
        let key_s = s.clone();
        rsx! {
            // FR-L31.29: the list hangs under the find pill (`.ed-findbox` in the top bar is its
            // containing block, `.ed-pal` in page.css places it), and the query row is a row of the
            // popover with a line under it, not a second framed field inside the frame.
            div { class: "ed-menu ed-pal", role: "dialog", "aria-label": "명령 팔레트",
                div { class: "ed-palq",
                    {icon_tone("search", 16, "muted")}
                    input {
                        "aria-label": "{crate::app::ui::palette::search_label(mode)}", placeholder: "{hint_text}", value: "{raw_text}", autofocus: true,
                        oninput: move |event| {
                            // Only a changed query moves the highlight back to the top, so an input event that
                            // repeats the text (focus, mount) keeps a picker on its current row.
                            let value = event.value();
                            if value != *query.read() { query.set(value); sel.set(0); }
                        },
                        onkeydown: move |event| {
                            match event.key() {
                                Key::Escape => { event.stop_propagation(); close_palette(&key_s); }
                                Key::ArrowDown => { event.stop_propagation(); sel.set(move_selection(chosen, count, true)); }
                                Key::ArrowUp => { event.stop_propagation(); sel.set(move_selection(chosen, count, false)); }
                                Key::Enter => {
                                    event.stop_propagation();
                                    if let Some(payload) = enter_payload.clone() {
                                        close_palette(&key_s);
                                        choose_palette_item(&key_s, payload);
                                    }
                                }
                                _ => {}
                            }
                        },
                    }
                }
                if crate::app::ui::palette::lists_files(mode) && index_running && !shown.is_empty() {
                    div { style: "padding:var(--sp1) var(--sp3); color:var(--muted); font-size:var(--fs-xs);", "파일을 더 찾는 중입니다…" }
                }
                if crate::app::ui::palette::lists_files(mode) && index_capped {
                    div { style: "padding:var(--sp1) var(--sp3); color:var(--muted); font-size:var(--fs-xs);", "파일이 많아 일부만 표시합니다." }
                }
                div { class: "ed-pall", role: "listbox",
                    if shown.is_empty() { div { style: "padding:var(--sp3); color:var(--muted);", "{crate::app::ui::palette::empty_text(mode, index_running)}" } }
                    for (row, r) in shown.iter().enumerate() {
                        {
                            let item = &items[r.index];
                            let segments = highlight_segments(&item.title, &r.matched);
                            let enabled = item.enabled;
                            let hint = if enabled { item.hint.clone() } else if mode == crate::app::ui::palette::Mode::GotoLine { String::new() } else if let crate::app::ui::palette::Payload::Action(a) = &item.payload { crate::app::ui::editor_actions::not_ready_hint(*a) } else { "준비 중".to_string() };
                            let payload = apply_line_suffix(item.payload.clone(), line_suffix);
                            let click_s = s.clone();
                            let picker_scroll = s.picker_scroll.clone();
                            let class = if row == chosen { "ed-tn sel" } else { "ed-tn" };
                            let row_style = if enabled { "--d:0; height:34px;" } else { "--d:0; height:34px; color:var(--muted);" };
                            rsx! { div { key: "{mode:?}-{row}", class, role: "option", "aria-selected": "{row == chosen}", "aria-disabled": "{!enabled}", style: "{row_style}",
                                onmounted: move |event| {
                                    if picker {
                                        picker_scroll.borrow_mut().mounted(row, event.data());
                                    }
                                },
                                onclick: move |_| {
                                    if !enabled { return; }
                                    close_palette(&click_s);
                                    choose_palette_item(&click_s, payload.clone());
                                },
                                // One item of the row, so the row's gap does not fall between the letters.
                                span { class: "ed-palname",
                                    for (i, (part, hit)) in segments.into_iter().enumerate() {
                                        span { key: "{i}", style: if hit { "font-weight:var(--fw-semibold); color:var(--text);" } else { "" }, "{part}" }
                                    }
                                }
                                div { class: "spacer" }
                                if !hint.is_empty() { kbd { class: "ed-sc", "{hint}" } }
                            } }
                        }
                    }
                }
            }
        }
    }

    fn find_options(s: &Shared) -> crate::app::ui::find::FindOptions {
        crate::app::ui::find::FindOptions {
            case_sensitive: *s.find.case_sensitive.read(),
            whole_word: *s.find.whole_word.read(),
            regex: *s.find.regex.read(),
            preserve_case: *s.find.preserve_case.read(),
            scope: if *s.find.in_selection.read() { *s.find.scope.read() } else { None },
        }
    }

    /// Asks the editor to do `goto` and `replacements`, once.
    fn find_send(s: &Shared, goto: Option<crate::app::ui::find::Match>, replacements: Vec<(crate::app::ui::find::Match, String)>) {
        let (mut cmd, mut next_id) = (s.find.cmd, s.find.next_id);
        let id = *next_id.read();
        next_id.set(id + 1);
        cmd.set(Some(super::FindCmd { id, goto, replacements }));
    }

    /// Goes to the next or the previous match: from the match the reader is on, else from the caret.
    fn find_go(s: &Shared, forward: bool) {
        let (matches, truncated, text) = {
            let bridge = s.bridge.borrow();
            let Some(doc) = s.current_document(&bridge) else { return; };
            let (m, tr) = crate::app::ui::find::cached_doc_matches(&doc.uri.key(), doc.generation, doc.version, &s.find.query.read(), find_options(s), || &doc.text);
            let text = if tr { Some(doc.text.clone()) } else { None };
            (m, tr, text)
        };
        if matches.is_empty() && !truncated { return; }
        let mut current = s.find.current;
        let from = match *current.read() {
            Some(i) if i < matches.len() => {
                let m = matches[i];
                if forward { (m.line, m.end) } else { (m.line, m.start) }
            }
            _ => {
                let (line, col) = *s.position.read();
                (line.saturating_sub(1) as u32, col.saturating_sub(1) as u32)
            }
        };
        let target = if !truncated {
            crate::app::ui::find::next_match(&matches, from, forward).map(|i| {
                current.set(Some(i));
                matches[i]
            })
        } else {
            let full_text = text.unwrap_or_default();
            crate::app::ui::find::find_nav_match(&full_text, &s.find.query.read(), find_options(s), &matches, truncated, from, forward).inspect(|&m| {
                current.set(matches.iter().position(|x| *x == m));
            })
        };
        if let Some(target) = target {
            find_send(s, Some(target), Vec::new());
        }
    }

    /// Replaces the match the reader is on (the first one when none is chosen yet).
    fn find_replace_one(s: &Shared) {
        let (matches, text) = {
            let bridge = s.bridge.borrow();
            let Some(doc) = s.current_document(&bridge) else { return; };
            (crate::app::ui::find::cached_doc_matches(&doc.uri.key(), doc.generation, doc.version, &s.find.query.read(), find_options(s), || &doc.text).0, doc.text.clone())
        };
        let mut current = s.find.current;
        let index = current.read().filter(|i| *i < matches.len()).or(if matches.is_empty() { None } else { Some(0) });
        let Some(index) = index else { return };
        let replacement = s.find.replacement.read().clone();
        find_send(s, None, crate::app::ui::find::replacement_edits(&text, &s.find.query.read(), find_options(s), &matches, Some(index), &replacement));
        current.set(None);
    }

    fn find_replace_all(s: &Shared) {
        let ((matches, truncated), text) = {
            let bridge = s.bridge.borrow();
            let Some(doc) = s.current_document(&bridge) else { return; };
            (crate::app::ui::find::cached_doc_matches(&doc.uri.key(), doc.generation, doc.version, &s.find.query.read(), find_options(s), || &doc.text), doc.text.clone())
        };
        if matches.is_empty() { return; }
        if truncated {
            notice(format!("결과가 {}개를 넘어 모두 바꾸기를 쓸 수 없습니다. 찾을 내용을 더 구체적으로 적으세요", crate::app::ui::find::MAX_MATCHES));
            return;
        }
        let replacement = s.find.replacement.read().clone();
        let mut current = s.find.current;
        find_send(s, None, crate::app::ui::find::replacement_edits(&text, &s.find.query.read(), find_options(s), &matches, None, &replacement));
        current.set(None);
    }

    /// Turns a find option (FR-L31.12) on or off. Turning 선택 영역에서 찾기 on takes the selection of that
    /// moment as the scope, as Code-OSS does.
    fn toggle_find_option(s: &Shared, option: crate::app::ui::keymap::FindOption) {
        use crate::app::ui::keymap::FindOption;
        let mut current = s.find.current;
        match option {
            FindOption::Regex => { let mut r = s.find.regex; let on = *r.read(); r.set(!on); }
            FindOption::PreserveCase => { let mut p = s.find.preserve_case; let on = *p.read(); p.set(!on); }
            FindOption::InSelection => {
                let mut in_sel = s.find.in_selection;
                let on = *in_sel.read();
                if !on {
                    let (anchor, active) = *s.find.selection.read();
                    let text = s.current_document(&s.bridge.borrow()).map(|d| d.text.clone()).unwrap_or_default();
                    let mut scope = s.find.scope;
                    scope.set(crate::app::ui::find::Scope::from_selection(anchor, active, &text));
                }
                in_sel.set(!on);
            }
        }
        current.set(None);
    }

    /// The find option a key pressed in a find bar field toggles, by the physical key so that macOS's
    /// Option letters (⌥R gives `®`) still match.
    fn find_option_for_event(event: &dioxus_elements::KeyboardEvent) -> Option<crate::app::ui::keymap::FindOption> {
        let m = event.modifiers();
        let code = format!("{:?}", event.code());
        let key = code.strip_prefix("Key").filter(|k| k.len() == 1).map(str::to_string).unwrap_or_else(|| key_name(&event.key()));
        let chord = crate::app::ui::editor::chord_from_key(&key, m.contains(Modifiers::CONTROL), m.contains(Modifiers::SHIFT), m.contains(Modifiers::ALT), m.contains(Modifiers::META));
        crate::app::ui::keymap::FindOption::for_chord(&chord, crate::app::ui::keymap::Os::current())
    }

    /// The find bar over the editor: a field with the case and whole-word options, the counter and the
    /// previous and next buttons, a replacement field with replace and replace all, and close. Enter goes
    /// to the next match, Shift+Enter to the previous, Escape closes.
    fn find_bar(s: &Shared) -> Element {
        let (mut query, mut replacement, mut case_sensitive, mut whole_word, mut current, mut open) =
            (s.find.query, s.find.replacement, s.find.case_sensitive, s.find.whole_word, s.find.current, s.find.open);
        let q = query.read().clone();
        let (matches, truncated) = {
            let bridge = s.bridge.borrow();
            if let Some(doc) = s.current_document(&bridge) {
                crate::app::ui::find::cached_doc_matches(&doc.uri.key(), doc.generation, doc.version, &q, find_options(s), || &doc.text)
            } else {
                (Vec::new(), false)
            }
        };
        let regex_bad = crate::app::ui::find::regex_error(&q, find_options(s)).is_some();
        let counter = if regex_bad { "잘못된 정규식".to_string() } else if truncated { format!("{}개 이상", crate::app::ui::find::MAX_MATCHES) } else { crate::app::ui::find::count_text(current.read().filter(|i| *i < matches.len()), matches.len(), &q) };
        let (prev_s, next_s, one_s, all_s, key_s, enter_s) = (s.clone(), s.clone(), s.clone(), s.clone(), s.clone(), s.clone());
        let has_doc = s.current_document(&s.bridge.borrow()).is_some();
        let has_matches = has_doc && (!matches.is_empty() || truncated);
        let (case_on, word_on) = (*case_sensitive.read(), *whole_word.read());
        let (regex_on, preserve_on, sel_on) = (*s.find.regex.read(), *s.find.preserve_case.read(), *s.find.in_selection.read());
        let (regex_s, sel_s, preserve_s, opt_q, opt_r) = (s.clone(), s.clone(), s.clone(), s.clone(), s.clone());
        let os = crate::app::ui::keymap::Os::current();
        use crate::app::ui::keymap::FindOption;
        let (regex_t, sel_t, preserve_t) = (format!("정규식 사용 ({})", FindOption::Regex.hint(os)), format!("선택 영역에서 찾기 ({})", FindOption::InSelection.hint(os)), format!("대소문자 보존 ({})", FindOption::PreserveCase.hint(os)));
        let on = |flag: bool| if flag { "ed-pj on" } else { "ed-pj" };
        rsx! {
            div { class: "ed-tsub", role: "search", "aria-label": "문서에서 찾기", style: "flex-wrap:wrap;",
                div { class: "ed-find", style: "width:220px; height:28px;",
                    {icon_tone("search", 16, "muted")}
                    input {
                        onmounted: move |event| remember_field("find", event.data()),
                        style: "flex:1; min-width:0; border:0; background:none; outline:none; color:var(--text); font:inherit;",
                        "aria-label": "찾을 내용", placeholder: "찾기", value: "{q}", autofocus: true,
                        oninput: move |event| { query.set(event.value()); current.set(None); },
                        onkeydown: move |event| {
                            match event.key() {
                                Key::Enter => { event.stop_propagation(); find_go(&key_s, !event.modifiers().contains(Modifiers::SHIFT)); }
                                Key::Escape => { event.stop_propagation(); open.set(false); }
                                _ => if let Some(option) = find_option_for_event(&event) { event.stop_propagation(); event.prevent_default(); toggle_find_option(&opt_q, option); }
                            }
                        },
                    }
                }
                button { class: on(case_on), title: "대소문자 구분", "aria-label": "대소문자 구분", "aria-pressed": "{case_on}", style: "border:1px solid var(--line);", onclick: move |_| { case_sensitive.set(!case_on); current.set(None); }, "Aa" }
                button { class: on(word_on), title: "단어 단위", "aria-label": "단어 단위", "aria-pressed": "{word_on}", style: "border:1px solid var(--line);", onclick: move |_| { whole_word.set(!word_on); current.set(None); }, "단어" }
                button { class: on(regex_on), title: "{regex_t}", "aria-label": "정규식 사용", "aria-pressed": "{regex_on}", style: "border:1px solid var(--line);", onclick: move |_| toggle_find_option(&regex_s, FindOption::Regex), ".*" }
                button { class: on(sel_on), title: "{sel_t}", "aria-label": "선택 영역에서 찾기", "aria-pressed": "{sel_on}", style: "border:1px solid var(--line);",
                    onclick: move |_| toggle_find_option(&sel_s, FindOption::InSelection), "선택" }
                span { class: "ed-sbi", role: "status", "{counter}" }
                button { class: "ed-ib", title: "이전 결과", "aria-label": "이전 결과", disabled: !has_matches, onclick: move |_| find_go(&prev_s, false), {icon("up")} }
                button { class: "ed-ib", title: "다음 결과", "aria-label": "다음 결과", disabled: !has_matches, onclick: move |_| find_go(&next_s, true), {icon("down")} }
                div { class: "ed-find", style: "width:200px; height:28px;",
                    input { style: "flex:1; min-width:0; border:0; background:none; outline:none; color:var(--text); font:inherit;",
                        "aria-label": "바꿀 내용", placeholder: "바꾸기", value: "{replacement}",
                        oninput: move |event| replacement.set(event.value()),
                        onkeydown: move |event| {
                            match event.key() {
                                Key::Enter => { event.stop_propagation(); find_replace_one(&enter_s); }
                                Key::Escape => { event.stop_propagation(); open.set(false); }
                                _ => if let Some(option) = find_option_for_event(&event) { event.stop_propagation(); event.prevent_default(); toggle_find_option(&opt_r, option); }
                            }
                        },
                    }
                }
                button { class: on(preserve_on), title: "{preserve_t}", "aria-label": "대소문자 보존", "aria-pressed": "{preserve_on}", style: "border:1px solid var(--line);", onclick: move |_| toggle_find_option(&preserve_s, FindOption::PreserveCase), "AB" }
                button { class: "ed-pj", style: "border:1px solid var(--line);", disabled: !has_matches, onclick: move |_| find_replace_one(&one_s), "바꾸기" }
                button { class: "ed-pj", style: "border:1px solid var(--line);", disabled: !has_matches, onclick: move |_| find_replace_all(&all_s), "모두 바꾸기" }
                div { class: "spacer" }
                button { class: "ed-ib", title: "닫기", "aria-label": "닫기", onclick: move |_| open.set(false), {icon("close")} }
            }
        }
    }

    /// The agent state and the branch of the project, from the client's rows.
    fn project_status(project: &str) -> (String, String) {
        crate::app::services::services().client.read(|st| {
            let found = project_boxes(st).into_iter().find(|b| b.id == project);
            let state = found
                .as_ref()
                .and_then(|b| b.top)
                .map(|t| status_pill(t).0.to_string())
                .unwrap_or_else(|| "팀원 없음".to_string());
            let branch = found.and_then(|b| b.branch).unwrap_or_else(|| "브랜치 미설정".to_string());
            (state, branch)
        })
    }

    fn handle_webview_update(s: &Shared, update: &crate::editor::webview::WebviewUpdate) {
        use crate::editor::webview::{WebviewKind, WebviewUpdate};
        match update {
            WebviewUpdate::Created { handle, kind, reveal, .. } => {
                match kind {
                    WebviewKind::Panel { .. } | WebviewKind::CustomEditor { .. } => {
                        let tab = webview_tab_path(handle);
                        let mut tabs = s.tabs;
                        tabs.write().open(&tab);
                        if reveal.is_some() {
                            tabs.write().activate(&tab);
                            s.host.send(HostCommand::Webview(crate::editor::webview::WebviewEvent::ViewState {
                                handle: handle.clone(),
                                visible: true,
                                active: true,
                                position: 1,
                            }));
                        }
                    }
                    WebviewKind::View { .. } => {}
                }
            }
            WebviewUpdate::Reveal { handle, preserve_focus, .. } => {
                let tab = webview_tab_path(handle);
                let mut tabs = s.tabs;
                tabs.write().activate(&tab);
                s.host.send(HostCommand::Webview(crate::editor::webview::WebviewEvent::ViewState {
                    handle: handle.clone(),
                    visible: true,
                    active: true,
                    position: 1,
                }));
                if !*preserve_focus {
                    s.host.send(HostCommand::Webview(crate::editor::webview::WebviewEvent::Focus {
                        handle: handle.clone(),
                        focused: true,
                    }));
                }
            }
            WebviewUpdate::Disposed { handle } => {
                let tab = webview_tab_path(handle);
                let mut tabs = s.tabs;
                tabs.write().close(&tab);
            }
            WebviewUpdate::OpenFailed { reason, .. } => {
                notice(format!("웹뷰를 열지 못했습니다: {reason}"));
            }
            _ => {}
        }
    }

    /// A webview panel or custom editor tab: shows the placeholder until the host node exists (FR-E8).
    pub(crate) fn webview_pane_view(_s: &Shared, pane: &crate::editor::webview::WebviewPane) -> Element {
        let title = &pane.title;
        let desc = pane.description.as_deref().unwrap_or("");
        let status_text = pane.status.text();
        rsx! {
            div { class: "ed-empty", role: "region", "aria-label": "{title}",
                style: "flex:1; width:100%; height:100%; display:flex; flex-direction:column; align-items:center; justify-content:center; gap:var(--sp2);",
                b { "{title}" }
                if !desc.is_empty() {
                    span { class: "muted", style: "font-size:var(--fs-xs);", "{desc}" }
                }
                if !status_text.is_empty() {
                    p { class: "muted", "{status_text}" }
                }
            }
        }
    }

    /// The hover card over the editor, when the active document has a hover and its position's
    /// rectangle is known (SPEC FR-E3).
    pub(super) fn hover_card(s: &super::Shared) -> Element {
        let doc = s.current_document(&s.bridge.borrow()).cloned();
        let Some(doc) = doc else { return rsx! {} };
        let Some(hover) = doc.hover.as_ref() else { return rsx! {} };
        let Some(card) = crate::app::ui::editor::hover_card(hover) else { return rsx! {} };
        let key = crate::app::ui::editor::hover_key(doc.generation, hover);
        let Some((at, rect)) = super::HOVER_RECT.with(|cell| cell.get()) else { return rsx! {} };
        if at != key {
            return rsx! {};
        }
        let height = crate::app::ui::window_size::current_window_size().height_dp;
        let style = crate::app::ui::editor::hover_card_style(rect, height);
        rsx! {
            div { class: "ed-menu", role: "tooltip", "aria-label": "호버 정보", "data-ed": "hover-card", style: "{style}",
                for (i, line) in card.diagnostics.iter().enumerate() {
                    div { key: "d{i}", style: "padding:var(--sp1) var(--sp3); color:var(--danger);", "{line}" }
                }
                for (i, source) in card.contents.iter().enumerate() {
                    div { key: "c{i}", style: "padding:var(--sp1) var(--sp3);",
                        for (j, block) in crate::app::ui::editor::markdown_blocks(source).iter().enumerate() {
                            div { key: "b{j}", {hover_markdown_block(block)} }
                        }
                    }
                }
            }
        }
    }

    /// One Markdown block of a hover card (SPEC FR-E3), drawn as elements: the provider's text is
    /// never interpreted as HTML.
    fn hover_markdown_block(block: &crate::app::ui::editor::MdBlock) -> Element {
        use crate::app::ui::editor::MdBlock;
        match block {
            MdBlock::Heading { level, spans } => {
                let size = if *level <= 2 { "1.05em" } else { "inherit" };
                rsx! { div { role: "heading", "aria-level": "{level}", style: "font-weight:var(--fw-semibold); font-size:{size}; margin:var(--sp1) 0;", {hover_markdown_spans(spans)} } }
            }
            MdBlock::Paragraph(spans) => rsx! { div { style: "margin:var(--sp1) 0; white-space:normal;", {hover_markdown_spans(spans)} } },
            MdBlock::List { ordered, items } => {
                let rows: Vec<(String, Element)> = items
                    .iter()
                    .enumerate()
                    .map(|(i, item)| (if *ordered { format!("{}.", i + 1) } else { "\u{2022}".to_owned() }, hover_markdown_spans(item)))
                    .collect();
                rsx! {
                    div { role: "list", style: "margin:var(--sp1) 0;",
                        for (i, (marker, body)) in rows.into_iter().enumerate() {
                            div { key: "{i}", role: "listitem", style: "display:flex; gap:var(--sp2);",
                                span { style: "color:var(--muted);", "{marker}" }
                                span { {body} }
                            }
                        }
                    }
                }
            }
            MdBlock::Code { lang, text } => rsx! {
                div { "data-lang": "{lang}", style: "margin:var(--sp1) 0; padding:var(--sp1) var(--sp2); background:var(--surface-2); border-radius:var(--r-xs); font-family:var(--mono); font-size:var(--fs-xs); white-space:pre-wrap;", "{text}" }
            },
            MdBlock::Rule => rsx! { div { role: "separator", style: "border-top:1px solid var(--line); margin:var(--sp1) 0;" } },
        }
    }

    /// The inline runs of one hover Markdown block.
    fn hover_markdown_spans(spans: &[crate::app::ui::editor::MdSpan]) -> Element {
        use crate::app::ui::editor::MdSpan;
        const CODE: &str = "font-family:var(--mono); font-size:var(--fs-xs); background:var(--surface-2); border-radius:var(--r-xs); padding:0 2px;";
        let runs: Vec<(String, &'static str, String)> = spans
            .iter()
            .map(|span| match span {
                MdSpan::Text(t) => (t.clone(), "", String::new()),
                MdSpan::Strong(t) => (t.clone(), "font-weight:var(--fw-semibold);", String::new()),
                MdSpan::Emphasis(t) => (t.clone(), "font-style:italic;", String::new()),
                MdSpan::Code(t) => (t.clone(), CODE, String::new()),
                MdSpan::Link { text, href } => (text.clone(), "color:var(--c-blue); text-decoration:underline;", href.clone()),
            })
            .collect();
        rsx! {
            for (i, (text, style, href)) in runs.into_iter().enumerate() {
                span { key: "{i}", style: "{style}", title: "{href}", "{text}" }
            }
        }
    }

    /// A key that reached the page.
    fn page_key(s: &Shared, event: &dioxus_elements::KeyboardEvent) {
        let m = event.modifiers();
        let keymap = *s.keymap.read();
        let name = key_name(&event.key());
        if event.key() == Key::Escape && !m.contains(Modifiers::CONTROL) && !m.contains(Modifiers::ALT) && !m.contains(Modifiers::META) && !m.contains(Modifiers::SHIFT) {
            // Escape ends a tab drag, or closes a menu of a tab or the file tree, and does nothing else (FR-L31.5).
            if cancel_tab_drag(s) || close_tab_menu(s) || close_tree_menu(s) {
                event.prevent_default();
                return;
            }
            if let Some(target) = crate::app::ui::editor::editor_focus_target(s.tabs.read().current_path()) {
                s.host.send(HostCommand::Focus(target));
            }
            crate::app::ui::editor_language::view::dismiss_hint(s);
        }
        if let Some(action) = crate::app::ui::editor_language::action_for_key(&name, m.contains(Modifiers::CONTROL), m.contains(Modifiers::SHIFT), m.contains(Modifiers::ALT), m.contains(Modifiers::META)) {
            crate::app::ui::editor_language::view::run(s, action);
        }
        let double = DOUBLE_SHIFT.with(|d| {
            d.borrow_mut().press(
                &name,
                event.is_auto_repeating(),
                m.contains(Modifiers::CONTROL),
                m.contains(Modifiers::ALT),
                m.contains(Modifiers::META),
                now_ms(),
            )
        });
        if double
            && let Some(action) = keymap.action_for(&Chord::DoubleShift, Os::current()) {
                run_action(s, action);
            }
        match page_key_resolution(s, keymap, &name, m) {
            crate::app::ui::editor_settings::KeyResolution::Default
            | crate::app::ui::editor_settings::KeyResolution::Unbound => {}
            // The code editor takes this key itself while it has the keyboard.
            crate::app::ui::editor_settings::KeyResolution::Action(action) if action.key_needs_code_focus() => {}
            crate::app::ui::editor_settings::KeyResolution::Action(action) => {
                event.prevent_default();
                run_action(s, action);
            }
            crate::app::ui::editor_settings::KeyResolution::Command(id) => {
                event.prevent_default();
                s.host.send(HostCommand::ExecuteCommand(id));
            }
        }
    }

    /// The page of a torn-off window (FR-B5): a title row, the tab strip, the editor and the status bar.
    /// The main window's page applies the session's updates; this one draws after it.
    pub(super) fn torn_off_page() -> Element {
        let s = shared();
        let window_safe = dioxus_compose::use_window_safe_area();
        let safe = crate::app::ui::safe_area::safe_area_from_toolkit(window_safe.top, window_safe.leading, window_safe.trailing);
        let _ = (*s.revision.read(), *s.applied.read());
        crate::app::ui::editor_search::view::apply_pending_reveal(&s);
        let tabs = s.tabs.read().clone();
        let current = tabs.current_path().map(str::to_owned);
        let paths: Vec<String> = tabs.paths().into_iter().map(str::to_owned).collect();
        let (dirty, active): (Vec<bool>, _) = {
            let (bridge, uris) = (s.bridge.borrow(), s.uris.borrow());
            let dirty = paths.iter().map(|p| uris.get(p).and_then(|u| bridge.document(u)).is_some_and(|d| d.dirty)).collect();
            (dirty, s.current_document(&bridge).map(|d| d.tab_width))
        };
        let open_error = current.as_ref().and_then(|p| s.open_errors.borrow().get(p).cloned());
        keyboard_after_closing(&s, active.is_some());
        // The app's theme, as in the main window, whose page has this one drawn again with it.
        let theme_pref = crate::app::ui::coexist::shared_ui().theme_pref.get_untracked();
        let dark = theme_pref.resolve(crate::app::ui::theme::system_scheme()) == crate::app::ui::theme::Scheme::Dark;
        // The code editor takes its colours from its window's theme (`shell::EditorWindow`).
        super::ICON_DARK.with(|d| d.set(dark));
        let keymap = *s.keymap.read();
        let (line, col) = *s.position.read();
        let (agent_state, project_branch) = project_status(&s.project);
        let branch = s.scm.branch_line().unwrap_or(project_branch);
        let menu_shown = !paths.is_empty() && crate::app::ui::editor_menu::menu_shown(*s.menu_open.read(), modal_up(&s));
        let style = format!("{} {}", crate::app::ui::editor::editor_page_size_style(), crate::app::ui::editor::editor_grid_style_torn_off());
        let strip_pad = crate::app::ui::editor::editor_strip_padding(safe.leading, safe.trailing);
        let name = s.project_name.clone();
        let (key_s, scrim_s) = (s.clone(), s.clone());
        rsx! {
            div { class: "ed no-left no-bottom", "data-theme": if dark { "dark" } else { "light" }, tabindex: "-1", autofocus: true, style: "{style}",
                onmounted: move |event| remember_field("page", event.data()),
                onkeydown: move |event| page_key(&key_s, &event),
                header { class: "ed-top", style: "{strip_pad}",
                    span { class: "ellipsis muted", "{name}" }
                    div { class: "spacer" }
                    div { class: "ed-findbox", if *s.palette_open.read() { {palette_sheet(&s, keymap)} } }
                }
                section { class: "ed-main", "aria-label": "편집기",
                    if !paths.is_empty() { {tab_strip(&s, &paths, &dirty, current.as_deref())} }
                    if let Some(menu) = s.tab_menu.read().clone() { {tab_context_menu(&s, &menu)} }
                    if let Some(path) = current.as_deref() {
                        {breadcrumbs(&s, path)}
                        {crate::app::ui::editor_debug::breakpoint_editor(&s, path)}
                        {crate::app::ui::editor_debug::gutter_menu(&s, path)}
                    }
                    {crate::app::ui::editor_states::view::banners(&s, current.as_deref())}
                    if *s.find.open.read() && active.is_some() { {find_bar(&s)} }
                    div { "data-ed": "code-pane", style: "flex:1; min-height:0; min-width:0; display:flex; overflow:hidden;",
                        onmounted: move |event| crate::app::ui::editor_language::view::set_pane_mount(event.data()),
                        if active.is_some() { WidgetView { app: editor_pane, style: "flex:1; min-width:0; height:100%;" } }
                        else if let (Some(path), Some(error)) = (current.as_ref(), open_error.as_ref()) {
                            div { class: "ed-empty", role: "alert",
                                b { "{crate::app::ui::editor::display_name(base_name(path))} 파일을 열 수 없습니다" }
                                p { "{error}" }
                            }
                        }
                    }
                    {crate::app::ui::editor_language::view::hint_in_editor(&s)}
                }
                div { class: "ed-layers",
                    if menu_shown { {menu(&s, keymap)} }
                    if *s.palette_open.read() {
                        div { style: "position:fixed; left:0; top:0; right:0; bottom:0; z-index:39;", "data-ed": "palette-scrim",
                            onclick: move |_| close_palette(&scrim_s) }
                    }
                    if let Some(request) = s.close_confirm.read().clone() { {close_confirm_sheet(&s, &request)} }
                    {crate::app::ui::editor_language::view::overlay(&s)}
                    {hover_card(&s)}
                    {crate::app::ui::editor_debug_hover::view::card(&s)}
                }
                {status_bar(&s, &agent_state, &branch, current.as_deref().filter(|_| active.is_some()), line, col, active.unwrap_or(4))}
            }
        }
    }

    pub(super) fn workbench_page() -> Element {
        let s = shared();
        // FR-L33.1 (#875): the window's safe area is 0 until the renderer first reports it, which
        // can be after the first render. Read through the hook, the report renders the page again,
        // also while nothing else does (the workspace trust prompt is up); read from the toolkit
        // state at render, the top bar kept the 0 inset and the logo sat under the traffic lights.
        let window_safe = dioxus_compose::use_window_safe_area();
        let safe = crate::app::ui::safe_area::safe_area_from_toolkit(window_safe.top, window_safe.leading, window_safe.trailing);
        let _ = *s.revision.read();
        let (error, can_retry, retrying, fallback, updates, edit_errors, gone, renamed) = {
            let mut state = s.host.state.lock().unwrap();
            (state.error.clone(), state.can_retry, state.reconnecting, state.fallback.clone(), std::mem::take(&mut state.updates), std::mem::take(&mut state.edit_errors), std::mem::take(&mut state.gone), std::mem::take(&mut state.renamed))
        };
        // SPEC FR-E10, Q-E2 (#32): an unsupported server shows one sentence and the VS Code button
        // instead of the editor; the user chooses, nothing switches by itself.
        let fallback_text_for = |has_vscode: bool| fallback.as_ref().map(|f| crate::app::ui::editor::fallback_sentence(&f.fallback, has_vscode));
        // The session whose VS Code launch the button asks for (FR-W4c (1c), INTENT D55,
        // `VsCodeFallback::for_editor`).
        let fallback_vscode = fallback.as_ref().and(s.vscode.clone());
        let fallback_text = fallback_text_for(fallback_vscode.is_some());
        let applied = !(updates.is_empty() && renamed.is_empty() && gone.is_empty());
        for (old, new) in renamed {
            // The tabs below the renamed path follow it (clean ones only: a rename with unsaved
            // changes is refused before it is sent); the session reopens them under the new name.
            for w in s.windows() {
                let current = w.tabs.read().current_path().map(str::to_owned);
                let moved = { let mut tabs = w.tabs; tabs.write().rename_prefix(&old, &new) };
                for (from, to) in moved {
                    s.host.send(HostCommand::Close(from.clone()));
                    s.host.send(HostCommand::Open(to.clone()));
                    if current.as_deref() == Some(from.as_str()) { s.host.send(HostCommand::Focus(to)); }
                }
            }
            let (updated, remapped) = crate::app::ui::editor::remap_expanded_paths(&s.expanded.read(), &old, &new);
            let mut expanded = s.expanded;
            *expanded.write() = updated;
            for dir in remapped {
                s.host.send(HostCommand::List(dir));
            }
            let mut tree_sel = s.tree_sel;
            tree_sel.set(None);
        }
        for message in edit_errors { notice(message); }
        for path in gone {
            for w in s.windows() {
                let doomed: Vec<String> = w.tabs.read().paths().into_iter().filter(|tab| crate::app::ui::editor::is_at_or_below(tab, &path)).map(str::to_owned).collect();
                let emptied = !doomed.is_empty() && doomed.len() == w.tabs.read().paths().len();
                let mut tabs = w.tabs;
                for tab in doomed {
                    tabs.write().close(&tab);
                    s.host.send(HostCommand::Close(tab));
                }
                tabs.write().forget_closed_below(&path);
                if emptied { crate::app::ui::editor_torn::close_if_torn_off(w.window); }
            }
            let mut expanded = s.expanded;
            expanded.write().retain(|p| !crate::app::ui::editor::is_at_or_below(p, &path));
            let mut tree_sel = s.tree_sel;
            tree_sel.set(None);
        }
        let saved = updates.iter().any(|u| matches!(u, crate::editor::SessionUpdate::Saved { .. }));
        let mut saved_paths: Vec<String> = Vec::new();
        let widget_edits = updates.iter().any(|u| matches!(u, crate::editor::SessionUpdate::Command { command: crate::editor::WidgetCommand::EditCode { .. } | crate::editor::WidgetCommand::InsertSnippet { .. }, .. }));
        for update in updates {
            if let crate::editor::SessionUpdate::Opened { uri, .. } = &update { s.uris.borrow_mut().insert(uri.path.clone(), uri.clone()); }
            if let crate::editor::SessionUpdate::Closed { uri } = &update { s.uris.borrow_mut().remove(&uri.path); }
            if let crate::editor::SessionUpdate::Opened { uri, .. } = &update { s.open_errors.borrow_mut().remove(&uri.path); crate::app::ui::editor_scm::view::open_settled(&uri.path); }
            if let crate::editor::SessionUpdate::Saved { uri } = &update { saved_paths.push(uri.path.clone()); }
            if let crate::editor::SessionUpdate::FormattedForSave { uri, version } = &update {
                for w in s.windows() { let mut tabs = w.tabs; tabs.write().save_moved(&uri.path, *version); }
            }
            // Hot exit (FR-L31.6a): the disk text of a restored buffer, or its failed open.
            crate::app::editor_backup::view::on_update(&s, &update);
            crate::app::ui::editor_debug::on_update(&s, &update);
            crate::app::ui::editor_debug_view::on_update(&s, &update);
            let action = s.bridge.borrow_mut().apply(update);
            match action {
                BridgeAction::Resync(uri) => { s.host.send(HostCommand::Resync(uri)); }
                BridgeAction::OpenFailed { uri, error } => {
                    tracing::warn!(path = %uri.path, %error, "opening a file failed");
                    s.open_errors.borrow_mut().insert(uri.path.clone(), crate::app::ui::editor::file_failure_reason(&error).to_string());
                    // 파일 열기 in the 커밋 window says so in a notice too (FR-L31.9, #781).
                    crate::app::ui::editor_scm::view::open_failed(&uri.path, crate::app::ui::editor::file_failure_reason(&error));
                }
                BridgeAction::SaveFailed { uri, error } => {
                    tracing::warn!(path = %uri.path, %error, "saving a file failed");
                    for w in s.windows() { save_result(&w, &uri.path, false); }
                    notice(format!("{}을(를) 저장하지 못했습니다: {}", crate::app::ui::editor::display_name(base_name(&uri.path)), crate::app::ui::editor::file_failure_reason(&error)));
                }
                BridgeAction::ExtensionNotice(message) => {
                    let prefix = message.source.clone().unwrap_or_else(|| "알림".to_string());
                    let mut logs = s.workbench_logs;
                    crate::app::ui::editor::push_workbench_log(&mut logs.write(), format!("[{prefix}] [{}] {}", message.severity.label(), message.message));
                    crate::app::ui::editor_notifications::view::push(&s, message);
                }
                BridgeAction::CommandFailed { id, error } => {
                    tracing::warn!(%id, %error, "extension command failed");
                    notice(format!("명령 {id}을(를) 실행하지 못했습니다: {error}"));
                }
                BridgeAction::RunCommand(command) => {
                    notice(format!("지원하지 않는 명령입니다: {}", command.id));
                }
                BridgeAction::FormatFailed { uri, error } => {
                    tracing::warn!(path = %uri.path, %error, "reopening a file with an encoding failed");
                    notice(crate::app::ui::editor_status::reopen_failure_text(&crate::app::ui::editor::display_name(base_name(&uri.path)), None, &error));
                }
                BridgeAction::FileNotice { uri, kind, detail } => {
                    tracing::warn!(path = ?uri.as_ref().map(|u| u.path.as_str()), ?kind, %detail, "the editor session reported a file problem");
                    let name = uri.as_ref().map(|u| crate::app::ui::editor::display_name(base_name(&u.path)));
                    notice(crate::app::ui::editor::file_notice_text(kind, name.as_deref()));
                }
                BridgeAction::Webview(ref wv_update) => {
                    handle_webview_update(&s, wv_update);
                }
                // FR-L31.42: the bridge has kept the sessions, the stop and the breakpoints; the
                // controls take them, and the launch picker its configurations.
                BridgeAction::Debug(ref debug_update) => {
                    crate::app::ui::editor_debug::on_debug(&s, debug_update);
                }
                _ => {}
            }
        }
        // After the whole batch, so the unsaved mark the session sends with `Saved` is in the bridge. If it
        // came in a later batch the mark is still the old dirty one and the tab stays open: the safe side.
        for path in saved_paths { for w in s.windows() { save_result(&w, &path, true); } }
        if saved {
            // A save changes the work tree: the changes list and the open diff follow it.
            s.scm.refresh();
        }
        // Reconnect, auto-save and compare follow the updates (FR-L31.6).
        let now_current = s.tabs.read().current_path().map(str::to_owned);
        crate::app::ui::editor_states::view::after_updates(&s, now_current.as_deref());
        // Hot exit (FR-L31.6a): put the backup's buffers back once, then keep the backup current.
        crate::app::editor_backup::view::after_updates(&s);
        // The document of an open working-tree diff stays open in the session (FR-L31.10).
        crate::app::ui::editor_scm::view::sync_diff_document(&s);
        if applied {
            // Read by the torn-off windows only, so this page is not drawn again for it.
            let mut applied = s.applied;
            *applied.write() += 1;
        }
        if widget_edits {
            // The editor pane is a tree of its own: one more render so it takes the queued edits.
            let mut revision = s.revision;
            *revision.write() += 1;
        }
        crate::app::ui::editor_language::view::after_updates(&s, saved);
        // FR-L31.42: a preLaunchTask or postDebugTask on its way (tasks.json read, task ended).
        crate::app::ui::editor_debug_tasks::poll(&s);
        let tabs = s.tabs;
        let current = tabs.read().current_path().map(str::to_owned);
        let paths: Vec<String> = tabs.read().paths().into_iter().map(str::to_owned).collect();
        let bridge = s.bridge.borrow();
        let uris = s.uris.borrow();
        let active = current.as_ref().and_then(|p| uris.get(p)).and_then(|u| bridge.document(u)).cloned();
        let open_error = current.as_ref().and_then(|p| s.open_errors.borrow().get(p).cloned());
        let dirty: Vec<bool> = paths.iter().map(|p| uris.get(p).and_then(|u| bridge.document(u)).is_some_and(|d| d.dirty)).collect();
        drop(uris);
        drop(bridge);
        crate::app::ui::editor_search::view::apply_pending_reveal(&s);
        crate::app::ui::editor_settings::view::apply_capture_hook(&s);
        let settings_shown = current.as_deref().is_some_and(crate::app::ui::editor_settings::is_settings_tab);
        let (line, col) = *s.position.read();
        let sel = *s.stripes.read();
        let keymap = *s.keymap.read();
        // A modal blocks the ⋯ menu (#831): it is not drawn, and an open one closes.
        let modal = modal_up(&s);
        if modal && *s.menu_open.peek() {
            let mut menu_open = s.menu_open;
            menu_open.set(false);
        }
        // FR-L31.36: the ⋯ menu belongs to the tab strip, so it closes with the last tab.
        if paths.is_empty() && *s.menu_open.peek() {
            let mut menu_open = s.menu_open;
            menu_open.set(false);
        }
        let em_shown = !paths.is_empty() && crate::app::ui::editor_menu::menu_shown(*s.menu_open.read(), modal);
        let palette_scrim_s = s.clone();
        let (agent_state, project_branch) = project_status(&s.project);
        // The branch git/status returned; the project row's until the first answer.
        let branch = s.scm.branch_line().unwrap_or(project_branch);
        let conflict_shown = s.scm.conflict_visible();
        let diff_shown = s.scm.diff_visible(current.as_deref());
        let compare_shown = crate::app::ui::editor_states::view::compare_visible(current.as_deref());
        keyboard_after_closing(&s, active.is_some() && !diff_shown && !conflict_shown && !compare_shown);
        let key_s = s.clone();
        let has_left = sel.selected(Side::Left).is_some();
        let has_bottom = sel.selected(Side::Bottom).is_some();
        // The theme the app shows, `EMBER_CR_SHELL` included (FR-L31.6 (7)), not only the saved one.
        // `shell::EditorPane` has the page drawn again when it changes.
        let theme_pref = crate::app::ui::coexist::shared_ui().theme_pref.get_untracked();
        let dark = theme_pref.resolve(crate::app::ui::theme::system_scheme()) == crate::app::ui::theme::Scheme::Dark;
        // The extension host follows the window's scheme, as Code-OSS's `MainThreadTheming` does (FR-L31.43).
        s.host.set_color_theme(dark);
        // The session reads a log file only while 출력 shows it (FR-L31.35).
        let output_open = sel.selected(Side::Bottom) == Some(ToolWindow::Output);
        let chosen = s.selected_output_channel.read().clone();
        let shown_output = output_open && s.bridge.borrow().output_channels().iter().any(|c| c.id == chosen);
        s.host.set_shown_output(shown_output.then_some(chosen));
        // The code editor, a Compose widget, takes its colours from the toolkit's theme: its window's
        // (`shell::EditorWindow`), or the app's where one window shows everything (`shell::FollowTheme`).
        super::ICON_DARK.with(|d| d.set(dark));
        let ed_class = format!(
            "ed{}{}",
            if has_left { "" } else { " no-left" },
            if has_bottom { "" } else { " no-bottom" },
        );
        // The grid the mockup's `.ed.no-left` and `.ed.no-bottom` rules give, written inline so a
        // closed column is 0 wide and the areas stay as the stylesheet has them.
        let maximized = has_bottom && *s.bottom_max.read();
        let grid = if maximized { crate::app::ui::editor::editor_grid_style_maximized() } else { crate::app::ui::editor::editor_grid_style(has_left, has_bottom) };
        // The page is the viewport on every system, and the viewport follows the window's content
        // box on every dp change, so growing and shrinking both lay the page out again.
        let ed_style = format!("{} {grid}", crate::app::ui::editor::editor_page_size_style());
        rsx! {
            // FR-L31.29: the window's keys are heard here, so the page has the keyboard from the start.
            div { class: "{ed_class}", "data-theme": if dark { "dark" } else { "light" }, tabindex: "-1", autofocus: true, style: "{ed_style}",
                onmounted: move |event| remember_field("page", event.data()),
                onkeydown: move |event| page_key(&key_s, &event),
                    {top_bar(&s, &branch, keymap, safe)}
                    div { class: "ed-rail",
                        {stripe_column(&s, sel, keymap, Strip::Left)}
                        {stripe_column(&s, sel, keymap, Strip::Bottom)}
                    }
                    if let (Some(w), false) = (sel.selected(Side::Left), maximized) {
                        if w == ToolWindow::Project {
                            {project_tree(&s, current.as_deref())}
                        } else if w == ToolWindow::Search {
                            {crate::app::ui::editor_search::view::panel(&s)}
                        } else if w == ToolWindow::Commit {
                            {crate::app::ui::editor_scm::view::commit_window(&s)}
                        } else if w == ToolWindow::Git {
                            {crate::app::ui::editor_scm::view::git_window(&s)}
                        } else if w == ToolWindow::Extensions {
                            {crate::app::ui::editor_extensions::view::panel(&s)}
                        } else if w == ToolWindow::Agent {
                            {crate::app::ui::editor_agent::view::panel(&s)}
                        } else if w == ToolWindow::Debug {
                            {crate::app::ui::editor_debug_view::panel(&s)}
                        } else {
                            {side_note(w, "ed-left")}
                        }
                    }
                    section { class: "ed-main", style: if maximized { "display:none;" } else if has_left { "" } else { "margin-left:calc(var(--gap) * -1);" }, "aria-label": "편집기",
                        {crate::app::ui::workspace_trust::view::banner(&s)}
                        // FR-L31.36: no tab strip while no tab is open, as the mockup's empty editor
                        // (`editor.js:81`), so the empty state takes the whole panel. The ⋯ of the strip
                        // goes with it; its commands stay in quick open.
                        if !paths.is_empty() { {tab_strip(&s, &paths, &dirty, current.as_deref())} }
                        if let Some(menu) = s.tab_menu.read().clone() { {tab_context_menu(&s, &menu)} }
                        if let Some(path) = current.as_deref().filter(|p| !settings_shown && !is_webview_tab(p)) {
                            {breadcrumbs(&s, path)}
                            if !diff_shown && !conflict_shown && !compare_shown {
                                {crate::app::ui::editor_debug::breakpoint_editor(&s, path)}
                                {crate::app::ui::editor_debug::gutter_menu(&s, path)}
                            }
                        }
                        {crate::app::ui::editor_states::view::banners(&s, current.as_deref())}
                        if *s.find.open.read() && active.is_some() && !diff_shown && !conflict_shown && !compare_shown { {find_bar(&s)} }
                        // FR-L31.13: the editor pane's box, which a list at the caret is kept inside.
                        div { "data-ed": "code-pane", style: "flex:1; min-height:0; min-width:0; display:flex; overflow:hidden;",
                            onmounted: move |event| crate::app::ui::editor_language::view::set_pane_mount(event.data()),
                            if conflict_shown { {crate::app::ui::editor_scm::view::conflict_pane(&s)} }
                            else if diff_shown { {crate::app::ui::editor_scm::view::diff_pane(&s)} }
                            else if compare_shown { {crate::app::ui::editor_states::view::compare_pane(&s)} }
                            else if settings_shown { {crate::app::ui::editor_settings::view::pane(&s)} }
                            else if let Some(pane) = current.as_deref().and_then(|p| webview_pane_for_tab(&s, p)) {
                                {webview_pane_view(&s, &pane)}
                            }
                            // FR-L31.27: the code editor fills the panel; the mockup's 8px padding (`editor.css:68`) is
                            // its own `content_padding_dp`, which scrolls with the text.
                            // FR-L31.6 (7): no connection is a state of the code area, inside the chrome.
                            // FR-E10: the unsupported-server sentence is a state of the code area too.
                            else if let Some(text) = fallback_text.clone() { {fallback_block(text, fallback_vscode.clone())} }
                            else if let Some(error) = error.as_deref() { {no_connection(&s, error, can_retry, retrying)} }
                            else if active.is_some() { WidgetView { app: editor_pane, style: "flex:1; min-width:0; height:100%;" } }
                            else if let Some(error) = current.as_ref().and_then(|p| open_error.clone().map(|e| (p.clone(), e))) {
                                div { class: "ed-empty", role: "alert",
                                    b { "{crate::app::ui::editor::display_name(base_name(&error.0))} 파일을 열 수 없습니다" }
                                    p { "{error.1}" }
                                }
                            }
                            else {
                                {
                                    let ((find_hint, find_label), (proj_hint, proj_label)) = crate::app::ui::editor::empty_state_hints(keymap, Os::current());
                                    rsx! {
                                        div { class: "ed-empty",
                                            b { "열린 파일이 없습니다" }
                                            div { class: "muted", style: "display:flex; flex-direction:column; gap:6px; align-items:center;",
                                                div { style: "display:flex; align-items:center; gap:6px;",
                                                    kbd { class: "ed-sc", "{find_hint}" }
                                                    span { "{find_label}" }
                                                }
                                                div { style: "display:flex; align-items:center; gap:6px;",
                                                    kbd { class: "ed-sc", "{proj_hint}" }
                                                    span { "{proj_label}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        {crate::app::ui::editor_language::view::hint_in_editor(&s)}
                    }
                    {stripe_column(&s, sel, keymap, Strip::Right)}
                    if let Some(w) = sel.selected(Side::Bottom) {
                        {bottom_window(&s, w)}
                    }
                    // FR-L31.26 (#874): the overlays are all `position:fixed`, grouped in one box that
                    // takes no room (`.ed-layers`); a fixed box is drawn from the root.
                    div { class: "ed-layers",
                        if em_shown { {menu(&s, keymap)} }
                        // FR-L31.29: the palette's scrim. A click outside the list closes it; the list
                        // itself is drawn under the find pill, from the top bar.
                        if *s.palette_open.read() {
                            div { style: "position:fixed; left:0; top:0; right:0; bottom:0; z-index:39;", "data-ed": "palette-scrim",
                                onclick: move |_| close_palette(&palette_scrim_s) }
                        }
                        if let Some(request) = s.close_confirm.read().clone() { {close_confirm_sheet(&s, &request)} }
                        {paste_confirm_sheet(&s)}
                        {crate::app::ui::editor_debug_tasks::prompt_sheet(&s)}
                        {crate::app::ui::workspace_trust::view::prompt(&s)}
                        {crate::app::ui::editor_notifications::view::layer(&s)}
                        {crate::app::ui::editor_language::view::overlay(&s)}
                        {hover_card(&s)}
                        {crate::app::ui::editor_debug_hover::view::card(&s)}
                    }
                    {status_bar(&s, &agent_state, &branch, current.as_deref().filter(|_| active.is_some()), line, col, active.as_ref().map_or(4, |d| d.tab_width))}
            }
        }
    }

    /// The code area when the window has no connection (FR-L31.6 (7)): the headline, the reason,
    /// 다시 시도 after a failed connection and 에디터 닫기, on the mockup's `.ed-empty` state.
    fn no_connection(s: &Shared, error: &str, can_retry: bool, retrying: bool) -> Element {
        let (headline, reason) = crate::app::editor_host::HostState::error_lines(error);
        let (headline, reason) = (headline.to_owned(), reason.map(str::to_owned));
        let retry_s = s.clone();
        let retry_label = if retrying { "연결하는 중입니다" } else { "다시 시도" };
        rsx! {
            div { class: "ed-empty", role: "alert", "data-ed": "no-connection",
                div { style: "display:flex; justify-content:center;", {icon_tone("warn", 24, "muted")} }
                b { "{headline}" }
                if let Some(reason) = reason { p { class: "muted", "{reason}" } }
                div { style: "display:flex; gap:var(--sp2); justify-content:center;",
                    if can_retry {
                        button { class: "btn sm primary", "aria-label": "{retry_label}", disabled: retrying,
                            onclick: move |_| { retry_s.host.send(HostCommand::Reconnect); },
                            "{retry_label}" }
                    }
                    button { class: "btn sm", "aria-label": "에디터 닫기",
                        onclick: move |_| crate::app::services::services().ui.close_editor(crate::app::open_editors::current()),
                        "에디터 닫기" }
                }
            }
        }
    }

    /// The code area when the server is not a supported Code-OSS commit (SPEC FR-E10): the
    /// sentence, `VS Code에서 열기` when a VS Code target exists, and 에디터 닫기, as the
    /// no-connection block draws them.
    fn fallback_block(text: String, vscode: Option<crate::app::ide::VsCodeFallback>) -> Element {
        let button = crate::app::ui::editor::FALLBACK_BUTTON;
        rsx! {
            div { class: "ed-empty", role: "alert", "data-ed": "fallback",
                div { style: "display:flex; justify-content:center;", {icon_tone("warn", 24, "muted")} }
                p { "{text}" }
                div { style: "display:flex; gap:var(--sp2); justify-content:center;",
                    if let Some(vscode) = vscode {
                        button { class: "btn sm primary", "aria-label": "{button}",
                            onclick: move |_| {
                                // A relay launch starts the `ember-app --vscode-window` helper with no
                                // credential in argv (`crate::app::ide::open_ide_relay`); a target with no launch
                                // asks the server for one first (`crate::app::ide::start_vscode`).
                                if let Err(e) = vscode.open() {
                                    tracing::warn!("could not open the VS Code target: {e}");
                                    notice(format!("VS Code: 열지 못했습니다: {e}"));
                                }
                            },
                            "{button}" }
                    }
                    button { class: "btn sm", "aria-label": "에디터 닫기",
                        onclick: move |_| crate::app::services::services().ui.close_editor(crate::app::open_editors::current()),
                        "에디터 닫기" }
                }
            }
        }
    }

    /// A mockup icon as an image: the HTML path draws SVG through `img`, which cannot take
    /// `currentColor`, so the stroke is the palette's `--text-2`, the colour of an icon button.
    pub(crate) fn icon(name: &str) -> Element {
        icon_px(name, 16)
    }

    /// A mockup icon at `px` dp (the mockup sizes tree, tab and breadcrumb icons by context).
    pub(crate) fn icon_px(name: &str, px: u32) -> Element {
        let dark = if super::ICON_DARK.with(|d| d.get()) { "@dark" } else { "" };
        rsx! { img { class: "i", src: "icon:{name}{dark}", width: "{px}", height: "{px}" } }
    }

    /// A mockup icon in the colour editor.css gives its place (`editor_icons::icon_stroke`):
    /// `muted`, `green` or `text`. An empty tone is the plain icon.
    pub(crate) fn icon_tone(name: &str, px: u32, tone: &str) -> Element {
        if tone.is_empty() {
            return icon_px(name, px);
        }
        let dark = if super::ICON_DARK.with(|d| d.get()) { "@dark" } else { "" };
        rsx! { img { class: "i", src: "icon:{name}.{tone}{dark}", width: "{px}", height: "{px}" } }
    }

    fn top_bar(s: &Shared, branch: &str, keymap: Keymap, safe: crate::app::ui::safe_area::SafeArea) -> Element {
        let theme_pref = crate::app::ui::coexist::shared_ui().theme_pref.get_untracked();
        let theme_title = format!("테마: {}", theme_pref.label());
        let name = s.project_name.clone();
        let branch = branch.to_string();
        let find = tooltip_text(keymap.find_label(), &keymap.hint(Action::Find, Os::current()));
        let find_hint = keymap.hint(Action::Find, Os::current());
        let find_s = s.clone();
        let git_s = s.clone();
        let ask_s = s.clone();
        let mut stripes = s.stripes;
        let project_tip = tooltip_text("프로젝트 창", &keymap.hint(Action::Project, Os::current()));
        // The traffic lights float over the top bar's left end under FullSize. `leading` is the
        // page's hook reading (FR-L33.1), so a later report renders this again.
        let strip_pad = crate::app::ui::editor::editor_strip_padding(safe.leading, safe.trailing);
        rsx! {
            header { class: "ed-top", style: "{strip_pad}",
                img { class: "logo logo-img", src: "icon:mark", width: "28", height: "28", alt: "Ember" }
                button { class: "ed-pj", title: "{project_tip}", "aria-label": "{project_tip}", onclick: move |_| stripes.write().toggle(ToolWindow::Project), span { class: "ellipsis", "{name}" } {icon_tone("chev-dn", 12, "muted")} }
                button { class: "ed-pj", title: "브랜치", "aria-label": "브랜치", onclick: move |_| crate::app::ui::editor_scm::view::show_git(&git_s), {icon_tone("git", 16, "text")} span { class: "ellipsis", "{branch}" } {icon_tone("chev-dn", 12, "muted")} }
                div { class: "spacer" }
                // FR-L31.29: the pill and the quick open list it opens share one box, so the list is
                // placed against the pill.
                div { class: "ed-findbox",
                button { class: "ed-find", title: "{find}", "aria-label": "{find}", onclick: move |_| run_action(&find_s, Action::Find),
                    {icon_tone("search", 16, "muted")}
                    span { class: "hide-md", "{crate::app::ui::editor::FIND_PILL_LABEL}" }
                    kbd { class: "ed-sc", "{find_hint}" }
                }
                    if *s.palette_open.read() { {palette_sheet(s, keymap)} }
                }
                {crate::app::ui::editor_debug::run_picker(s)}
                // The mockup's order (`editor.js:75-76`): run configuration, run, stop, ask agent, theme.
                // No ⋯ here: the tab strip's ⋯ opens the menu (owner placement rule 2026-11-13, rule 5).
                button { class: "ed-ib", title: "에이전트에게 묻기", "aria-label": "에이전트에게 묻기", onclick: move |_| run_action(&ask_s, Action::Ask), {icon("spark")} }
                button { class: "ed-ib", title: "{theme_title}", "aria-label": "{theme_title}", onclick: move |_| {
                    // The app's theme and the saved one: every window follows it.
                    crate::app::ui::coexist::shared_ui().set_theme_pref(theme_pref.next());
                }, {icon(if super::ICON_DARK.with(|d| d.get()) { "moon" } else { "sun" })} }
            }
        }
    }

    /// Entries shown in the ⋯ menu: the current tab's own context menu opens directly on right-click
    /// or Shift+F10 / ContextMenu on the tab strip, so the redundant tab group is omitted here.
    pub(super) fn main_menu_entries(has_tab: bool) -> Vec<crate::app::ui::editor_menu::Entry> {
        use crate::app::ui::editor_menu::{Entry, Submenu};
        crate::app::ui::editor_menu::entries(has_tab)
            .into_iter()
            .filter(|entry| *entry != Entry::Group(Submenu::Tab))
            .collect()
    }

    /// The ⋯ menu (FR-L31, #795): fixed under the top bar at the page level, its groups opened as
    /// submenus beside it (`editor_menu`), so it fits the window without scrolling.
    fn menu(s: &Shared, keymap: Keymap) -> Element {
        use crate::app::ui::editor_menu::{self as em, Submenu};
        let os = Os::current();
        let current_tab = s.tabs.read().current_path().map(str::to_owned);
        let rows: Vec<_> = em::top_rows(current_tab.is_some())
            .into_iter()
            .filter(|row| *row != em::TopRow::Group(Submenu::Tab))
            .collect();
        let open = em::open_submenu().filter(|sub| *sub != Submenu::Tab);
        let group = |sub: Submenu, label: String| {
            let mut revision = s.revision;
            let on = open == Some(sub);
            rsx! {
                button { key: "{label}", role: "menuitem", "aria-haspopup": "menu", "aria-expanded": "{on}",
                    style: if on { "background:var(--hover);" } else { "" },
                    onclick: move |_| { em::toggle_submenu(sub); *revision.write() += 1; },
                    span { class: "spacer", "{label}" }
                    {icon_px("chev", 12)}
                }
            }
        };
        let submenu = match open {
            None => rsx! {},
            Some(sub) => {
                let size = match sub {
                    Submenu::Tab => 0,
                    Submenu::Code => 1 + crate::app::ui::editor_language::MENU.len(),
                    Submenu::AutoSave => crate::app::ui::editor_states::AutoSave::ALL.len(),
                    Submenu::Keymap => Keymap::ALL.len(),
                };
                let top = em::submenu_top_fitted(&rows, sub, size).unwrap_or(em::TOP);
                let style = em::submenu_style(top);
                let body = match sub {
                    Submenu::Tab => rsx! {},
                    Submenu::Code => rsx! {
                        {
                            let s = s.clone();
                            let label = Action::Format.label();
                            let hint = keymap.hint(Action::Format, os);
                            let mut menu_open = s.menu_open;
                            rsx! {
                                button { key: "{label}", role: "menuitem", onclick: move |_| { menu_open.set(false); run_action(&s, Action::Format); },
                                    span { class: "spacer", "{label}" }
                                    if !hint.is_empty() { span { class: "ed-msc", "{hint}" } }
                                }
                            }
                        }
                        // The language features are in the menu too, as Code-OSS's editor menu has them; their
                        // chords also reach them from the focused code (`on_key_preview`, compose-rust#554).
                        for (action, label, hint) in crate::app::ui::editor_language::MENU {
                            {
                                let s = s.clone();
                                let mut menu_open = s.menu_open;
                                rsx! {
                                    button { key: "{label}", role: "menuitem", onclick: move |_| { menu_open.set(false); crate::app::ui::editor_language::view::run(&s, action); },
                                        span { class: "spacer", "{label}" }
                                        span { class: "ed-msc", "{hint}" }
                                    }
                                }
                            }
                        }
                    },
                    Submenu::AutoSave => crate::app::ui::editor_states::view::menu_items(s),
                    Submenu::Keymap => rsx! {
                        for k in Keymap::ALL {
                            {
                                let mut menu_open = s.menu_open;
                                let mut keymap_sig = s.keymap;
                                let selected = k == keymap;
                                let hint = k.hint(Action::Find, os);
                                rsx! {
                                    button { key: "{k.label()}", role: "menuitemradio", "aria-checked": "{selected}", onclick: move |_| {
                                        menu_open.set(false);
                                        keymap_sig.set(k);
                                        crate::app::services::services().ui.update_prefs(|p| p.keymap = k);
                                    },
                                        span { class: "ed-mchk", if selected { {icon_tone("check", 14, "text")} } }
                                        span { class: "spacer", "{k.label()}" }
                                        span { class: "ed-msc", "{hint}" }
                                    }
                                }
                            }
                        }
                    },
                };
                rsx! { div { class: "ed-menu ed-mainmenu", role: "menu", style: "{style}", {body} } }
            }
        };
        let menu_style = em::menu_style();
        // The mockup's items, a separator, then Ember's (owner placement rule 2026-11-13, rule 5).
        let entries = main_menu_entries(current_tab.is_some());
        let item = |top: em::TopItem| -> Element {
            use em::TopItem as T;
            let s = s.clone();
            let mut menu_open = s.menu_open;
            let (label, hint): (String, String) = match top {
                T::Save => (Action::Save.label().to_string(), keymap.hint(Action::Save, os)),
                T::Recent => (Action::Recent.label().to_string(), keymap.hint(Action::Recent, os)),
                T::GotoLine => (Action::GotoLine.label().to_string(), keymap.hint(Action::GotoLine, os)),
                T::CloseOthers => ("다른 탭 모두 닫기".to_string(), String::new()),
                T::Palette => (keymap.palette_label().to_string(), keymap.hint(Action::Palette, os)),
                T::FindInFile => (Action::FindInFile.label().to_string(), keymap.hint(Action::FindInFile, os)),
                T::ReopenClosed => (Action::ReopenClosed.label().to_string(), keymap.hint(Action::ReopenClosed, os)),
                T::Settings => (Action::Settings.label().to_string(), keymap.hint(Action::Settings, os)),
                T::CloseEditor => ("에디터 닫기".to_string(), String::new()),
            };
            let tab_path = current_tab.clone();
            rsx! {
                button { key: "{label}", role: "menuitem", onclick: move |_| {
                    menu_open.set(false);
                    match top {
                        T::Save => run_action(&s, Action::Save),
                        T::Recent => run_action(&s, Action::Recent),
                        T::GotoLine => run_action(&s, Action::GotoLine),
                        T::CloseOthers => if let Some(path) = tab_path.as_deref() { run_tab_menu_item(&s, crate::app::ui::editor::TabMenuItem::CloseOthers, path); },
                        T::Palette => run_action(&s, Action::Palette),
                        T::FindInFile => run_action(&s, Action::FindInFile),
                        T::ReopenClosed => run_action(&s, Action::ReopenClosed),
                        T::Settings => run_action(&s, Action::Settings),
                        T::CloseEditor => crate::app::services::services().ui.close_editor(crate::app::open_editors::current()),
                    }
                },
                    span { class: "spacer", "{label}" }
                    if !hint.is_empty() { span { class: "ed-msc", "{hint}" } }
                }
            }
        };
        rsx! {
            div { class: "ed-menu ed-mainmenu", role: "menu", "aria-label": "편집기 메뉴", style: "{menu_style}",
                for entry in entries.into_iter() {
                    {
                        match entry {
                            em::Entry::Item(top) => item(top),
                            em::Entry::Group(Submenu::Code) => group(Submenu::Code, "코드".to_string()),
                            em::Entry::Group(Submenu::Keymap) => group(Submenu::Keymap, "단축키 체계".to_string()),
                            em::Entry::Group(Submenu::AutoSave) => group(Submenu::AutoSave, "자동 저장".to_string()),
                            em::Entry::Group(Submenu::Tab) => rsx! {},
                            em::Entry::Sep => rsx! { div { class: "ed-msep" } },
                        }
                    }
                }
            }
            {submenu}
        }
    }

    fn stripe_button(s: &Shared, w: ToolWindow, selected: bool, keymap: Keymap) -> Element {
        let mut stripes = s.stripes;
        let scm_s = s.clone();
        // 알림 opens the notification center, an overlay as in Code-OSS, not a side window (FR-L31.16).
        let selected = if w == ToolWindow::Notifications { s.notifications.borrow().center_open() } else { selected };
        let center_s = s.clone();
        let hint = w.action().map(|a| keymap.hint(a, Os::current())).unwrap_or_default();
        let tip = tooltip_text(w.label(), &hint);
        let class = if selected { "ed-sb on" } else { "ed-sb" };
        rsx! {
            button { key: "{w.label()}", class, title: "{tip}", "aria-label": "{tip}", "aria-pressed": "{selected}", onclick: move |_| {
                if w == ToolWindow::Notifications { crate::app::ui::editor_notifications::view::toggle_center(&center_s); }
                else if w.side() == Side::Right { notice(crate::app::ui::editor_actions::tool_window_notice(w)); } else { stripes.write().toggle(w); }
                if matches!(w, ToolWindow::Commit | ToolWindow::Git) && stripes.read().is_selected(w) { scm_s.scm.refresh(); }
            }, {icon_tone(icon_name(w), 16, if selected { "text" } else { "" })} }
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Strip { Left, Bottom, Right }

    fn icon_name(w: ToolWindow) -> &'static str {
        match w {
            ToolWindow::Project => "folder",
            ToolWindow::Search => "search",
            ToolWindow::Commit => "commit",
            ToolWindow::Git => "git",
            ToolWindow::Extensions => "blocks",
            ToolWindow::Agent => "spark",
            ToolWindow::Notifications => "bell",
            ToolWindow::Terminal => "code",
            ToolWindow::Run => "play",
            ToolWindow::Problems => "warn",
            ToolWindow::Output => "code",
            ToolWindow::Debug => "play",
            ToolWindow::DebugConsole => "code",
        }
    }

    fn stripe_column(s: &Shared, sel: Stripes, keymap: Keymap, strip: Strip) -> Element {
        let (class, windows): (&str, &[ToolWindow]) = match strip {
            Strip::Left => ("ed-stripe ed-stripe-l", &ToolWindow::LEFT_STRIPE),
            Strip::Bottom => ("ed-stripe ed-stripe-b", &ToolWindow::BOTTOM_STRIPE),
            Strip::Right => ("ed-stripe ed-stripe-r", &ToolWindow::RIGHT_STRIPE),
        };
        rsx! {
            nav { class, "aria-label": "도구 창",
                for w in windows.iter().copied() { {stripe_button(s, w, sel.is_selected(w), keymap)} }
            }
        }
    }

    fn side_note(w: ToolWindow, area: &str) -> Element {
        let class = format!("ed-tw {area}");
        rsx! {
            section { class, "aria-label": "{w.label()}",
                div { class: "ed-twh", b { class: "ed-twt", "{w.label()}" } }
                div { style: "padding:12px;",
                    div { style: "color:var(--text-2);", "{SOON}" }
                    div { style: "color:var(--muted); padding-top:6px; font-size:var(--fs-2xs);", "서버가 알려 주면 이곳에 표시됩니다." }
                }
            }
        }
    }

    fn project_tree(s: &Shared, current: Option<&str>) -> Element {
        use crate::app::ui::editor::TreePrompt;
        let mut tabs = s.tabs;
        let mut expanded = s.expanded;
        let mut stripes = s.stripes;
        let mut tree_sel = s.tree_sel;
        let mut tree_multi_sel = s.tree_multi_sel;
        let mut tree_clipboard = s.tree_clipboard;
        let mut tree_drag_src = s.tree_drag_src;
        let mut prompt = s.prompt;
        let mut prompt_text = s.prompt_text;
        let mut prompt_at = s.prompt_at;
        let unsaved = super::unsaved_open_paths(s);
        let root = s.folder.clone();
        let rows = {
            let state = s.host.state.lock().unwrap();
            // `files.exclude` hides rows here, so everything below works on what is shown (FR-L31.17).
            crate::app::ui::editor_settings::visible_tree_rows(
                crate::app::ui::editor::tree_rows(&root, &state.listings, &expanded.read()),
                &root,
                &state.settings.exclude_matcher(),
            )
        };
        let root_name = base_name(&root).to_string();
        let selected: Option<(String, bool)> = tree_sel.read().clone();
        let tree_rows_owned = rows.clone();
        let unsaved_for_key = unsaved.clone();
        let tree_root = root.clone();
        let tree_host = s.host.clone();
        let tree_open_errors = s.open_errors.clone();
        let pending = prompt.read().clone();
        let parent_for_new = crate::app::ui::editor::new_item_parent(selected.as_ref().map(|(p, d)| (p.as_str(), *d)), &root);
        let (new_file_parent, new_dir_parent) = (parent_for_new.clone(), parent_for_new);
        let submit_host = s.host.clone();
        let submit_root = root.clone();
        let unsaved_for_submit = unsaved.clone();
        let submit = move |pending: TreePrompt| {
            let outcome = crate::app::ui::editor::evaluate_prompt_submit(&pending, &prompt_text.read(), &unsaved_for_submit);
            match outcome {
                crate::app::ui::editor::PromptSubmitOutcome::CreateFile { parent, name } => {
                    expanded.write().insert(parent.clone());
                    submit_host.send(HostCommand::CreateFile { parent, name });
                }
                crate::app::ui::editor::PromptSubmitOutcome::CreateDir { parent, name } => {
                    expanded.write().insert(parent.clone());
                    submit_host.send(HostCommand::CreateDir { parent, name });
                }
                crate::app::ui::editor::PromptSubmitOutcome::Rename { path, new_name } => {
                    submit_host.send(HostCommand::Rename { path, new_name });
                }
                crate::app::ui::editor::PromptSubmitOutcome::BlockedDirty { dirty_files, .. } => {
                    notice(format!("저장하지 않은 변경이 있어 이름을 바꿀 수 없습니다. 먼저 저장하세요: {}", dirty_files.iter().map(|u| base_name(u).to_string()).collect::<Vec<_>>().join(", ")));
                    prompt.set(None);
                    prompt_text.set(String::new());
                    return;
                }
                crate::app::ui::editor::PromptSubmitOutcome::Delete { path, is_dir } => {
                    submit_host.send(HostCommand::Delete { path, is_dir });
                }
                crate::app::ui::editor::PromptSubmitOutcome::DeleteMany { items } => {
                    submit_host.send(HostCommand::DeleteMany { items });
                }
                crate::app::ui::editor::PromptSubmitOutcome::EmptyName
                | crate::app::ui::editor::PromptSubmitOutcome::Unchanged => {}
            }
            let _ = &submit_root;
            prompt.set(None);
            prompt_text.set(String::new());
        };
        let mut submit_enter = submit.clone();
        let mut submit_ok = submit.clone();
        // A rename edits the renamed row in place (#797); other prompts sit at the top of the tree.
        let rename_at = crate::app::ui::editor::rename_in_place_row(pending.as_ref(), &rows);
        let mut prompt_inline: Option<Element> = None;
        let prompt_row = match pending.clone() {
            None => rsx! {},
            Some(TreePrompt::Delete { path, is_dir }) => {
                let affected: Vec<String> = unsaved.iter().filter(|p| crate::app::ui::editor::is_at_or_below(p, &path)).cloned().collect();
                let message = crate::app::ui::editor::delete_confirmation(&path, &root, is_dir, &affected);
                let confirm = TreePrompt::Delete { path, is_dir };
                // A deletion cannot be undone: the answer that is safe is the one a stray key or an early
                // double click gives. Cancel is the default (Enter and Escape cancel), and a click on
                // the delete button is ignored for the first 600 ms after the question appears.
                rsx! {
                    div { class: "ed-tn", role: "alertdialog", "aria-label": "삭제 확인", tabindex: "0", style: "--d:0; height:auto; flex-wrap:wrap; padding:var(--sp2); white-space:normal; background:var(--c-red-soft); color:var(--c-red);",
                        onkeydown: move |event| { if matches!(event.key(), Key::Enter | Key::Escape) { event.stop_propagation(); prompt.set(None); } },
                        div { style: "flex:1 1 100%;", "{message}" }
                        button { class: "ed-pj", style: "border:1px solid var(--line); background:var(--surface); color:var(--text);", autofocus: true, onclick: move |_| prompt.set(None), "취소" }
                        button { class: "ed-pj", style: "background:var(--c-red); color:var(--ink-text);", onclick: move |_| {
                            if crate::app::ui::editor::delete_click_allowed(*prompt_at.read(), now_ms()) { submit_ok(confirm.clone()); }
                        }, "삭제" }
                    }
                }
            }
            Some(TreePrompt::DeleteMany { items }) => {
                let affected: Vec<String> = unsaved.iter().filter(|p| items.iter().any(|(ip, _)| crate::app::ui::editor::is_at_or_below(p, ip))).cloned().collect();
                let message = crate::app::ui::editor::delete_many_confirmation(&items, &root, &affected);
                let confirm = TreePrompt::DeleteMany { items };
                rsx! {
                    div { class: "ed-tn", role: "alertdialog", "aria-label": "삭제 확인", tabindex: "0", style: "--d:0; height:auto; flex-wrap:wrap; padding:var(--sp2); white-space:normal; background:var(--c-red-soft); color:var(--c-red);",
                        onkeydown: move |event| { if matches!(event.key(), Key::Enter | Key::Escape) { event.stop_propagation(); prompt.set(None); } },
                        div { style: "flex:1 1 100%;", "{message}" }
                        button { class: "ed-pj", style: "border:1px solid var(--line); background:var(--surface); color:var(--text);", autofocus: true, onclick: move |_| prompt.set(None), "취소" }
                        button { class: "ed-pj", style: "background:var(--c-red); color:var(--ink-text);", onclick: move |_| {
                            if crate::app::ui::editor::delete_click_allowed(*prompt_at.read(), now_ms()) { submit_ok(confirm.clone()); }
                        }, "삭제" }
                    }
                }
            }
            Some(other) => {
                let label = match &other { TreePrompt::NewFile { .. } => "새 파일 이름", TreePrompt::NewDir { .. } => "새 폴더 이름", _ => "새 이름" };
                let enter = other.clone();
                let field = rsx! {
                        input { style: "flex:1; min-width:0; height:22px; border:1px solid var(--line); border-radius:var(--r-xs); background:var(--surface); color:var(--text); padding:0 6px;",
                            "aria-label": "{label}", placeholder: "{label}", value: "{prompt_text}", autofocus: true,
                            // In place on a row, a click in the field must not select, open or toggle the row.
                            onmousedown: move |event| event.stop_propagation(),
                            onclick: move |event| event.stop_propagation(),
                            oninput: move |event| prompt_text.set(event.value()),
                            onblur: move |_| { if crate::app::ui::editor::blur_closes_prompt(&prompt_text.read()) { prompt.set(None); } },
                            onkeydown: move |event| {
                                match event.key() {
                                    Key::Enter => { event.stop_propagation(); submit_enter(enter.clone()); }
                                    Key::Escape => { event.stop_propagation(); prompt.set(None); }
                                    _ => {}
                                }
                            },
                        }
                };
                if rename_at.is_some() {
                    prompt_inline = Some(field);
                    rsx! {}
                } else {
                    let icon_name = crate::app::ui::editor::tree_prompt_icon(&other);
                    rsx! {
                        div { class: "ed-tn", style: "--d:0;",
                            {icon_tone(icon_name, 15, "muted")}
                            {field}
                        }
                    }
                }
            }
        };
        // The tree's menus (owner placement rule 2026-11-13, rules 1 and 2): the header "+" menu and the
        // context menu share one item list and one handler.
        use crate::app::ui::editor_tree_menu::{self as tm, TreeMenuEntry, TreeMenuItem};
        let tree_menu_state = tm::TreeMenuState {
            has_selection: selected.is_some() || !tree_multi_sel.read().is_empty(),
            has_clipboard: tree_clipboard.read().is_some(),
            tab_open: selected.as_ref().is_some_and(|(p, d)| !*d && s.tabs.read().paths().contains(&p.as_str())),
        };
        let run_host = s.host.clone();
        let run_root = root.clone();
        let run_rows = rows.clone();
        let run_unsaved = unsaved.clone();
        let run_s = s.clone();
        let run_selected = selected.clone();
        let run_tree_item = move |item: TreeMenuItem| {
            let items = {
                let sel = tree_multi_sel.read();
                if sel.is_empty() { run_selected.clone().into_iter().collect::<Vec<_>>() } else { sel.clone() }
            };
            let pruned = crate::app::ui::editor::prune_redundant_selection(&items);
            match item {
                TreeMenuItem::NewFile => { prompt_text.set(String::new()); prompt.set(Some(TreePrompt::NewFile { parent: new_file_parent.clone() })); }
                TreeMenuItem::NewFolder => { prompt_text.set(String::new()); prompt.set(Some(TreePrompt::NewDir { parent: new_dir_parent.clone() })); }
                TreeMenuItem::Cut | TreeMenuItem::Copy => {
                    if !pruned.is_empty() {
                        let n = pruned.len();
                        let cut = item == TreeMenuItem::Cut;
                        let kind = if cut { crate::app::ui::editor::ClipboardKind::Cut } else { crate::app::ui::editor::ClipboardKind::Copy };
                        tree_clipboard.set(Some(crate::app::ui::editor::TreeClipboard { kind, paths: pruned }));
                        notice(if cut { format!("{n}개 항목을 잘라냈습니다") } else { format!("{n}개 항목을 복사했습니다") });
                    }
                }
                TreeMenuItem::Paste => {
                    let clip = tree_clipboard.read().clone();
                    if let Some(clip) = clip {
                        let dest_dir = crate::app::ui::editor::new_item_parent(run_selected.as_ref().map(|(p, d)| (p.as_str(), *d)), &run_root);
                        let sources: Vec<String> = clip.paths.into_iter().map(|(p, _)| p).collect();
                        expanded.write().insert(dest_dir.clone());
                        match clip.kind {
                            crate::app::ui::editor::ClipboardKind::Copy => {
                                run_host.send(HostCommand::CopyPaths { sources, dest_dir });
                            }
                            crate::app::ui::editor::ClipboardKind::Cut => {
                                run_host.send(HostCommand::MovePaths { sources, dest_dir });
                                tree_clipboard.set(None);
                            }
                        }
                    }
                }
                TreeMenuItem::Rename => {
                    if let Some((path, _)) = run_selected.clone() {
                        let blocked: Vec<String> = run_unsaved.iter().filter(|u| crate::app::ui::editor::is_at_or_below(u, &path)).cloned().collect();
                        if !blocked.is_empty() {
                            notice(format!("저장하지 않은 변경이 있어 이름을 바꿀 수 없습니다. 먼저 저장하세요: {}", blocked.iter().map(|u| base_name(u).to_string()).collect::<Vec<_>>().join(", ")));
                        } else {
                            prompt_text.set(base_name(&path).to_string());
                            prompt.set(Some(TreePrompt::Rename { path }));
                        }
                    }
                }
                TreeMenuItem::Delete => {
                    if !pruned.is_empty() {
                        prompt_at.set(now_ms());
                        if pruned.len() == 1 {
                            prompt.set(Some(TreePrompt::Delete { path: pruned[0].0.clone(), is_dir: pruned[0].1 }));
                        } else {
                            prompt.set(Some(TreePrompt::DeleteMany { items: pruned }));
                        }
                    }
                }
                TreeMenuItem::CloseTab => {
                    if let Some((path, false)) = run_selected.clone() {
                        run_tab_menu_item(&run_s, crate::app::ui::editor::TabMenuItem::Close, &path);
                    }
                }
                TreeMenuItem::SelectAll => {
                    let (all, last) = crate::app::ui::editor::select_all_tree_rows(&run_rows);
                    tree_multi_sel.set(all);
                    tree_sel.set(last);
                }
            }
        };
        let menu_at = tm::open_menu();
        let plus_open = menu_at == Some(tm::TreeMenuAt::Plus);
        let mut tree_revision = s.revision;
        let mut key_revision = s.revision;
        let tree_key_s = s.clone();
        let tree_menu = match menu_at {
            None => rsx! {},
            Some(at) => {
                let entries = at.entries(tree_menu_state);
                let style = at.style();
                let mac = matches!(Os::current(), Os::Mac);
                let (scrim_s, scrim_s2, menu_key_s) = (s.clone(), s.clone(), s.clone());
                // The items alone, in order: the arrows pass over the lines between them.
                let can_run: Vec<bool> = entries.iter().filter_map(|e| match e { TreeMenuEntry::Item(_, enabled) => Some(*enabled), TreeMenuEntry::Sep => None }).collect();
                let first = can_run.iter().position(|enabled| *enabled);
                let mut items = 0;
                rsx! {
                    div { class: "ed-scrim", style: "z-index:40;",
                        onclick: move |_| { close_tree_menu(&scrim_s); },
                        oncontextmenu: move |event| { event.prevent_default(); close_tree_menu(&scrim_s2); } }
                    div { class: "ed-menu", role: "menu", "aria-label": "프로젝트 메뉴", style: "{style}",
                        onkeydown: move |event| {
                            if event.key() == Key::Escape {
                                event.stop_propagation();
                                event.prevent_default();
                                close_tree_menu(&menu_key_s);
                            }
                        },
                        for (i, entry) in entries.into_iter().enumerate() {
                            {
                                match entry {
                                    TreeMenuEntry::Sep => rsx! { div { key: "sep{i}", class: "ed-msep" } },
                                    TreeMenuEntry::Item(item, enabled) => {
                                        let mut run = run_tree_item.clone();
                                        let hint = item.hint(mac);
                                        let aria_disabled = (!enabled).to_string();
                                        let item_s = s.clone();
                                        let at_item = items;
                                        items += 1;
                                        let all = can_run.clone();
                                        let mut rev = s.revision;
                                        rsx! {
                                            button { key: "{item.label()}", role: "menuitem", "aria-label": "{item.label()}", disabled: !enabled, "aria-disabled": "{aria_disabled}", autofocus: first == Some(at_item),
                                                onmounted: move |event| remember_mount(&TREE_MENU_MOUNTS, at_item.to_string(), event.data()),
                                                onkeydown: move |event| {
                                                    if let Some(next) = crate::app::ui::editor::menu_key_target(&key_name(&event.key()), at_item, &all) {
                                                        event.stop_propagation();
                                                        event.prevent_default();
                                                        focus_mount(&TREE_MENU_MOUNTS, &next.to_string());
                                                        *rev.write() += 1;
                                                    }
                                                },
                                                onclick: move |_| {
                                                    // An item that opens a field or a question leaves the keyboard to it: the
                                                    // row must not take it first, or the new field does not get it.
                                                    if matches!(item, TreeMenuItem::NewFile | TreeMenuItem::NewFolder | TreeMenuItem::Rename | TreeMenuItem::Delete) {
                                                        crate::app::ui::editor_tree_menu::close();
                                                        *rev.write() += 1;
                                                    } else {
                                                        close_tree_menu(&item_s);
                                                    }
                                                    if enabled { run(item); }
                                                },
                                                span { class: "spacer", "{item.label()}" }
                                                if !hint.is_empty() { span { class: "ed-msc", "{hint}" } }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        };
        let paste_selected = selected.clone();
        let paste_host = s.host.clone();
        let paste_root = root.clone();
        let clip_state = tree_clipboard.read().clone();
        let clip_badge = crate::app::ui::editor::clipboard_badge_text(clip_state.as_ref());
        let key_host = s.host.clone();
        let root_for_key = root.clone();
        let root_for_drop = root.clone();
        let drop_root_host = s.host.clone();
        let (tree_container_ti, tree_root_ti, tree_row_tis) = crate::app::ui::editor::tree_roving_tabindex(
            &rows,
            selected.as_ref().map(|(p, d)| (p.as_str(), *d)),
            &tree_multi_sel.read(),
        );
        let reveal_current = current.map(str::to_string);
        let reveal_root = root.clone();
        let reveal_host = s.host.clone();
        let reveal_disabled = reveal_current.is_none();
        let modified = s.scm.modified_paths(&root);
        rsx! {
            section { class: "ed-tw ed-left", "aria-label": "프로젝트",
                // The mockup's three actions and one "+" (owner placement rule 2026-11-13, rule 1).
                div { class: "ed-twh",
                    b { class: "ed-twt", "프로젝트" }
                    div { class: "spacer" }
                    button { class: "ed-ib", title: "추가", "aria-label": "추가", "aria-haspopup": "menu", "aria-expanded": "{plus_open}", onclick: move |_| {
                        crate::app::ui::editor_tree_menu::toggle_plus();
                        *tree_revision.write() += 1;
                    }, {icon("plus")} }
                    button { class: "ed-ib", title: "모두 접기", "aria-label": "모두 접기", onclick: move |_| expanded.write().clear(), {icon_px("chev-dn", 16)} }
                    button { class: "ed-ib", title: "열린 파일 찾기", "aria-label": "열린 파일 찾기", disabled: reveal_disabled, onclick: move |_| {
                        if let Some(cur_path) = reveal_current.clone() {
                            for dir in crate::app::ui::editor::ancestor_dirs_to_expand(&reveal_root, &cur_path) {
                                expanded.write().insert(dir.clone());
                                reveal_host.send(HostCommand::List(dir));
                            }
                            tree_multi_sel.set(vec![(cur_path.clone(), false)]);
                            tree_sel.set(Some((cur_path, false)));
                        }
                    }, {icon("search")} }
                    button { class: "ed-ib", title: "숨기기", "aria-label": "숨기기", onclick: move |_| stripes.write().hide(Side::Left), {icon("close")} }
                }
                {tree_menu}
                div { class: "ed-tree", role: "tree", "aria-label": "프로젝트 트리", "aria-multiselectable": "true", tabindex: "{tree_container_ti}",
                    onkeydown: move |event| {
                        if !crate::app::ui::editor::tree_handles_key(prompt.read().as_ref()) {
                            return;
                        }
                        // Shift+F10 or the context-menu key opens the context menu from the keyboard, as in
                        // Code-OSS, beside right-click (compose-rust#417, #100, #717; #832).
                        {
                            let m = event.modifiers();
                            if crate::app::ui::editor::tab_menu_key(&key_name(&event.key()), m.contains(Modifiers::CONTROL), m.contains(Modifiers::SHIFT), m.contains(Modifiers::ALT), m.contains(Modifiers::META)) {
                                event.stop_propagation();
                                event.prevent_default();
                                crate::app::ui::editor_tree_menu::open(crate::app::ui::editor_tree_menu::TreeMenuAt::Keyboard);
                                *key_revision.write() += 1;
                                return;
                            }
                        }
                        if event.key() == Key::Escape {
                            event.stop_propagation();
                            if close_tree_menu(&tree_key_s) {
                                return;
                            }
                            if let Some(current_path) = tabs.read().current_path() {
                                tree_host.send(HostCommand::Focus(current_path.to_string()));
                            }
                            return;
                        }
                        let m = event.modifiers();
                        let cmd = m.contains(Modifiers::META) || m.contains(Modifiers::CONTROL);
                        // Copy, cut and paste are Cmd or Ctrl alone; with Shift or Alt the chord is
                        // the window's, such as ⇧⌘X for 확장 (#1490).
                        if cmd && !m.intersects(Modifiers::SHIFT | Modifiers::ALT) {
                            match event.key() {
                                Key::Character(ref c) if c.eq_ignore_ascii_case("c") => {
                                    event.stop_propagation();
                                    event.prevent_default();
                                    let sel = tree_multi_sel.read();
                                    let items = if sel.is_empty() {
                                        selected.clone().into_iter().collect::<Vec<_>>()
                                    } else {
                                        sel.clone()
                                    };
                                    let pruned = crate::app::ui::editor::prune_redundant_selection(&items);
                                    if !pruned.is_empty() {
                                        let n = pruned.len();
                                        tree_clipboard.set(Some(crate::app::ui::editor::TreeClipboard {
                                            kind: crate::app::ui::editor::ClipboardKind::Copy,
                                            paths: pruned,
                                        }));
                                        notice(format!("{n}개 항목을 복사했습니다"));
                                    }
                                    return;
                                }
                                Key::Character(ref c) if c.eq_ignore_ascii_case("x") => {
                                    event.stop_propagation();
                                    event.prevent_default();
                                    let sel = tree_multi_sel.read();
                                    let items = if sel.is_empty() {
                                        selected.clone().into_iter().collect::<Vec<_>>()
                                    } else {
                                        sel.clone()
                                    };
                                    let pruned = crate::app::ui::editor::prune_redundant_selection(&items);
                                    if !pruned.is_empty() {
                                        let n = pruned.len();
                                        tree_clipboard.set(Some(crate::app::ui::editor::TreeClipboard {
                                            kind: crate::app::ui::editor::ClipboardKind::Cut,
                                            paths: pruned,
                                        }));
                                        notice(format!("{n}개 항목을 잘라냈습니다"));
                                    }
                                    return;
                                }
                                Key::Character(ref c) if c.eq_ignore_ascii_case("v") => {
                                    event.stop_propagation();
                                    event.prevent_default();
                                    let clip = tree_clipboard.read().clone();
                                    if let Some(clip) = clip {
                                        let dest_dir = crate::app::ui::editor::new_item_parent(selected.as_ref().map(|(p, d)| (p.as_str(), *d)), &root_for_key);
                                        let sources: Vec<String> = clip.paths.into_iter().map(|(p, _)| p).collect();
                                        expanded.write().insert(dest_dir.clone());
                                        match clip.kind {
                                            crate::app::ui::editor::ClipboardKind::Copy => {
                                                key_host.send(HostCommand::CopyPaths { sources, dest_dir });
                                            }
                                            crate::app::ui::editor::ClipboardKind::Cut => {
                                                key_host.send(HostCommand::MovePaths { sources, dest_dir });
                                                tree_clipboard.set(None);
                                            }
                                        }
                                    }
                                    return;
                                }
                                _ => {}
                            }
                        } else if !cmd && matches!(event.key(), Key::Delete | Key::Backspace) {
                            let sel = tree_multi_sel.read();
                            let items = if sel.is_empty() {
                                selected.clone().into_iter().collect::<Vec<_>>()
                            } else {
                                sel.clone()
                            };
                            let pruned = crate::app::ui::editor::prune_redundant_selection(&items);
                            if !pruned.is_empty() {
                                event.stop_propagation();
                                event.prevent_default();
                                prompt_at.set(now_ms());
                                if pruned.len() == 1 {
                                    prompt.set(Some(TreePrompt::Delete { path: pruned[0].0.clone(), is_dir: pruned[0].1 }));
                                } else {
                                    prompt.set(Some(TreePrompt::DeleteMany { items: pruned }));
                                }
                            }
                            return;
                        }
                        if cmd || m.contains(Modifiers::ALT) {
                            return;
                        }
                        let key_str = key_name(&event.key());
                        let cur_sel = tree_sel.read().clone();
                        let outcome = crate::app::ui::editor::tree_key_action(
                            &tree_rows_owned,
                            cur_sel.as_ref().map(|(p, d)| (p.as_str(), *d)),
                            &tree_root,
                            &key_str,
                        );
                        if let Some(action) = outcome {
                            event.stop_propagation();
                            match action {
                                crate::app::ui::editor::TreeKeyOutcome::Select(p, is_dir) => {
                                    focus_mount(&ROW_MOUNTS, &p);
                                    tree_multi_sel.set(vec![(p.clone(), is_dir)]);
                                    tree_sel.set(Some((p, is_dir)));
                                }
                                crate::app::ui::editor::TreeKeyOutcome::Expand(p) => {
                                    expanded.write().insert(p.clone());
                                    tree_host.send(HostCommand::List(p));
                                }
                                crate::app::ui::editor::TreeKeyOutcome::Collapse(p) => {
                                    expanded.write().remove(&p);
                                }
                                crate::app::ui::editor::TreeKeyOutcome::OpenFile(p) => {
                                    tree_open_errors.borrow_mut().remove(&p);
                                    tabs.write().open(&p);
                                    tree_host.send(HostCommand::Open(p.clone()));
                                    tree_host.send(HostCommand::Focus(p));
                                }
                                crate::app::ui::editor::TreeKeyOutcome::Rename(p) => {
                                    let blocked: Vec<String> = unsaved_for_key.iter().filter(|u| crate::app::ui::editor::is_at_or_below(u, &p)).cloned().collect();
                                    if !blocked.is_empty() {
                                        notice(format!("저장하지 않은 변경이 있어 이름을 바꿀 수 없습니다. 먼저 저장하세요: {}", blocked.iter().map(|u| base_name(u).to_string()).collect::<Vec<_>>().join(", ")));
                                    } else {
                                        prompt_text.set(base_name(&p).to_string());
                                        prompt.set(Some(TreePrompt::Rename { path: p }));
                                    }
                                }
                            }
                        }
                    },
                    div { class: "ed-tn", role: "treeitem", "aria-expanded": "true", "aria-label": "{root_name} 폴더", tabindex: "{tree_root_ti}", style: "--d:0;",
                        ondragover: move |event| { event.prevent_default(); },
                        ondrop: move |event| {
                            event.prevent_default();
                            let drag_src = tree_drag_src.read().clone();
                            if let Some(src) = drag_src {
                                let dest_dir = root_for_drop.clone();
                                let multi = tree_multi_sel.read().clone();
                                let sources = if multi.iter().any(|(p, _)| p == &src) {
                                    crate::app::ui::editor::prune_redundant_selection(&multi)
                                        .into_iter()
                                        .map(|(p, _)| p)
                                        .filter(|p| p != &dest_dir)
                                        .collect()
                                } else if src != dest_dir {
                                    vec![src]
                                } else {
                                    Vec::new()
                                };
                                if !sources.is_empty() {
                                    drop_root_host.send(HostCommand::MovePaths { sources, dest_dir });
                                }
                                tree_drag_src.set(None);
                            }
                        },
                        {icon_tone("chev-dn", 12, "muted")} {icon_tone("folder", 15, "muted")} span { class: "ellipsis", b { "{root_name}" } }
                    }
                    if let Some(badge) = clip_badge {
                        div { class: "ed-tn", style: "--d:0; padding:0 var(--sp2); background:var(--surface-2);",
                            span { class: "ed-sc", style: "flex:none;", "{badge}" }
                            div { class: "spacer" }
                            button { class: "ed-sc", title: "붙여넣기", "aria-label": "붙여넣기", style: "flex:none; cursor:pointer; color:var(--text);", onclick: move |event| {
                                event.stop_propagation();
                                let clip = tree_clipboard.read().clone();
                                if let Some(clip) = clip {
                                    let dest_dir = crate::app::ui::editor::new_item_parent(paste_selected.as_ref().map(|(p, d)| (p.as_str(), *d)), &paste_root);
                                    let sources: Vec<String> = clip.paths.into_iter().map(|(p, _)| p).collect();
                                    expanded.write().insert(dest_dir.clone());
                                    match clip.kind {
                                        crate::app::ui::editor::ClipboardKind::Copy => {
                                            paste_host.send(HostCommand::CopyPaths { sources, dest_dir });
                                        }
                                        crate::app::ui::editor::ClipboardKind::Cut => {
                                            paste_host.send(HostCommand::MovePaths { sources, dest_dir });
                                            tree_clipboard.set(None);
                                        }
                                    }
                                }
                            }, "붙여넣기" }
                            button { class: "ed-ib", title: "클립보드 비우기", "aria-label": "클립보드 비우기", style: "width:20px; height:20px; flex-shrink:0;", onclick: move |event| {
                                event.stop_propagation();
                                tree_clipboard.set(None);
                            }, {icon_px("close", 12)} }
                        }
                    }
                    {prompt_row}
                    for (row_idx, row) in rows.iter().enumerate() {
                        {
                            let row_ti = tree_row_tis.get(row_idx).copied().unwrap_or("-1");
                            let path = row.path.clone();
                            let host = s.host.clone();
                            let mut recent_files = s.recent_files;
                            let is_dir = row.is_dir;
                            let in_multi = tree_multi_sel.read().iter().any(|(p, _)| p == &row.path);
                            let in_cut = tree_clipboard.read().as_ref().is_some_and(|c| c.kind == crate::app::ui::editor::ClipboardKind::Cut && c.paths.iter().any(|(p, _)| p == &row.path));
                            let chosen = in_multi || selected.as_ref().map(|(p, _)| p.as_str()) == Some(row.path.as_str());
                            let active_row = chosen || (selected.is_none() && tree_multi_sel.read().is_empty() && current == Some(row.path.as_str()));
                            let is_mod = !is_dir && modified.contains(&row.path);
                            let class = crate::app::ui::editor::tree_row_class(active_row, is_mod);
                            let depth = row.depth + 1;
                            let row_style = if in_cut { format!("--d:{depth}; opacity:0.55;") } else { format!("--d:{depth};") };
                            let ctx_path = row.path.clone();
                            let mut ctx_revision = s.revision;
                            let row_label = crate::app::ui::editor::tree_item_aria_label(&row.name, is_dir);
                            let path_for_down = row.path.clone();
                            let rows_for_down = rows.clone();
                            let rows_for_click = rows.clone();
                            let preview_s = s.clone();
                            let keep_s = s.clone();
                            let keep_path = row.path.clone();
                            let drag_path = row.path.clone();
                            let drop_path = row.path.clone();
                            let drop_is_dir = is_dir;
                            let drop_host = s.host.clone();
                            let drop_root = root.clone();
                            rsx! { div { key: "{row.path}", class, role: "treeitem", "aria-label": "{row_label}", "aria-selected": "{chosen}", tabindex: "{row_ti}", style: "{row_style}",
                                "aria-expanded": if is_dir { "{row.open}" } else { "" },
                                draggable: "true",
                                onmounted: { let mount_path = row.path.clone(); move |event| remember_mount(&ROW_MOUNTS, mount_path.clone(), event.data()) },
                                ondragstart: move |_| {
                                    tree_drag_src.set(Some(drag_path.clone()));
                                },
                                ondragend: move |_| {
                                    tree_drag_src.set(None);
                                },
                                ondragover: move |event| {
                                    event.prevent_default();
                                },
                                ondrop: move |event| {
                                    event.prevent_default();
                                    let drag_src = tree_drag_src.read().clone();
                                    if let Some(src) = drag_src {
                                        let dest_dir = if drop_is_dir {
                                            drop_path.clone()
                                        } else {
                                            crate::app::ui::editor::new_item_parent(Some((drop_path.as_str(), false)), &drop_root)
                                        };
                                        let multi = tree_multi_sel.read().clone();
                                        let raw_sources = if multi.iter().any(|(p, _)| p == &src) {
                                            crate::app::ui::editor::prune_redundant_selection(&multi)
                                                .into_iter()
                                                .map(|(p, _)| p)
                                                .collect()
                                        } else {
                                            vec![src]
                                        };
                                        let sources = crate::app::ui::editor::filter_move_sources(raw_sources, &dest_dir);
                                        if !sources.is_empty() {
                                            expanded.write().insert(dest_dir.clone());
                                            drop_host.send(HostCommand::MovePaths { sources, dest_dir });
                                        }
                                        tree_drag_src.set(None);
                                    }
                                },
                                onmousedown: move |event| {
                                    let close = prompt.read().as_ref().is_some_and(|p| crate::app::ui::editor::row_click_closes_prompt(p, &prompt_text.read()));
                                    if close { prompt.set(None); }
                                    let m = event.modifiers();
                                    let shift = m.contains(Modifiers::SHIFT);
                                    let toggle = m.contains(Modifiers::META) || m.contains(Modifiers::CONTROL);
                                    super::MODIFIER_CLICK.with(|c| c.set(shift || toggle));
                                    if shift || toggle {
                                        event.stop_propagation();
                                        let new_multi = crate::app::ui::editor::update_tree_selection(
                                            &tree_multi_sel.read(),
                                            (path_for_down.clone(), is_dir),
                                            &rows_for_down,
                                            shift,
                                            toggle,
                                        );
                                        let new_sel = new_multi.last().cloned().or_else(|| Some((path_for_down.clone(), is_dir)));
                                        tree_multi_sel.set(new_multi);
                                        tree_sel.set(new_sel);
                                    }
                                },
                                onclick: move |_| {
                                    if super::MODIFIER_CLICK.with(|c| c.replace(false)) {
                                        return;
                                    }
                                    let close = prompt.read().as_ref().is_some_and(|p| crate::app::ui::editor::row_click_closes_prompt(p, &prompt_text.read()));
                                    if close { prompt.set(None); }
                                    let new_multi = crate::app::ui::editor::update_tree_selection(
                                        &tree_multi_sel.read(),
                                        (path.clone(), is_dir),
                                        &rows_for_click,
                                        false,
                                        false,
                                    );
                                    let new_sel = new_multi.last().cloned().or_else(|| Some((path.clone(), is_dir)));
                                    tree_multi_sel.set(new_multi);
                                    tree_sel.set(new_sel);
                                    if is_dir {
                                        let was_open = expanded.read().contains(&path);
                                        if was_open { expanded.write().remove(&path); }
                                        else { expanded.write().insert(path.clone()); host.send(HostCommand::List(path.clone())); }
                                    } else {
                                        // A single click opens the preview tab; a double-click (`ondoubleclick`,
                                        // compose-rust#417) keeps it (FR-L31.5).
                                        open_preview(&preview_s, &path);
                                        record_recent_file(&mut recent_files, &path);
                                    }
                                },
                                ondoubleclick: move |_| {
                                    if !is_dir {
                                        open_tab_file(&keep_s, &keep_path);
                                    }
                                },
                                // Right-click selects the row (keeping a multi-selection it is part of)
                                // and opens the tree's context menu (owner placement rule, rule 2).
                                oncontextmenu: move |event| {
                                    event.prevent_default();
                                    event.stop_propagation();
                                    if !tree_multi_sel.read().iter().any(|(p, _)| p == &ctx_path) {
                                        tree_multi_sel.set(vec![(ctx_path.clone(), is_dir)]);
                                    }
                                    tree_sel.set(Some((ctx_path.clone(), is_dir)));
                                    let at = event.client_coordinates();
                                    crate::app::ui::editor_tree_menu::open(crate::app::ui::editor_tree_menu::TreeMenuAt::Pointer { x: at.x, y: at.y });
                                    *ctx_revision.write() += 1;
                                },
                                if is_dir { if row.open { {icon_tone("chev-dn", 12, "muted")} } else { {icon_tone("chev", 12, "muted")} } } else { span { class: "chev-sp" } }
                                if is_dir { {icon_tone("folder", 15, "muted")} } else { {icon_tone("file", 15, "muted")} }
                                if rename_at == Some(row_idx) {
                                    {prompt_inline.take()}
                                } else {
                                    span { class: "ellipsis", "{row.name}" }
                                }
                            } }
                        }
                    }
                }
            }
        }
    }

    /// Whether a modal is up: the trust prompt, the unsaved-changes sheet or an extension's modal
    /// message (#831). Code-OSS's modal dialogs block the workbench, so the ⋯ menu stays closed.
    pub(super) fn modal_up(s: &Shared) -> bool {
        crate::app::ui::workspace_trust::view::prompt_up(s) || s.close_confirm.peek().is_some() || s.notifications.borrow().modal().is_some() || s.debug.peek().task_prompt.is_some() || s.term_paste_confirm.peek().is_open()
    }

    /// Where the tab menu opens from the keyboard (Shift+F10 or the context-menu key): under its tab
    /// in the last layout, moved left where it would pass the strip's right edge.
    pub(super) fn keyboard_tab_menu_anchor(strip: DragRect, tab: DragRect) -> (f64, f64) {
        let x = tab.left.min(strip.right - f64::from(crate::app::ui::editor::TAB_MENU_MIN_W)).max(strip.left);
        (x, tab.bottom)
    }

    /// Closes the tab menu and gives the keyboard back: to the tab it was opened from by key, or to
    /// the open file when the pointer opened it. Returns whether there was a menu.
    fn close_tab_menu(s: &Shared) -> bool {
        let mut tab_menu = s.tab_menu;
        let Some(menu) = tab_menu.peek().clone() else { return false };
        tab_menu.set(None);
        let index = s.tabs.peek().paths().iter().position(|p| *p == menu.path);
        match index {
            Some(i) if menu.by_key => {
                KEYBOARD_ASKED.with(|asked| asked.set(true));
                focus_mount(&TAB_MOUNTS, &i.to_string());
            }
            _ => {
                if let Some(target) = crate::app::ui::editor::editor_focus_target(s.tabs.peek().current_path()) {
                    s.host.send(HostCommand::Focus(target.clone()));
                    focus_editor(s, &target);
                }
            }
        }
        true
    }

    /// Closes the file tree's menu. The keyboard goes back to the row the context menu was opened on;
    /// without one, and after the "+" menu, where [`keyboard_after_closing`] puts it. Returns whether
    /// there was a menu.
    fn close_tree_menu(s: &Shared) -> bool {
        use crate::app::ui::editor_tree_menu::{self as tm, TreeMenuAt};
        let Some(at) = tm::open_menu() else { return false };
        tm::close();
        let row = s.tree_sel.peek().as_ref().map(|(path, _)| path.clone());
        if let (TreeMenuAt::Pointer { .. } | TreeMenuAt::Keyboard, Some(path)) = (at, row) {
            KEYBOARD_ASKED.with(|asked| asked.set(true));
            focus_mount(&ROW_MOUNTS, &path);
        }
        crate::app::editor_host::redraw(s.revision);
        true
    }

    fn tab_strip(s: &Shared, paths: &[String], dirty: &[bool], current: Option<&str>) -> Element {
        let mut tabs = s.tabs;
        let mut menu_open = s.menu_open;
        let host = s.host.clone();
        let scm = s.scm.clone();
        let strip_s = s.clone();
        let menu_s = s.clone();
        let modified = s.scm.modified_paths(&s.folder);
        let paths_owned: Vec<String> = paths.to_vec();
        let dirty_owned: Vec<bool> = dirty.to_vec();
        let current_owned: Option<String> = current.map(str::to_string);
        let (strip_ti, tab_tis) = crate::app::ui::editor::tab_strip_roving_tabindex(paths, current);
        let model = s.tabs.read().clone();
        let drop_at = *s.tab_drop.read();
        rsx! {
            div { class: "ed-tabs", role: "tablist", "aria-label": "열린 파일", tabindex: "{strip_ti}",
                onmounted: move |event| STRIP_MOUNT.with(|m| *m.borrow_mut() = Some(event.data())),
                onkeydown: move |event| {
                    if event.key() == Key::Escape {
                        event.stop_propagation();
                        if cancel_tab_drag(&strip_s) {
                            return;
                        }
                        if let Some(ref current_path) = current_owned {
                            host.send(HostCommand::Focus(current_path.clone()));
                        }
                        return;
                    }
                    let key_str = key_name(&event.key());
                    let m = event.modifiers();
                    // Shift+F10 / ContextMenu opens the current tab's own context menu directly,
                    // matching right-click on a tab (FR-L31.5).
                    if crate::app::ui::editor::tab_menu_key(
                        &key_str,
                        m.contains(Modifiers::CONTROL),
                        m.contains(Modifiers::SHIFT),
                        m.contains(Modifiers::ALT),
                        m.contains(Modifiers::META),
                    ) {
                        event.stop_propagation();
                        event.prevent_default();
                        if let Some(ref current_path) = current_owned
                            && let Some(i) = paths_owned.iter().position(|p| p == current_path)
                            && let Some((strip, boxes)) = strip_boxes(strip_s.window, paths_owned.len())
                        {
                            let (x, y) = keyboard_tab_menu_anchor(strip, boxes[i]);
                            menu_open.set(false);
                            let mut tab_menu = strip_s.tab_menu;
                            tab_menu.set(Some(TabMenu { path: current_path.clone(), x, y, by_key: true }));
                        }
                        return;
                    }
                    // Move Editor Left / Right (FR-L31.5).
                    if let Some(right) = crate::app::ui::editor::tab_move_key(
                        &key_str,
                        m.contains(Modifiers::CONTROL),
                        m.contains(Modifiers::SHIFT),
                        m.contains(Modifiers::ALT),
                        m.contains(Modifiers::META),
                    ) {
                        event.stop_propagation();
                        if let Some(ref current_path) = current_owned {
                            let mut t = tabs.write();
                            if right { t.move_right(current_path); } else { t.move_left(current_path); }
                        }
                        return;
                    }
                    let outcome = crate::app::ui::editor::tab_strip_key_with_dirty(
                        &paths_owned,
                        &dirty_owned,
                        current_owned.as_deref(),
                        &key_str,
                    );
                    if let Some(action) = outcome {
                        event.stop_propagation();
                        match action {
                            crate::app::ui::editor::TabKeyOutcome::Activate(path) => {
                                if let Some(i) = crate::app::ui::editor::tab_key_focus(&paths_owned, &crate::app::ui::editor::TabKeyOutcome::Activate(path.clone())) {
                                    focus_mount(&TAB_MOUNTS, &i.to_string());
                                }
                                scm.close_diff();
                                tabs.write().activate(&path);
                                if let Some(handle) = webview_handle_from_tab(&path) {
                                    host.send(HostCommand::Webview(crate::editor::webview::WebviewEvent::ViewState {
                                        handle: handle.to_string(),
                                        visible: true,
                                        active: true,
                                        position: 1,
                                    }));
                                } else {
                                    host.send(HostCommand::Focus(path));
                                }
                            }
                            crate::app::ui::editor::TabKeyOutcome::Close(path) | crate::app::ui::editor::TabKeyOutcome::RefuseDirty(path) => {
                                // A dirty tab is not closed at once: the window asks, as Code-OSS does.
                                sync_dirty(&strip_s);
                                let request = strip_s.tabs.read().close_request(&path);
                                request_close(&strip_s, request);
                            }
                        }
                    }
                },
                for (i, path) in paths.iter().enumerate() {
                    {
                        let tab_ti = tab_tis.get(i).copied().unwrap_or("-1");
                        let path = path.clone(); let close_path = path.clone();
                        let close_path_key = path.clone();
                        let host = s.host.clone(); let key_host = s.host.clone();
                        let close_s = s.clone(); let close_key_s = s.clone();
                        let mut recent_files = s.recent_files;
                        let mut key_recent_files = s.recent_files;
                        let selected = current == Some(path.as_str());
                        let label = if let Some(handle) = webview_handle_from_tab(&path) {
                            s.bridge.borrow().webview_panes().get(handle).map(|p| p.title.clone()).unwrap_or_else(|| base_name(&path).to_string())
                        } else {
                            base_name(&path).to_string()
                        };
                        let deleted = s.uris.borrow().get(&path).and_then(|u| s.bridge.borrow().document(u).map(|d| crate::app::ui::editor_states::is_deleted(d.external_change))).unwrap_or(false);
                        let shown_label = crate::app::ui::editor_states::tab_label(&label, deleted);
                        let label_style = crate::app::ui::editor_states::tab_label_style(deleted);
                        let is_mod = modified.contains(&path);
                        let pinned = model.is_pinned(&path);
                        let preview = model.is_preview(&path);
                        let class = crate::app::ui::editor::tab_class_with(selected, is_mod, pinned, preview);
                        let tab_label = crate::app::ui::editor::tab_aria_label(&shown_label, dirty[i]);
                        let close_label = if pinned { format!("고정 해제: {label}") } else { format!("닫기: {label}") };
                        let scm = s.scm.clone();
                        let key_scm = s.scm.clone();
                        let tab_path = path.clone();
                        let keep_path = path.clone();
                        let menu_path = path.clone();
                        let mut tab_menu = s.tab_menu;
                        let mut top_menu = s.menu_open;
                        let (press_s, move_s, release_s, cancel_s) = (s.clone(), s.clone(), s.clone(), s.clone());
                        rsx! {
                        if drop_at == Some(i) { span { class: "ed-drop", "aria-hidden": "true" } }
                        div { class, role: "tab", "aria-selected": "{selected}", "aria-label": "{tab_label}", tabindex: "{tab_ti}", title: "{path}",
                            onclick: move |_| {
                                scm.close_diff();
                                tabs.write().activate(&path);
                                record_recent_file(&mut recent_files, &path);
                                if let Some(handle) = webview_handle_from_tab(&path) {
                                    host.send(HostCommand::Webview(crate::editor::webview::WebviewEvent::ViewState {
                                        handle: handle.to_string(),
                                        visible: true,
                                        active: true,
                                        position: 1,
                                    }));
                                } else {
                                    host.send(HostCommand::Focus(path.clone()));
                                }
                            },
                            ondoubleclick: move |_| {
                                tabs.write().keep_open(&keep_path);
                            },
                            onmounted: move |event| remember_mount(&TAB_MOUNTS, i.to_string(), event.data()),
                            // The tab that took the press keeps hearing the pointer wherever it goes.
                            onpointerdown: move |event| {
                                if event.trigger_button() == Some(MouseButton::Primary) {
                                    let at = event.client_coordinates();
                                    tab_pressed(&press_s, i, DragPoint::new(at.x, at.y));
                                }
                            },
                            onpointermove: move |event| {
                                let at = event.client_coordinates();
                                tab_dragged(&move_s, DragPoint::new(at.x, at.y), event.pointer_id() as u32);
                            },
                            onpointerup: move |_| tab_released(&release_s),
                            onpointercancel: move |_| { cancel_tab_drag(&cancel_s); },
                            oncontextmenu: move |event| {
                                event.prevent_default();
                                event.stop_propagation();
                                let at = event.client_coordinates();
                                top_menu.set(false);
                                tab_menu.set(Some(TabMenu { path: menu_path.clone(), x: at.x, y: at.y, by_key: false }));
                            },
                            onkeydown: move |event| {
                                if matches!(event.key(), Key::Enter) || matches!(event.key(), Key::Character(ref c) if c == " ") {
                                    event.stop_propagation();
                                    key_scm.close_diff();
                                    tabs.write().activate(&tab_path);
                                    record_recent_file(&mut key_recent_files, &tab_path);
                                    if let Some(handle) = webview_handle_from_tab(&tab_path) {
                                        key_host.send(HostCommand::Webview(crate::editor::webview::WebviewEvent::ViewState {
                                            handle: handle.to_string(),
                                            visible: true,
                                            active: true,
                                            position: 1,
                                        }));
                                    } else {
                                        key_host.send(HostCommand::Focus(tab_path.clone()));
                                    }
                                }
                            },
                            {icon_px(if selected { "file-w" } else { "file" }, 14)}
                            span { class: "ellipsis", style: "{label_style}", "{shown_label}" }
                            if dirty[i] { span { class: "ed-dirty" } }
                            // A pinned tab shows the pin where the close button is; a click on it unpins, as in Code-OSS.
                            button {
                                class: "ed-tx",
                                tabindex: "-1",
                                title: "{close_label}",
                                "aria-label": "{close_label}",
                                onclick: move |event| {
                                    event.stop_propagation();
                                    if pinned {
                                        let mut t = close_s.tabs;
                                        t.write().unpin(&close_path);
                                        return;
                                    }
                                    sync_dirty(&close_s);
                                    let request = close_s.tabs.read().close_request(&close_path);
                                    request_close(&close_s, request);
                                },
                                onkeydown: move |event| {
                                    if matches!(event.key(), Key::Enter) || matches!(event.key(), Key::Character(ref c) if c == " ") {
                                        event.stop_propagation();
                                        if pinned {
                                            let mut t = close_key_s.tabs;
                                            t.write().unpin(&close_path_key);
                                            return;
                                        }
                                        sync_dirty(&close_key_s);
                                        let request = close_key_s.tabs.read().close_request(&close_path_key);
                                        request_close(&close_key_s, request);
                                    }
                                },
                                if pinned {
                                    {icon_px(if selected { "pin-w" } else { "pin" }, 12)}
                                } else {
                                    {icon_px(if selected { "close-w" } else { "close" }, 12)}
                                }
                            }
                        } }
                    }
                }
                if drop_at == Some(paths.len()) { span { class: "ed-drop", "aria-hidden": "true" } }
                div { class: "spacer" }
                button { class: "ed-ib", title: "탭 메뉴", "aria-label": "탭 메뉴", onclick: move |_| { crate::app::ui::editor_menu::close_submenu(); let open = *menu_open.read(); menu_open.set(crate::app::ui::editor_menu::toggled(open, modal_up(&menu_s))); }, {icon("more")} }
            }
        }
    }

    /// The context menu of a tab (FR-L31.5): Code-OSS's close, pin and keep-open items, and the move items
    /// that do from the menu what dragging the tab does.
    /// It takes the keyboard while it is open: the arrows, Home and End move among the items that can
    /// run, and Escape closes it.
    fn tab_context_menu(s: &Shared, menu: &TabMenu) -> Element {
        use crate::app::ui::editor::TabMenuItem;
        let TabMenu { path, x, y, .. } = menu;
        let path = path.as_str();
        let mut items = crate::app::ui::editor::tab_menu_items(&s.tabs.read(), path);
        items.extend(crate::app::ui::editor_torn::menu_items(s, path));
        // Code-OSS's groups: the close items | keep open and pin | (Ember) the move items.
        let seps: Vec<bool> = items
            .iter()
            .enumerate()
            .map(|(i, (item, _))| match item {
                TabMenuItem::KeepOpen | TabMenuItem::MoveLeft | TabMenuItem::NewWindow => true,
                TabMenuItem::Pin | TabMenuItem::Unpin => i == 0 || items[i - 1].0 != TabMenuItem::KeepOpen,
                _ => false,
            })
            .collect();
        let enabled_items: Vec<bool> = items.iter().map(|(_, enabled)| *enabled).collect();
        let first = enabled_items.iter().position(|enabled| *enabled);
        let mut tab_menu = s.tab_menu;
        let key_s = s.clone();
        let style = format!("position:fixed; left:{x}px; top:{y}px; right:auto;");
        rsx! {
            div { class: "ed-scrim", onclick: move |_| tab_menu.set(None), oncontextmenu: move |event| { event.prevent_default(); tab_menu.set(None); } }
            div { class: "ed-menu ed-tabmenu", role: "menu", "aria-label": "탭 메뉴", style: "{style}",
                onkeydown: move |event| {
                    if event.key() == Key::Escape {
                        event.stop_propagation();
                        event.prevent_default();
                        close_tab_menu(&key_s);
                    }
                },
                for (i, (item, enabled)) in items.into_iter().enumerate() {
                    {
                        let s = s.clone();
                        let path = path.to_string();
                        let mut tab_menu = s.tab_menu;
                        let sep = seps[i];
                        let aria_disabled = (!enabled).to_string();
                        let all = enabled_items.clone();
                        let mut revision = s.revision;
                        rsx! {
                            if sep { div { class: "ed-msep" } }
                            button { role: "menuitem", disabled: !enabled, "aria-disabled": "{aria_disabled}", autofocus: first == Some(i),
                                onmounted: move |event| remember_mount(&TAB_MENU_MOUNTS, i.to_string(), event.data()),
                                onkeydown: move |event| {
                                    if let Some(next) = crate::app::ui::editor::menu_key_target(&key_name(&event.key()), i, &all) {
                                        event.stop_propagation();
                                        event.prevent_default();
                                        focus_mount(&TAB_MENU_MOUNTS, &next.to_string());
                                        *revision.write() += 1;
                                    }
                                },
                                onclick: move |_| {
                                    tab_menu.set(None);
                                    if enabled { run_tab_menu_item(&s, item, &path); }
                                },
                                span { class: "spacer", "{item.label()}" }
                            }
                        }
                    }
                }
            }
        }
    }

    fn run_tab_menu_item(s: &Shared, item: crate::app::ui::editor::TabMenuItem, path: &str) {
        use crate::app::ui::editor::TabMenuItem;
        let mut tabs = s.tabs;
        match item {
            TabMenuItem::KeepOpen => tabs.write().keep_open(path),
            TabMenuItem::Pin => tabs.write().pin(path),
            TabMenuItem::Unpin => tabs.write().unpin(path),
            TabMenuItem::MoveLeft => { tabs.write().move_left(path); }
            TabMenuItem::MoveRight => { tabs.write().move_right(path); }
            TabMenuItem::NewWindow => { crate::app::ui::editor_torn::tear_off(s, path, None); }
            TabMenuItem::MainWindow => { crate::app::ui::editor_torn::merge_into_main(s, path); }
            TabMenuItem::Close | TabMenuItem::CloseOthers | TabMenuItem::CloseRight | TabMenuItem::CloseAll => {
                sync_dirty(s);
                let request = {
                    let t = tabs.read();
                    match item {
                        TabMenuItem::Close => t.close_request(path),
                        TabMenuItem::CloseOthers => t.close_others_request(path),
                        TabMenuItem::CloseRight => t.close_right_request(path),
                        _ => t.close_all_request(),
                    }
                };
                if request.anchor.is_some() {
                    s.scm.close_diff();
                }
                request_close(s, request);
            }
        }
    }

    /// The unsaved-changes question on a close (FR-L31.5), worded and ordered as Code-OSS's dialog:
    /// 저장 (모두 저장 for several files), 저장 안 함, 취소. 취소 is the default and Escape answers it.
    fn close_confirm_sheet(s: &Shared, request: &crate::app::ui::editor::CloseRequest) -> Element {
        use crate::app::ui::editor::DirtyChoice;
        let title = request.confirm_title();
        let detail = request.confirm_detail();
        let save_label = request.save_label();
        let names = request.dirty_names();
        let (save_s, dont_s, cancel_s, key_s, scrim_s) = (s.clone(), s.clone(), s.clone(), s.clone(), s.clone());
        rsx! {
            div { class: "modal", role: "presentation",
                onclick: move |_| answer_close(&scrim_s, DirtyChoice::Cancel),
                onkeydown: move |event| {
                    if event.key() == Key::Escape {
                        event.stop_propagation();
                        answer_close(&key_s, DirtyChoice::Cancel);
                    }
                },
                div { class: "card ed-confirm", role: "alertdialog", "aria-modal": "true", "aria-label": "{title}",
                    onclick: move |event| event.stop_propagation(),
                    div { class: "card-b",
                        b { "{title}" }
                        if !names.is_empty() {
                            ul { class: "ed-confirm-files",
                                for name in names.iter() { li { key: "{name}", "{name}" } }
                            }
                        }
                        p { class: "muted", "{detail}" }
                        div { class: "ed-confirm-acts",
                            button { class: "btn primary sm", onclick: move |_| answer_close(&save_s, DirtyChoice::Save), "{save_label}" }
                            button { class: "btn sm", onclick: move |_| answer_close(&dont_s, DirtyChoice::DontSave), "저장 안 함" }
                            button { class: "btn sm", autofocus: true, onclick: move |_| answer_close(&cancel_s, DirtyChoice::Cancel), "취소" }
                        }
                    }
                }
            }
        }
    }

    fn breadcrumbs(s: &Shared, path: &str) -> Element {
        let segments = crate::app::ui::editor::breadcrumb_segments(path, &s.folder);
        let last = segments.len().saturating_sub(1);
        rsx! { div { class: "ed-crumbs", role: "navigation", "aria-label": "경로",
            for (i, seg) in segments.iter().enumerate() {
                if i > 0 { {icon_tone("chev", 11, "muted")} }
                span { class: if i == last { "cur" } else { "" }, "{seg}" }
            }
            {crate::app::ui::editor_language::view::symbol_crumbs(s, path)}
        } }
    }

    /// Mounted elements by name, kept to move keyboard focus to one.
    type Mounts = std::cell::RefCell<std::collections::HashMap<String, std::rc::Rc<dioxus_elements::MountedData>>>;

    /// The project tree's rows, by path: focus follows the arrow keys' selection (#302).
    static ROW_MOUNTS: crate::app::open_editors::PerWindow<Mounts> = crate::app::open_editors::PerWindow::new(|| std::cell::RefCell::new(Default::default()));
    /// The tab strip's tabs, by position in the strip.
    static TAB_MOUNTS: crate::app::open_editors::PerWindow<Mounts> = crate::app::open_editors::PerWindow::new(|| std::cell::RefCell::new(Default::default()));

    /// The page and the fields [`focus_field`] puts the keyboard in, by name.
    static FIELD_MOUNTS: crate::app::open_editors::PerWindow<Mounts> = crate::app::open_editors::PerWindow::new(|| std::cell::RefCell::new(Default::default()));
    /// What the last render of the page showed, and whether a field asked for the keyboard since.
    static SHOWN_PARTS: crate::app::open_editors::PerWindow<std::cell::Cell<Parts>> = crate::app::open_editors::PerWindow::new(|| std::cell::Cell::new(Parts::default()));
    /// Whether the quick open list was asked for with the keyboard in the terminal.
    static PALETTE_FROM_TERMINAL: crate::app::open_editors::PerWindow<std::cell::Cell<bool>> = crate::app::open_editors::PerWindow::new(|| std::cell::Cell::new(false));
    static KEYBOARD_ASKED: crate::app::open_editors::PerWindow<std::cell::Cell<bool>> = crate::app::open_editors::PerWindow::new(|| std::cell::Cell::new(false));

    /// The items of the open tab menu, by position in it.
    static TAB_MENU_MOUNTS: crate::app::open_editors::PerWindow<Mounts> = crate::app::open_editors::PerWindow::new(|| std::cell::RefCell::new(Default::default()));
    /// The items of the file tree's open menu, by position among the items.
    static TREE_MENU_MOUNTS: crate::app::open_editors::PerWindow<Mounts> = crate::app::open_editors::PerWindow::new(|| std::cell::RefCell::new(Default::default()));

    /// The tab strip itself, and the drag of one of its tabs: the tab's path and its gesture.
    static STRIP_MOUNT: crate::app::open_editors::PerWindow<std::cell::RefCell<Option<std::rc::Rc<dioxus_elements::MountedData>>>> = crate::app::open_editors::PerWindow::new(|| std::cell::RefCell::new(None));
    static TAB_DRAG: crate::app::open_editors::PerWindow<std::cell::RefCell<Option<(String, DetachGesture)>>> = crate::app::open_editors::PerWindow::new(|| std::cell::RefCell::new(None));

    /// The box of a mounted element in the last layout, in the page's own dp.
    fn mounted_box(data: &dioxus_elements::MountedData) -> Option<DragRect> {
        use futures_util::FutureExt;
        let r = data.get_client_rect().now_or_never()?.ok()?;
        Some(DragRect::new(r.origin.x, r.origin.y, r.origin.x + r.size.width, r.origin.y + r.size.height))
    }

    /// A press on the tab at `index`: the start of a click or of a drag (FR-L31.5).
    fn tab_pressed(s: &Shared, index: usize, at: DragPoint) {
        let paths: Vec<String> = s.tabs.peek().paths().into_iter().map(str::to_owned).collect();
        let gesture = strip_boxes(s.window, paths.len())
            .and_then(|(strip, tabs)| Some((paths.get(index)?.clone(), DetachGesture::begin(at, strip, tabs, index))));
        TAB_DRAG.with(|d| *d.borrow_mut() = gesture);
    }

    /// The pointer that pressed a tab moved: the mark follows it.
    fn tab_dragged(s: &Shared, at: DragPoint, pointer_id: u32) {
        let step = TAB_DRAG.with(|d| {
            let mut drag = d.borrow_mut();
            let (path, gesture) = drag.as_mut()?;
            Some((gesture.update(at)?, path.clone(), gesture.source(), gesture.grip()))
        });
        match step {
            Some((GestureOutcome::Reorder(target), _, source, _)) => show_drop_mark(s, drop_mark(source, target)),
            Some((GestureOutcome::Detach, path, _, grip)) => {
                cancel_tab_drag(s);
                crate::app::ui::editor_torn::tear_off(s, &path, Some((pointer_id, grip)));
            }
            None => {}
        }
    }

    /// The boxes of the strip and of its tabs in `window`'s last layout.
    pub(crate) fn strip_boxes(window: u32, count: usize) -> Option<(DragRect, Vec<DragRect>)> {
        let strip = STRIP_MOUNT.with_in(window, |m| m.borrow().as_deref().and_then(mounted_box))?;
        let tabs = TAB_MOUNTS.with_in(window, |m| {
            let m = m.borrow();
            (0..count).map(|i| mounted_box(m.get(&i.to_string())?)).collect::<Option<Vec<_>>>()
        })?;
        Some((strip, tabs))
    }

    /// The button came up: the tab goes to the marked place.
    fn tab_released(s: &Shared) {
        let dragged = TAB_DRAG.with(|d| d.borrow_mut().take());
        show_drop_mark(s, None);
        if let Some((path, mut gesture)) = dragged
            && let Some(GestureOutcome::Reorder(target)) = gesture.finish()
        {
            let mut tabs = s.tabs;
            tabs.write().move_to(&path, target);
        }
    }

    /// Ends a drag with the order as it was. Returns whether there was one.
    fn cancel_tab_drag(s: &Shared) -> bool {
        show_drop_mark(s, None);
        TAB_DRAG.with(|d| d.borrow_mut().take()).is_some()
    }

    /// Written only when it changes, so a move inside one place does not draw the page again.
    pub(crate) fn show_drop_mark(s: &Shared, mark: Option<usize>) {
        let mut tab_drop = s.tab_drop;
        if *tab_drop.peek() != mark {
            tab_drop.set(mark);
        }
    }

    /// An element's `onmounted`: kept under `name` for [`focus_mount`].
    fn remember_mount(mounts: &'static crate::app::open_editors::PerWindow<Mounts>, name: String, data: std::rc::Rc<dioxus_elements::MountedData>) {
        mounts.with(|m| { m.borrow_mut().insert(name, data); });
    }

    /// Asks for keyboard focus on the element kept under `name`. The request is applied after the
    /// next render, which the selection change that goes with it asks for.
    fn focus_mount(mounts: &'static crate::app::open_editors::PerWindow<Mounts>, name: &str) {
        use futures_util::FutureExt;
        if let Some(data) = mounts.with(|m| m.borrow().get(name).cloned()) {
            let _ = data.set_focus(true).now_or_never();
        }
    }

    /// The terminal panel element, to read its laid-out size (FR-L31.20).
    static TERM_MOUNT: crate::app::open_editors::PerWindow<std::cell::RefCell<Option<std::rc::Rc<dioxus_elements::MountedData>>>> = crate::app::open_editors::PerWindow::new(|| std::cell::RefCell::new(None));
    static TERM_FIT: crate::app::open_editors::PerWindow<std::cell::RefCell<crate::app::ui::term_fit::PanelFit>> = crate::app::open_editors::PerWindow::new(|| std::cell::RefCell::new(Default::default()));
    /// The panel's rows, to keep the last one in view (FR-L31.20).
    static TERM_TAIL: crate::app::open_editors::PerWindow<std::cell::RefCell<TailScroll>> = crate::app::open_editors::PerWindow::new(|| std::cell::RefCell::new(TailScroll::default()));
    /// IME composition state of the terminal panel (FR-L31.21): only committed text is sent.
    static TERMINAL_IME: crate::app::open_editors::PerWindow<std::cell::RefCell<crate::app::terminal_input::ImeInput>> = crate::app::open_editors::PerWindow::new(|| std::cell::RefCell::new(crate::app::terminal_input::ImeInput::default()));

    /// Scrolls the panel to its last row when the screen has more rows than the panel shows: the
    /// size is another client's while that one has control, and stays as it was while the
    /// connection is down. It scrolls when the number of rows drawn or shown changes, so a person
    /// can scroll up in between.
    #[derive(Default)]
    struct TailScroll {
        rows: HashMap<usize, std::rc::Rc<dioxus_elements::MountedData>>,
        shown: Option<(usize, usize)>,
        target: Option<usize>,
    }

    impl TailScroll {
        fn show(&mut self, drawn: usize, panel: usize) {
            if self.shown.replace((drawn, panel)) == Some((drawn, panel)) {
                return;
            }
            self.rows.retain(|&row, _| row < drawn);
            self.target = tail_row(drawn, panel);
            if let Some(data) = self.target.and_then(|row| self.rows.get(&row)) {
                drop(data.scroll_to(ScrollBehavior::Instant));
            }
        }

        fn mounted(&mut self, row: usize, data: std::rc::Rc<dioxus_elements::MountedData>) {
            if self.target == Some(row) {
                drop(data.scroll_to(ScrollBehavior::Instant));
            }
            self.rows.insert(row, data);
        }
    }

    /// The row to bring into view when `drawn` rows do not fit in a panel of `panel` rows.
    pub(in crate::app::ui) fn tail_row(drawn: usize, panel: usize) -> Option<usize> {
        (drawn > panel).then(|| drawn - 1)
    }

    /// Fits the PTY to the panel on every render (FR-L31.20, #334): the panel's size from the last
    /// layout, debounced, to [`TerminalHandle::resize`]. A held-back size asks for one more render.
    /// The panel's `onresize` (dioxus-compose#207) asks for a render when its box changes size, as
    /// xterm's fit addon follows a `ResizeObserver`, so a window or sash resize is seen at once.
    /// Returns the rows the panel shows, once it was measured.
    fn fit_terminal(s: &Shared, handle: &TerminalHandle) -> Option<u16> {
        use futures_util::FutureExt;
        let rect = TERM_MOUNT.with(|m| {
            let m = m.borrow();
            let r = m.as_ref()?.get_client_rect().now_or_never()?.ok()?;
            Some((r.size.width as f32, r.size.height as f32))
        });
        let step = TERM_FIT.with(|f| f.borrow_mut().step(rect, std::time::Instant::now()));
        if let Some((cols, rows)) = step.send {
            handle.resize(cols, rows);
        }
        if let Some(after) = step.wake_after {
            let revision = s.revision;
            crate::app::services::services().rt.spawn(async move {
                tokio::time::sleep(after).await;
                crate::app::editor_host::redraw(revision);
            });
        }
        step.send.map(|(_, rows)| rows)
    }

    /// The active terminal tab's attachment (FR-P6, FR-L31.23). The panel lists the folder's
    /// terminals on first show and reattaches to those the node kept. `None` when the editor was not
    /// given a server URL and a computer, or the list is not there yet.
    fn terminal_handle(s: &Shared) -> Option<TerminalHandle> {
        if !can_attach(&s.server_url, &s.computer) {
            return None;
        }
        let revision = s.revision;
        let on_change: ChangeCallback = Arc::new(move || {
            let mut revision = revision;
            *revision.write() += 1;
        });
        crate::app::ui::editor_terminals::ensure(
            terminal_stream::TermReach::for_base(&s.server_url),
            &s.computer,
            &s.folder,
            &s.project,
            on_change,
        );
        crate::app::ui::editor_terminals::active_handle()
    }

    /// What the terminal panel shows for one state.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(super) struct PanelView {
        pub banner: Option<String>,
        pub lines: Vec<String>,
        /// The cursor's row and column on the screen, and how it is drawn unless it is hidden.
        pub cursor: (usize, usize),
        pub drawn: Option<crate::app::terminal_cursor::DrawnCursor>,
        pub notice: Option<String>,
    }

    /// `focused`: the keys typed now go to this terminal.
    pub(super) fn panel_view(state: &TerminalState, focused: bool, cursor: &crate::app::terminal_cursor::CursorSettings) -> PanelView {
        PanelView {
            banner: state.banner(),
            lines: state.lines.clone(),
            cursor: state.cursor,
            drawn: crate::app::terminal_cursor::drawn_cursor(state.cursor_style, focused, cursor),
            notice: state.notice(),
        }
    }

    /// The editor can attach only with both a server URL and a computer id.
    pub(crate) fn can_attach(server_url: &str, computer: &str) -> bool {
        !server_url.trim().is_empty() && !computer.trim().is_empty()
    }

    /// Bytes for a key press in the terminal. The Meta key is the app's, not the shell's.
    pub(crate) fn terminal_input(name: &str, ctrl: bool, alt: bool, shift: bool, meta: bool) -> Option<Vec<u8>> {
        if meta {
            return None;
        }
        terminal_stream::key_bytes(name, terminal_stream::Modifiers { ctrl, alt, shift })
    }

    /// True when the panel offers the take-control button: another client holds control.
    /// Control changes hands only through that button, never through typing.
    pub(super) fn offers_take_control(state: &TerminalState) -> bool {
        state.controlled_by_other()
    }

    /// True when keystrokes are sent to the node. While another client controls, the node
    /// would refuse them, so they are dropped here.
    pub(super) fn sends_input(state: &TerminalState) -> bool {
        !state.controlled_by_other()
    }

    /// The terminal tab strip (FR-L31.23): one tab per terminal of the folder with switch, rename
    /// (double-click) and kill (trash), and + for a new one, as in Code-OSS's terminal tabs.
    fn terminal_strip(s: &Shared) -> Element {
        let revision = s.revision;
        let bump = move || {
            let mut revision = revision;
            *revision.write() += 1;
        };
        strip_of(terms::view(), bump)
    }

    /// The strip for one [`terms::StripView`]. The + sits outside the scrolling tab list, after it,
    /// so it stays visible in every state as in Code-OSS (#799); inside the scrolling list the
    /// renderer drew it only while a rename field was open.
    pub(super) fn strip_of(view: Option<terms::StripView>, bump: impl Fn() + Copy + 'static) -> Element {
        let (tabs, active, renaming, error) = match view {
            Some(v) => (v.tabs, v.active, v.renaming, v.error),
            None => (Vec::new(), None, None, None),
        };
        rsx! {
            div { class: "ed-tstrip",
            div { class: "ed-tsub", role: "tablist", "aria-label": "터미널",
                for (id, label) in tabs {
                    if renaming.as_ref().is_some_and(|(r, _)| *r == id) {
                        input { key: "{id}", class: "ed-tren", "aria-label": "터미널 이름", value: renaming.as_ref().map(|(_, t)| t.clone()).unwrap_or_default(),
                            oninput: move |event| { terms::rename_text(event.value()); bump(); },
                            onkeydown: move |event| {
                                match event.key() {
                                    Key::Enter => { terms::end_rename(true); bump(); }
                                    Key::Escape => { terms::end_rename(false); bump(); }
                                    _ => {}
                                }
                            },
                        }
                    } else {
                        {
                            let on = active.as_deref() == Some(id.as_str());
                            let (sel, ren, del, f2, pen) = (id.clone(), id.clone(), id.clone(), id.clone(), id.clone());
                            rsx! {
                                button { key: "{id}", class: if on { "on" } else { "" }, role: "tab", "aria-selected": if on { "true" } else { "false" }, title: "{label}",
                                    onclick: move |_| { terms::select(&sel); bump(); },
                                    // A double-click (compose-rust#417), F2 and the pencil button rename.
                                    ondoubleclick: move |_| { terms::begin_rename(&ren); bump(); },
                                    onkeydown: move |event| {
                                        let m = event.modifiers();
                                        let name = key_name(&event.key());
                                        if crate::app::terminal_list::tab_key_action(&name, m.contains(Modifiers::CONTROL), m.contains(Modifiers::ALT), m.contains(Modifiers::SHIFT), m.contains(Modifiers::META)).is_some() {
                                            event.stop_propagation();
                                            event.prevent_default();
                                            terms::begin_rename(&f2);
                                            bump();
                                        }
                                    },
                                    {icon_tone("code", 14, if on { "text" } else { "" })} "{label}"
                                    if on {
                                        span { class: "ed-ib", role: "button", title: "이름 바꾸기", "aria-label": "이름 바꾸기: {label}", tabindex: "-1",
                                            onclick: move |event| { event.stop_propagation(); terms::begin_rename(&pen); bump(); },
                                            {icon_px("edit", 12)}
                                        }
                                    }
                                    span { class: "ed-ib", role: "button", title: "터미널 종료", "aria-label": "터미널 종료: {label}", tabindex: "-1",
                                        onclick: move |event| { event.stop_propagation(); terms::kill(&del); bump(); },
                                        {icon_px("trash", 12)}
                                    }
                                }
                            }
                        }
                    }
                }
            }
                button { class: "ed-ib ed-tnew", title: "새 터미널", "aria-label": "새 터미널", onclick: move |_| { terms::new_terminal(); bump(); }, {icon("plus")} }
            }
            if let Some(error) = error {
                div { class: "tl", style: "padding:0 var(--sp3); color:var(--c-red);", "{error}" }
            }
        }
    }

    /// Whether the terminal panel has the keyboard focus in its page (FR-L31.21).
    static TERMINAL_FOCUS: crate::app::open_editors::PerWindow<std::cell::Cell<bool>> = crate::app::open_editors::PerWindow::new(|| std::cell::Cell::new(false));

    pub(super) fn terminal_has_focus() -> bool {
        TERMINAL_FOCUS.with(std::cell::Cell::get)
    }

    /// Keeps whether the terminal has the focus, and draws the cursor again when that changed.
    fn set_terminal_focus(mut revision: dioxus_compose::prelude::SyncSignal<u64>, focused: bool) {
        if TERMINAL_FOCUS.with(|f| f.replace(focused)) != focused {
            *revision.write() += 1;
        }
    }

    fn cursor_drawn(view: &PanelView, composed: &str) -> bool {
        view.drawn.is_some() || !composed.is_empty()
    }

    /// How many rows [`screen_rows`] draws. The screen's blank last rows are not among the lines;
    /// the cursor may be on one of them.
    pub(super) fn drawn_rows(view: &PanelView, composed: &str) -> usize {
        if cursor_drawn(view, composed) { view.lines.len().max(view.cursor.0 + 1) } else { view.lines.len() }
    }

    /// The terminal's rows, with the cursor and the text being composed on the cursor's row
    /// (FR-L31.21).
    pub(super) fn screen_rows(view: &PanelView, composed: &str) -> Element {
        use crate::app::terminal_cursor::cursor_row;
        use crate::app::terminal_stream::CursorShape;
        let (row, column) = view.cursor;
        let at_cursor = cursor_drawn(view, composed);
        let rows = drawn_rows(view, composed);
        let shape = match view.drawn.and_then(|drawn| drawn.shape) {
            None => "",
            Some(CursorShape::Block) => " block",
            Some(CursorShape::Underline) => " underline",
            Some(CursorShape::Bar) => " bar",
        };
        let blink = if view.drawn.is_some_and(|drawn| drawn.blinking) { " blink" } else { "" };
        // The bar's own width; the underline takes the cell's from the stylesheet.
        let marker = match view.drawn {
            Some(drawn) if drawn.shape == Some(CursorShape::Bar) => Some(format!("width:{}px;", drawn.width)),
            Some(drawn) if drawn.shape == Some(CursorShape::Underline) => Some(String::new()),
            _ => None,
        };
        let cell = crate::app::ui::term_fit::PANEL_CELL.width;
        rsx! {
            div { style: "white-space:pre;",
                for i in 0..rows {
                    {
                        let line = view.lines.get(i).map_or("", String::as_str);
                        if at_cursor && i == row {
                            let cut = cursor_row(line, column, composed);
                            let gap = cut.gap as f32 * cell;
                            let width = cut.cells as f32 * cell;
                            rsx! {
                                div { key: "{i}", class: "tl ed-tcrow",
                                    onmounted: move |event| TERM_TAIL.with(|t| t.borrow_mut().mounted(i, event.data())),
                                    if !cut.before.is_empty() { span { "{cut.before}" } }
                                    if composed.is_empty() {
                                        // Keyed by its cell, so a blinking cursor starts shown wherever it goes.
                                        for at in [column] {
                                            span { key: "{at}", class: "ed-tcur{shape}{blink}", style: "margin-left:{gap}px; width:{width}px;",
                                                "{cut.at}"
                                                if let Some(marker) = &marker { i { style: "{marker}" } }
                                            }
                                        }
                                    } else {
                                        span { class: "ed-tcomp", style: "margin-left:{gap}px;", "{cut.at}" }
                                    }
                                    if !cut.after.is_empty() { span { "{cut.after}" } }
                                }
                            }
                        } else {
                            rsx! {
                                div { key: "{i}", class: "tl",
                                    onmounted: move |event| TERM_TAIL.with(|t| t.borrow_mut().mounted(i, event.data())),
                                    "{line}"
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Answers the multi-line paste question and gives the focus back to the terminal.
    fn answer_paste(s: &Shared, choice: crate::app::terminal_input::PasteChoice) {
        let mut confirm = s.term_paste_confirm;
        let handle = terms::active_handle();
        let snap = handle.as_ref().map(TerminalHandle::snapshot).unwrap_or_default();
        let bytes = confirm.write().decide(choice, snap.bracketed_paste);
        if let (Some(handle), Some(bytes)) = (handle, bytes)
            && sends_input(&snap)
        {
            handle.send_input(&bytes);
        }
        focus_terminal();
    }

    /// Gives the shown terminal the keyboard.
    fn focus_terminal() {
        use futures_util::FutureExt;
        if let Some(terminal) = TERM_MOUNT.with(|m| m.borrow().clone()) {
            let _ = terminal.set_focus(true).now_or_never();
        }
    }

    /// The multi-line paste question (FR-L31.21), a modal dialog of the window as Code-OSS's: the
    /// terminal keeps its rows behind it. 붙여넣기 is the default and Escape is 취소.
    pub(super) fn paste_confirm_sheet(s: &Shared) -> Element {
        use crate::app::terminal_input::{multiline_warning_text, PasteChoice, WARN_CANCEL, WARN_PASTE, WARN_SINGLE_LINE};
        let Some(question) = s.term_paste_confirm.read().text().map(multiline_warning_text) else { return rsx! {} };
        let (paste_s, single_s, cancel_s, key_s) = (s.clone(), s.clone(), s.clone(), s.clone());
        rsx! {
            div { class: "modal", role: "presentation",
                onkeydown: move |event| {
                    if event.key() == Key::Escape {
                        event.stop_propagation();
                        answer_paste(&key_s, PasteChoice::Cancel);
                    }
                },
                div { class: "card ed-confirm", role: "alertdialog", "aria-modal": "true", "aria-label": "여러 줄 붙여넣기 확인",
                    div { class: "card-b",
                        b { "{question}" }
                        div { class: "ed-confirm-acts",
                            button { class: "btn primary sm", autofocus: true, onclick: move |_| answer_paste(&paste_s, PasteChoice::Paste), "{WARN_PASTE}" }
                            button { class: "btn sm", onclick: move |_| answer_paste(&single_s, PasteChoice::SingleLine), "{WARN_SINGLE_LINE}" }
                            button { class: "btn sm", onclick: move |_| answer_paste(&cancel_s, PasteChoice::Cancel), "{WARN_CANCEL}" }
                        }
                    }
                }
            }
        }
    }

    pub(super) fn terminal_body(s: &Shared) -> Element {
        if let Some(sample) = crate::app::terminal_cursor::capture_sample() {
            return rsx! {
                div { class: "ed-term", role: "log", "aria-label": "터미널 출력",
                    {screen_rows(&panel_view(&sample.state, sample.focused, &Default::default()), sample.composed)}
                }
            };
        }
        if !can_attach(&s.server_url, &s.computer) {
            // FR-L31.34: a notice is prose in the UI face (`.ed-note`); only terminal output is mono.
            return rsx! { div { class: "ed-note", role: "log", "aria-label": "터미널 출력", "터미널은 서버에 연결했을 때만 사용할 수 있습니다. 이 창에는 서버 주소나 컴퓨터가 없습니다." } };
        }
        let handle = terminal_handle(s);
        let strip = terminal_strip(s);
        let Some(handle) = handle else {
            let text = match terms::view().map(|v| v.load) {
                Some(terms::Load::Failed(e)) => e,
                Some(terms::Load::Ready) => "열린 터미널이 없습니다. +를 눌러 새 터미널을 엽니다.".to_string(),
                _ => "터미널 목록을 불러오는 중입니다.".to_string(),
            };
            return rsx! { {strip} div { class: "ed-note", role: "log", "aria-label": "터미널 출력", "{text}" } };
        };
        let panel_rows = fit_terminal(s, &handle);
        let focused = terminal_has_focus() && crate::app::open_editors::is_active();
        let cursor = {
            let state = s.host.state.lock().unwrap();
            crate::app::terminal_cursor::CursorSettings::read(|key| state.settings.scopes.value(key, None))
        };
        let view = panel_view(&handle.snapshot(), focused, &cursor);
        let composed = TERMINAL_IME.with(|ime| ime.borrow().preedit().to_owned());
        if let Some(panel_rows) = panel_rows {
            TERM_TAIL.with(|t| t.borrow_mut().show(drawn_rows(&view, &composed), panel_rows.into()));
        }
        let key_handle = handle.clone();
        let ime_handle = handle.clone();
        let text_handle = handle.clone();
        let control_handle = handle.clone();
        let paste_confirm_key = s.term_paste_confirm;
        let offer_control = offers_take_control(&handle.snapshot());
        let offer_reconnect = handle.snapshot().needs_reconnect();
        let revision = s.revision;
        let paste_s = s.clone();
        let term_key_s = s.clone();
        rsx! {
            {strip}
            // Beside the panel and not in it: the panel gives the PTY fewer rows, and no row of the
            // screen is pushed out of view.
            if let Some(banner) = &view.banner {
                div { class: "ed-tnote warn", role: "status",
                    div { style: "flex:1;", "{banner}" }
                    if offer_control {
                        button { class: "ed-pj", style: "background:var(--c-orange); color:var(--ink-text); height:24px;",
                            onclick: move |_| control_handle.take_control(), "제어권 가져오기" }
                    }
                }
            }
            if view.notice.is_some() || offer_reconnect {
                div { class: "ed-tnote", role: "status",
                    if let Some(notice) = &view.notice {
                        div { style: "flex:1;", "{notice}" }
                    }
                    if offer_reconnect {
                        button { class: "ed-pj", style: "border:1px solid var(--line);",
                            onclick: move |_| {
                                terms::reattach_active();
                                let mut revision = revision;
                                *revision.write() += 1;
                            }, "다시 연결" }
                    }
                }
            }
            div { class: "ed-term", role: "log", "aria-label": "터미널 출력", tabindex: "0", style: "outline:none;",
                onmounted: move |event| {
                    TERM_MOUNT.with(|m| *m.borrow_mut() = Some(event.data()));
                    set_terminal_focus(revision, false);
                },
                onfocus: move |_| set_terminal_focus(revision, true),
                onblur: move |_| set_terminal_focus(revision, false),
                onresize: move |_| {
                    let mut revision = revision;
                    *revision.write() += 1;
                },
                // FR-L31.21: paste chord and IME composition (`crate::app::terminal_input`).
                onkeydown: move |event| {
                    let m = event.modifiers();
                    let name = key_name(&event.key());
                    if TERMINAL_IME.with(|ime| ime.borrow().drops_key(&name, event.is_composing())) {
                        return;
                    }
                    if crate::app::terminal_input::is_paste_chord(&name, m.contains(Modifiers::CONTROL), m.contains(Modifiers::ALT), m.contains(Modifiers::SHIFT), m.contains(Modifiers::META)) {
                        event.stop_propagation();
                        event.prevent_default();
                        // Code-OSS `terminalInstance.paste`: read the clipboard, then send it or ask
                        // first (`terminal.integrated.enableMultiLinePasteWarning`, old booleans
                        // included).
                        let setting = crate::app::terminal_input::MultiLinePasteWarning::from_setting(
                            paste_s.host.state.lock().unwrap().settings.scopes
                                .value("terminal.integrated.enableMultiLinePasteWarning", None).as_ref(),
                        );
                        let paste_handle = key_handle.clone();
                        let mut paste_confirm = paste_confirm_key;
                        compose_rust::clipboard::read_text(move |result| match result {
                            Ok(Some(text)) => {
                                let snap = paste_handle.snapshot();
                                if !sends_input(&snap) {
                                    return;
                                }
                                match crate::app::terminal_input::plan_paste(
                                    &text,
                                    setting,
                                    snap.bracketed_paste,
                                ) {
                                    crate::app::terminal_input::PasteAction::Send(bytes) => {
                                        paste_handle.send_input(&bytes);
                                    }
                                    crate::app::terminal_input::PasteAction::Confirm(pending) => {
                                        paste_confirm.write().ask(pending);
                                    }
                                    crate::app::terminal_input::PasteAction::Empty => {}
                                }
                            }
                            Ok(None) => {}
                            Err(_) => notice(crate::app::terminal_input::PASTE_TOO_LONG),
                        });
                        return;
                    }
                    let bytes = terminal_input(&name, m.contains(Modifiers::CONTROL), m.contains(Modifiers::ALT), m.contains(Modifiers::SHIFT), m.contains(Modifiers::META));
                    // #1133: Code-OSS's rule (`terminal.integrated.commandsToSkipShell`, keys the shell has
                    // no bytes for go on); one place, `keymap::terminal_keeps_key`.
                    let (keymap, chord, page) = terminal_page_key(&term_key_s, &name, m);
                    if !crate::app::ui::keymap::terminal_keeps_key(keymap, &chord, &page, bytes.is_some()) {
                        return;
                    }
                    event.stop_propagation();
                    if crate::app::terminal_input::types_text(&name, m.contains(Modifiers::CONTROL), m.contains(Modifiers::ALT), m.contains(Modifiers::META)) {
                        return;
                    }
                    event.prevent_default();
                    if let Some(bytes) = bytes
                        && sends_input(&key_handle.snapshot()) {
                            key_handle.send_input(&bytes);
                        }
                },
                // A character the input method committed without composing it.
                oninput: move |event| {
                    let bytes = terminal_stream::text_bytes(&event.value());
                    if !bytes.is_empty() && sends_input(&text_handle.snapshot()) {
                        text_handle.send_input(&bytes);
                    }
                },
                oncompositionstart: move |_| TERMINAL_IME.with(|ime| ime.borrow_mut().start()),
                // The text being composed is drawn at the cursor and not sent.
                oncompositionupdate: move |event| {
                    TERMINAL_IME.with(|ime| ime.borrow_mut().update(&event.data().data()));
                    let mut revision = revision;
                    *revision.write() += 1;
                },
                oncompositionend: move |event| {
                    let bytes = TERMINAL_IME.with(|ime| ime.borrow_mut().end(&event.data().data()));
                    let mut revision = revision;
                    *revision.write() += 1;
                    if !bytes.is_empty() && sends_input(&ime_handle.snapshot()) {
                        ime_handle.send_input(&bytes);
                    }
                },
                {screen_rows(&view, &composed)}
            }
        }
    }

    /// The problems list: a row per marker, errors first; a click opens the file and moves the caret.
    fn problems_body(s: &Shared, rows: Vec<(String, crate::editor::widget::Severity, String, String, String, u32, u32)>) -> Element {
        use crate::editor::widget::Severity;
        if rows.is_empty() {
            return rsx! { div { class: "ed-note", role: "status", "문제가 없습니다." } };
        }
        let limit = *s.problems_limit.read();
        let (visible_rows, overflow) = crate::app::ui::editor::paginate_problems(&rows, limit);
        let mut problems_limit = s.problems_limit;
        rsx! {
            div { class: "ed-plist", role: "list", "aria-label": "문제 목록",
                for (i, (path, severity, message, location, source, start_line, start_col)) in visible_rows.iter().cloned().enumerate() {
                    {
                        let dot = match severity { Severity::Error => "ed-pdot err", Severity::Warning => "ed-pdot warn", _ => "ed-pdot" };
                        let row_label = crate::app::ui::editor::problem_aria_label(match severity { Severity::Error => "오류", Severity::Warning => "경고", _ => "정보" }, &message, &location);
                        let key_path = path.clone();
                        let (click_s, key_s) = (s.clone(), s.clone());
                        rsx! { div { key: "{i}", class: "ed-prow", role: "listitem", "aria-label": "{row_label}", tabindex: "0",
                            onclick: move |_| {
                                open_tab_file(&click_s, &path).go_to(&path, start_line, start_col);
                            },
                            onkeydown: move |event| {
                                if matches!(event.key(), Key::Enter) || matches!(event.key(), Key::Character(ref c) if c == " ") {
                                    event.stop_propagation();
                                    event.prevent_default();
                                    open_tab_file(&key_s, &key_path).go_to(&key_path, start_line, start_col);
                                }
                            },
                            span { class: "{dot}" }
                            span { style: "flex:1; min-width:0; overflow:hidden; white-space:nowrap;", "{message}" }
                            span { style: "color:var(--muted); font-size:var(--fs-xs); white-space:nowrap;", "{source} {location}" }
                        } }
                    }
                }
                if overflow > 0 {
                    button {
                        class: "ed-pj ed-prow-more",
                        style: "width:100%; justify-content:center; padding:var(--sp2); color:var(--c-blue); font-size:var(--fs-xs);",
                        onclick: move |_| {
                            let cur = *problems_limit.read();
                            problems_limit.set(cur.saturating_add(crate::app::ui::editor::MAX_VISIBLE_PROBLEMS));
                        },
                        "외 {overflow}개 항목 더 보기…"
                    }
                }
            }
        }
    }

    /// The output panel: channel selector, log text, and clear button.
    fn output_body(s: &Shared) -> Element {
        let bridge = s.bridge.borrow();
        let channels = bridge.output_channels().to_vec();
        drop(bridge);

        let selected_sig = s.selected_output_channel;
        let selected_id = selected_sig.read().clone();

        let all_channels: Vec<(String, String)> = std::iter::once(("ember-workbench".into(), "워크벤치".into()))
            .chain(channels.iter().map(|c| (c.id.clone(), c.label.clone())))
            .collect();

        let active_id = if all_channels.iter().any(|(id, _)| id == &selected_id) {
            selected_id
        } else {
            "ember-workbench".into()
        };

        let text = if active_id == "ember-workbench" {
            s.workbench_logs.read().join("\n")
        } else {
            channels.iter().find(|c| c.id == active_id).map(|c| c.text.clone()).unwrap_or_default()
        };

        let clear_id = active_id.clone();
        let mut clear_s = s.clone();

        rsx! {
            div { class: "ed-tsub", style: "display:flex; align-items:center; gap:var(--sp2); padding:var(--sp1) var(--sp2);",
                // FR-L31.35: the channels are the mockup's 30px pills (`.ed-btabs button`, `editor.css:89-91`),
                // the shown one on the `ink` fill, as the tabs of the window above them.
                div { class: "ed-btabs", role: "group", "aria-label": "출력 채널",
                    for (id, label) in all_channels {
                        {
                            let is_on = id == active_id;
                            let cid = id.clone();
                            let mut sel = selected_sig;
                            let bridge = s.bridge.clone();
                            rsx! {
                                button {
                                    key: "{id}",
                                    class: if is_on { "on" } else { "" },
                                    "aria-pressed": "{is_on}",
                                    onclick: move |_| {
                                        sel.set(cid.clone());
                                        bridge.borrow_mut().set_active_output_channel(cid.clone());
                                    },
                                    "{label}"
                                }
                            }
                        }
                    }
                }
                div { class: "spacer" }
                button {
                    class: "ed-pj",
                    title: "지우기",
                    "aria-label": "지우기",
                    style: "border:1px solid var(--line);",
                    onclick: move |_| {
                        if clear_id == "ember-workbench" {
                            clear_s.workbench_logs.write().clear();
                        } else {
                            clear_s.bridge.borrow_mut().clear_output_channel(&clear_id);
                            let mut rev = clear_s.revision;
                            *rev.write() += 1;
                        }
                    },
                    "지우기"
                }
            }
            // FR-L31.34: the empty note is prose (`.ed-note`); a channel's text is a log in the mono
            // face of `.ed-term` (the old inline `var(--font-mono)` named no token, so the log fell
            // back to the UI face).
            if text.trim().is_empty() {
                div { class: "ed-note", role: "log", "aria-label": "출력 로그", "출력이 없습니다." }
            } else {
                div { class: "ed-term", role: "log", "aria-label": "출력 로그", style: "white-space:pre-wrap; outline:none;",
                    for (i, line) in text.lines().enumerate() {
                        div { key: "{i}", class: "tl", "{line}" }
                    }
                }
            }
        }
    }

    fn bottom_window(s: &Shared, w: ToolWindow) -> Element {
        let mut stripes = s.stripes;
        let mut bottom_max = s.bottom_max;
        let max = *bottom_max.read();
        let has_left = s.stripes.read().selected(Side::Left).is_some();
        let problem_rows: Vec<(String, crate::editor::widget::Severity, String, String, String, u32, u32)> = s
            .bridge
            .borrow()
            .problems()
            .iter()
            .map(|p| (
                p.uri.path.clone(),
                p.severity,
                p.message.clone(),
                crate::app::ui::editor::problem_location(&p.uri.path, &s.folder, p.range.start.line),
                p.source.clone().unwrap_or_default(),
                p.range.start.line,
                p.range.start.col,
            ))
            .collect();
        let problem_count = problem_rows.len();
        let body = match w {
            ToolWindow::Run => "실행 구성이 없습니다. 구성이 연결되면 이곳에 출력이 표시됩니다.",
            _ => "진단 정보가 아직 연결되지 않았습니다. 연결되면 이곳에 문제가 표시됩니다.",
        };
        let max_label = if max { "원래 크기" } else { "최대화" };
        rsx! {
            section { class: "ed-tw ed-bottom", style: if max { "grid-row:2 / 4;" } else if has_left { "" } else { "margin-left:calc(var(--gap) * -1);" }, "aria-label": "아래 도구 창",
                div { class: "ed-twh",
                    div { class: "ed-btabs", role: "tablist", "aria-label": "아래 도구 창 탭",
                        for b in ToolWindow::BOTTOM {
                            {
                                let class = if b == w { "on" } else { "" };
                                let label = if b == ToolWindow::Problems { crate::app::ui::editor::problems_tab_label(problem_count) } else { b.label().to_string() };
                                rsx! { button { key: "{b.label()}", class, role: "tab", "aria-selected": "{b == w}", onclick: move |_| { if !stripes.read().is_selected(b) { stripes.write().toggle(b); } }, "{label}" } }
                            }
                        }
                    }
                    div { class: "spacer" }
                    button { class: "ed-ib", title: "{max_label}", "aria-label": "{max_label}", onclick: move |_| bottom_max.set(!max), {icon(if max { "down" } else { "up" })} }
                    button { class: "ed-ib", title: "숨기기", "aria-label": "숨기기", onclick: move |_| { bottom_max.set(false); stripes.write().hide(Side::Bottom); }, {icon("close")} }
                }
                if w == ToolWindow::Terminal {
                    {terminal_body(s)}
                } else if w == ToolWindow::Problems {
                    {problems_body(s, problem_rows)}
                } else if w == ToolWindow::Output {
                    {output_body(s)}
                } else if w == ToolWindow::Run {
                    {crate::app::ui::editor_tasks::view::body(s)}
                } else if w == ToolWindow::DebugConsole {
                    {crate::app::ui::editor_debug_view::console_body(s)}
                } else {
                    div { class: "ed-note", role: "status", "{body}" }
                }
            }
        }
    }

    /// The blame item's text, hover and accessible name for `line` (from 1) of the open file, or
    /// `None` while there is nothing to show (FR-L31.8).
    fn blame_item(s: &Shared, current: Option<&str>, line: usize) -> Option<(String, String, String)> {
        let abs = current?;
        let (dirty, version, text) = {
            let bridge = s.bridge.borrow();
            let doc = s.current_document(&bridge).filter(|d| d.uri.path == abs)?;
            (doc.dirty, doc.version, doc.dirty.then(|| doc.text.clone()))
        };
        let unsaved = if dirty { text.as_deref().map(|t| (version, t)) } else { None };
        let b = s.scm.blame.item(&s.folder, abs, u32::try_from(line).ok()?, unsaved)?;
        let now = crate::app::ui::editor_blame::now_secs();
        use crate::app::ui::editor_blame::{aria_text, hover_text, status_text};
        Some((status_text(&b, now), hover_text(&b, now), aria_text(&b, now)))
    }

    fn status_bar(s: &Shared, agent_state: &str, branch: &str, current: Option<&str>, line: usize, col: usize, tab_width: u32) -> Element {
        let crumbs = crate::app::ui::editor::status_crumbs(&s.folder, current);
        let agent = agent_status_text(agent_state);
        let dot = crate::app::ui::editor::agent_dot_class(agent_state);
        let position = position_text(line, col);
        let tab_w = active_indentation(s).map_or_else(|| crate::app::ui::editor::tab_width_text(tab_width), |(i, _)| crate::app::ui::editor_status::indentation_text(i));
        let branch = branch.to_string();
        let has_file = current.is_some();
        // EOL, encoding and language of the active document (FR-L31.7).
        let format = active_format(s).and_then(|(_, f, _)| f);
        let crate::app::ui::editor_status::StatusTexts { eol: eol_t, encoding: enc_t, language: lang_t } =
            crate::app::ui::editor_status::status_texts(format.as_ref());
        let (eol_s, enc_s, lang_s, tab_s) = (s.clone(), s.clone(), s.clone(), s.clone());
        let goto_s = s.clone();
        let git_s = s.clone();
        // FR-L31.8: the cursor line's blame, as Code-OSS's git.blame.statusBarItem.
        let (blame_text, blame_hover, blame_aria) = blame_item(s, current, line).unwrap_or_default();
        rsx! {
            footer { class: "ed-status", role: "group", "aria-label": "상태 표시줄",
                span { class: "ed-sbi crumbs-s", "{crumbs}" }
                div { class: "spacer" }
                span { class: "ed-sbi", span { class: "{dot}" } "{agent}" }
                if !blame_text.is_empty() {
                    span { class: "ed-sbi hide-md", title: "{blame_hover}", "aria-label": "{blame_aria}", {icon("commit")} "{blame_text}" }
                }
                if has_file {
                    button { class: "ed-sbi", title: "줄/열로 이동", "aria-label": "줄/열로 이동", onclick: move |_| run_action(&goto_s, Action::GotoLine), "{position}" }
                    button { class: "ed-sbi hide-md", title: "줄 끝 시퀀스 선택", "aria-label": "줄 끝 시퀀스 선택: {eol_t}",
                        onclick: move |_| open_picker(&eol_s, crate::app::ui::palette::Mode::Eol), "{eol_t}" }
                    button { class: "ed-sbi hide-md", title: "인코딩 선택", "aria-label": "인코딩 선택: {enc_t}",
                        onclick: move |_| open_picker(&enc_s, crate::app::ui::palette::Mode::EncodingAction), "{enc_t}" }
                    button { class: "ed-sbi hide-md", title: "들여쓰기 선택", "aria-label": "들여쓰기 선택: {tab_w}",
                        onclick: move |_| open_picker(&tab_s, crate::app::ui::palette::Mode::Indentation), "{tab_w}" }
                    button { class: "ed-sbi hide-md", title: "언어 모드 선택", "aria-label": "언어 모드 선택: {lang_t}",
                        onclick: move |_| open_picker(&lang_s, crate::app::ui::palette::Mode::Language), "{lang_t}" }
                }
                button { class: "ed-sbi", title: "Git 브랜치", "aria-label": "Git 브랜치", onclick: move |_| crate::app::ui::editor_scm::view::show_git(&git_s), {icon("git")} "{branch}" }
            }
        }
    }
}

#[cfg(test)]
#[path = "editor_terminal_strip_tests.rs"]
mod terminal_strip_tests;

#[cfg(test)]
#[path = "editor_terminal_input_tests.rs"]
mod terminal_input_tests;

#[cfg(test)]
#[path = "editor_terminal_cursor_tests.rs"]
mod terminal_cursor_tests;

#[cfg(test)]
#[path = "editor_workbench_glue_tests.rs"]
mod glue_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn fr_e1_tabs_activate_and_close() { let mut t = EditorTabs::default(); t.open("a"); t.open("b"); t.activate("a"); t.close("a"); assert_eq!(t.current_path(), Some("b")); }
    #[test] fn fr_l31_join_paths() { assert_eq!(join_path("/", "a"), "/a"); assert_eq!(join_path("/x/", "a"), "/x/a"); assert_eq!(join_path("", "a"), "a"); }
    #[test] fn fr_l31_breadcrumbs_strip_the_folder_and_join_with_a_quote() {
        use crate::app::ui::editor::{breadcrumb_segments, breadcrumb_text};
        assert_eq!(breadcrumb_segments("/w/p/src/lib.rs", "/w/p"), vec!["src", "lib.rs"]);
        assert_eq!(breadcrumb_segments("src/lib.rs", ""), vec!["src", "lib.rs"]);
        assert_eq!(breadcrumb_segments("/w/pp/a.rs", "/w/p"), vec!["w", "pp", "a.rs"]);
        assert_eq!(breadcrumb_text("/w/p/src/lib.rs", "/w/p/"), "src \u{203A} lib.rs");
    }
    #[test] fn fr_l31_status_text_and_chords() {
        use crate::app::ui::editor::{agent_status_text, chord_from_key};
        use crate::app::ui::keymap::{Action, Keymap, Os};
        assert_eq!(agent_status_text("대기"), "에이전트 대기");
        let chord = chord_from_key("s", true, false, false, false);
        assert_eq!(Keymap::VsCode.action_for(&chord, Os::Other), Some(Action::Save));
        assert_eq!(page::key_name(&dioxus_compose::html::prelude::dioxus_elements::Key::Escape), "Esc");
    }
    #[test] fn fr_l31_terminal_panel_attaches_only_with_server_and_computer() {
        assert!(page::can_attach("http://s:1", "node"));
        assert!(!page::can_attach("", "node"));
        assert!(!page::can_attach("http://s:1", "  "));
    }
    #[test] fn fr_l31_terminal_panel_view_shows_banner_lines_and_notice() {
        let mut state = crate::app::terminal_stream::TerminalState::default();
        let view = page::panel_view(&state, true, &Default::default());
        assert_eq!(view.notice.as_deref(), Some("터미널이 연결되지 않았습니다."));
        assert!(view.banner.is_none() && view.lines.is_empty());
        state.apply(crate::app::terminal_stream::TerminalUpdate::Lines(vec!["$ ls".into()]));
        let view = page::panel_view(&state, true, &Default::default());
        assert_eq!(view.lines, ["$ ls"]);
        assert!(view.notice.is_none());
    }
    #[test] fn fr_l31_terminal_keys_map_to_bytes_and_meta_is_not_sent() {
        assert_eq!(page::terminal_input("Enter", false, false, false, false), Some(b"\r".to_vec()));
        assert_eq!(page::terminal_input("ArrowUp", false, false, false, false), Some(b"\x1b[A".to_vec()));
        assert_eq!(page::terminal_input("c", true, false, false, false), Some(vec![3]));
        assert_eq!(page::terminal_input("c", false, false, false, true), None);
    }
    #[test] fn fr_p4_take_control_is_offered_and_input_held_while_another_client_controls() {
        use crate::app::terminal_stream::{TermClient, TerminalState};
        let mut state = TerminalState::default();
        assert!(!page::offers_take_control(&state));
        assert!(page::sends_input(&state));
        state.client = Some(1);
        state.controller = Some(TermClient { client: 2, device: "d".into(), kind: None, read_only: false });
        assert!(page::offers_take_control(&state));
        assert!(!page::sends_input(&state));
        state.controller = Some(TermClient { client: 1, device: "me".into(), kind: None, read_only: false });
        assert!(!page::offers_take_control(&state));
        assert!(page::sends_input(&state));
    }
    #[test] fn fr_l31_status_position() { assert_eq!(position_text(2, 3), "2행 3열"); }

    #[test]
    fn fr_l31_5_tab_strip_keyboard_menu_opens_tab_context_menu_and_main_menu_omits_tab_group() {
        use crate::app::ui::editor_menu::{Entry, Submenu};
        // The ⋯ menu drops the redundant current-tab group when a tab is open or closed.
        for has_tab in [true, false] {
            let entries = page::main_menu_entries(has_tab);
            assert!(!entries.contains(&Entry::Group(Submenu::Tab)), "tab group must be omitted");
            assert!(entries.contains(&Entry::Group(Submenu::Code)));
        }
        // The menu opens under its tab, and stays inside the strip at its right edge.
        use crate::app::ui::editor_windows::Rect as DragRect;
        let strip = DragRect::new(330.0, 36.0, 1230.0, 76.0);
        assert_eq!(page::keyboard_tab_menu_anchor(strip, DragRect::new(338.0, 41.0, 430.0, 71.0)), (338.0, 71.0));
        assert_eq!(page::keyboard_tab_menu_anchor(strip, DragRect::new(1150.0, 41.0, 1222.0, 71.0)), (1010.0, 71.0));
        assert_eq!(page::keyboard_tab_menu_anchor(strip, DragRect::new(200.0, 41.0, 300.0, 71.0)), (330.0, 71.0));
        // Wiring check: tab_strip handles tab_menu_key by setting tab_menu instead of opening ⋯.
        let src = include_str!("editor_workbench.rs");
        let strip = &src[src.find("fn tab_strip(").expect("tab_strip")..src.find("fn tab_context_menu(").expect("tab_context_menu")];
        let key_block = &strip[strip.find("tab_menu_key(").expect("tab_menu_key")..strip.find("tab_move_key(").expect("tab_move_key")];
        assert!(key_block.contains("tab_menu.set(Some(TabMenu {"), "keyboard shortcut opens tab_menu directly");
        assert!(key_block.contains("menu_open.set(false)"), "keyboard shortcut closes the ⋯ menu");
        assert!(!key_block.contains("menu_open.set(true)"), "keyboard shortcut no longer opens ⋯");
    }

    #[test]
    fn fr_l31_21_editor_terminal_paste_chord_reads_clipboard_and_confirms_multiline() {
        let src = include_str!("editor_workbench.rs");
        let term = &src[src.find("fn terminal_body(").expect("terminal_body")..src.find("fn problems_body(").expect("problems_body")];
        assert!(term.contains("compose_rust::clipboard::read_text("), "paste chord reads the clipboard");
        assert!(term.contains("crate::app::terminal_input::plan_paste("), "paste chord routes through plan_paste");
        assert!(
            term.contains("MultiLinePasteWarning::from_setting(") && term.contains("\"terminal.integrated.enableMultiLinePasteWarning\""),
            "paste chord follows the multi-line warning setting"
        );
        assert!(!term.contains("alertdialog"), "the question is a dialog of the window and takes no row of the terminal");
        assert!(!term.contains("PASTE_UNAVAILABLE"), "stub paste notice is gone");
    }
}
