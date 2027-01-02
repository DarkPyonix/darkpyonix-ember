//! The workbench page's glue (#618, follow-up of #616), rendered: the page runs in an `HtmlDom`
//! with a host that keeps the commands sent to it ([`EditorHost::fake`]), the test feeds it
//! session updates the way the real host queues them, and the page is driven through its own
//! handlers (a click on a tree row, the save chord on the page, leaving the new-name field).
//! No renderer is attached: nothing is laid out, and the code editor stays an empty widget box.

use std::cell::RefCell;

use dioxus_compose::html::prelude::dioxus_core::ScopeId;
use dioxus_compose::html::prelude::dioxus_elements::{Code, Key, Modifiers};
use dioxus_compose::html::prelude::*;
use dioxus_compose::html::{HtmlDom, KeyInput, NodeId, PointerInput};
use dioxus_compose::prelude::{ReadableExt, WritableExt};
use crate::editor::{SessionUpdate, WidgetEvent};
use crate::editor_conn::uri::UriComponents;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::app::editor_host::{EditorHost, HostCommand};
use crate::app::ui::editor::{file_failure_reason, EditorTarget};
use crate::app::ui::keymap::{Action, Chord, Os};

const ROOT: &str = "/w";
const FILE: &str = "/w/a.rs";
const NOT_FOUND: &str = "remote error: EntryNotFound (FileSystemError)";

thread_local! {
    /// The host the page under test talks to. `init` builds a real one in its hook; the test app
    /// puts this one in its place on every render.
    static FAKE: RefCell<Option<EditorHost>> = const { RefCell::new(None) };
    /// The folder the page under test is opened on ([`Page::open_at`]).
    static FOLDER: RefCell<String> = RefCell::new(ROOT.to_string());
    /// Whether the page names a server and a computer, which its terminal needs.
    static SERVED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn target() -> EditorTarget {
    let served = |text: &str| if SERVED.get() { text.to_owned() } else { String::new() };
    EditorTarget {
        project: String::new(),
        folder: FOLDER.with(|f| f.borrow().clone()),
        endpoint: String::new(),
        ose_path: String::new(),
        ticket: String::new(),
        server_url: served("http://127.0.0.1:9"),
        computer: served("node-a"),
        relay: String::new(),
        session: String::new(),
        vscode: false,
    }
}

fn app() -> Element {
    super::init(target());
    let fake = FAKE.with(|f| f.borrow().clone()).expect("fake host installed");
    super::SHARED.with(|s| s.borrow_mut().as_mut().expect("workbench initialized").host = fake);
    super::page::workbench_page()
}

fn uri() -> UriComponents {
    UriComponents::remote("test", FILE)
}

/// A command as text, for assertions (`HostCommand` has no `Debug`).
fn describe(command: &HostCommand) -> String {
    match command {
        HostCommand::Open(path) => format!("open {path}"),
        HostCommand::Close(path) => format!("close {path}"),
        HostCommand::Focus(path) => format!("focus {path}"),
        HostCommand::List(path) => format!("list {path}"),
        HostCommand::ReadBreakpointLines(asked) => {
            let lines: Vec<String> = asked.iter().map(|a| format!("{}:{}", a.uri.path, a.line)).collect();
            format!("read lines {}", lines.join(","))
        }
        HostCommand::Widget(uri, generation, WidgetEvent::CodeSaveRequested { version }) => {
            format!("save {} generation {generation} version {version}", uri.path)
        }
        HostCommand::Widget(uri, _, WidgetEvent::CodeDelaySaveRequested { .. }) => format!("delay save {}", uri.path),
        HostCommand::WriteSetting { scope, key, value } => format!("set {scope:?} {key} {}", value.clone().unwrap_or_default()),
        HostCommand::Widget(uri, _, _) => format!("widget event {}", uri.path),
        HostCommand::Restore { path, text } => format!("restore {path} text {text:?}"),
        HostCommand::RestoreWithBase { path, text, base } => format!("restore {path} text {text:?} base {base:?}"),
        HostCommand::SetIndentation { path, action } => format!("set indentation {path} {action:?}"),
        HostCommand::CreateFile { parent, name } => format!("create file {parent} {name}"),
        HostCommand::Rename { path, new_name } => format!("rename {path} {new_name}"),
        HostCommand::CopyPaths { sources, dest_dir } => format!("copy {} -> {dest_dir}", sources.join(",")),
        HostCommand::MovePaths { sources, dest_dir } => format!("move {} -> {dest_dir}", sources.join(",")),
        HostCommand::Webview(event) => match event {
            crate::editor::webview::WebviewEvent::Ready { handle } => format!("webview ready {handle}"),
            crate::editor::webview::WebviewEvent::Message { handle, message } => format!("webview message {handle} {}", message.json),
            crate::editor::webview::WebviewEvent::State { handle, state } => format!("webview state {handle} {state}"),
            crate::editor::webview::WebviewEvent::ViewState { handle, visible, active, position } => {
                format!("webview view_state {handle} visible={visible} active={active} pos={position}")
            }
            crate::editor::webview::WebviewEvent::Closed { handle } => format!("webview closed {handle}"),
            crate::editor::webview::WebviewEvent::Focus { handle, focused } => format!("webview focus {handle} {focused}"),
            _ => "webview other".to_string(),
        },
        HostCommand::Reconnect => "reconnect".to_string(),
        HostCommand::ActiveOutputChannel(id) => format!("output {}", id.as_deref().unwrap_or("none")),
        _ => "other".to_string(),
    }
}

struct Page {
    dom: HtmlDom,
    commands: UnboundedReceiver<HostCommand>,
}

impl Page {
    /// The page with one file, `a.rs`, listed under the project folder.
    fn open() -> Page {
        Page::open_at(ROOT)
    }

    /// The page opened on `folder`, with one file, `a.rs`, listed under it.
    fn open_at(folder: &str) -> Page {
        Page::open_with(folder, None)
    }

    /// The page with the editor's own stylesheets (`page::config`), so it can be laid out.
    fn open_styled() -> Page {
        Page::open_with(ROOT, Some(super::page::config()))
    }

    fn open_with(folder: &str, config: Option<dioxus_compose::html::HtmlConfig>) -> Page {
        let commands = Page::install_host(folder);
        let mut dom = match config {
            Some(config) => HtmlDom::with_config(app, config),
            None => HtmlDom::new(app),
        };
        dom.render();
        Page { dom, commands }
    }

    /// Makes the host the page on `folder` talks to, connected and with `a.rs` listed.
    fn install_host(folder: &str) -> UnboundedReceiver<HostCommand> {
        FOLDER.with(|f| *f.borrow_mut() = folder.to_string());
        SERVED.set(false);
        let (host, commands) = EditorHost::fake();
        {
            let mut state = host.state.lock().unwrap();
            state.connected = true;
            state.listings.insert(
                folder.to_string(),
                vec![("a.rs".to_string(), crate::editor_conn::remote_fs::file_type::FILE)],
            );
        }
        FAKE.with(|f| *f.borrow_mut() = Some(host));
        commands
    }

    fn host(&self) -> EditorHost {
        FAKE.with(|f| f.borrow().clone()).expect("fake host installed")
    }

    /// Renders again after the host's state changed, as a revision bump does in the window.
    fn redraw(&mut self) {
        self.dom.virtual_dom_mut().mark_dirty(ScopeId::APP);
        self.dom.render();
    }

    /// Queues `update` as the host does for a session update, and renders.
    fn deliver(&mut self, update: SessionUpdate) {
        self.host().state.lock().unwrap().updates.push(update);
        self.redraw();
    }

    /// The commands sent since the last call, as text.
    fn sent(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(command) = self.commands.try_recv() {
            out.push(describe(&command));
        }
        out
    }

    fn attr(&self, node: NodeId, name: &str) -> Option<String> {
        let node = self.dom.document().get_node(node)?;
        node.attrs()?.iter().find(|a| &*a.name.local == name).map(|a| a.value.clone())
    }

    /// The nodes in the page. The writer keeps every rsx template as a detached subtree that it
    /// clones for each use, with the template's static attributes (`"aria-label": "새 파일"`), so a
    /// node counts only when its parents lead to the document's root element.
    fn connected(&self) -> Vec<NodeId> {
        let doc = self.dom.document();
        let root = doc.root_element().id;
        let ids: Vec<NodeId> = doc.tree().iter().map(|(id, _)| id).collect();
        ids.into_iter()
            .filter(|&id| {
                let mut at = Some(id);
                while let Some(node) = at {
                    if node == root {
                        return true;
                    }
                    at = doc.get_node(node).and_then(|n| n.parent);
                }
                false
            })
            .collect()
    }

    /// The one element in the page that `matches`; panics when more than one does, so a test
    /// never acts on whichever came first.
    fn find_where(&self, what: &str, matches: impl Fn(NodeId) -> bool) -> Option<NodeId> {
        let found: Vec<NodeId> = self.connected().into_iter().filter(|&id| matches(id)).collect();
        assert!(found.len() <= 1, "{} elements match {what}: {found:?}", found.len());
        found.first().copied()
    }

    /// The one element whose attribute `name` is `value`.
    fn find(&self, name: &str, value: &str) -> Option<NodeId> {
        self.find_where(&format!("{name}={value:?}"), |id| self.attr(id, name).as_deref() == Some(value))
    }

    fn has_attr(&self, name: &str) -> bool {
        self.connected().into_iter().any(|id| self.attr(id, name).is_some())
    }

    fn text(&self) -> String {
        self.dom.document().root_element().text_content()
    }

    fn click(&mut self, name: &str, value: &str) {
        let node = self.find(name, value).unwrap_or_else(|| panic!("no element with {name}={value:?}"));
        self.dom.click_node(node);
        self.dom.render();
    }

    fn click_row(&mut self) {
        let row = self
            .find_where("the a.rs tree row", |id| {
                self.attr(id, "role").as_deref() == Some("treeitem") && self.attr(id, "aria-label").as_deref() == Some("a.rs")
            })
            .expect("the a.rs row in the project tree");
        self.dom.click_node(row);
        self.dom.render();
    }

    /// Presses the active keymap's save chord on the page itself (not in the code editor).
    fn press_save(&mut self) {
        let page = self.find("class", "ed").expect("the page's key listener (.ed)");
        self.press_chord(Some(page), Action::Save, Code::KeyS);
    }

    /// Presses the active keymap's chord of `action` on `node`, or where the keyboard is.
    fn press_chord(&mut self, node: Option<NodeId>, action: Action, code: Code) {
        let keymap = crate::app::services::services().ui.prefs.get_untracked().keymap;
        let Some(Chord::Keys { ctrl, shift, alt, meta, key }) = keymap.chord(action, Os::current()) else {
            panic!("{keymap:?} binds {action:?} to a key chord");
        };
        let mut modifiers = Modifiers::empty();
        if ctrl { modifiers |= Modifiers::CONTROL; }
        if shift { modifiers |= Modifiers::SHIFT; }
        if alt { modifiers |= Modifiers::ALT; }
        if meta { modifiers |= Modifiers::META; }
        self.dom.key_down_input(node, &KeyInput::new(Key::Character(key.to_lowercase()), code, modifiers));
        self.dom.render();
    }
}

// The window does this when the shell stops composing it (`open_editors::unregister`): the
// values kept per window (signals owned by this page's tree, such as the auto-save state of
// `editor_states`) go with the tree. Without it a second page on the same thread (window 0 outside
// a renderer) reads the first page's dropped signals.
impl Drop for Page {
    fn drop(&mut self) {
        crate::app::open_editors::release(crate::app::open_editors::current());
    }
}

fn opened(generation: u64) -> SessionUpdate {
    SessionUpdate::Opened { uri: uri(), generation, text: "fn main() {}\n".into(), language_id: "rust".into(), tab_width: 4 }
}

// FR-L31 (#618, item 1): Cmd/Ctrl+S that reaches the page saves the document in the active tab, the
// same request the code editor sends for its own Cmd+S; with nothing open it says so and sends nothing.
#[test]
fn fr_l31_the_save_chord_on_the_page_asks_the_session_to_save_the_active_document() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();

    page.press_save();
    assert!(page.sent().iter().all(|c| !c.starts_with("save")), "nothing to save yet");
    let notice = crate::app::ui::coexist::shared_ui().notice.get_untracked().map(|(_, text)| text);
    assert_eq!(notice.as_deref(), Some("저장할 파일이 열려 있지 않습니다"));

    page.click_row();
    page.deliver(opened(7));
    page.sent();
    page.press_save();
    let sent = page.sent();
    assert!(sent.contains(&format!("save {FILE} generation 7 version 0")), "{sent:?}");
}

/// Gives the page a user's settings.json, as the host does once it was read or saved.
fn set_user_settings(page: &mut Page, text: &str) {
    {
        let host = page.host();
        let mut state = host.state.lock().unwrap();
        state.settings.scopes.user = crate::editor::settings::parse_layer(text).expect("settings");
        state.settings.revision += 1;
    }
    page.redraw();
}

fn saves(sent: Vec<String>) -> Vec<String> {
    sent.into_iter().filter(|c| c.starts_with("save") || c.starts_with("delay save")).collect()
}

// FR-L31.17, #1652: the settings file decides 자동 저장. Turning it on saves what is unsaved, and so does
// leaving the window in the two focus modes; the ⋯ menu writes the setting.
#[test]
fn fr_l31_17_auto_save_follows_the_settings() {
    use crate::app::ui::editor_states::{view, AutoSave};
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    page.click_row();
    page.deliver(opened(7));
    set_user_settings(&mut page, "{}");
    let dirty = || SessionUpdate::Dirty { uri: uri(), dirty: true };
    page.deliver(dirty());
    page.sent();
    let s = super::shared();
    let save = format!("save {FILE} generation 7 version 0");

    set_user_settings(&mut page, r#"{ "files.autoSave": "afterDelay", "files.autoSaveDelay": 5 }"#);
    assert_eq!(view::auto_save(&s), AutoSave::AfterDelay);
    assert_eq!(saves(page.sent()), [format!("delay save {FILE}")], "turned on with an unsaved file");
    set_user_settings(&mut page, r#"{ "files.autoSave": "onWindowChange" }"#);
    assert_eq!(saves(page.sent()), std::slice::from_ref(&save));
    set_user_settings(&mut page, r#"{ "files.autoSave": "onWindowChange", "editor.tabSize": 2 }"#);
    assert_eq!(saves(page.sent()), Vec::<String>::new(), "another setting is no reason to save");

    view::set_auto_save(&s, AutoSave::Off);
    assert!(page.sent().contains(&"set User files.autoSave \"off\"".to_string()));
    page.host().state.lock().unwrap().settings.scopes.workspace = crate::editor::settings::parse_layer(r#"{ "files.autoSave": "off" }"#).unwrap();
    view::set_auto_save(&s, AutoSave::OnFocusChange);
    assert!(page.sent().contains(&"set Workspace files.autoSave \"onFocusChange\"".to_string()), "where it is set, it is changed");
}

// FR-L31.6: leaving a window of the editor saves in the two focus modes, a torn-off window included.
#[test]
fn fr_l31_6_leaving_a_window_saves_what_is_unsaved() {
    use crate::app::open_editors;
    let _guard = crate::app::services::test_guard();
    let mut w = TwoWindows::open();
    let keys: Vec<u64> = crate::app::ui::coexist::shared_ui().editors.get_untracked().iter().map(|e| e.key).collect();
    for (mode, saved) in [("onWindowChange", true), ("onFocusChange", true), ("off", false)] {
        for key in &keys {
            open_editors::set_active(*key, true);
        }
        set_user_settings(&mut w.page, &format!(r#"{{ "files.autoSave": "{mode}" }}"#));
        for key in &keys {
            w.page.deliver(SessionUpdate::Dirty { uri: UriComponents::remote("test", "/w/b.rs"), dirty: true });
            w.page.sent();
            open_editors::set_active(*key, false);
            w.page.redraw();
            let sent = saves(w.page.sent());
            assert_eq!(sent.iter().any(|c| c.starts_with("save /w/b.rs")), saved, "{mode}: {sent:?}");
        }
    }
}

// FR-L31.17, #1652: `editor.wordWrap` reaches the code editor, and goes away with the setting.
#[test]
fn fr_l31_17_word_wrap_reaches_the_code_editor() {
    use dioxus_compose::protocol::{Mutation, PropertyValue, decode_batch};
    use dioxus_compose::schema::PropertyKind;
    let _guard = crate::app::services::test_guard();
    drop(Page::open());
    let mut page = dioxus_compose::Host::html(app, super::page::config);
    page.rebuild().expect("rebuild");
    let s = super::shared();
    s.host.state.lock().unwrap().settings.scopes.user =
        crate::editor::settings::parse_layer(r#"{ "editor.wordWrap": "bounded", "editor.wordWrapColumn": 60 }"#).unwrap();
    super::page::open_tab_file(&s, FILE);
    s.host.state.lock().unwrap().updates.push(opened(7));
    crate::app::editor_host::redraw(s.revision);
    let mut wrap = None;
    for frame in 1..=6_u64 {
        let batch = page.render_frame(frame * 16_000_000).expect("render").to_vec();
        for record in decode_batch(&batch).expect("decode") {
            if let Mutation::SetProp { property: PropertyKind::WordWrap, value: PropertyValue::Integer(value), .. } = record {
                wrap = Some(value);
            }
        }
    }
    assert_eq!(wrap, Some(compose_rust::code::WordWrap::Bounded(60).to_value()));
}

/// The nodes a batch made as code editors, and the nodes it asks the renderer to focus.
fn editors_and_focus(batch: &[u8]) -> (Vec<u32>, Vec<u32>) {
    use dioxus_compose::protocol::{Mutation, decode_batch};
    let (mut editors, mut focus) = (Vec::new(), Vec::new());
    for record in decode_batch(batch).expect("decode") {
        match record {
            Mutation::Create { node_id, widget: dioxus_compose::schema::WidgetKind::CodeEditor } => editors.push(node_id),
            Mutation::RequestFocus { node_id } => focus.push(node_id),
            _ => {}
        }
    }
    (editors, focus)
}

/// The page as the renderer gets it: each [`Drawn::draw`] gives the code editors made and the
/// nodes asked to take the keyboard since the last one.
struct Drawn {
    page: dioxus_compose::Host,
    batches: Vec<Vec<u8>>,
    at: u64,
    /// Kept so the page's commands have somewhere to go.
    _commands: UnboundedReceiver<HostCommand>,
}

impl Drawn {
    /// The page on `folder`, on a host that answers when the test says so.
    fn open_at(folder: &str) -> Drawn {
        let commands = Page::install_host(folder);
        let mut page = dioxus_compose::Host::html(app, super::page::config);
        let batches = vec![page.rebuild().expect("rebuild").to_vec()];
        Drawn { page, batches, at: 0, _commands: commands }
    }

    fn draw(&mut self) -> (Vec<u32>, Vec<u32>) {
        let (mut editors, mut focus) = (Vec::new(), Vec::new());
        // The pane is told its box by a first layout, and draws its editor in the next frame.
        for _ in 0..4 {
            self.at += 16_000_000;
            self.batches.push(self.page.render_frame(self.at).expect("render").to_vec());
        }
        for batch in self.batches.drain(..) {
            let (e, f) = editors_and_focus(&batch);
            editors.extend(e);
            focus.extend(f);
        }
        (editors, focus)
    }
}

// As for `Page`: the values kept per window go with the window.
impl Drop for Drawn {
    fn drop(&mut self) {
        crate::app::open_editors::release(crate::app::open_editors::current());
    }
}

// FR-L31.29 (#1567): the window has the keyboard before anything in it is pressed: the renderer is
// asked for it in the first frame, and the go-to-file chord opens quick open.
#[test]
fn fr_l31_29_a_window_has_the_keyboard_before_any_press() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    let s = super::shared();
    super::page::open_tab_file(&s, FILE);
    page.press_chord(None, Action::Find, Code::KeyP);
    assert!(*s.palette_open.peek(), "the chord reaches the page");
    assert_eq!(*s.pending_focus.borrow(), None, "a file that opens now leaves the keyboard in the list");
    drop(page);

    let (_, focus) = Drawn::open_at(ROOT).draw();
    assert!(matches!(focus[..], [node] if node != 0), "{focus:?}");
}

// FR-L31.29, FR-L31.6a (#1567): the editor of the current tab has the keyboard when the unsaved
// text of a window that ended is put back.
#[test]
fn fr_l31_29_restored_text_has_the_keyboard() {
    use crate::app::editor_backup::{backup_dir, encode, window_file_name, BackupEntry, BackupFile, BackupKey, BACKUP_VERSION};
    const FOLDER_BACK: &str = "/w-back";
    const FILE_BACK: &str = "/w-back/a.rs";
    let _guard = crate::app::services::test_guard();
    let services = crate::app::services::services();
    let dir = backup_dir(services.config.data_dir.as_deref().expect("a data folder"));
    std::fs::create_dir_all(&dir).unwrap();
    let backup = BackupFile {
        version: BACKUP_VERSION,
        written_at_ms: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64,
        computer: String::new(),
        project: String::new(),
        folder: FOLDER_BACK.into(),
        current: Some(FILE_BACK.into()),
        entries: vec![BackupEntry { path: FILE_BACK.into(), text: "fn kept() {}\n".into(), base: None }],
    };
    std::fs::write(dir.join(window_file_name(&BackupKey::new("", "", FOLDER_BACK), 0)), encode(&backup)).unwrap();

    let mut page = Drawn::open_at(FOLDER_BACK);
    page.draw();
    let s = super::shared();
    assert_eq!(s.tabs.peek().current_path(), Some(FILE_BACK), "the tab is back");
    s.host.state.lock().unwrap().updates.push(SessionUpdate::Opened {
        uri: UriComponents::remote("test", FILE_BACK),
        generation: 7,
        text: "fn kept() {}\n".into(),
        language_id: "rust".into(),
        tab_width: 4,
    });
    crate::app::editor_host::redraw(s.revision);
    let (editors, focus) = page.draw();
    let [editor] = editors[..] else { panic!("one editor is drawn: {editors:?}") };
    assert_eq!(focus, [editor]);
}

// FR-L31.29 (#1548): a file opened as a full tab has the keyboard once its editor is on screen, though
// the session opens it later; so does one that is already open. A preview leaves the keyboard in the list.
#[test]
fn fr_l31_29_a_file_opened_from_quick_open_has_the_keyboard() {
    let _guard = crate::app::services::test_guard();
    let mut page = Drawn::open_at(ROOT);
    page.draw();

    let s = super::shared();
    super::page::open_tab_file(&s, FILE);
    let (editors, _) = page.draw();
    assert_eq!(editors, Vec::<u32>::new(), "the session has not opened the file yet");
    s.host.state.lock().unwrap().updates.push(opened(7));
    crate::app::editor_host::redraw(s.revision);
    let (editors, focus) = page.draw();
    let [editor] = editors[..] else { panic!("one editor is drawn: {editors:?}") };
    assert_eq!(focus, [editor]);

    crate::app::editor_host::redraw(s.revision);
    assert_eq!(page.draw().1, Vec::<u32>::new(), "it is asked once");
    super::page::open_tab_file(&s, FILE);
    assert_eq!(page.draw().1, [editor], "the file is already open");
    super::page::open_preview(&s, FILE);
    assert_eq!(page.draw().1, Vec::<u32>::new(), "a preview leaves the keyboard where it is");

    // FR-L31.42: 편집 on a breakpoint opens its file too, and the keyboard is for the condition field.
    let edit = crate::app::ui::editor_debug_view::ViewAction::EditBreakpoint { id: "bp".into(), uri: uri(), line: 1 };
    crate::app::ui::editor_debug_view::act(&s, edit);
    assert_eq!(page.draw().1, Vec::<u32>::new(), "the file's editor does not take the keyboard");
}

/// The page with `a.rs` open and drawn, and the node of its code editor.
fn drawn_with_file() -> (Drawn, u32) {
    let mut page = Drawn::open_at(ROOT);
    page.draw();
    let s = super::shared();
    super::page::open_tab_file(&s, FILE);
    s.host.state.lock().unwrap().updates.push(opened(7));
    crate::app::editor_host::redraw(s.revision);
    let (editors, _) = page.draw();
    let [editor] = editors[..] else { panic!("one editor is drawn: {editors:?}") };
    (page, editor)
}

// FR-L31.29: closing what held the keyboard gives it to the code editor, as in Code-OSS. It was lost
// with the closed part, and no shortcut worked until the editor was pressed.
#[test]
fn fr_l31_29_the_editor_has_the_keyboard_when_a_part_beside_it_closes() {
    use crate::app::ui::editor::{Side, ToolWindow};
    let _guard = crate::app::services::test_guard();
    let (mut page, editor) = drawn_with_file();
    let s = super::shared();
    let (mut stripes, mut find, mut palette) = (s.stripes, s.find.open, s.palette_open);
    for (part, side) in [(ToolWindow::Terminal, Side::Bottom), (ToolWindow::Project, Side::Left)] {
        stripes.write().show(part);
        page.draw();
        stripes.write().hide(side);
        assert_eq!(page.draw().1, [editor], "{part:?} closes");
        assert_eq!(page.draw().1, Vec::<u32>::new(), "{part:?}: it is given once");
    }
    assert!(super::page::open_find_bar(&s));
    page.draw();
    find.set(false);
    assert_eq!(page.draw().1, [editor], "the find bar closes");
    palette.set(true);
    page.draw();
    palette.set(false);
    assert_eq!(page.draw().1, [editor], "the quick open list closes");

    // Another window of the same side in its place closes nothing.
    stripes.write().show(ToolWindow::Terminal);
    page.draw();
    stripes.write().show(ToolWindow::Problems);
    assert_eq!(page.draw().1, Vec::<u32>::new(), "문제 takes the place of 터미널");

    // 문서에서 찾기 chosen in the list: the field has the keyboard, not the editor.
    palette.set(true);
    page.draw();
    palette.set(false);
    assert!(super::page::open_find_bar(&s));
    let focus = page.draw().1;
    assert!(!focus.is_empty() && !focus.contains(&editor), "{focus:?}");
}

// FR-L31.29 (#1666): quick open asked for from a terminal gives the keyboard back to it, as Code-OSS's
// quick input does, and a chosen file has it.
#[test]
fn fr_l31_29_quick_open_from_a_terminal_goes_back_to_it() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    page.click_row();
    page.deliver(opened(7));
    let s = super::shared();
    let (terminal, _frames) = crate::app::terminal_stream::TerminalHandle::recording();
    crate::app::ui::editor_terminals::show_only(terminal);
    SERVED.set(true);
    let (mut stripes, mut recent) = (s.stripes, s.recent_files);
    stripes.write().show(crate::app::ui::editor::ToolWindow::Terminal);
    recent.set(vec![FILE.to_string()]);
    page.redraw();
    let terminal = |page: &Page| {
        page.find_where("the terminal", |id| page.attr(id, "aria-label").as_deref() == Some("터미널 출력") && page.attr(id, "tabindex").as_deref() == Some("0"))
            .expect("the terminal")
    };
    let quick_open = |page: &mut Page| {
        let node = terminal(page);
        page.dom.focus(node);
        page.dom.render();
        page.press_chord(Some(node), Action::Find, Code::KeyP);
        assert!(*s.palette_open.peek(), "the chord passes the terminal");
        page.sent();
        page.dom.focused().filter(|field| *field != node).expect("the list's field has the keyboard")
    };

    let field = quick_open(&mut page);
    page.dom.key_down(field, Key::Escape, Code::Escape, Modifiers::empty());
    page.dom.render();
    assert!(!*s.palette_open.peek());
    assert_eq!(page.dom.focused(), Some(terminal(&page)), "the terminal has it again");
    assert_eq!(*s.pending_focus.borrow(), None, "and the editor does not take it");

    let field = quick_open(&mut page);
    page.dom.key_down(field, Key::Enter, Code::Enter, Modifiers::empty());
    page.dom.render();
    assert!(!*s.palette_open.peek());
    assert!(page.sent().contains(&format!("focus {FILE}")), "the chosen file has it");
    assert_ne!(page.dom.focused(), Some(terminal(&page)));
}

// FR-L31.29: with no file open the page itself takes the keyboard back, so the shortcuts go on.
#[test]
fn fr_l31_29_the_page_has_the_keyboard_when_a_part_closes_and_no_file_is_open() {
    use crate::app::ui::editor::ToolWindow;
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    let s = super::shared();
    let mut stripes = s.stripes;
    stripes.write().hide(crate::app::ui::editor::Side::Left);
    stripes.write().show(ToolWindow::Terminal);
    page.redraw();
    let hide = page.find("aria-label", "숨기기").expect("the bottom window's 숨기기");
    page.dom.focus(hide);
    page.click("aria-label", "숨기기");
    assert_eq!(stripes.peek().selected(crate::app::ui::editor::Side::Bottom), None);
    let root = page.find_where("the page", |id| page.attr(id, "class").is_some_and(|c| c == "ed" || c.starts_with("ed no-"))).expect("the page");
    assert_eq!(page.dom.focused(), Some(root));
    page.press_chord(None, Action::Find, Code::KeyP);
    assert!(*s.palette_open.peek(), "the chord reaches the page");
}

// FR-L31.29: asking again for a field that is on screen puts the keyboard back in it. It stayed in
// the document, and what was typed changed the file.
#[test]
fn fr_l31_29_find_search_and_settings_take_the_keyboard_again() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    page.click_row();
    page.deliver(opened(7));
    let s = super::shared();
    let find = |s: &super::Shared| assert!(super::page::open_find_bar(s));
    let search = |s: &super::Shared| crate::app::ui::editor_search::view::open(s, false);
    let settings = |s: &super::Shared| crate::app::ui::editor_settings::view::open(s);
    type Case<'a> = (&'a str, &'a dyn Fn(&super::Shared));
    let cases: [Case; 3] = [("찾을 내용", &find), ("검색어", &search), ("설정 검색", &settings)];
    for (label, open) in cases {
        open(&s);
        page.redraw();
        let field = |page: &Page| page.find("aria-label", label).unwrap_or_else(|| panic!("no field {label}"));
        assert_eq!(page.dom.focused(), Some(field(&page)), "{label}: opened");
        let root = page.find_where("the page", |id| page.attr(id, "class").is_some_and(|c| c == "ed" || c.starts_with("ed no-"))).expect("the page");
        page.dom.focus(root);
        open(&s);
        page.redraw();
        assert_eq!(page.dom.focused(), Some(field(&page)), "{label}: asked for again");
    }
}

// FR-L31.42 (#1158): a menu request the renderer reports over the gutter opens the breakpoint menu for
// that line; the same request over the text does not.
#[test]
fn fr_l31_42_a_secondary_press_in_the_gutter_opens_the_menu_of_its_line() {
    use dioxus_compose::protocol::{HostEvent, Mutation, PropertyValue, decode_batch, encode_event};
    use dioxus_compose::schema::{EventPayload, PointerKind, PointerType, PropertyKind, WheelDeltaMode};
    let _guard = crate::app::services::test_guard();
    drop(Page::open());
    let mut page = dioxus_compose::Host::html(app, super::page::config);
    page.rebuild().expect("rebuild");
    let s = super::shared();
    super::page::open_tab_file(&s, FILE);
    s.host.state.lock().unwrap().updates.push(opened(7));
    crate::app::editor_host::redraw(s.revision);
    let (mut handler, mut kinds) = (None, None);
    for frame in 1..=6_u64 {
        let batch = page.render_frame(frame * 16_000_000).expect("render").to_vec();
        for record in decode_batch(&batch).expect("decode") {
            match record {
                Mutation::SetProp { node_id, property: PropertyKind::OnCodePointer, value: PropertyValue::Integer(id) } => {
                    handler = Some((node_id, id as u64));
                }
                Mutation::SetProp { node_id, property: PropertyKind::PointerKinds, value: PropertyValue::Integer(mask) } => {
                    kinds = Some((node_id, mask));
                }
                _ => {}
            }
        }
    }
    let (editor, handler) = handler.expect("the code editor hears the pointer");
    let menu = i64::from(compose_rust::PointerKinds::CONTEXT_MENU.bits());
    assert!(kinds.is_some_and(|(node, mask)| node == editor && mask & menu != 0), "and its menu requests: {kinds:?}");

    let mut press = |gutter_line: Option<u32>| {
        let payload = EventPayload::CodePointer {
            kind: PointerKind::ContextMenu, pointer_id: 1, pointer_type: PointerType::Mouse, x: 4.0, y: 12.0,
            buttons: 2, button: 0, modifiers: 0, click_count: 0, delta_x: 0.0, delta_y: 0.0,
            delta_mode: WheelDeltaMode::Pixel, timestamp_nanos: 0, position: None, gutter_line,
        };
        let mut bytes = Vec::new();
        encode_event(&HostEvent::new(editor, handler, payload), &mut bytes).unwrap();
        page.dispatch_event(&bytes).unwrap();
        crate::app::ui::editor_debug::gutter_menu_shown(&s)
    };
    assert_eq!(press(None), None, "over the text");
    assert_eq!(press(Some(0)), Some(1));
}

// FR-L31.42: a live session's debug toolbar stands where 작업 중지 is, and Shift+F5 stops the shown
// session, else the running task (Ctrl+C to its terminal).
#[test]
fn fr_l31_42_the_debug_toolbar_replaces_the_task_stop_and_shift_f5_stops_what_runs() {
    use crate::app::terminal_stream::{input_frame, TerminalHandle};
    use crate::app::ui::keymap::Keymap;
    use crate::editor::debugger::{DebugRequest, DebugUpdate, SessionInfo, SessionState};
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    let mut keymap = super::shared().keymap;
    keymap.set(Keymap::VsCode);
    page.redraw();
    let (task, mut frames) = TerminalHandle::recording();
    crate::app::ui::editor_tasks::view::set_run("build", task.clone());
    let mut written = move || std::iter::from_fn(|| frames.try_recv().ok()).collect::<Vec<String>>();
    let ctrl_c = [input_frame(&[3])];
    let shift_f5 = |page: &mut Page| {
        let root = page.find("class", "ed").expect("the page's key listener (.ed)");
        page.dom.key_down(root, Key::F5, Code::F5, Modifiers::SHIFT);
        page.dom.render();
    };
    let stops = |page: &mut Page| {
        let mut out = Vec::new();
        while let Ok(command) = page.commands.try_recv() {
            if let HostCommand::Debug(request) = command {
                out.push(request);
            }
        }
        out
    };
    let sessions = |state: Option<SessionState>| {
        let session = state.map(|state| SessionInfo {
            id: "s".into(),
            name: "test".into(),
            debug_type: "lldb".into(),
            request: "launch".into(),
            parent: None,
            state,
            thread_id: None,
            frame_id: None,
            can_set_variables: false,
            no_debug: false,
        });
        let active = session.as_ref().map(|s| s.id.clone());
        SessionUpdate::Debug(DebugUpdate::Sessions { sessions: session.into_iter().collect(), active })
    };

    // No session: 작업 중지 and Shift+F5 stop the task.
    let button = page.find("aria-label", "작업 중지").expect("작업 중지 without a session");
    let place = page.parent(button);
    assert_eq!(page.find("class", "ed-debug-toolbar"), None);
    page.click("aria-label", "작업 중지");
    assert_eq!(written(), ctrl_c);
    shift_f5(&mut page);
    assert_eq!(written(), ctrl_c);
    assert!(stops(&mut page).is_empty());

    // A session: its toolbar is in that place, and Shift+F5 leaves the task alone.
    page.deliver(sessions(Some(SessionState::Running)));
    page.redraw();
    let toolbar = page.find("class", "ed-debug-toolbar").expect("the debug toolbar");
    assert_eq!(page.parent(toolbar), place);
    assert_eq!(page.find("aria-label", "작업 중지"), None);
    stops(&mut page);
    shift_f5(&mut page);
    assert_eq!(stops(&mut page), [DebugRequest::Stop { session: Some("s".into()) }]);
    assert_eq!(written(), Vec::<String>::new());

    // The session ended: 작업 중지 is back, and the key is the task's again.
    page.deliver(sessions(None));
    page.redraw();
    assert_eq!(page.find("class", "ed-debug-toolbar"), None);
    let button = page.find("aria-label", "작업 중지").expect("작업 중지 after the session");
    assert_eq!(page.parent(button), place);
    shift_f5(&mut page);
    assert_eq!(written(), ctrl_c);
    assert!(stops(&mut page).is_empty());

    // A task that ended gets nothing.
    task.exits(0);
    shift_f5(&mut page);
    assert_eq!(written(), Vec::<String>::new());
}

// FR-L31.42 (#1158): the menu in the page. 조건부 중단점 추가 opens the empty editor and closes the menu,
// and only 저장 sends the breakpoint.
fn breakpoint_at(id: &str, path: &str, line: u32) -> crate::editor::debugger::SourceBreakpoint {
    crate::editor::debugger::SourceBreakpoint {
        id: id.into(),
        uri: UriComponents::remote("test", path),
        line,
        column: None,
        condition: None,
        hit_condition: None,
        log_message: None,
        triggered_by: None,
        triggered_in: Vec::new(),
        enabled: true,
        verified: false,
        adapter_line: None,
        message: None,
        adapter_id: None,
        raw: serde_json::Value::Null,
    }
}

// FR-L31.42: what stands for the lines of files that are not open. Without a connection it says at
// once that they cannot be read. They are read when it is back, each one once, and one that joins
// the list later is read too.
#[test]
fn fr_l31_42_the_lines_to_wait_for_say_whether_they_are_being_read() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    page.click_row();
    page.deliver(opened(7));
    let breakpoints = |source| {
        SessionUpdate::Debug(crate::editor::debugger::DebugUpdate::Breakpoints { source, functions: Vec::new(), exception_filters: Vec::new() })
    };
    let mut all = vec![breakpoint_at("here", FILE, 1), breakpoint_at("b", "/w/b.rs", 3)];
    page.deliver(breakpoints(all.clone()));
    page.host().state.lock().unwrap().connected = false;
    crate::app::ui::editor_debug::edit_breakpoint(&super::shared(), "here".into());
    page.sent();
    page.redraw();
    assert!(page.text().contains("소스를 읽지 못했습니다"));
    assert!(!page.text().contains("불러오는 중..."));
    assert!(!page.sent().iter().any(|c| c.starts_with("read lines")), "nothing would answer");

    page.host().state.lock().unwrap().connected = true;
    page.redraw();
    assert!(page.text().contains("불러오는 중..."));
    assert!(page.sent().contains(&"read lines /w/b.rs:3".to_string()));
    page.host().state.lock().unwrap().breakpoint_lines.insert(("b".into(), 3), Some("let b = 1;".into()));
    page.redraw();
    assert!(page.text().contains("let b = 1;"));

    all.push(breakpoint_at("c", "/w/c.rs", 5));
    page.deliver(breakpoints(all));
    let read: Vec<String> = page.sent().into_iter().filter(|c| c.starts_with("read lines")).collect();
    assert_eq!(read, ["read lines /w/c.rs:5"]);
}

#[test]
fn fr_l31_42_the_gutter_menu_adds_a_conditional_breakpoint_when_its_editor_is_saved() {
    use crate::editor::debugger::DebugRequest;
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    page.click_row();
    page.deliver(opened(7));
    let s = super::shared();
    crate::app::ui::editor_debug::open_gutter_menu(&s, &uri(), 1, 10.0, 10.0);
    page.redraw();
    page.sent();
    page.click("id", "debug-gutter-menu-1");
    assert_eq!(page.find("id", "debug-gutter-menu"), None, "a choice closes the menu");
    let condition = page.find("id", "debug-breakpoint-condition").expect("the editor is open");
    page.dom.input(condition, "x > 1");
    page.dom.render();
    let added = |page: &mut Page| {
        let mut out = Vec::new();
        while let Ok(command) = page.commands.try_recv() {
            if let HostCommand::Debug(request @ DebugRequest::AddBreakpoint { .. }) = command {
                out.push(request);
            }
        }
        out
    };
    assert!(added(&mut page).is_empty(), "nothing is added before 저장");
    page.click("id", "debug-save-breakpoint");
    assert_eq!(
        added(&mut page),
        [DebugRequest::AddBreakpoint {
            uri: uri(),
            line: 1,
            column: None,
            condition: Some("x > 1".into()),
            hit_condition: None,
            log_message: None,
            triggered_by: None,
        }]
    );
    assert_eq!(page.find("id", "debug-breakpoint-editor"), None, "저장 closes the editor");
    assert_eq!(s.pending_focus.borrow().as_deref(), Some(FILE), "the code editor has the keyboard again");
}

// FR-L31 (#618, item 2): a file that could not be opened shows why in the editor area; a click on its
// row again clears the reason and asks again; Opened clears it and shows the editor.
#[test]
fn fr_l31_an_open_failure_shows_its_reason_a_new_click_retries_and_opened_clears_it() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    let headline = "a.rs 파일을 열 수 없습니다";

    page.click_row();
    assert!(page.sent().contains(&format!("open {FILE}")));
    page.deliver(SessionUpdate::OpenFailed { uri: uri(), error: NOT_FOUND.into() });
    let text = page.text();
    assert!(text.contains(headline), "{text}");
    assert!(text.contains(file_failure_reason(NOT_FOUND)), "{text}");
    assert!(!text.contains(NOT_FOUND), "the raw error is not shown: {text}");

    page.click_row();
    assert!(page.sent().contains(&format!("open {FILE}")), "a new click asks again");
    assert!(!page.text().contains(headline), "the retry clears the old reason");

    page.deliver(SessionUpdate::OpenFailed { uri: uri(), error: NOT_FOUND.into() });
    assert!(page.text().contains(headline));
    assert!(!page.has_attr("data-compose-widget"));
    page.deliver(opened(3));
    assert!(!page.text().contains(headline), "Opened clears the reason");
    assert!(page.has_attr("data-compose-widget"), "the code editor takes the area");
}

// FR-L31 (#618, item 3): leaving the new-name field with nothing typed closes the prompt; a typed
// name stays, and nothing is created either way.
#[test]
fn fr_l31_leaving_an_empty_new_name_field_closes_it_and_a_typed_name_stays() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    let field_label = "새 파일 이름";

    // 새 파일 is in the header "+" menu (owner placement rule 2026-11-13, rule 1).
    crate::app::ui::editor_tree_menu::close();
    page.click("aria-label", "추가");
    page.click("aria-label", "새 파일");
    let field = page.find("aria-label", field_label).expect("the new-name field");
    page.dom.blur(field);
    page.dom.render();
    assert!(page.find("aria-label", field_label).is_none(), "an empty field closes on blur");

    page.click("aria-label", "추가");
    page.click("aria-label", "새 파일");
    let field = page.find("aria-label", field_label).expect("the new-name field again");
    page.dom.input(field, "notes.md");
    page.dom.render();
    let field = page.find("aria-label", field_label).expect("the field after typing");
    page.dom.blur(field);
    page.dom.render();
    assert!(page.find("aria-label", field_label).is_some(), "a typed name stays after blur");
    assert!(page.sent().iter().all(|c| !c.starts_with("create")), "blur creates nothing");
}

// FR-L31 (#832, #827 rule 2): Shift+F10 or the context-menu key on a focused tree row opens the
// tree's context menu with the row's items, as in Code-OSS, beside right-click (compose-rust#417).
// This pins Ember's side of the key path; compose-rust#100 and #717 are in the v0.0.11 pin, and a
// real run reaching this handler is not yet checked on a display.
#[test]
fn fr_l31_shift_f10_and_the_context_menu_key_on_a_tree_row_open_its_context_menu() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    crate::app::ui::editor_tree_menu::close();
    page.click_row();
    let row_of = |page: &Page| {
        page.find_where("the a.rs tree row", |id| {
            page.attr(id, "role").as_deref() == Some("treeitem") && page.attr(id, "aria-label").as_deref() == Some("a.rs")
        })
        .expect("the a.rs row in the project tree")
    };

    for (key, code, modifiers) in [
        (Key::F10, Code::F10, Modifiers::SHIFT),
        (Key::ContextMenu, Code::ContextMenu, Modifiers::empty()),
    ] {
        crate::app::ui::editor_tree_menu::close();
        page.redraw();
        assert!(page.find("aria-label", "프로젝트 메뉴").is_none(), "no menu before {key:?}");
        let row = row_of(&page);
        page.dom.key_down(row, key.clone(), code, modifiers);
        page.dom.render();
        assert_eq!(
            crate::app::ui::editor_tree_menu::open_menu(),
            Some(crate::app::ui::editor_tree_menu::TreeMenuAt::Keyboard),
            "{key:?} opens the keyboard context menu"
        );
        assert!(page.find("aria-label", "프로젝트 메뉴").is_some(), "{key:?} shows the menu");
        let rename = page.find("aria-label", "이름 바꾸기").expect("the row's rename item");
        assert_eq!(page.attr(rename, "aria-disabled").as_deref(), Some("false"), "the row's items are enabled");
    }

    // F10 alone is not the menu key.
    crate::app::ui::editor_tree_menu::close();
    page.redraw();
    let row = row_of(&page);
    page.dom.key_down(row, Key::F10, Code::F10, Modifiers::empty());
    page.dom.render();
    assert_eq!(crate::app::ui::editor_tree_menu::open_menu(), None);
}

// FR-L31.5 (compose-rust#417, #673): the tree row and the tab keep a preview on the real
// `ondoubleclick` and open their menus on `oncontextmenu`; two `onclick`s within 500 ms no longer
// stand in for a double-click.
#[test]
fn fr_l31_5_double_click_and_right_click_are_the_real_events() {
    let page = include_str!("editor_workbench.rs");
    let production = &page[..page.find("#[cfg(test)]").unwrap_or(page.len())];
    assert!(!production.contains(concat!("DOUBLE", "_CLICK")), "the 500 ms stand-in is gone");
    let editor = include_str!("editor.rs");
    assert!(!editor.contains(concat!("pub struct Double", "Click")) && !editor.contains(concat!("DOUBLE_CLICK", "_MS")));
    let tree = &production[production.find(r#"role: "treeitem", "aria-label": "{row_label}""#).expect("tree row")..];
    let tree = &tree[..tree.find("chev-sp").expect("row content")];
    assert!(tree.contains("ondoubleclick:") && tree.contains("open_tab_file(&keep_s, &keep_path)"), "a double-click keeps the preview");
    assert!(tree.contains("oncontextmenu:") && tree.contains("TreeMenuAt::Pointer"), "a right-click opens the context menu");
    let tab = &production[production.find(r#"role: "tab", "aria-selected": "{selected}""#).expect("editor tab")..];
    let tab = &tab[..tab.find("onkeydown:").expect("tab keys")];
    assert!(tab.contains("ondoubleclick:") && tab.contains("oncontextmenu:") && tab.contains("tab_menu.set(Some("));
    assert!(!tab[..tab.find("ondoubleclick:").unwrap()].contains("keep_open"), "a single click does not keep the tab");
}

// FR-L31.9 (#781): 파일 열기 on a change row of the 커밋 window. The window's status and repository
// root are put in the source control state directly (the page has no project, so nothing is read from
// a server), and the window is shown with its stripe button.

fn change(path: &str) -> crate::core::api::GitFile {
    crate::core::api::GitFile { path: path.into(), old_path: None, index: '.', worktree: 'M' }
}

impl Page {
    /// Shows the 커밋 window with `files` as the work tree changes of the repository at `toplevel`,
    /// the folder being `prefix` below it.
    fn show_changes(&mut self, toplevel: &str, prefix: &str, files: Vec<crate::core::api::GitFile>) {
        {
            let s = super::shared();
            let mut st = s.scm.state.lock().unwrap();
            st.toplevel = Some(crate::app::ui::editor_scm_repo::Toplevel { toplevel: toplevel.into(), prefix: prefix.into() });
            st.load = crate::app::ui::editor_scm::ScmLoad::Ready(crate::core::api::GitStatus {
                branch: "main".into(),
                files,
                ..crate::core::api::GitStatus::default()
            });
        }
        let stripe = self
            .find_where("the 커밋 stripe button", |id| {
                self.attr(id, "aria-pressed").is_some() && self.attr(id, "title").is_some_and(|t| t.starts_with("커밋"))
            })
            .expect("the 커밋 stripe button");
        self.dom.click_node(stripe);
        self.dom.render();
        assert!(self.find("aria-label", "변경된 파일").is_some(), "the 커밋 window lists the changes");
    }

    /// The 파일 열기 icon of the change row of `name`.
    fn open_icon(&self, name: &str) -> NodeId {
        self.find("aria-label", &format!("파일 열기: {name}")).unwrap_or_else(|| panic!("the 파일 열기 icon of {name}"))
    }

    /// Whether the editor's tab strip has `path` as its current tab.
    fn current_tab_is(&self, path: &str) -> bool {
        self.find_where(&format!("the tab of {path}"), |id| {
            self.attr(id, "role").as_deref() == Some("tab") && self.attr(id, "title").as_deref() == Some(path)
        })
        .is_some_and(|tab| self.attr(tab, "aria-selected").as_deref() == Some("true"))
    }

    /// The elements around `node`, nearest first, up to the 변경된 파일 list (included).
    fn around_in_list(&self, node: NodeId) -> Vec<NodeId> {
        let doc = self.dom.document();
        let mut out = Vec::new();
        let mut at = doc.get_node(node).and_then(|n| n.parent);
        while let Some(id) = at {
            out.push(id);
            if self.attr(id, "aria-label").as_deref() == Some("변경된 파일") {
                break;
            }
            at = doc.get_node(id).and_then(|n| n.parent);
        }
        out
    }

    fn notice(&self) -> Option<String> {
        crate::app::ui::coexist::shared_ui().notice.get_untracked().map(|(_, text)| text)
    }

    fn diff_open(&self) -> bool {
        super::shared().scm.snapshot().diff.is_some()
    }
}

/// Clicks 파일 열기 on `name` and checks that `path` opens in a tab and nothing else happens.
fn assert_icon_opens(page: &mut Page, name: &str, path: &str) {
    page.sent();
    let icon = page.open_icon(name);
    page.dom.click_node(icon);
    page.dom.render();
    let sent = page.sent();
    assert!(sent.contains(&format!("open {path}")), "{name}: {sent:?}");
    assert!(sent.contains(&format!("focus {path}")), "{name}: {sent:?}");
    assert!(page.current_tab_is(path), "{name} is the current tab, {path}");
    assert!(!page.diff_open(), "{name}: the icon opens the file, not the diff");
}

// The icon is a click target of its own: no element around it, up to the list, takes the click, so
// the renderer has one box under the pointer and the row's diff click cannot take it instead or as
// well. The row's file icon and name still open the diff (a target beside the icon, not around it).
#[test]
fn fr_l31_9_the_open_icon_is_not_inside_the_rows_click_target() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_at("/w/r/app");
    page.show_changes("/w/r", "app", vec![change("app/src/main.rs"), change("docs/GUIDE.md")]);

    for name in ["main.rs", "GUIDE.md"] {
        let icon = page.open_icon(name);
        assert!(page.dom.listeners(icon).contains(&"click"), "{name}: the icon listens for clicks");
        let around: Vec<NodeId> = page.around_in_list(icon).into_iter().filter(|&id| page.dom.listeners(id).contains(&"click")).collect();
        assert!(around.is_empty(), "{name}: an element around the 파일 열기 icon takes clicks: {around:?}");

        let label = page
            .find_where(&format!("the name {name}"), |id| {
                page.dom.document().get_node(id).is_some_and(|n| n.is_element() && n.text_content() == name)
                    && page.attr(id, "aria-label").is_none()
            })
            .unwrap_or_else(|| panic!("the name {name} in its row"));
        let (target, _) = page.dom.listener_target(label, "click").unwrap_or_else(|| panic!("{name}: a click on the name has a target"));
        assert!(!page.around_in_list(icon).contains(&target), "{name}: the name's diff target is beside the icon");
    }
}

// Inside the folder: the folder path, the same tab the explorer opens.
#[test]
fn fr_l31_9_the_open_icon_opens_a_change_inside_the_folder() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_at("/w/r/app");
    page.show_changes("/w/r", "app", vec![change("app/src/main.rs"), change("docs/GUIDE.md")]);
    assert_icon_opens(&mut page, "main.rs", "/w/r/app/src/main.rs");
}

// Outside the folder: the absolute path below the repository root.
#[test]
fn fr_l31_9_the_open_icon_opens_a_change_outside_the_folder() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_at("/w/r/app");
    page.show_changes("/w/r", "app", vec![change("app/src/main.rs"), change("docs/GUIDE.md")]);
    assert_icon_opens(&mut page, "GUIDE.md", "/w/r/docs/GUIDE.md");
}

// The folder is the repository root.
#[test]
fn fr_l31_9_the_open_icon_opens_a_change_when_the_folder_is_the_root() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_at("/w/r");
    page.show_changes("/w/r", "", vec![change("src/main.rs"), change("README.md")]);
    assert_icon_opens(&mut page, "main.rs", "/w/r/src/main.rs");
    assert_icon_opens(&mut page, "README.md", "/w/r/README.md");
}

// A file that cannot be opened is named in a notice with the reason: the session's open failed, or
// the connection is lost (the host drops commands then, so nothing is asked).
#[test]
fn fr_l31_9_a_failed_open_from_the_icon_says_so_in_a_notice() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_at("/w/r/app");
    page.show_changes("/w/r", "app", vec![change("app/src/main.rs"), change("docs/GUIDE.md")]);

    assert_icon_opens(&mut page, "GUIDE.md", "/w/r/docs/GUIDE.md");
    page.deliver(SessionUpdate::OpenFailed { uri: UriComponents::remote("test", "/w/r/docs/GUIDE.md"), error: NOT_FOUND.into() });
    let notice = page.notice().unwrap_or_default();
    assert_eq!(notice, crate::app::ui::editor_scm::open_failed_text("GUIDE.md", file_failure_reason(NOT_FOUND)));

    page.host().state.lock().unwrap().lost = Some("connection closed".into());
    page.sent();
    let icon = page.open_icon("main.rs");
    page.dom.click_node(icon);
    page.dom.render();
    assert!(page.sent().iter().all(|c| !c.starts_with("open")), "nothing is asked while the connection is lost");
    assert_eq!(page.notice().unwrap_or_default(), crate::app::ui::editor_scm::open_offline_text("main.rs"));
}

#[test]
fn fr_e8_extension_webview_panel_lifecycle_and_messaging() {
    use crate::editor::webview::{ContentOptions, PanelOptions, ShowOptions, WebviewKind, WebviewUpdate};
    use crate::editor_conn::webview::WebviewMessage;

    let mut page = Page::open();
    let _ = page.sent(); // Clear initial commands

    // 1. Deliver Created for a markdown preview webview panel
    page.deliver(SessionUpdate::Webview(WebviewUpdate::Created {
        handle: "wv-md".into(),
        kind: WebviewKind::Panel { view_type: "markdown.preview".into() },
        title: "Markdown Preview".into(),
        content: ContentOptions::default(),
        panel: PanelOptions::default(),
        state: None,
        reveal: Some(ShowOptions { preserve_focus: false, view_column: Some(1) }),
    }));

    // Check that ViewState was sent to host on reveal
    let sent = page.sent();
    assert!(sent.iter().any(|s| s == "webview view_state wv-md visible=true active=true pos=1"));

    // Check that tab was opened
    let tab = page.find_where("the webview tab", |id| {
        page.attr(id, "role").as_deref() == Some("tab") && page.attr(id, "title").as_deref() == Some("ember-webview:wv-md")
    }).expect("webview tab present in tab strip");
    assert_eq!(page.attr(tab, "aria-selected").as_deref(), Some("true"));

    // Check that webview pane placeholder renders with title and WAITING_TEXT
    let _region = page.find_where("the webview region", |id| {
        page.attr(id, "role").as_deref() == Some("region") && page.attr(id, "aria-label").as_deref() == Some("Markdown Preview")
    }).expect("webview region rendered in editor pane");
    assert!(page.text().contains("Markdown Preview"));
    assert!(page.text().contains(crate::editor::webview::WAITING_TEXT));

    // 2. Deliver Ready: placeholder updates (WAITING_TEXT is cleared)
    page.deliver(SessionUpdate::Webview(WebviewUpdate::Ready { handle: "wv-md".into() }));
    assert!(page.find_where("the webview region after ready", |id| {
        page.attr(id, "role").as_deref() == Some("region") && page.attr(id, "aria-label").as_deref() == Some("Markdown Preview")
    }).is_some());
    assert!(!page.text().contains(crate::editor::webview::WAITING_TEXT));

    // 3. Post message from webview to session
    let s = super::shared();
    super::post_webview_message(&s, "wv-md", WebviewMessage {
        json: r#"{"command":"click","id":42}"#.into(),
        buffers: Vec::new(),
    });
    let sent = page.sent();
    assert!(sent.iter().any(|s| s == "webview message wv-md {\"command\":\"click\",\"id\":42}"));

    // 4. Set state from webview
    super::set_webview_state(&s, "wv-md", r#"{"scrollPos":350}"#);
    let sent = page.sent();
    assert!(sent.iter().any(|s| s == "webview state wv-md {\"scrollPos\":350}"));

    // 5. Close webview tab
    super::page::finish_close(&s, &["ember-webview:wv-md".to_string()], None);
    let sent = page.sent();
    assert!(sent.iter().any(|s| s == "webview closed wv-md"));
    page.redraw();
    assert!(page.find_where("the webview tab after close", |id| {
        page.attr(id, "title").as_deref() == Some("ember-webview:wv-md")
    }).is_none(), "webview tab removed after close");
}

// FR-L31.26 (#874): the status bar is --sbh (32 px) high and its bottom edge is the page's bottom
// edge, as in the mockup (`editor.html`: the bar's top line at y 868 of a 900 px window). On
// v0.0.10 the window showed 16 px of page under the bar. This lays the page out with its own
// stylesheets and no renderer, so it tells the two possible causes apart: when it fails, the
// grid itself leaves room under the bar (the message lists the page's grid items and their
// boxes); when it passes and the window still shows the band, the page is laid out in a viewport
// 16 px shorter than the window, which is the renderer's or dioxus-compose's island size.
#[test]
fn fr_l31_26_the_status_bar_is_32_high_and_flush_with_the_page_bottom() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_styled();
    page.click_row();
    page.deliver(opened(3));
    let ed = page.find("class", "ed").expect("the page grid (.ed) with the tree and the bottom window open");
    let bar = page.find("aria-label", "상태 표시줄").expect("the status bar");
    let _ = page.dom.layout(1440.0, 900.0, 1.0);
    let list = page.dom.display_list().expect("laid out");
    let ed_rect = list.get(ed).expect("the page draws its background").rect;
    let bar_rect = list.get(bar).expect("the status bar draws its line").rect;
    let doc = page.dom.document();
    let items: Vec<String> = doc
        .get_node(ed)
        .map(|n| n.children.clone())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|id| {
            let node = doc.get_node(id)?;
            let rect = list.get(id).map(|e| format!("{:?}", e.rect)).unwrap_or_else(|| "no box".into());
            // A text or comment child is a grid item too (an anonymous one), so it is listed.
            let tag = match node.element_data() {
                Some(e) if node.is_anonymous() => format!("anonymous {}", e.name.local),
                Some(e) => format!("{}.{}", e.name.local, page.attr(id, "class").unwrap_or_default()),
                None if node.is_text_node() => format!("text {:?}", node.text_data().map(|t| t.content.clone()).unwrap_or_default()),
                None => "comment or other".to_string(),
            };
            Some(format!("{tag} {rect}"))
        })
        .collect();
    // The boxes the grid places (comments are not among them; anonymous blocks are).
    let laid: Vec<String> = doc
        .get_node(ed)
        .and_then(|n| n.layout_children.borrow().clone())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|id| {
            let node = doc.get_node(id)?;
            let name = node.element_data().map(|e| format!("{}{}.{}", if node.is_anonymous() { "anonymous " } else { "" }, e.name.local, page.attr(id, "class").unwrap_or_default()));
            let l = node.final_layout();
            Some(format!("{} at {},{} {}x{}", name.unwrap_or_else(|| "text".into()), l.location.x, l.location.y, l.size.width, l.size.height))
        })
        .collect();
    let items = format!("{items:#?}; grid items {laid:#?}");
    let close = |a: f32, b: f32| (a - b).abs() < 0.5;
    assert!(close(bar_rect.height, 32.0), "bar {bar_rect:?}; items {items}");
    assert!(
        close(bar_rect.y + bar_rect.height, ed_rect.y + ed_rect.height),
        "the bar ends at {} but the page at {}; page {ed_rect:?}; items {items}",
        bar_rect.y + bar_rect.height,
        ed_rect.y + ed_rect.height,
    );
    assert!(close(ed_rect.y + ed_rect.height, 900.0), "the page fills the viewport: {ed_rect:?}");
    let page_css = include_str!("../../../assets/editor/page.css");
    let wb = include_str!("editor_workbench.rs");
    assert!(!page_css.contains(&[".ed", "-none"].concat()), "dioxus-compose#266: .ed-none stand-in is gone");
    assert!(!page_css.contains(concat!("TODO(dioxus-compose#", "266")));
    assert!(!wb.contains(&["\"ed", "-none\""].concat()), "dioxus-compose#266: no ed-none div in the workbench");
}

/// A node's laid-out box in the page, as `(x, y, width, height)`: its layout's location added up
/// through its parents, so a node that draws nothing (a pane, a widget's placeholder) has one too.
fn page_box(page: &Page, node: NodeId) -> (f32, f32, f32, f32) {
    let doc = page.dom.document();
    let n = doc.get_node(node).expect("the node");
    let size = n.final_layout().size;
    let (mut x, mut y, mut at) = (0.0, 0.0, Some(node));
    while let Some(id) = at {
        let Some(node) = doc.get_node(id) else { break };
        x += node.final_layout().location.x;
        y += node.final_layout().location.y;
        at = node.parent;
    }
    (x, y, size.width, size.height)
}

// FR-L31.40 (#301): the code editor's box is the editor pane under the breadcrumb row (the 8 px
// above the first line is the editor's own content padding since #477, FR-L31.27), and ends where the pane does, above the bottom panel: the
// box `use_widget_box` hands the editor is the area the reader sees, so a line the editor counts
// as on screen is drawn there. The window measured the same (pane 1054x456 at 337,135 and box
// 1054x448 at 1440x900); this keeps the stylesheet and the pane's inline sizes from drifting.
#[test]
fn fr_l31_40_the_code_editor_box_is_the_pane_under_the_breadcrumb() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_styled();
    page.click_row();
    page.deliver(opened(3));
    let widget = page.find_where("the code editor", |id| page.attr(id, "data-compose-widget").is_some()).expect("the code editor's box");
    let pane = page.find("data-ed", "code-pane").expect("the editor pane");
    let crumbs = page.find("class", "ed-crumbs").expect("the breadcrumb row");
    let bottom = page.find("aria-label", "아래 도구 창").expect("the bottom tool window");
    for (width, height) in [(1440.0, 900.0), (1280.0, 820.0), (1000.0, 620.0)] {
        let _ = page.dom.layout(width, height, 1.0);
        let (w, p, c, b) = (page_box(&page, widget), page_box(&page, pane), page_box(&page, crumbs), page_box(&page, bottom));
        let close = |a: f32, b: f32| (a - b).abs() < 0.5;
        let at = format!("at {width}x{height}: box {w:?}, pane {p:?}, crumbs {c:?}, bottom panel {b:?}");
        assert!(p.3 > 0.0 && w.3 > 0.0, "laid out {at}");
        assert!(close(p.1, c.1 + c.3), "the pane starts under the breadcrumb row {at}");
        assert!(close(w.0, p.0) && close(w.2, p.2), "the box is the pane's width {at}");
        assert!(close(w.1, p.1), "the box starts at the pane's top; the 8 px is padding inside the editor {at}");
        assert!(close(w.1 + w.3, p.1 + p.3), "the box ends where the pane does {at}");
        assert!(w.1 + w.3 <= b.1 + 0.5, "the box ends above the bottom panel {at}");
    }
}

/// A laid-out box as `(x, y, width, height)`.
type LayoutBox = (f32, f32, f32, f32);

/// The page grid's and the status bar's boxes, as `(x, y, width, height)`, with the page laid out
/// in a `width` by `height` viewport.
fn page_and_bar_boxes(page: &mut Page, ed: NodeId, bar: NodeId, width: f32, height: f32) -> (LayoutBox, LayoutBox) {
    let _ = page.dom.layout(width, height, 1.0);
    let list = page.dom.display_list().expect("laid out");
    let e = list.get(ed).expect("the page draws its background").rect;
    let b = list.get(bar).expect("the status bar draws its line").rect;
    ((e.x, e.y, e.width, e.height), (b.x, b.y, b.width, b.height))
}

// #301, #320: the page is the viewport, so it follows the window when it grows and when it
// shrinks. The window's sizes are those of #320 (1280x820 opened, 1500x900 grown, 1000x620
// shrunk); at each one the page grid is exactly the viewport and the status bar ends at its
// bottom edge and spans its width. No renderer is attached: this is the page's own layout, given
// the viewport the HTML runtime takes from the window's content box.
#[test]
fn fr_l31_37_the_page_follows_the_viewport_when_it_grows_and_when_it_shrinks() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_styled();
    page.click_row();
    page.deliver(opened(3));
    let ed = page.find("class", "ed").expect("the page grid (.ed) with the tree and the bottom window open");
    let bar = page.find("aria-label", "상태 표시줄").expect("the status bar");
    let close = |a: f32, b: f32| (a - b).abs() < 0.5;
    for (width, height) in [(1280.0_f32, 820.0_f32), (1500.0, 900.0), (1000.0, 620.0), (1280.0, 820.0)] {
        let (e, b) = page_and_bar_boxes(&mut page, ed, bar, width, height);
        assert!(close(e.0, 0.0) && close(e.1, 0.0), "at {width}x{height} the page starts at {},{}", e.0, e.1);
        assert!(close(e.2, width), "at {width}x{height} the page is {} wide", e.2);
        assert!(close(e.3, height), "at {width}x{height} the page is {} high", e.3);
        assert!(close(b.1 + b.3, height), "at {width}x{height} the status bar ends at {}", b.1 + b.3);
        assert!(close(b.0, 0.0) && close(b.2, width), "at {width}x{height} the status bar spans {} from {}", b.2, b.0);
    }
}

// #1501: at 390 the traffic lights and the run configuration left the project name less room than
// its text, which was drawn over the run menu, and the theme button fell out of the window.
#[test]
fn fr_l31_37_the_top_bar_draws_no_part_over_another_at_any_width() {
    use compose_rust::protocol::HostEvent;
    use compose_rust::{EventPayload, WindowHeightClass, WindowSizeClass};
    let _guard = crate::app::services::test_guard();
    for (width, leading) in [(390.0_f32, 0.0_f32), (390.0, 78.0), (560.0, 78.0), (600.0, 78.0), (768.0, 78.0), (900.0, 78.0), (1024.0, 78.0), (1440.0, 78.0)] {
        // A toolkit Host resets the window's measurement when it is made, so it comes first.
        let mut toolkit = compose_rust::Host::new(|| Box::new(compose_rust::Recomposer::new(toolkit_probe)));
        toolkit.rebuild().expect("rebuild");
        let mut page = Page::open_styled();
        toolkit
            .dispatch(HostEvent::new(0, 0, EventPayload::WindowSizeChanged {
                    width_dp: width,
                    height_dp: 844.0,
                    class: WindowSizeClass::from_width_dp(width),
                    height_class: WindowHeightClass::from_height_dp(844.0),
                    safe_area_top: 28.0,
                    safe_area_leading: leading,
                    safe_area_trailing: 0.0,
                    safe_area_bottom: 0.0,
                }))
            .expect("dispatch");
        page.dom.virtual_dom_mut().process_events();
        page.dom.render();
        let _ = page.dom.layout(width, 844.0, 1.0);
        let list = page.dom.display_list().expect("laid out");
        let span = |id: NodeId| list.get(id).map(|e| (e.rect.x, e.rect.x + e.rect.width)).filter(|(a, b)| b > a);
        let top = page.find("class", "ed-top").expect("the top bar");
        let inside = |id: NodeId| std::iter::successors(Some(id), |&n| page.parent(n)).any(|n| n == top);
        let is_button = |id: NodeId| page.dom.document().get_node(id).and_then(|n| n.element_data()).is_some_and(|e| &*e.name.local == "button");
        let mut parts: Vec<(f32, f32, String)> = page
            .all_where(|id| inside(id) && is_button(id))
            .into_iter()
            .filter_map(|id| span(id).map(|(a, b)| (a, b, page.attr(id, "aria-label").unwrap_or_default())))
            .collect();
        parts.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert!(parts.iter().any(|p| p.2.starts_with("테마")), "at {width} the theme button is shown: {parts:?}");
        assert!(parts[0].0 >= leading, "at {width} the bar clears the window controls: {parts:?}");
        for pair in parts.windows(2) {
            assert!(pair[0].1 <= pair[1].0 + 0.5, "at {width} (controls {leading}) two parts overlap: {parts:?}");
        }
        assert!(parts.last().is_some_and(|p| p.1 <= width), "at {width} a part leaves the window: {parts:?}");

        // The find pill holds its shortcut: a crowded bar shortens the names, not the pill.
        let hint = page.all_where(|id| page.has_class(id, "ed-sc") && page.parent(id).is_some_and(|p| page.has_class(p, "ed-find")));
        assert_eq!(hint.len(), 1, "the find pill has one shortcut");
        if let Some((a, b)) = span(hint[0]) {
            let (from, to) = page.parent(hint[0]).and_then(span).expect("a shown shortcut's pill is shown");
            assert!(from <= a && b <= to, "at {width} the shortcut {a}..{b} leaves the find pill {from}..{to}");
        }

        // A name is cut inside its button, never drawn past it.
        let labels = page.all_where(|id| page.has_class(id, "ellipsis") && inside(id) && page.parent(id).is_some_and(is_button));
        assert!(labels.len() >= 2, "the project and the branch names can be cut");
        for label in labels {
            let Some((a, b)) = span(label) else { continue };
            let (from, to) = page.parent(label).and_then(span).expect("a shown label's button is shown");
            assert!(from <= a && b <= to + 0.5, "at {width} a label {a}..{b} leaves its button {from}..{to}");
        }
        compose_rust::window::reset_window_size();
    }
}

impl Page {
    /// The border boxes (x, y, width, height) of `nodes` with the page laid out at 1440x900.
    fn boxes(&mut self, nodes: &[(&str, NodeId)]) -> Vec<(f32, f32, f32, f32)> {
        let _ = self.dom.layout(1440.0, 900.0, 1.0);
        let list = self.dom.display_list().expect("laid out");
        nodes
            .iter()
            .map(|(what, id)| {
                let r = list.get(*id).unwrap_or_else(|| panic!("{what} has no box")).rect;
                (r.x, r.y, r.width, r.height)
            })
            .collect()
    }

    fn parent(&self, node: NodeId) -> Option<NodeId> {
        self.dom.document().get_node(node).and_then(|n| n.parent)
    }

    fn has_class(&self, node: NodeId, class: &str) -> bool {
        self.attr(node, "class").is_some_and(|c| c.split_whitespace().any(|c| c == class))
    }
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.75
}

// FR-L31.29 (#895, design review E4): quick open hangs under the find pill, ending at the pill's
// right edge, and its query row is a row of the popover, not a second framed field.
#[test]
fn fr_l31_29_quick_open_hangs_under_the_find_pill_in_one_frame() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_styled();
    let pill = page.find("class", "ed-find").expect("the find pill");
    page.dom.click_node(pill);
    page.dom.render();
    let list = page
        .find_where("the quick open list", |id| page.attr(id, "role").as_deref() == Some("dialog"))
        .expect("the find pill opens quick open");
    // `find` panics on two matches, so this also says the popover holds no framed `.ed-find` field.
    let pill = page.find("class", "ed-find").expect("the find pill, the only framed field");
    let query = page.find("class", "ed-palq").expect("the query row");
    assert_eq!(page.parent(query), Some(list), "the query row is a row of the popover");
    assert_eq!(page.parent(list), page.parent(pill), "the list is placed against the pill's box");
    let b = page.boxes(&[("the find pill", pill), ("the quick open list", list), ("the query row", query)]);
    let (pill, list, query) = (b[0], b[1], b[2]);
    assert!(near(pill.2, 300.0), "the pill keeps its 300px: {pill:?}");
    assert!(near(list.0 + list.2, pill.0 + pill.2), "the list ends at the pill's right edge: list {list:?}, pill {pill:?}");
    let gap = list.1 - (pill.1 + pill.3);
    assert!((0.0..=8.0).contains(&gap), "the list starts right under the pill: list {list:?}, pill {pill:?}");
    assert!(near(list.2, 560.0), "the list is 560px wide at 1440: {list:?}");
    assert!(near(query.2, list.2 - 2.0), "the query row spans the popover inside its border: query {query:?}, list {list:?}");
}

/// FR-L31.29 (#1548): the pieces of a name whose letters match the query are one item of the row,
/// so the name reads as one word.
#[test]
fn fr_l31_29_matched_letters_stay_in_the_name() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_styled();
    let files = [format!("{ROOT}/head.py")];
    super::shared().host.state.lock().unwrap().file_items = std::sync::Arc::new(crate::app::ui::palette::file_items(ROOT, &files));
    let pill = page.find("class", "ed-find").expect("the find pill");
    page.dom.click_node(pill);
    page.dom.render();
    let list = page.find_where("the quick open list", |id| page.attr(id, "role").as_deref() == Some("dialog")).expect("quick open");
    let field = page
        .all_where(|id| page.dom.document().get_node(id).and_then(|n| n.element_data()).is_some_and(|e| &*e.name.local == "input"))
        .into_iter()
        .find(|&id| page.inside(id, list))
        .expect("the query field");
    page.dom.input(field, "a.py");
    page.dom.render();
    let hits = page.all_where(|id| page.inside(id, list) && page.attr(id, "style").is_some_and(|s| s.contains("--fw-semibold")));
    assert!(hits.len() >= 2, "head.py matches a.py in two places: {}", page.text());
    for hit in hits {
        let name = page.parent(hit).expect("inside the name");
        assert!(page.has_class(name, "ed-palname"), "a matched piece is inside the name");
        assert_eq!(page.parent(name).and_then(|row| page.attr(row, "role")).as_deref(), Some("option"));
    }
}

/// FR-L31.25 (#1551): a session with a title and a last message takes the height of its lines in
/// the 에이전트 window, so the next session starts under it.
#[test]
fn fr_l31_25_a_session_row_is_as_high_as_its_lines() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_styled();
    let session = |id: &str| crate::app::ui::editor_agent::AgentSession {
        id: id.into(),
        title: "창 확인".into(),
        member: id.into(),
        role: "리뷰".into(),
        agent: "codex".into(),
        status: "완료".into(),
        status_badge: "ok".into(),
        preview: "마지막 메시지".into(),
        turns: vec![],
    };
    super::shared().agent.state.lock().unwrap().sessions = vec![session("one"), session("two")];
    let stripe = page
        .find_where("the 에이전트 stripe button", |id| {
            page.attr(id, "aria-pressed").is_some() && page.attr(id, "title").is_some_and(|t| t.starts_with("에이전트"))
        })
        .expect("the 에이전트 stripe button");
    page.dom.click_node(stripe);
    page.dom.render();
    let list = page.find("aria-label", "팀원 세션 목록").expect("the sessions");
    let rows = page.all_where(|id| page.has_class(id, "ed-prow") && page.parent(id) == Some(list));
    assert!(rows.len() >= 2, "{}", page.text());
    let row_boxes = page.boxes(&rows.iter().map(|&id| ("a session", id)).collect::<Vec<_>>());
    for pair in row_boxes.windows(2) {
        assert!(pair[1].1 >= pair[0].1 + pair[0].3 - 0.5, "rows overlap: {row_boxes:?}");
    }
    for row in &row_boxes {
        // Three lines and the row's own padding do not fit in the 30 px of a one-line row.
        assert!(row.3 > 45.0, "a row is as high as its lines: {row_boxes:?}");
    }
}

impl Page {
    /// Whether `node` is under `ancestor`.
    fn inside(&self, node: NodeId, ancestor: NodeId) -> bool {
        std::iter::successors(self.parent(node), |&id| self.parent(id)).any(|id| id == ancestor)
    }

    /// Every element in the page that `matches`, in document order.
    fn all_where(&self, matches: impl Fn(NodeId) -> bool) -> Vec<NodeId> {
        let mut found: Vec<NodeId> = self.connected().into_iter().filter(|&id| matches(id)).collect();
        found.sort();
        found
    }
}

fn file_change(path: &str, index: char, worktree: char) -> crate::core::api::GitFile {
    crate::core::api::GitFile { path: path.into(), old_path: None, index, worktree }
}

// FR-L31.32 (#895, design review E7): a row of the 커밋 window is as wide as the window, the status
// letter is a 20px badge at the row's right end, and the action icons keep their columns whether a
// row has one, two or three of them. The group's action sits over the rows' stage column.
#[test]
fn fr_l31_32_commit_rows_fill_the_window_and_their_columns_line_up() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_styled();
    page.show_changes(
        ROOT,
        "",
        vec![
            // Modified: open, discard, stage. Deleted: no open. Untracked: no discard.
            file_change("ember-units/ember-server/src/api/vcs.rs", '.', 'M'),
            file_change("ember-units/ember-server/src/legacy.rs", '.', 'D'),
            file_change("docs/GIT.md", '?', '?'),
        ],
    );
    let list = page.find("aria-label", "변경된 파일").expect("the list");
    let rows = page.all_where(|id| page.has_class(id, "ed-scm-row"));
    let badges = page.all_where(|id| page.has_class(id, "ed-scm-st"));
    let stages = page.all_where(|id| page.attr(id, "aria-label").is_some_and(|l| l.starts_with("스테이지: ")));
    let opens = page.all_where(|id| page.attr(id, "aria-label").is_some_and(|l| l.starts_with("파일 열기: ")));
    let discards = page.all_where(|id| page.attr(id, "aria-label").is_some_and(|l| l.starts_with("변경 사항 취소: ")));
    let all = page.find("aria-label", "모두 스테이지").expect("the group's action");
    assert_eq!((rows.len(), badges.len(), stages.len(), opens.len(), discards.len()), (3, 3, 3, 2, 2));

    let named = |what: &'static str, ids: &[NodeId]| -> Vec<(&'static str, NodeId)> { ids.iter().map(|&id| (what, id)).collect() };
    let list_box = page.boxes(&[("the list", list)])[0];
    let row_boxes = page.boxes(&named("a row", &rows));
    let badge_boxes = page.boxes(&named("a badge", &badges));
    let stage_boxes = page.boxes(&named("a stage button", &stages));
    let open_boxes = page.boxes(&named("an open button", &opens));
    let discard_boxes = page.boxes(&named("a discard button", &discards));
    let all_box = page.boxes(&[("the group's action", all)])[0];

    // `.ed-tree` pads its rows by `--sp2` (8px) on each side.
    for row in &row_boxes {
        assert!(near(row.0, list_box.0 + 8.0) && near(row.2, list_box.2 - 16.0), "a row fills the list: row {row:?}, list {list_box:?}");
    }
    let right = row_boxes[0].0 + row_boxes[0].2;
    for badge in &badge_boxes {
        assert!(near(badge.2, 20.0) && near(badge.3, 20.0), "a 20px badge: {badge:?}");
        assert!(near(badge.0 + badge.2, right - 8.0), "the badge ends 8px inside the row: badge {badge:?}, row right {right}");
    }
    for (what, column) in [("stage", &stage_boxes), ("open", &open_boxes), ("discard", &discard_boxes)] {
        assert!(column.iter().all(|b| near(b.0, column[0].0) && near(b.2, 20.0)), "the {what} icons share one column: {column:?}");
    }
    // From the right: badge, stage, discard, open.
    assert!(stage_boxes[0].0 < badge_boxes[0].0 && discard_boxes[0].0 < stage_boxes[0].0 && open_boxes[0].0 < discard_boxes[0].0);
    assert!(near(all_box.0, stage_boxes[0].0), "the group's action is over the stage column: {all_box:?}, {stage_boxes:?}");
}

// FR-L31.32: a badge's tone is the soft pair of the letter's colour, and each tone has its rule.
#[test]
fn fr_l31_32_status_badges_take_the_soft_pair_of_the_letters_colour() {
    use crate::app::ui::editor_scm::{letter_color, letter_tone};
    let css = include_str!("../../../assets/editor/page.css");
    for letter in ['M', 'A', 'D', 'R', 'C', 'T', 'U', '!'] {
        let tone = letter_tone(letter);
        if tone == "grey" {
            assert_eq!(letter_color(letter), "var(--muted)");
            assert!(css.contains(".ed-scm-st.grey{background:var(--c-grey-soft);color:var(--text-2)}"));
        } else {
            assert_eq!(letter_color(letter), format!("var(--c-{tone})"), "{letter}");
            assert!(css.contains(&format!(".ed-scm-st.{tone}{{background:var(--c-{tone}-soft);color:var(--c-{tone})}}")), "{letter}");
        }
    }
    // The amend check is the mockup's square (`vcs.css:68-69`), not a native control.
    assert!(css.contains(".ed-scm-cb{width:18px;height:18px;flex:none;border:1.5px solid var(--c-grey);border-radius:5px;"));
    assert!(css.contains(".ed-scm-cb.on{background:var(--ink);border-color:var(--ink)}"));
    let scm = include_str!("editor_scm.rs");
    assert!(scm.contains(r#"role: "checkbox", "aria-checked": "{st.amend}", "aria-label": "이전 커밋 수정","#));
    assert!(!scm.contains(r#"r#type: "checkbox""#));
}

// FR-L31.39: every letter takes the mockup's pair (`vcs.js:19` `VCS_ST`): M orange, A green,
// D red, R blue; untracked (U, git's `?`) joins A, C joins R, a conflict joins M.
#[test]
fn fr_l31_39_status_badges_follow_the_mockups_map() {
    use crate::app::ui::editor_scm::{letter_color, letter_tone};
    for (letter, tone) in [('M', "orange"), ('A', "green"), ('D', "red"), ('R', "blue"), ('C', "blue"), ('U', "green"), ('!', "orange")] {
        assert_eq!(letter_tone(letter), tone, "{letter}");
        assert_eq!(letter_color(letter), format!("var(--c-{tone})"), "{letter}");
    }
}

// FR-L31.33 (#895, design review E8): the commit button is the mockup's: at least 40px high across
// the window, 14/500 with the branch in mono, and its icon in the fill's text colour.
#[test]
fn fr_l31_33_the_commit_button_is_40_high_and_names_the_branch() {
    use crate::app::ui::editor_scm::commit_button_label;
    let status = |branch: &str| crate::core::api::GitStatus { branch: branch.into(), ..crate::core::api::GitStatus::default() };
    assert_eq!(commit_button_label(false, false, Some(&status("feat/git-api"))), (Some("feat/git-api".to_string()), "에 커밋"));
    assert_eq!(commit_button_label(false, false, Some(&status("(detached)"))), (None, "커밋"));
    assert_eq!(commit_button_label(false, false, None), (None, "커밋"));
    assert_eq!(commit_button_label(false, true, Some(&status("main"))), (None, "이전 커밋 수정"));
    assert_eq!(commit_button_label(true, true, Some(&status("main"))), (None, "작업하는 중…"));

    let css = include_str!("../../../assets/editor/page.css");
    assert!(css.contains("min-height:var(--h-btn);padding:8px 16px;background:var(--ink);color:var(--ink-text);font-size:var(--fs-md);font-weight:var(--fw-medium);"));
    assert!(css.contains(".ed-scm-commit b{font-family:var(--mono);font-size:var(--fs-sm);font-weight:var(--fw-medium)}"));
    assert!(include_str!("../../../assets/editor/style.css").contains("--h-btn:40px"));

    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_styled();
    page.show_changes(ROOT, "", vec![change("a.rs")]);
    let button = page
        .find_where("the commit button", |id| page.has_class(id, "ed-scm-commit"))
        .expect("the commit button");
    assert!(page.attr(button, "aria-label").is_some_and(|l| l.starts_with("커밋 (")));
    assert!(page.dom.document().get_node(button).is_some_and(|n| n.text_content() == "main에 커밋"), "the branch, then the words");
    let icon = page.dom.document().get_node(button).map(|n| n.children.clone()).unwrap_or_default().into_iter().find_map(|id| page.attr(id, "src"));
    assert!(icon.is_some_and(|src| src.starts_with("icon:commit-w")), "the icon is drawn in the fill's text colour");
    let message = page.find("aria-label", "커밋 메시지").expect("the message box");
    let b = page.boxes(&[("the commit button", button), ("the message box", message)]);
    assert!(near(b[0].3, 40.0), "40px high on one line: {:?}", b[0]);
    assert!(near(b[0].0, b[1].0) && near(b[0].2, b[1].2), "as wide as the message box: {b:?}");
}

impl Page {
    /// Clicks the bottom tool window's tab whose label starts with `label`.
    fn show_bottom_tab(&mut self, label: &str) {
        let tab = self
            .find_where(&format!("the bottom tab {label}"), |id| {
                self.attr(id, "role").as_deref() == Some("tab")
                    && self.dom.document().get_node(id).is_some_and(|n| n.text_content().starts_with(label))
                    && self.parent(id).is_some_and(|p| self.has_class(p, "ed-btabs"))
            })
            .unwrap_or_else(|| panic!("the bottom tab {label}"));
        self.dom.click_node(tab);
        self.dom.render();
    }

    /// The text of the one notice (`.ed-note`) in the bottom tool window.
    fn bottom_note(&self) -> String {
        let note = self
            .find_where("the bottom window's notice", |id| self.has_class(id, "ed-note"))
            .expect("a notice in the bottom window");
        assert!(!self.has_class(note, "ed-term"), "a notice is not terminal text");
        self.dom.document().get_node(note).map(|n| n.text_content()).unwrap_or_default()
    }
}

// FR-L31.34 (#895, design review E9): the notices of the bottom tool window are prose in the UI
// face (`.ed-note`), all four the same; the mono terminal body is for output only.
#[test]
fn fr_l31_34_tool_window_notices_are_prose_not_terminal_text() {
    let css = include_str!("../../../assets/editor/page.css");
    assert!(css.contains(".ed-note{flex:1;overflow:auto;min-height:0;padding:var(--sp3) var(--sp4);font:var(--fw-regular) var(--fs-sm)/var(--lh-sm) var(--font);color:var(--muted)}"));
    assert!(include_str!("../../../assets/editor/editor.css").contains(".ed-term{flex:1;overflow:auto;padding:var(--sp3) var(--sp4);font:var(--code-fs)/var(--code-lh) var(--mono);"));
    for (file, source) in [("editor_workbench.rs", include_str!("editor_workbench.rs")), ("editor_tasks.rs", include_str!("editor_tasks.rs"))] {
        assert!(!source.contains(r#"class: "ed-term", style: "color:var(--muted);""#), "{file}: a muted note in the terminal class");
        assert!(!source.contains(r#"class: "ed-term", style: "flex:1; color:var(--muted);""#), "{file}: a muted note in the terminal class");
        assert!(!source.contains("font-family:var(--font-mono)"), "{file}: a font token that does not exist");
    }

    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    // No server address in this window: the terminal says so.
    assert!(page.bottom_note().starts_with("터미널은 서버에 연결했을 때만"));
    page.show_bottom_tab("문제");
    assert_eq!(page.bottom_note(), "문제가 없습니다.");
    page.show_bottom_tab("출력");
    assert_eq!(page.bottom_note(), "출력이 없습니다.");
}

// FR-L31.35 (#895, design review E10): 출력's channels are 30px pills, the shown one filled, by the
// mockup's bottom-tab rule.
#[test]
fn fr_l31_35_output_channels_are_30px_pills() {
    let css = include_str!("../../../assets/editor/editor.css");
    assert!(css.contains(".ed-btabs button{height:30px;padding:0 10px;border:0;border-radius:var(--pill);background:none;"));
    assert!(css.contains(".ed-btabs button.on{background:var(--ink);color:var(--ink-text)}"));

    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_styled();
    page.show_bottom_tab("출력");
    let group = page.find("aria-label", "출력 채널").expect("the channel switch");
    assert!(page.has_class(group, "ed-btabs"), "the channels take the bottom tabs' rule");
    let channels = page.all_where(|id| page.parent(id) == Some(group) && page.attr(id, "aria-pressed").is_some());
    assert_eq!(channels.len(), 1, "워크벤치 alone until an extension opens a channel");
    let workbench = channels[0];
    assert_eq!(page.attr(workbench, "aria-pressed").as_deref(), Some("true"));
    assert!(page.has_class(workbench, "on") && !page.has_class(workbench, "ed-pj"));
    let _ = page.dom.layout(1440.0, 900.0, 1.0);
    let list = page.dom.display_list().expect("laid out");
    let entry = list.get(workbench).expect("the channel's box");
    assert!(near(entry.rect.height, 30.0), "30px high: {:?}", entry.rect);
    assert!(entry.background.is_some() && entry.radii.is_some(), "the shown channel is a filled pill");
}

// FR-L31.35 (#1569): the session hears which channel 출력 shows, once per change, and hears that it
// shows none when another tab is in front or the bottom window is closed.
#[test]
fn fr_l31_35_the_session_hears_which_channel_is_shown() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    let outputs = |page: &mut Page| page.sent().into_iter().filter(|c| c.starts_with("output ")).collect::<Vec<_>>();
    let channel = crate::editor::output::OutputChannel::new("log-1", "JSON");
    page.deliver(SessionUpdate::OutputChannels { channels: vec![channel], active_id: None });
    page.show_bottom_tab("출력");
    assert_eq!(outputs(&mut page), Vec::<String>::new(), "워크벤치 is Ember's own");

    let group = page.find("aria-label", "출력 채널").expect("the channel switch");
    let pill = page.all_where(|id| page.parent(id) == Some(group) && page.attr(id, "aria-pressed").as_deref() == Some("false"))[0];
    page.dom.click_node(pill);
    page.redraw();
    assert_eq!(outputs(&mut page), ["output log-1"]);
    page.redraw();
    assert_eq!(outputs(&mut page), Vec::<String>::new());

    page.show_bottom_tab("터미널");
    page.redraw();
    assert_eq!(outputs(&mut page), ["output none"]);
    page.show_bottom_tab("출력");
    page.redraw();
    assert_eq!(outputs(&mut page), ["output log-1"], "the chosen channel is back");
    assert_eq!(page.host().state.lock().unwrap().shown_output.as_deref(), Some("log-1"), "kept for the next connection");
}

// FR-L31.36 (#895, design review E11): with no tab open the editor panel has no tab strip (and no
// ⋯ button or divider), and the empty state starts at the panel's top; the strip is back with the
// first tab.
#[test]
fn fr_l31_36_the_editor_has_no_tab_strip_while_no_tab_is_open() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_styled();
    // A trusted folder, so no restricted-mode banner sits above the empty state.
    page.host().state.lock().unwrap().trust = crate::app::ui::workspace_trust::TrustState { trusted: true, prompt: false, banner_dismissed: false };
    page.redraw();
    assert!(page.find("aria-label", "열린 파일").is_none(), "no tab strip");
    assert!(page.find("title", "탭 메뉴").is_none(), "no ⋯ button");
    assert!(page.text().contains("열린 파일이 없습니다"));
    let main = page.find("aria-label", "편집기").expect("the editor panel");
    let empty = page.find("class", "ed-empty").expect("the empty state");
    let b = page.boxes(&[("the editor panel", main), ("the empty state", empty)]);
    // The panel has a 1px border; the empty state fills what is inside it.
    assert!(near(b[1].1, b[0].1 + 1.0), "the empty state starts at the panel's top: {b:?}");
    assert!(near(b[1].3, b[0].3 - 2.0), "and fills the panel: {b:?}");

    page.click_row();
    page.deliver(opened(1));
    let strip = page.find("aria-label", "열린 파일").expect("the tab strip, with a tab open");
    assert_eq!(page.attr(strip, "role").as_deref(), Some("tablist"));
    assert!(page.find("title", "탭 메뉴").is_some(), "the ⋯ button is back");
    assert!(page.current_tab_is(FILE));
}

#[compose_rust::runtime::Composable]
fn toolkit_probe() {
    { use ::compose_rust::ui::Text; Text!("probe".to_string()) };
}

// FR-L33.1 (#875): the window's safe area reaches the toolkit after the page's first render. The
// report renders the page again, so the top bar takes the traffic lights' inset, also while the
// workspace trust prompt is up and nothing else renders the page.
#[test]
fn fr_l33_1_the_safe_area_arriving_after_the_first_render_moves_the_top_bar() {
    use compose_rust::protocol::HostEvent;
    use compose_rust::{EventPayload, WindowHeightClass, WindowSizeClass};
    use crate::app::ui::safe_area::SafeArea;
    let _guard = crate::app::services::test_guard();
    // A toolkit Host resets the window's measurement when it is made, so it comes first.
    let mut toolkit = compose_rust::Host::new(|| Box::new(compose_rust::Recomposer::new(toolkit_probe)));
    toolkit.rebuild().expect("rebuild");
    let mut page = Page::open();
    page.host().state.lock().unwrap().trust = crate::app::ui::workspace_trust::TrustState { trusted: false, prompt: true, banner_dismissed: false };
    page.redraw();
    assert!(page.find("aria-label", crate::app::ui::workspace_trust::PROMPT_TITLE).is_some(), "the trust prompt is up");
    let top = page.find("class", "ed-top").expect("the top bar");
    let before = page.attr(top, "style").unwrap_or_default();
    assert_eq!(before, crate::app::ui::editor::editor_strip_padding(0.0, 0.0), "nothing reported yet");

    let lights = SafeArea { top: 28.0, leading: 78.0, trailing: 0.0 };
    toolkit
        .dispatch(HostEvent::new(0, 0, EventPayload::WindowSizeChanged {
                width_dp: 1440.0,
                height_dp: 900.0,
                class: WindowSizeClass::from_width_dp(1440.0),
                height_class: WindowHeightClass::from_height_dp(900.0),
                safe_area_top: lights.top,
                safe_area_leading: lights.leading,
                safe_area_trailing: lights.trailing,
                safe_area_bottom: 0.0,
            }))
        .expect("dispatch");
    // The report woke the page; nothing else asks it to render.
    page.dom.virtual_dom_mut().process_events();
    page.dom.render();
    let top = page.find("class", "ed-top").expect("the top bar");
    let after = page.attr(top, "style").unwrap_or_default();
    let expected = crate::app::ui::editor::editor_strip_padding(lights.leading, lights.trailing);
    assert_eq!(after, expected, "the top bar follows the reported safe area with the prompt up");
    assert!(page.find("aria-label", crate::app::ui::workspace_trust::PROMPT_TITLE).is_some(), "the prompt is still up");
    compose_rust::window::reset_window_size();
}

#[test]
fn fr_l33_1_a_zero_safe_area_in_full_screen_drops_the_top_bar_padding_and_it_comes_back() {
    // #409: macOS full screen hides the traffic lights and the renderer reports a zero safe area;
    // leaving it reports the footprint again. The editor's top bar follows each report.
    use compose_rust::protocol::HostEvent;
    use compose_rust::{EventPayload, WindowHeightClass, WindowSizeClass};
    use crate::app::ui::safe_area::SafeArea;
    let _guard = crate::app::services::test_guard();
    // A toolkit Host resets the window's measurement when it is made, so it comes first.
    let mut toolkit = compose_rust::Host::new(|| Box::new(compose_rust::Recomposer::new(toolkit_probe)));
    toolkit.rebuild().expect("rebuild");
    let mut page = Page::open();
    let mut report = |page: &mut Page, area: SafeArea| -> String {
        toolkit
            .dispatch(HostEvent::new(0, 0, EventPayload::WindowSizeChanged {
                    width_dp: 1440.0,
                    height_dp: 900.0,
                    class: WindowSizeClass::from_width_dp(1440.0),
                    height_class: WindowHeightClass::from_height_dp(900.0),
                    safe_area_top: area.top,
                    safe_area_leading: area.leading,
                    safe_area_trailing: area.trailing,
                    safe_area_bottom: 0.0,
                }))
            .expect("dispatch");
        page.dom.virtual_dom_mut().process_events();
        page.dom.render();
        let top = page.find("class", "ed-top").expect("the top bar");
        page.attr(top, "style").unwrap_or_default()
    };
    let lights = SafeArea { top: 28.0, leading: 78.0, trailing: 0.0 };
    let windowed = crate::app::ui::editor::editor_strip_padding(lights.leading, lights.trailing);
    assert!(!windowed.is_empty(), "the lights' footprint pads the top bar");
    assert_eq!(report(&mut page, lights), windowed, "windowed: the top bar clears the lights");
    // Full screen: a zero report alone, at the same size.
    assert_eq!(report(&mut page, SafeArea::default()), "", "full screen: no leading padding");
    // Back to a window.
    assert_eq!(report(&mut page, lights), windowed, "leaving full screen brings the padding back");
    compose_rust::window::reset_window_size();
}

fn compose_root() -> Element {
    super::view::root_with(app)
}

// #301: the editor window is a Compose root with the page in an `HtmlView`. The page mounts there
// with its own stylesheets and draws the project tree; the events of the code editor inside it reach
// the page through the root since dioxus-compose a64f3b92 (its fr34_3 island tests). The rendered
// window is a display check.
#[test]
fn fr_l31_the_editor_page_mounts_inside_a_compose_root() {
    let _guard = crate::app::services::test_guard();
    FOLDER.with(|f| *f.borrow_mut() = ROOT.to_string());
    let (host, _commands) = EditorHost::fake();
    {
        let mut state = host.state.lock().unwrap();
        state.connected = true;
        state.listings.insert(ROOT.to_string(), vec![("a.rs".to_string(), crate::editor_conn::remote_fs::file_type::FILE)]);
    }
    FAKE.with(|f| *f.borrow_mut() = Some(host));
    let mut root = dioxus_compose::Host::new(compose_root);
    let bytes = root.rebuild().expect("the Compose root with the editor page did not build");
    let batch = dioxus_compose::protocol::decode_batch(bytes).expect("decode");
    let sent: Vec<String> = batch.iter().map(|m| format!("{m:?}")).collect();
    assert!(sent.iter().any(|m| m.contains("\"a.rs\"")), "the project tree row a.rs is not in the root's first batch");
}

// SPEC FR-E3 (#32 phase A step 7): a hover update for the active document draws the hover card over
// the editor once the editor has said where the hovered word is; a hover for another place, or
// none, draws nothing.
#[test]
fn fr_e3_a_hover_draws_the_card_where_the_editor_says_the_word_is() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    page.click_row();
    page.deliver(opened(7));
    let word = crate::editor::WidgetRange::new(crate::editor::WidgetPos::new(0, 3), crate::editor::WidgetPos::new(0, 7));
    let popup = crate::editor::hover::HoverPopup {
        doc: uri().key(),
        generation: 7,
        pos: crate::editor::WidgetPos::new(0, 5),
        range: Some(word),
        diagnostics: Vec::new(),
        contents: vec![crate::editor::hover::MarkdownString { value: "fn main()".into(), is_trusted: false, support_theme_icons: false, support_html: false, raw: serde_json::Value::Null }],
        complete: true,
    };
    page.deliver(SessionUpdate::Hover(popup));
    assert!(page.find("data-ed", "hover-card").is_none(), "no card before the editor answers");
    super::set_hover_rect((7, 0, 9), Some(compose_rust::code::CodeRect::new(40.0, 60.0, 2.0, 18.0)));
    page.redraw();
    assert!(page.find("data-ed", "hover-card").is_none(), "an answer for another position draws nothing");
    super::set_hover_rect((7, 0, 3), Some(compose_rust::code::CodeRect::new(40.0, 60.0, 2.0, 18.0)));
    page.redraw();
    let card = page.find("data-ed", "hover-card").expect("the card is drawn");
    assert!(page.attr(card, "style").unwrap_or_default().contains("top:80px;"));
    assert!(page.text().contains("fn main()"));
    page.deliver(SessionUpdate::HoverHidden { uri: uri() });
    assert!(page.find("data-ed", "hover-card").is_none(), "the card goes with the hover");
    super::set_hover_rect((0, 0, 0), None);
}

impl Page {
    /// The page with `a.rs` and `b.rs` listed under the project folder.
    fn open_two_files() -> Page {
        let mut page = Page::open();
        page.host().state.lock().unwrap().listings.insert(
            ROOT.to_string(),
            vec![
                ("a.rs".to_string(), crate::editor_conn::remote_fs::file_type::FILE),
                ("b.rs".to_string(), crate::editor_conn::remote_fs::file_type::FILE),
            ],
        );
        page.redraw();
        page
    }

    fn tree_row(&self, name: &str) -> NodeId {
        self.find_where(&format!("the {name} tree row"), |id| {
            self.attr(id, "role").as_deref() == Some("treeitem") && self.attr(id, "aria-label").as_deref() == Some(name)
        })
        .unwrap_or_else(|| panic!("the {name} row in the project tree"))
    }

    fn tab_of(&self, path: &str) -> NodeId {
        self.find_where(&format!("the tab of {path}"), |id| {
            self.attr(id, "role").as_deref() == Some("tab") && self.attr(id, "title").as_deref() == Some(path)
        })
        .unwrap_or_else(|| panic!("the tab of {path}"))
    }

    fn press(&mut self, node: Option<NodeId>, key: Key, code: Code) {
        let input = dioxus_compose::html::KeyInput::new(key, code, Modifiers::empty());
        self.dom.key_down_input(node, &input);
        self.dom.render();
    }
}

// FR-L31.5 (#302): Down from a.rs, then Enter, opens b.rs, the row the arrow key selected, and never
// a.rs, the row that had focus before it.
#[test]
fn fr_l31_tree_enter_opens_the_row_the_arrow_keys_selected() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_two_files();
    page.click_row();
    page.sent();

    let a = page.tree_row("a.rs");
    page.press(Some(a), Key::ArrowDown, Code::ArrowDown);
    assert_eq!(page.attr(page.tree_row("b.rs"), "aria-selected").as_deref(), Some("true"));
    page.sent();

    // The key goes to whichever row holds focus, as the window delivers it.
    page.press(None, Key::Enter, Code::Enter);
    let sent = page.sent();
    assert!(sent.contains(&format!("open {ROOT}/b.rs")), "{sent:?}");
    assert!(!sent.contains(&format!("open {ROOT}/a.rs")), "{sent:?}");
}

// FR-L31.5 (#302): an arrow key moves keyboard focus to the row it selected, as Code-OSS does, so
// the row with `tabindex="0"`, the selected row and the focused row are one.
#[test]
fn fr_l31_tree_focus_follows_the_arrow_selection() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_two_files();
    page.click_row();

    let a = page.tree_row("a.rs");
    page.press(Some(a), Key::ArrowDown, Code::ArrowDown);
    assert_eq!(page.dom.focused(), Some(page.tree_row("b.rs")), "Down moves focus to b.rs");
    assert_eq!(page.attr(page.tree_row("b.rs"), "tabindex").as_deref(), Some("0"));

    let b = page.tree_row("b.rs");
    page.press(Some(b), Key::ArrowUp, Code::ArrowUp);
    assert_eq!(page.dom.focused(), Some(page.tree_row("a.rs")), "Up moves focus back to a.rs");
}

// FR-L31.5 (#302): the arrow keys in the tab strip move focus to the tab they activated, as they do
// in the tree.
#[test]
fn fr_l31_tabs_arrow_keys_move_focus_with_the_selection() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_two_files();
    {
        use dioxus_compose::html::prelude::dioxus_signals::WritableExt;
        let mut tabs = super::shared().tabs;
        let mut tabs = tabs.write();
        tabs.open(&format!("{ROOT}/a.rs"));
        tabs.open(&format!("{ROOT}/b.rs"));
        tabs.activate(&format!("{ROOT}/a.rs"));
    }
    page.redraw();

    let a = page.tab_of(&format!("{ROOT}/a.rs"));
    page.press(Some(a), Key::ArrowRight, Code::ArrowRight);
    assert!(page.current_tab_is(&format!("{ROOT}/b.rs")));
    assert_eq!(page.dom.focused(), Some(page.tab_of(&format!("{ROOT}/b.rs"))), "Right moves focus to b.rs");

    let b = page.tab_of(&format!("{ROOT}/b.rs"));
    page.press(Some(b), Key::ArrowLeft, Code::ArrowLeft);
    assert_eq!(page.dom.focused(), Some(page.tab_of(&format!("{ROOT}/a.rs"))), "Left moves focus back to a.rs");
}

// FR-L31.7 (#302): the tab width is a button with a name, as the line ending, the encoding and the
// language are; it opens the indentation pick.
#[test]
fn fr_l31_status_tab_width_is_a_button_with_a_name() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    page.click_row();
    page.deliver(opened(1));

    let item = page.find("aria-label", "들여쓰기 선택: 4칸").expect("the tab width item is named");
    let tag = page.dom.document().get_node(item).and_then(|n| n.element_data().map(|e| e.name.local.to_string()));
    assert_eq!(tag.as_deref(), Some("button"), "the tab width is a button, not static text");
    assert_eq!(page.attr(item, "title").as_deref(), Some("들여쓰기 선택"));

    page.click("aria-label", "들여쓰기 선택: 4칸");
    assert!(page.find("aria-label", "들여쓰기 작업 검색").is_some(), "the indentation pick is open");
    assert!(page.find("aria-label", "설정 검색").is_none(), "the settings view is not");
}

impl Page {
    /// The titles of the rows of the open pick, in order.
    fn pick_rows(&self) -> Vec<String> {
        // Document order: node ids follow creation order, and a row the list drew again has a new id.
        let doc = self.dom.document();
        let mut rows = Vec::new();
        let mut stack = vec![doc.root_element().id];
        while let Some(id) = stack.pop() {
            if self.attr(id, "role").as_deref() == Some("option") {
                rows.push(doc.get_node(id).map(|n| n.text_content()).unwrap_or_default());
            }
            if let Some(node) = doc.get_node(id) {
                stack.extend(node.children.iter().rev());
            }
        }
        rows
    }

    /// Clicks the row of the open pick whose text is `text`.
    fn click_pick_row(&mut self, text: &str) {
        let row = self
            .find_where(&format!("the pick row {text:?}"), |id| {
                self.attr(id, "role").as_deref() == Some("option")
                    && self.dom.document().get_node(id).is_some_and(|n| n.text_content() == text)
            })
            .unwrap_or_else(|| panic!("no pick row {text:?} in {:?}", self.pick_rows()));
        self.dom.click_node(row);
        self.dom.render();
    }

    /// The indentation commands sent since the last call (closing a pick also cancels the file index).
    fn sent_indentation(&mut self) -> Vec<String> {
        self.sent().into_iter().filter(|c| c.starts_with("set indentation ")).collect()
    }

    /// A page with `a.rs` open and the indentation pick showing.
    fn open_indentation_pick() -> Page {
        let mut page = Page::open();
        page.click_row();
        page.deliver(opened(1));
        let _ = page.sent();
        page.click("aria-label", "들여쓰기 선택: 4칸");
        page
    }
}

// FR-L31.7 (#302): the status bar's indentation item opens Code-OSS's "Select Indentation" pick: the
// rows of `showIndentationPicker` in its order, as Code-OSS's Korean pack words them.
#[test]
fn fr_l31_status_indentation_opens_the_select_indentation_pick() {
    let _guard = crate::app::services::test_guard();
    let page = Page::open_indentation_pick();
    assert_eq!(
        page.pick_rows(),
        [
            "공백을 사용한 들여쓰기",
            "탭을 사용한 들여쓰기",
            "탭 표시 크기 변경",
            "콘텐츠에서 들여쓰기 감지",
            "들여쓰기를 공백으로 변환",
            "들여쓰기를 탭으로 변환",
            "후행 공백 자르기",
        ]
    );
}

// FR-L31.7 (#302): spaces, then a size: the list of sizes marks the current one, the choice goes to
// the session as that document's options, and the setting is not touched.
#[test]
fn fr_l31_indent_using_spaces_then_size_sets_the_document_options() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_indentation_pick();
    page.click_pick_row("공백을 사용한 들여쓰기");
    assert!(page.find("aria-label", "탭 크기 검색").is_some(), "the size list is open");
    let rows = page.pick_rows();
    assert_eq!(rows.len(), 8);
    assert_eq!(rows[3], "4구성된 탭 크기", "the settings' size is marked");
    assert_eq!(rows[1], "2");
    page.click_pick_row("2");
    let sent = page.sent_indentation();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].starts_with("set indentation ") && sent[0].ends_with("IndentUsing { insert_spaces: true, size: 2 }"), "{sent:?}");

    // The session answers with the document's options: the item shows them.
    page.deliver(SessionUpdate::Indentation { uri: uri(), indentation: crate::editor::Indentation::new(2, true) });
    assert!(page.find("aria-label", "들여쓰기 선택: 2칸").is_some());
    page.deliver(SessionUpdate::Indentation { uri: uri(), indentation: crate::editor::Indentation::new(4, false) });
    assert!(page.find("aria-label", "들여쓰기 선택: 탭 크기: 4").is_some());
    // The user setting is what it was: the document's choice is not a setting.
    assert_eq!(page.host().state.lock().unwrap().settings.editor(None).tab_size, 4);
}

#[test]
fn fr_l31_change_tab_display_size_keeps_insert_spaces() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_indentation_pick();
    page.click_pick_row("탭 표시 크기 변경");
    page.click_pick_row("8");
    let sent = page.sent_indentation();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].ends_with("DisplaySize(8)"), "only the tab's width changes: {sent:?}");
    page.deliver(SessionUpdate::Indentation {
        uri: uri(),
        indentation: crate::editor::Indentation { tab_size: 8, indent_size: 4, insert_spaces: true },
    });
    assert!(page.find("aria-label", "들여쓰기 선택: 4칸 (탭 크기: 8)").is_some());
}

#[test]
fn fr_l31_detect_and_convert_indentation_go_to_the_session() {
    let _guard = crate::app::services::test_guard();
    sends_indentation_action("콘텐츠에서 들여쓰기 감지", "Detect");
}

#[test]
fn fr_l31_convert_indentation_to_spaces_goes_to_the_session() {
    let _guard = crate::app::services::test_guard();
    sends_indentation_action("들여쓰기를 공백으로 변환", "Convert { to_spaces: true }");
}

#[test]
fn fr_l31_convert_indentation_to_tabs_goes_to_the_session() {
    let _guard = crate::app::services::test_guard();
    sends_indentation_action("들여쓰기를 탭으로 변환", "Convert { to_spaces: false }");
}

#[test]
fn fr_l31_trim_trailing_whitespace_goes_to_the_session() {
    let _guard = crate::app::services::test_guard();
    sends_indentation_action("후행 공백 자르기", "TrimTrailingWhitespace");
}

/// One page per test: the page's UI signals live in the first page's scope, so a second page in the
/// same test reads dropped signals.
fn sends_indentation_action(row: &str, ends_with: &str) {
    let mut page = Page::open_indentation_pick();
    page.click_pick_row(row);
    let sent = page.sent_indentation();
    assert_eq!(sent.len(), 1, "{row}: {sent:?}");
    assert!(sent[0].ends_with(ends_with), "{row}: {sent:?}");
}

#[test]
fn fr_e3_hover_renders_markdown_instead_of_raw_syntax() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    page.click_row();
    page.deliver(opened(7));
    let word = crate::editor::WidgetRange::new(crate::editor::WidgetPos::new(0, 3), crate::editor::WidgetPos::new(0, 7));
    let markdown = "## Heading\n\nUse **bold**, *italic*, `inline_code()`, and [docs](https://example.com).\n\n- first item\n- second item\n\n```rust\nlet x = 1;\n```";
    let popup = crate::editor::hover::HoverPopup {
        doc: uri().key(),
        generation: 7,
        pos: crate::editor::WidgetPos::new(0, 5),
        range: Some(word),
        diagnostics: Vec::new(),
        contents: vec![crate::editor::hover::MarkdownString {
            value: markdown.into(),
            is_trusted: false,
            support_theme_icons: false,
            support_html: false,
            raw: serde_json::Value::Null,
        }],
        complete: true,
    };
    page.deliver(SessionUpdate::Hover(popup));
    super::set_hover_rect((7, 0, 3), Some(compose_rust::code::CodeRect::new(40.0, 60.0, 2.0, 18.0)));
    page.redraw();
    let card = page.find("data-ed", "hover-card").expect("the hover card is drawn");
    let card_text = page.dom.document().get_node(card).expect("card node").text_content();
    assert!(!card_text.contains("**bold**"), "raw bold markers must not appear: {card_text}");
    assert!(!card_text.contains("`inline_code()`"), "raw backticks must not appear: {card_text}");
    assert!(!card_text.contains("```rust"), "raw fence markers must not appear: {card_text}");
    assert!(!card_text.contains("## Heading"), "raw heading markers must not appear: {card_text}");
    assert!(card_text.contains("Heading"), "heading text present: {card_text}");
    assert!(card_text.contains("bold"), "bold text present: {card_text}");
    assert!(card_text.contains("italic"), "italic text present: {card_text}");
    assert!(card_text.contains("inline_code()"), "inline code text present: {card_text}");
    assert!(card_text.contains("let x = 1;"), "fenced code text present: {card_text}");
    assert!(card_text.contains("first item"), "list item text present: {card_text}");
    assert!(card_text.contains("docs"), "link text present: {card_text}");
    super::set_hover_rect((0, 0, 0), None);
}

/// FR-E3, #1647: nothing in the card runs past its right edge. A long line of code wraps, as in
/// Code-OSS, and so does a single word with no place to break.
#[test]
fn fr_e3_a_long_line_wraps_inside_the_hover_card() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_styled();
    page.click_row();
    page.deliver(opened(7));
    let word = "W".repeat(200);
    let signature = format!("fn open({})", ["a_rather_long_parameter: Option<String>"; 8].join(", "));
    let value = format!("```short\nfn f()\n```\n\n```long\n{signature}\n```\n\n```word\n{word}\n```\n\n{word}\n\n- {word}");
    page.deliver(SessionUpdate::Hover(crate::editor::hover::HoverPopup {
        doc: uri().key(),
        generation: 7,
        pos: crate::editor::WidgetPos::new(0, 5),
        range: Some(crate::editor::WidgetRange::new(crate::editor::WidgetPos::new(0, 3), crate::editor::WidgetPos::new(0, 7))),
        diagnostics: vec![crate::editor::diagnostics::HoverDiagnostic {
            owner: "test".into(),
            severity: crate::editor::widget::Severity::Error,
            message: word.clone(),
            source: None,
            code: None,
        }],
        contents: vec![crate::editor::hover::MarkdownString { value, is_trusted: false, support_theme_icons: false, support_html: false, raw: serde_json::Value::Null }],
        complete: true,
    }));
    super::set_hover_rect((7, 0, 3), Some(compose_rust::code::CodeRect::new(40.0, 60.0, 2.0, 18.0)));
    page.redraw();
    let card = page.find("data-ed", "hover-card").expect("the card");
    let code = |page: &Page, lang: &str| page.find("data-lang", lang).unwrap_or_else(|| panic!("the {lang} block"));
    let (short, long, one_word) = (code(&page, "short"), code(&page, "long"), code(&page, "word"));
    // The blocks that hold the word alone: the diagnostic, the paragraph and the list's text.
    let doc = page.dom.document();
    let mut of_word: Vec<NodeId> = Vec::new();
    let mut open = vec![card];
    while let Some(id) = open.pop() {
        let node = doc.get_node(id).expect("node");
        // A bare `div` only wraps the block that is looked for.
        let wrapper = node.element_data().is_some_and(|e| &*e.name.local == "div") && page.attr(id, "style").is_none();
        if id != one_word && !wrapper && node.element_data().is_some() && node.text_content() == word {
            of_word.push(id);
        } else {
            open.extend(node.children.iter().copied());
        }
    }
    assert_eq!(of_word.len(), 3, "the diagnostic, the paragraph and the list item's text");
    let mut nodes = vec![("card", card), ("short", short), ("long", long), ("word", one_word)];
    nodes.extend(of_word.iter().map(|id| ("text", *id)));
    let boxes = page.boxes(&nodes);
    let (card, line) = (boxes[0], boxes[1].3);
    assert!(card.2 <= 480.0 && line > 0.0, "{boxes:?}");
    for (i, (name, _)) in nodes.iter().enumerate().skip(2) {
        let (x, _, width, height) = boxes[i];
        assert!(x + width <= card.0 + card.2 + 0.5, "{name} {i} runs past the card: {boxes:?}");
        assert!(height > line * 1.5, "{name} {i} stays on one line: {boxes:?}");
    }
    super::set_hover_rect((0, 0, 0), None);
}

#[test]
fn fr_e3_hover_positioning_uses_window_height() {
    use compose_rust::protocol::HostEvent;
    use compose_rust::{EventPayload, WindowHeightClass, WindowSizeClass};
    let _guard = crate::app::services::test_guard();
    let mut toolkit = compose_rust::Host::new(|| Box::new(compose_rust::Recomposer::new(toolkit_probe)));
    toolkit.rebuild().expect("rebuild");
    let mut page = Page::open();
    page.click_row();
    page.deliver(opened(7));
    let word = crate::editor::WidgetRange::new(crate::editor::WidgetPos::new(0, 3), crate::editor::WidgetPos::new(0, 7));
    let popup = crate::editor::hover::HoverPopup {
        doc: uri().key(),
        generation: 7,
        pos: crate::editor::WidgetPos::new(0, 5),
        range: Some(word),
        diagnostics: Vec::new(),
        contents: vec![crate::editor::hover::MarkdownString {
            value: "fn main()".into(),
            is_trusted: false,
            support_theme_icons: false,
            support_html: false,
            raw: serde_json::Value::Null,
        }],
        complete: true,
    };
    page.deliver(SessionUpdate::Hover(popup));

    // Short window (400px tall): rect.y = 300.0 has only 80px below vs 298px above, so it must flip above.
    toolkit
        .dispatch(HostEvent::new(0, 0, EventPayload::WindowSizeChanged {
            width_dp: 800.0,
            height_dp: 400.0,
            class: WindowSizeClass::from_width_dp(800.0),
            height_class: WindowHeightClass::from_height_dp(400.0),
            safe_area_top: 0.0,
            safe_area_leading: 0.0,
            safe_area_trailing: 0.0,
            safe_area_bottom: 0.0,
        }))
        .expect("dispatch 400");
    super::set_hover_rect((7, 0, 3), Some(compose_rust::code::CodeRect::new(40.0, 300.0, 2.0, 18.0)));
    page.redraw();
    let card = page.find("data-ed", "hover-card").expect("hover card in 400px window");
    let short_style = page.attr(card, "style").unwrap_or_default();
    assert!(short_style.contains("bottom:calc(100vh - 298px);"), "short window must flip above: {short_style}");

    // Tall window (1200px tall): rect.y = 380.0 has 800px below, so it must stay below.
    toolkit
        .dispatch(HostEvent::new(0, 0, EventPayload::WindowSizeChanged {
            width_dp: 1200.0,
            height_dp: 1200.0,
            class: WindowSizeClass::from_width_dp(1200.0),
            height_class: WindowHeightClass::from_height_dp(1200.0),
            safe_area_top: 0.0,
            safe_area_leading: 0.0,
            safe_area_trailing: 0.0,
            safe_area_bottom: 0.0,
        }))
        .expect("dispatch 1200");
    super::set_hover_rect((7, 0, 3), Some(compose_rust::code::CodeRect::new(40.0, 380.0, 2.0, 18.0)));
    page.redraw();
    let card = page.find("data-ed", "hover-card").expect("hover card in 1200px window");
    let tall_style = page.attr(card, "style").unwrap_or_default();
    assert!(tall_style.contains("top:400px;"), "tall window must stay below: {tall_style}");

    super::set_hover_rect((0, 0, 0), None);
    compose_rust::window::reset_window_size();
}

#[test]
fn double_click_pins_preview_tab_from_tree_and_tab_strip() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_styled();
    page.host().state.lock().unwrap().listings.insert(
        ROOT.to_string(),
        vec![
            ("a.rs".to_string(), crate::editor_conn::remote_fs::file_type::FILE),
            ("b.rs".to_string(), crate::editor_conn::remote_fs::file_type::FILE),
            ("c.rs".to_string(), crate::editor_conn::remote_fs::file_type::FILE),
            ("d.rs".to_string(), crate::editor_conn::remote_fs::file_type::FILE),
        ],
    );
    page.redraw();
    let _ = page.dom.layout(1280.0, 820.0, 1.0);

    let row_of = |p: &Page, name: &str| {
        p.find_where(&format!("tree row {name}"), |id| {
            p.attr(id, "role").as_deref() == Some("treeitem") && p.attr(id, "aria-label").as_deref() == Some(name)
        })
        .unwrap_or_else(|| panic!("missing tree row {name}"))
    };
    let tab_of = |p: &Page, path: &str| {
        p.find_where(&format!("tab {path}"), |id| {
            p.attr(id, "role").as_deref() == Some("tab") && p.attr(id, "title").as_deref() == Some(path)
        })
    };

    // Single-click opens a.rs as a preview tab.
    let row_a = row_of(&page, "a.rs");
    page.dom.click_node(row_a);
    page.dom.render();
    let _ = page.dom.layout(1280.0, 820.0, 1.0);
    assert!(super::shared().tabs.read().is_preview("/w/a.rs"));

    // Double-click on the tree row keeps a.rs permanent.
    let row_a = row_of(&page, "a.rs");
    page.dom.pointer_event(row_a, &PointerInput::press(10.0, 10.0, 1, 2));
    page.dom.pointer_event(row_a, &PointerInput::release(10.0, 10.0, 1, 2));
    page.dom.render();
    let _ = page.dom.layout(1280.0, 820.0, 1.0);
    assert!(!super::shared().tabs.read().is_preview("/w/a.rs"), "tree double-click keeps a.rs permanent");

    // Single-click b.rs opens b.rs as preview without replacing a.rs.
    let row_b = row_of(&page, "b.rs");
    page.dom.click_node(row_b);
    page.dom.render();
    let _ = page.dom.layout(1280.0, 820.0, 1.0);
    assert!(tab_of(&page, "/w/a.rs").is_some(), "a.rs stays open");
    assert!(super::shared().tabs.read().is_preview("/w/b.rs"), "b.rs opens as preview");

    // Double-click on the b.rs tab in the tab strip keeps b.rs permanent.
    let tab_b = tab_of(&page, "/w/b.rs").expect("b.rs tab");
    page.dom.pointer_event(tab_b, &PointerInput::press(10.0, 10.0, 1, 2));
    page.dom.pointer_event(tab_b, &PointerInput::release(10.0, 10.0, 1, 2));
    page.dom.render();
    let _ = page.dom.layout(1280.0, 820.0, 1.0);
    assert!(!super::shared().tabs.read().is_preview("/w/b.rs"), "tab double-click keeps b.rs permanent");

    // Single-click c.rs opens c.rs as preview alongside both permanent tabs.
    let row_c = row_of(&page, "c.rs");
    page.dom.click_node(row_c);
    page.dom.render();
    let _ = page.dom.layout(1280.0, 820.0, 1.0);
    assert!(tab_of(&page, "/w/a.rs").is_some());
    assert!(tab_of(&page, "/w/b.rs").is_some());
    assert!(tab_of(&page, "/w/c.rs").is_some());

    // Double-clicking an unopened tree row directly (before onclick) opens it as permanent.
    let row_d = row_of(&page, "d.rs");
    page.dom.pointer_event(row_d, &PointerInput::press(10.0, 10.0, 1, 2));
    page.dom.pointer_event(row_d, &PointerInput::release(10.0, 10.0, 1, 2));
    page.dom.render();
    assert!(!super::shared().tabs.read().is_preview("/w/d.rs"), "direct double-click opens d.rs permanent");
    assert!(tab_of(&page, "/w/d.rs").is_some());
}

#[test]
fn ctrl_tab_and_ctrl_shift_tab_switch_open_tabs() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    page.host().state.lock().unwrap().listings.insert(
        ROOT.to_string(),
        vec![
            ("a.rs".to_string(), crate::editor_conn::remote_fs::file_type::FILE),
            ("b.rs".to_string(), crate::editor_conn::remote_fs::file_type::FILE),
            ("c.rs".to_string(), crate::editor_conn::remote_fs::file_type::FILE),
        ],
    );
    super::page::open_tab_file(&super::shared(), "/w/a.rs");
    super::page::open_tab_file(&super::shared(), "/w/b.rs");
    super::page::open_tab_file(&super::shared(), "/w/c.rs");
    page.redraw();
    let _ = page.sent();
    assert!(page.current_tab_is("/w/c.rs"));

    let root = page.find("class", "ed").expect("workbench root");
    page.dom.key_down(root, Key::Tab, Code::Tab, Modifiers::CONTROL);
    page.dom.render();
    assert!(page.current_tab_is("/w/a.rs"), "Ctrl+Tab wraps from last tab to first");
    assert!(page.sent().iter().any(|c| c == "focus /w/a.rs"));

    let root = page.find("class", "ed").expect("workbench root");
    page.dom.key_down(root, Key::Tab, Code::Tab, Modifiers::CONTROL);
    page.dom.render();
    assert!(page.current_tab_is("/w/b.rs"), "Ctrl+Tab advances to second tab");
    assert!(page.sent().iter().any(|c| c == "focus /w/b.rs"));

    let root = page.find("class", "ed").expect("workbench root");
    page.dom.key_down(root, Key::Tab, Code::Tab, Modifiers::CONTROL | Modifiers::SHIFT);
    page.dom.render();
    assert!(page.current_tab_is("/w/a.rs"), "Ctrl+Shift+Tab moves back to first tab");
    assert!(page.sent().iter().any(|c| c == "focus /w/a.rs"));
}

#[test]
fn tree_self_drop_and_unchanged_rename_do_not_send_noop_commands() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_styled();
    page.host().state.lock().unwrap().listings.insert(
        ROOT.to_string(),
        vec![
            ("a.rs".to_string(), crate::editor_conn::remote_fs::file_type::FILE),
            ("b.rs".to_string(), crate::editor_conn::remote_fs::file_type::FILE),
        ],
    );
    page.redraw();
    let _ = page.dom.layout(1280.0, 820.0, 1.0);

    let row_a = page
        .find_where("a.rs tree row", |id| {
            page.attr(id, "role").as_deref() == Some("treeitem") && page.attr(id, "aria-label").as_deref() == Some("a.rs")
        })
        .expect("a.rs row");
    page.dom.click_node(row_a);
    page.dom.render();
    let _ = page.dom.layout(1280.0, 820.0, 1.0);
    let _ = page.sent();

    // Drag a.rs slightly and drop it on itself: same parent directory, so no MovePaths is sent.
    let row_a = page
        .find_where("a.rs tree row", |id| {
            page.attr(id, "role").as_deref() == Some("treeitem") && page.attr(id, "aria-label").as_deref() == Some("a.rs")
        })
        .expect("a.rs row");
    page.dom.pointer_event(row_a, &PointerInput::press(10.0, 10.0, 1, 1));
    let mut move_ev = PointerInput::press(20.0, 10.0, 1, 0);
    move_ev.kind = dioxus_compose::html::PointerKind::Move;
    move_ev.buttons = 1;
    page.dom.pointer_event(row_a, &move_ev);
    page.dom.pointer_event(row_a, &PointerInput::release(20.0, 10.0, 1, 1));
    page.dom.render();
    let sent = page.sent();
    assert!(
        !sent.iter().any(|c| c.starts_with("move ")),
        "dropping a file onto itself must not send MovePaths: {sent:?}"
    );

    // F2 starts rename; pressing Enter without editing closes the prompt without sending Rename.
    let tree = page.find("role", "tree").expect("project tree");
    page.dom.key_down(tree, Key::F2, Code::F2, Modifiers::empty());
    page.dom.render();
    let input = page.find("aria-label", "새 이름").expect("inline rename input");
    page.dom.key_down(input, Key::Enter, Code::Enter, Modifiers::empty());
    page.dom.render();
    assert!(page.find("aria-label", "새 이름").is_none(), "rename input closes on unchanged Enter");
    let sent = page.sent();
    assert!(
        !sent.iter().any(|c| c.starts_with("rename ")),
        "unchanged rename must not send Rename: {sent:?}"
    );

    // F2 + new name + Enter still sends Rename.
    let tree = page.find("role", "tree").expect("project tree");
    page.dom.key_down(tree, Key::F2, Code::F2, Modifiers::empty());
    page.dom.render();
    let input = page.find("aria-label", "새 이름").expect("inline rename input");
    page.dom.input(input, "renamed.rs");
    page.dom.render();
    let input = page.find("aria-label", "새 이름").expect("inline rename input");
    page.dom.key_down(input, Key::Enter, Code::Enter, Modifiers::empty());
    page.dom.render();
    let sent = page.sent();
    assert!(
        sent.iter().any(|c| c == "rename /w/a.rs renamed.rs"),
        "changed rename sends Rename: {sent:?}"
    );
}

// FR-L31.6 (A3, window half): the editor pane tells the bridge about every mount of its code editor,
// once per mount. A mount of a document the reader already typed in puts the widget's count back to 0,
// so an edit the session queued for the widget is written against the widget's own numbering.
#[test]
fn fr_l31_6_a3_window_a_remount_is_reported_once_and_queued_edits_use_the_widget_numbering() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    page.click_row();
    page.deliver(opened(7));
    let shared = super::shared();
    let other = UriComponents::remote("test", "/w/b.rs");
    super::forget_mount();

    // First mount, then one character typed: the widget is at version 1, and so is the session.
    assert!(super::report_mount(&shared, &uri(), 7), "the first mount is reported");
    let typed = shared.bridge.borrow_mut().on_code_changed(&uri(), 1, crate::editor::WidgetRange::empty(crate::editor::WidgetPos::new(0, 0)), "x".into());
    assert!(matches!(typed, Some((_, 7, WidgetEvent::CodeChanged { version: 1, .. }))));
    // A render without a remount does not report again.
    assert!(!super::report_mount(&shared, &uri(), 7), "a re-render is not a mount");

    // To b.rs and back: the editor is built again and counts from 0.
    assert!(super::report_mount(&shared, &other, 8));
    assert!(super::report_mount(&shared, &uri(), 7), "coming back is a new mount");
    assert_eq!(shared.bridge.borrow().document(&uri()).unwrap().widget_version_of(1), 0);

    // An edit the session wrote against its version 1 reaches the widget as version 0.
    page.deliver(SessionUpdate::Command {
        uri: uri(),
        command: crate::editor::WidgetCommand::EditCode { request_id: 9, base_version: 1, range: crate::editor::WidgetRange::empty(crate::editor::WidgetPos::new(0, 0)), text: "y".into() },
    });
    let queued = shared.bridge.borrow_mut().take_pending_edits(&uri());
    assert!(matches!(queued.as_slice(), [crate::editor::WidgetCommand::EditCode { base_version: 0, .. }]), "{queued:?}");

    // The next character typed in the widget (its version 1) is the session's version 2: no gap.
    let typed = shared.bridge.borrow_mut().on_code_changed(&uri(), 1, crate::editor::WidgetRange::empty(crate::editor::WidgetPos::new(0, 1)), "z".into());
    assert!(matches!(typed, Some((_, 7, WidgetEvent::CodeChanged { version: 2, .. }))));
    assert_eq!(shared.bridge.borrow().document(&uri()).unwrap().text, "xzfn main() {}\n");
    super::forget_mount();
}

// FR-L31.6 (A3, compare view): the compare view's editable side is a code editor of its own over the same
// document. Opening it is a mount; going back to the tab's pane is another; and the compare view going
// away while the pane is on screen does not make the pane's next render count as a mount, which would
// reset the version count under a widget that kept its own.
#[test]
fn fr_l31_6_a3_window_the_compare_view_editor_is_its_own_mount() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    page.click_row();
    page.deliver(opened(7));
    let shared = super::shared();
    super::forget_mount();
    super::forget_view_mount("diff");

    assert!(super::report_mount(&shared, &uri(), 7), "the pane's first mount is reported");
    let typed = shared.bridge.borrow_mut().on_code_changed(&uri(), 1, crate::editor::WidgetRange::empty(crate::editor::WidgetPos::new(0, 0)), "x".into());
    assert!(matches!(typed, Some((_, 7, WidgetEvent::CodeChanged { version: 1, .. }))));

    // The compare view opens over the same document and generation: a new widget, counted from 0.
    assert!(super::report_view_mount(&shared, &uri(), 7, "diff"), "the compare view's editor is a mount");
    assert!(!super::report_view_mount(&shared, &uri(), 7, "diff"), "a re-render of it is not");
    assert_eq!(shared.bridge.borrow().document(&uri()).unwrap().widget_version_of(1), 0);
    let typed = shared.bridge.borrow_mut().on_code_changed(&uri(), 1, crate::editor::WidgetRange::empty(crate::editor::WidgetPos::new(0, 1)), "y".into());
    assert!(matches!(typed, Some((_, 7, WidgetEvent::CodeChanged { version: 2, .. }))), "{typed:?}");

    // Back to the tab: the pane's editor is built again, so that is a mount too.
    assert!(super::report_mount(&shared, &uri(), 7), "the pane after the compare view is a mount");
    // The compare view's scope ends after the pane drew: the pane's record stays.
    drop(super::MountGuard("diff"));
    assert!(!super::report_mount(&shared, &uri(), 7), "the pane's re-render is still not a mount");
    assert_eq!(shared.bridge.borrow().document(&uri()).unwrap().text, "xyfn main() {}\n");
    super::forget_mount();
}

#[test]
fn fr_l31_6_a3_window_the_compare_view_reports_its_mount_before_it_copies_the_document() {
    // The compare view's render tells the bridge it is a new widget, then copies the document,
    // so the copy carries the widget's numbering.
    let src = include_str!("editor_scm.rs");
    let src = &src[..src.find("#[cfg(test)]").unwrap_or(src.len())];
    let report = src.find("report_view_mount(&s, &uri, generation, DIFF_VIEW);").expect("the compare view reports its mount");
    let copy = src[report..].find("let doc = s.bridge.borrow().document(&uri).cloned();").expect("then copies the document");
    assert!(copy > 0);
}

const OTHER: &str = "/w/b.rs";

fn other_opened(generation: u64, text: &str) -> SessionUpdate {
    SessionUpdate::Opened { uri: UriComponents::remote("test", OTHER), generation, text: text.into(), language_id: "rust".into(), tab_width: 4 }
}

impl Page {
    /// a.rs (with one character typed, so it has unsaved edits) and b.rs (untouched) are open in tabs.
    fn open_dirty_a_clean_b() -> Page {
        let mut page = Page::open_two_files();
        let shared = super::shared();
        { let mut tabs = shared.tabs; let mut tabs = dioxus_compose::prelude::WritableExt::write(&mut tabs); tabs.open(FILE); tabs.open(OTHER); tabs.activate(FILE); }
        page.deliver(opened(7));
        page.deliver(other_opened(8, "fn other() {}\n"));
        shared.bridge.borrow_mut().on_code_changed(&uri(), 1, crate::editor::WidgetRange::empty(crate::editor::WidgetPos::new(0, 0)), "x".into()).expect("a.rs is open");
        page.sent();
        page
    }

    /// The window's connection came back: the host counts one more reconnect.
    fn reconnect(&mut self) {
        self.host().state.lock().unwrap().reconnects += 1;
        self.redraw();
    }
}

// FR-L31.6 (A2, window half): after a reconnect the tab with unsaved edits is put back with the file
// text it was based on, and the tab without is only opened again, so it shows the file as it is now.
#[test]
fn fr_l31_6_a2_window_a_reconnect_restores_only_the_dirty_tab_and_passes_its_disk_base() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_dirty_a_clean_b();
    page.reconnect();
    let sent = page.sent();
    assert!(sent.contains(&format!("restore {FILE} text \"xfn main() {{}}\\n\" base Some(\"fn main() {{}}\\n\")")), "{sent:?}");
    assert!(sent.contains(&format!("open {OTHER}")), "{sent:?}");
    assert!(sent.iter().all(|c| !c.starts_with(&format!("restore {OTHER}"))), "a clean tab is not restored: {sent:?}");
}

// FR-L31.6 (A2, window half): a dirty tab over a file that changed while the connection was lost shows
// the conflict bar, and a clean tab shows the new file text.
#[test]
fn fr_l31_6_a2_window_after_a_reconnect_a_dirty_tab_shows_the_conflict_and_a_clean_tab_the_new_disk_text() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_dirty_a_clean_b();
    page.reconnect();
    // The new session answers: b.rs as the file is now, and a.rs raised as changed under its edits.
    page.deliver(other_opened(9, "fn other_new() {}\n"));
    page.deliver(SessionUpdate::ExternalChange { uri: uri(), change: crate::editor::ExternalChange::ChangedWhileDirty });
    let shared = super::shared();
    let b = shared.bridge.borrow().document(&UriComponents::remote("test", OTHER)).cloned().expect("b.rs is open");
    assert_eq!(b.text, "fn other_new() {}\n");
    assert!(!b.dirty);
    assert!(page.text().contains("a.rs 파일이 디스크에서 바뀌었습니다"), "{}", page.text());
}

fn posted_notice() -> Option<String> {
    crate::app::ui::coexist::shared_ui().notice.get_untracked().map(|(_, text)| text)
}

// FR-L31.6 (B3, window half): a file notice from the session (a reload that failed, a watch the server
// refused, a watcher error, an edit the editor did not apply) is shown, in Korean, naming the file.
#[test]
fn fr_l31_6_b3_window_each_file_notice_kind_is_shown_with_the_file_name() {
    use crate::editor::FileNoticeKind::{EditRejected, ReloadFailed, WatchRefused, WatcherError};
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    page.click_row();
    page.deliver(opened(7));
    let mut seen = Vec::new();
    for (kind, uri_of, expect) in [
        (ReloadFailed, Some(uri()), "다시 읽지 못했습니다"),
        (WatchRefused, Some(uri()), "감시"),
        (WatcherError, None, "파일 감시"),
        (EditRejected, Some(uri()), "적용하지 못했습니다"),
    ] {
        page.deliver(SessionUpdate::FileNotice { uri: uri_of.clone(), kind, detail: "EIO: raw server text at /secret".into() });
        let text = posted_notice().unwrap_or_else(|| panic!("{kind:?} shows nothing"));
        assert!(text.contains(expect), "{kind:?}: {text}");
        assert_eq!(text.contains("a.rs"), uri_of.is_some(), "{kind:?} names the file when it has one: {text}");
        assert!(!text.contains("secret") && !text.contains("EIO"), "the server's words are not shown: {text}");
        assert!(!seen.contains(&text), "each kind says its own thing");
        seen.push(text);
    }
}

// FR-L31.6 (B3, window half): a save the session refused because the file changed on disk says so in
// Korean, not in the session's English.
#[test]
fn fr_l31_6_b3_window_a_stale_save_is_shown_in_korean() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    page.click_row();
    page.deliver(opened(7));
    page.deliver(SessionUpdate::ExternalChange { uri: uri(), change: crate::editor::ExternalChange::ChangedWhileDirty });
    page.deliver(SessionUpdate::SaveFailed {
        uri: uri(),
        error: "the file changed on disk after it was opened or last saved, so nothing was written".into(),
    });
    let text = posted_notice().expect("the failed save is shown");
    assert!(text.contains("a.rs") && text.contains("디스크에서 바뀌어"), "{text}");
    assert!(!text.contains("nothing was written") && !text.contains("알 수 없는 오류"), "{text}");
}

/// The modifiers and key of a keymap chord, as a key event carries them.
fn chord_event(chord: &Chord) -> (Key, Modifiers) {
    let Chord::Keys { ctrl, shift, alt, meta, key } = chord else {
        panic!("a key chord, not {chord:?}");
    };
    let mut modifiers = Modifiers::empty();
    if *ctrl { modifiers |= Modifiers::CONTROL; }
    if *shift { modifiers |= Modifiers::SHIFT; }
    if *alt { modifiers |= Modifiers::ALT; }
    if *meta { modifiers |= Modifiers::META; }
    let key = if key.chars().count() == 1 { Key::Character(key.to_lowercase()) } else { Key::Character(key.clone()) };
    (key, modifiers)
}

// FR-L31.21 (#1133): with the code editor focused, the keys the terminal keeps for the shell still run
// their page actions: 최근 파일 (JetBrains ⌘E / Ctrl+E, VS Code ⌃R / Ctrl+R) opens its list from the page.
#[test]
fn fr_l31_21_terminal_keys_still_run_their_actions_from_the_code_editor() {
    use crate::app::ui::keymap::Keymap;
    use dioxus_compose::html::prelude::dioxus_signals::WritableExt;
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    for keymap in Keymap::ALL {
        let (mut keymap_sig, mut palette_open) = (super::shared().keymap, super::shared().palette_open);
        keymap_sig.set(keymap);
        palette_open.set(false);
        page.redraw();
        let chord = keymap.chord(Action::Recent, Os::current()).expect("최근 파일 has a chord");
        let (key, modifiers) = chord_event(&chord);
        let root = page.find("class", "ed").expect("the page's key listener (.ed)");
        page.dom.key_down(root, key, Code::Unidentified, modifiers);
        page.dom.render();
        assert!(*super::shared().palette_open.read(), "{keymap:?}: {chord:?} opens 최근 파일 from the code editor");
        assert_eq!(*super::shared().palette_mode.read(), crate::app::ui::palette::Mode::Recent, "{keymap:?}");
    }
}

// FR-L31.21 (#1133): the terminal asks the page what a key would run, through the page's own keymap and
// keybindings.json: 최근 파일, an unbound Ctrl+D and Ctrl+R/Ctrl+E stay with the shell; the palette, quick
// open and Shift+F5 (중지, Code-OSS debug.stop) go on to the page.
#[test]
fn fr_l31_21_the_terminal_keeps_shell_keys_and_passes_the_palette() {
    use crate::app::ui::keymap::{terminal_keeps_key, Keymap, PageKey};
    use dioxus_compose::html::prelude::dioxus_signals::WritableExt;
    let _guard = crate::app::services::test_guard();
    let _page = Page::open();
    let s = super::shared();
    for keymap in Keymap::ALL {
        let mut keymap_sig = s.keymap;
        keymap_sig.set(keymap);
        // The shell's bytes for the chord, as the terminal handler computes them.
        let keeps = |chord: &Chord| {
            let Chord::Keys { key, ctrl, alt, shift, meta } = chord else { panic!("{chord:?}") };
            let (_, modifiers) = chord_event(chord);
            let (k, c, page) = super::page::terminal_page_key(&s, key, modifiers);
            let bytes = super::page::terminal_input(key, *ctrl, *alt, *shift, *meta).is_some();
            (page.clone(), terminal_keeps_key(k, &c, &page, bytes))
        };
        if let Some(chord @ Chord::Keys { .. }) = keymap.chord(Action::Recent, Os::current()) {
            let (page, kept) = keeps(&chord);
            assert_eq!(page, PageKey::Action(Action::Recent), "{keymap:?} {chord:?}");
            // ⌘E on macOS has no shell bytes and goes on, as in Code-OSS; Ctrl+R / Ctrl+E stay.
            let meta = matches!(chord, Chord::Keys { meta: true, .. });
            assert_eq!(kept, !meta, "{keymap:?} {chord:?}");
        }
        for key in ["R", "E", "D"] {
            let chord = Chord::Keys { ctrl: true, shift: false, alt: false, meta: false, key: key.into() };
            assert!(keeps(&chord).1, "{keymap:?}: Ctrl+{key} reaches the shell");
        }
        for action in [Action::Palette, Action::Find, Action::Stop] {
            if let Some(chord @ Chord::Keys { .. }) = keymap.chord(action, Os::current()) {
                let (page, kept) = keeps(&chord);
                assert_eq!(page, PageKey::Action(action), "{keymap:?} {chord:?}");
                assert!(!kept, "{keymap:?}: {action:?} runs from the terminal");
            }
        }
    }
}

// FR-L31.21 (#1133): the terminal's key handler asks `terminal_keeps_key` before it stops a key, and a key
// it does not keep is left to bubble to the page unsent.
#[test]
fn fr_l31_21_terminal_key_handler_consults_the_one_rule() {
    let src = include_str!("editor_workbench.rs");
    let term = &src[src.find("fn terminal_body(").expect("terminal_body")..src.find("fn problems_body(").expect("problems_body")];
    let keys = &term[term.find("let bytes = terminal_input(").expect("terminal key bytes")..term.find("oncompositionstart").expect("ime")];
    assert!(keys.contains("terminal_page_key(&term_key_s, &name, m)"), "the terminal asks what the page would run");
    let rule = keys.find("crate::app::ui::keymap::terminal_keeps_key(").expect("the terminal consults the rule");
    let stop = keys.find("event.stop_propagation();").expect("the terminal stops the keys it keeps");
    let send = keys.find("send_input(").expect("the terminal sends the shell its bytes");
    assert!(rule < stop && stop < send, "the rule is asked before the key is stopped or sent");
    assert!(keys[rule..stop].contains("return;"), "a key the terminal does not keep goes on unsent");
}

#[test]
fn fr_l31_7_language_picker_shows_every_row_and_moves_the_highlight() {
    use crate::app::ui::palette::{Mode, search_label};

    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    page.click_row();
    page.deliver(opened(1));
    page.deliver(SessionUpdate::Format {
        uri: uri(),
        format: crate::editor::DocumentFormat {
            eol: crate::editor::Eol::Lf,
            encoding: crate::editor::Encoding::Utf8,
            language_id: "rust".into(),
            language_name: "Rust".into(),
        },
    });
    let languages: Vec<_> = (0..40)
        .map(|i| crate::editor::LanguageInfo {
            id: format!("language-{i:02}"),
            name: format!("Alpha {i:02}"),
        })
        .chain([
            crate::editor::LanguageInfo { id: "rust".into(), name: "Rust".into() },
            crate::editor::LanguageInfo { id: "zeta".into(), name: "Zeta".into() },
        ])
        .collect();
    let option_count = languages.len() + 1;
    page.host().state.lock().unwrap().languages = languages;
    page.redraw();
    page.click("title", "언어 모드 선택");

    let options: Vec<_> = page
        .connected()
        .into_iter()
        .filter(|&id| page.attr(id, "role").as_deref() == Some("option"))
        .collect();
    assert_eq!(options.len(), option_count, "every language and auto-detect should be rendered");
    assert!(page.find("aria-label", "위 항목 더 보기").is_none());

    let selected_text = |page: &Page| {
        let row = page
            .find_where("selected language", |id| {
                page.attr(id, "role").as_deref() == Some("option")
                    && page.attr(id, "aria-selected").as_deref() == Some("true")
            })
            .expect("a highlighted language");
        page.dom.document().get_node(row).unwrap().text_content()
    };
    assert!(selected_text(&page).starts_with("Rust"));
    let input = page.find("aria-label", search_label(Mode::Language)).expect("language search");
    page.dom.key_down(input, Key::ArrowDown, Code::ArrowDown, Modifiers::empty());
    page.dom.render();
    assert!(selected_text(&page).starts_with("Zeta"));
    page.dom.key_down(input, Key::ArrowUp, Code::ArrowUp, Modifiers::empty());
    page.dom.render();
    assert!(selected_text(&page).starts_with("Rust"));
}

// FR-L31 (owner, 2026-11-30): the editor's chrome is tight and even. Each stripe button sits 5 px
// from the window edge and 5 px from the tool window beside it (the grid gap used to add 8 px to
// the inner side only, 5 px outside and 13 px inside; the owner asked for the gaps to shrink), the top bar is 36 high with its controls centred in
// it (Code-OSS's title bar is 35), and a bottom tab pill's side padding is a third of its height
// rather than more than the space above and below its label.
#[test]
fn fr_l31_editor_chrome_is_evenly_spaced() {
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open_styled();
    page.click_row();
    page.deliver(opened(3));
    let nodes = page.connected();
    let main = page.find_where("the editor pane (.ed-main)", |id| page.has_class(id, "ed-main")).expect(".ed-main");
    let left = page.find_where("the left tool window", |id| page.has_class(id, "ed-left"));
    let top = page.find("class", "ed-top").expect("the top bar");
    let close = |a: f32, b: f32| (a - b).abs() < 0.5;
    for (width, height) in [(1440.0, 900.0), (1280.0, 820.0), (1000.0, 620.0)] {
        let _ = page.dom.layout(width, height, 1.0);
        let m = page_box(&page, main);
        let inner_left = left.map(|l| page_box(&page, l)).filter(|b| b.2 > 0.0).map_or(m.0, |b| b.0.min(m.0));
        let inner_right = m.0 + m.2;
        let buttons: Vec<_> = nodes.iter().copied().filter(|&id| page.has_class(id, "ed-sb")).map(|id| page_box(&page, id)).filter(|b| b.2 > 0.0).collect();
        assert!(buttons.iter().any(|b| b.0 < width / 2.0) && buttons.iter().any(|b| b.0 > width / 2.0), "stripe buttons on both sides at {width}x{height}: {buttons:?}");
        for b in &buttons {
            let (outer, inner) = if b.0 < width / 2.0 { (b.0, inner_left - (b.0 + b.2)) } else { (width - (b.0 + b.2), b.0 - inner_right) };
            assert!(close(outer, 5.0) && close(inner, 5.0), "stripe button {b:?} at {width}x{height}: {outer} to the window edge, {inner} to the tool window, both should be 5");
        }
        let t = page_box(&page, top);
        assert!(close(t.3, crate::app::ui::cr::shell::EDITOR_BAR_H), "the top bar is as high as its window tells the toolkit at {width}x{height}: {t:?}");
        let doc = page.dom.document();
        let kids: Vec<NodeId> = doc.get_node(top).expect("top").children.to_vec();
        let mut centred = 0;
        for k in kids {
            let b = page_box(&page, k);
            if b.2 > 0.0 && b.3 > 0.0 {
                assert!(close(b.1 + b.3 / 2.0, t.1 + t.3 / 2.0), "top bar control {:?} {b:?} is centred in {t:?}", page.attr(k, "class"));
                assert!(b.3 >= 24.0, "top bar control {b:?} keeps a 24 px hit target");
                centred += 1;
            }
        }
        assert!(centred >= 3, "the top bar's controls were laid out");
    }
    let tab = page.find_where("the bottom tab pill", |id| page.attr(id, "role").as_deref() == Some("tab") && page.attr(id, "aria-selected").as_deref() == Some("true") && doc_parent_has(&page, id, "ed-btabs")).expect("the selected bottom tab");
    let doc = page.dom.document();
    let l = &doc.get_node(tab).expect("tab").final_layout();
    assert!(close(l.padding.left, l.padding.right), "equal side padding: {:?}", l.padding);
    assert!(close(l.padding.left, (l.size.height / 3.0).round()), "side padding {} is a third of the height {}", l.padding.left, l.size.height);
}

fn doc_parent_has(page: &Page, id: NodeId, class: &str) -> bool {
    let parent = page.dom.document().get_node(id).and_then(|n| n.parent);
    parent.is_some_and(|p| page.has_class(p, class))
}

/// The page in `theme` whose first connection failed with `reason`, as the host leaves it.
fn open_without_connection(theme: crate::app::ui::theme::ThemePref, reason: &str) -> Page {
    crate::app::ui::coexist::shared_ui().theme_pref.set(theme);
    let mut page = Page::open();
    {
        let host = page.host();
        let mut state = host.state.lock().unwrap();
        state.connected = false;
        state.listings.clear();
        state.connect_failed(reason);
    }
    page.redraw();
    page
}

/// Whether `node` is `ancestor` or below it.
fn is_inside(page: &Page, node: NodeId, ancestor: NodeId) -> bool {
    let doc = page.dom.document();
    let mut at = Some(node);
    while let Some(id) = at {
        if id == ancestor {
            return true;
        }
        at = doc.get_node(id).and_then(|n| n.parent);
    }
    false
}

// FR-L31.6 (7) (#477): without a connection the window still draws its chrome (top bar, both
// stripes, status bar) in the theme the app shows, and the message is an alert inside the code
// area whose 다시 시도 asks the host to connect again.
#[test]
fn fr_l31_6_no_connection_keeps_the_chrome_and_the_theme() {
    use crate::app::ui::theme::ThemePref;
    let _guard = crate::app::services::test_guard();
    let before = crate::app::ui::coexist::shared_ui().theme_pref.get_untracked();
    for (theme, expected) in [(ThemePref::Dark, "dark"), (ThemePref::Light, "light")] {
        let mut page = open_without_connection(theme, "refused");
        let ed = page.find_where("the page grid (.ed)", |id| page.attr(id, "data-theme").is_some()).unwrap_or_else(|| panic!("{expected}: the page grid (.ed)"));
        assert_eq!(page.attr(ed, "data-theme").as_deref(), Some(expected), "the page takes the app's theme");
        for chrome in ["ed-top", "ed-stripe ed-stripe-l", "ed-stripe ed-stripe-r"] {
            assert!(page.find("class", chrome).is_some(), "{expected}: no {chrome} without a connection");
        }
        assert!(page.find("aria-label", "상태 표시줄").is_some(), "{expected}: the status bar");
        let main = page.find("aria-label", "편집기").expect("the code area");
        let alert = page.find("data-ed", "no-connection").expect("the no-connection block");
        assert!(is_inside(&page, alert, main), "the message is inside the code area");
        assert_eq!(page.attr(alert, "role").as_deref(), Some("alert"));
        assert_eq!(page.attr(alert, "class").as_deref(), Some("ed-empty"));
        let text = page.dom.document().get_node(alert).expect("the block").text_content();
        assert!(text.contains("서버에 연결할 수 없습니다") && text.contains("refused"), "{text}");
        assert!(page.find("aria-label", "에디터 닫기").is_some());
        page.sent();
        page.click("aria-label", "다시 시도");
        assert!(page.sent().contains(&"reconnect".to_string()), "다시 시도 asks the host to connect again");
        page.host().state.lock().unwrap().reconnecting = true;
        page.redraw();
        assert!(page.find("aria-label", "연결하는 중입니다").is_some(), "a running retry says so");
    }
    // An empty endpoint has nothing to retry.
    let mut page = open_without_connection(ThemePref::Light, "x");
    *page.host().state.lock().unwrap() = crate::app::editor_host::HostState::missing_endpoint();
    page.redraw();
    assert!(page.find("data-ed", "no-connection").is_some());
    assert!(page.find("aria-label", "다시 시도").is_none());
    crate::app::ui::coexist::shared_ui().theme_pref.set(before);
}

// NFR-L3 (#1585): a page that is open shows the theme the app has when it is drawn, not the one it
// opened with, and its theme button changes the app's.
#[test]
fn nfr_l3_an_open_editor_page_shows_the_apps_theme() {
    use crate::app::ui::theme::ThemePref;
    let _guard = crate::app::services::test_guard();
    let ui = crate::app::ui::coexist::shared_ui();
    let before = ui.theme_pref.get_untracked();
    ui.theme_pref.set(ThemePref::Light);
    let mut page = Page::open();
    let shown = |page: &Page| {
        let ed = page.find_where("the page grid (.ed)", |id| page.attr(id, "data-theme").is_some()).expect("the page grid (.ed)");
        page.attr(ed, "data-theme")
    };
    assert_eq!(shown(&page).as_deref(), Some("light"));
    ui.set_theme_pref(ThemePref::Dark);
    page.redraw();
    assert_eq!(shown(&page).as_deref(), Some("dark"), "the change made in another window");
    ui.set_theme_pref(ThemePref::Light);
    page.redraw();
    page.click("aria-label", "테마: 라이트");
    assert_eq!(ui.theme_pref.get_untracked(), ThemePref::Dark, "the button changes the app's theme");
    page.redraw();
    assert_eq!(shown(&page).as_deref(), Some("dark"));
    assert!(page.find("aria-label", "테마: 다크").is_some(), "the button names the new theme");
    ui.set_theme_pref(before);
}

// FR-E10 (#477): the unsupported-server fallback keeps the chrome and the theme too; the sentence
// is an alert inside the code area, with 에디터 닫기.
#[test]
fn fr_e10_fallback_keeps_the_chrome_and_the_theme() {
    use crate::app::ui::theme::ThemePref;
    let _guard = crate::app::services::test_guard();
    let before = crate::app::ui::coexist::shared_ui().theme_pref.get_untracked();
    for (theme, expected) in [(ThemePref::Dark, "dark"), (ThemePref::Light, "light")] {
        crate::app::ui::coexist::shared_ui().theme_pref.set(theme);
        let mut page = Page::open();
        page.host().state.lock().unwrap().fall_back(crate::editor::fallback::FallbackTarget {
            fallback: crate::editor::Fallback::OpenInVsCode { server_commit: Some("0123456789abcdef".into()) },
        });
        page.redraw();
        let ed = page.find_where("the page grid (.ed)", |id| page.attr(id, "data-theme").is_some()).expect("the page grid (.ed)");
        assert_eq!(page.attr(ed, "data-theme").as_deref(), Some(expected));
        for chrome in ["ed-top", "ed-stripe ed-stripe-l", "ed-stripe ed-stripe-r"] {
            assert!(page.find("class", chrome).is_some(), "{expected}: no {chrome} on the fallback");
        }
        assert!(page.find("aria-label", "상태 표시줄").is_some());
        let main = page.find("aria-label", "편집기").expect("the code area");
        let alert = page.find("data-ed", "fallback").expect("the fallback block");
        assert!(is_inside(&page, alert, main), "the sentence is inside the code area");
        assert_eq!(page.attr(alert, "role").as_deref(), Some("alert"));
        let text = page.dom.document().get_node(alert).expect("the block").text_content();
        assert!(text.contains("0123456789ab"), "{text}");
        assert!(page.find("aria-label", "에디터 닫기").is_some());
    }
    crate::app::ui::coexist::shared_ui().theme_pref.set(before);
}

// FR-L31.4 (#1490): with the project tree focused, ⇧⌘X opens 확장 as anywhere else in the window: the
// tree takes C, X and V only without Shift and Alt, and leaves the files and its clipboard alone.
#[test]
fn fr_l31_4_the_tree_leaves_shift_and_alt_chords_to_the_window() {
    use crate::app::ui::editor::{Side, ToolWindow};
    use crate::app::ui::keymap::Keymap;
    use dioxus_compose::html::prelude::dioxus_signals::WritableExt;
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    page.click_row();
    let mut keymap = super::shared().keymap;
    keymap.set(Keymap::VsCode);
    page.redraw();
    let _ = page.sent();

    let (key, modifiers) = chord_event(&Keymap::VsCode.chord(Action::Extensions, Os::current()).expect("확장 has a chord"));
    let tree = page.find("role", "tree").expect("project tree");
    page.dom.key_down(tree, key, Code::KeyX, modifiers);
    page.dom.render();
    assert_eq!(super::shared().stripes.read().selected(Side::Left), Some(ToolWindow::Extensions), "확장 opened");
    assert!(super::shared().tree_clipboard.read().is_none(), "the tree cut the selected file");

    let mut page = Page::open();
    page.click_row();
    let tree = page.find("role", "tree").expect("project tree");
    let main = if Os::current() == Os::Mac { Modifiers::META } else { Modifiers::CONTROL };
    for extra in [Modifiers::SHIFT, Modifiers::ALT] {
        for (c, code) in [("c", Code::KeyC), ("x", Code::KeyX)] {
            page.dom.key_down(tree, Key::Character(c.into()), code, main | extra);
            assert!(super::shared().tree_clipboard.read().is_none(), "{c} with {extra:?}");
        }
    }
    page.dom.key_down(tree, Key::Character("c".into()), Code::KeyC, main);
    assert!(super::shared().tree_clipboard.read().is_some(), "copy still works");
    let _ = page.sent();
    page.dom.key_down(tree, Key::Character("v".into()), Code::KeyV, main);
    assert!(page.sent().iter().any(|c| c.starts_with("copy ")), "paste still works");
    for extra in [Modifiers::SHIFT, Modifiers::ALT] {
        page.dom.key_down(tree, Key::Character("v".into()), Code::KeyV, main | extra);
        let sent = page.sent();
        assert!(!sent.iter().any(|c| c.starts_with("copy ") || c.starts_with("move ")), "{extra:?}: {sent:?}");
    }
}

/// A strip with a.rs, b.rs and c.rs open and laid out.
fn page_with_three_tabs() -> Page {
    let mut page = Page::open_styled();
    {
        let mut tabs = super::shared().tabs;
        super::open_preview_tabs_in(&mut tabs.write(), &["/w/a.rs", "/w/b.rs", "/w/c.rs"].map(str::to_owned));
    }
    page.redraw();
    let _ = page.dom.layout(1280.0, 820.0, 1.0);
    page
}

fn tab_order() -> Vec<String> {
    super::shared().tabs.peek().paths().into_iter().map(str::to_owned).collect()
}

fn tab_node(page: &Page, path: &str) -> NodeId {
    page.find_where(&format!("tab {path}"), |id| {
        page.attr(id, "role").as_deref() == Some("tab") && page.attr(id, "title").as_deref() == Some(path)
    })
    .unwrap_or_else(|| panic!("no tab {path}"))
}

/// Presses the tab `path` and moves the pointer by `(dx, dy)`, as the renderer reports it: to the
/// tab that took the press, in that tab's own space.
fn drag_tab(page: &mut Page, path: &str, dx: f32, dy: f32) -> (NodeId, f32, f32) {
    let tab = tab_node(page, path);
    page.dom.pointer_event(tab, &PointerInput::press(10.0, 10.0, 1, 1));
    let (x, y) = (10.0 + dx, 10.0 + dy);
    let moved = PointerInput { buttons: 1, ..PointerInput::new(dioxus_compose::html::PointerKind::Move, x, y) };
    page.dom.pointer_event(tab, &moved);
    page.dom.render();
    let _ = page.dom.layout(1280.0, 820.0, 1.0);
    (tab, x, y)
}

fn drop_marks(page: &Page) -> usize {
    page.connected().into_iter().filter(|&id| page.attr(id, "class").as_deref() == Some("ed-drop")).count()
}

#[test]
fn fr_l31_5_dragging_a_tab_along_the_strip_moves_it_there() {
    let _guard = crate::app::services::test_guard();
    let mut page = page_with_three_tabs();
    let (tab, x, y) = drag_tab(&mut page, "/w/a.rs", 700.0, 0.0);
    assert_eq!(drop_marks(&page), 1, "the place is marked");
    assert_eq!(tab_order(), ["/w/a.rs", "/w/b.rs", "/w/c.rs"], "nothing moves before the release");
    page.dom.pointer_event(tab, &PointerInput::release(x, y, 1, 1));
    page.dom.render();
    assert_eq!(tab_order(), ["/w/b.rs", "/w/c.rs", "/w/a.rs"]);
    assert_eq!(super::shared().tabs.peek().current_path(), Some("/w/a.rs"));
    assert_eq!(drop_marks(&page), 0);
}

#[test]
fn fr_l31_5_escape_ends_a_tab_drag_with_the_order_as_it_was() {
    let _guard = crate::app::services::test_guard();
    let mut page = page_with_three_tabs();
    let (tab, x, y) = drag_tab(&mut page, "/w/a.rs", 700.0, 0.0);
    let root = page.find("class", "ed").expect("the page's key listener (.ed)");
    page.dom.key_down(root, Key::Escape, Code::Escape, Modifiers::empty());
    page.dom.render();
    assert_eq!(drop_marks(&page), 0);
    page.dom.pointer_event(tab, &PointerInput::release(x, y, 1, 1));
    page.dom.render();
    assert_eq!(tab_order(), ["/w/a.rs", "/w/b.rs", "/w/c.rs"]);
}

#[test]
fn fr_l31_5_a_click_on_a_tab_does_not_move_it() {
    let _guard = crate::app::services::test_guard();
    let mut page = page_with_three_tabs();
    let (tab, x, y) = drag_tab(&mut page, "/w/c.rs", -3.0, 1.0);
    assert_eq!(drop_marks(&page), 0);
    page.dom.pointer_event(tab, &PointerInput::release(x, y, 1, 1));
    page.dom.render();
    assert_eq!(tab_order(), ["/w/a.rs", "/w/b.rs", "/w/c.rs"]);
}

// FR-L31.5: a press on a tab never moves the window, whichever part of the title area it lies in.
#[test]
fn fr_l31_5_a_press_on_a_tab_never_moves_the_window() {
    let _guard = crate::app::services::test_guard();
    let page = page_with_three_tabs();
    for path in ["/w/a.rs", "/w/b.rs", "/w/c.rs"] {
        assert_eq!(page.dom.app_region(tab_node(&page, path)), dioxus_compose::html::AppRegion::NoDrag, "{path}");
    }
}

fn tab_menu_items(page: &Page) -> Vec<NodeId> {
    let menu = page.find_where("the tab menu", |id| page.attr(id, "class").as_deref() == Some("ed-menu ed-tabmenu")).expect("the tab menu");
    // In the order they are drawn: a menu opened again reuses node ids, so id order is not menu order.
    let children = page.dom.document().get_node(menu).expect("the menu's node").children.clone();
    children.into_iter().filter(|&id| page.attr(id, "role").as_deref() == Some("menuitem")).collect()
}

// FR-L31.5 (#1658): a right press at a place on the page opens the menu of the tab drawn there, and
// its 닫기 closes that tab only, whichever tab is current.
#[test]
fn fr_l31_5_close_in_a_tabs_menu_closes_the_tab_under_the_press_only() {
    use dioxus_compose::html::PointerKind;
    let _guard = crate::app::services::test_guard();
    let all = ["/w/a.rs", "/w/b.rs", "/w/c.rs"];
    for (i, path) in all.into_iter().enumerate() {
        let mut page = page_with_three_tabs();
        let (_, boxes) = super::page::strip_boxes(super::shared().window, 3).expect("the strip is laid out");
        // 20 dp in: on the icon, away from the close button at the end.
        let (dx, dy) = (20.0_f32, 10.0_f32);
        let hit = page.dom.hit_test(boxes[i].left as f32 + dx, boxes[i].top as f32 + dy).expect("something is drawn there");
        let tab = tab_node(&page, path);
        assert!(is_inside(&page, hit, tab), "{path} is what the press finds");
        page.dom.pointer_event(tab, &PointerInput::new(PointerKind::ContextMenu, dx, dy));
        page.dom.render();
        assert_eq!(super::shared().tab_menu.peek().as_ref().map(|menu| menu.path.clone()).as_deref(), Some(path));

        let close = tab_menu_items(&page)[0];
        assert!(page.dom.click_node(close).is_some());
        page.dom.render();
        let left: Vec<String> = all.into_iter().filter(|p| *p != path).map(str::to_owned).collect();
        assert_eq!(tab_order(), left, "닫기 in the menu of {path}");
    }
}

#[test]
fn fr_l31_5_the_tab_menu_opened_by_key_stands_under_its_tab_and_escape_gives_the_tab_the_keyboard_back() {
    let _guard = crate::app::services::test_guard();
    let mut page = page_with_three_tabs();
    { let mut tabs = super::shared().tabs; tabs.write().activate("/w/c.rs"); }
    page.redraw();
    let _ = page.dom.layout(1280.0, 820.0, 1.0);
    let tab = tab_node(&page, "/w/c.rs");
    page.dom.focus(tab);
    page.dom.key_down(tab, Key::F10, Code::F10, Modifiers::SHIFT);
    page.dom.render();
    let (_, tabs) = super::page::strip_boxes(super::shared().window, 3).expect("the strip is laid out");
    let menu = super::shared().tab_menu.peek().clone().expect("the menu is open");
    assert_eq!((menu.path.as_str(), menu.x, menu.y), ("/w/c.rs", tabs[2].left, tabs[2].bottom));

    let items = tab_menu_items(&page);
    assert_eq!(page.dom.focused(), Some(items[0]), "the menu has the keyboard");
    page.dom.key_down(items[0], Key::ArrowDown, Code::ArrowDown, Modifiers::empty());
    page.dom.render();
    assert_eq!(page.dom.focused(), Some(items[1]), "Down moves to 다른 항목 닫기");

    page.dom.key_down(items[1], Key::Escape, Code::Escape, Modifiers::empty());
    page.dom.render();
    assert!(super::shared().tab_menu.peek().is_none(), "Escape closes the menu");
    assert_eq!(page.dom.focused(), Some(tab_node(&page, "/w/c.rs")));
}

#[test]
fn fr_l31_5_escape_closes_a_tab_menu_the_pointer_opened_and_gives_the_file_the_keyboard_back() {
    let _guard = crate::app::services::test_guard();
    let mut page = page_with_three_tabs();
    for on_page in [false, true] {
        let mut tab_menu = super::shared().tab_menu;
        tab_menu.set(Some(super::TabMenu { path: "/w/b.rs".into(), x: 340.0, y: 60.0, by_key: false }));
        page.redraw();
        page.sent();
        let at = if on_page { page.find("class", "ed").expect("the page's key listener (.ed)") } else { tab_menu_items(&page)[0] };
        page.dom.key_down(at, Key::Escape, Code::Escape, Modifiers::empty());
        page.dom.render();
        assert!(super::shared().tab_menu.peek().is_none(), "Escape on the page: {on_page}");
        assert_eq!(page.sent().iter().filter(|c| *c == "focus /w/a.rs").count(), 1, "the open file takes the keyboard");
        assert_eq!(super::shared().pending_focus.borrow_mut().take().as_deref(), Some("/w/a.rs"), "its editor as well, not the session alone");
    }
}

// FR-L31.29 (#1673): a tab closed from its menu leaves the keyboard in the editor of the current tab,
// and on the page when no file is left. It was lost with the menu, and no shortcut worked.
#[test]
fn fr_l31_29_closing_a_tab_from_its_menu_gives_the_keyboard_back() {
    let _guard = crate::app::services::test_guard();
    let mut page = page_with_three_tabs();
    for (generation, path) in [(1, "/w/a.rs"), (2, "/w/b.rs"), (3, "/w/c.rs")] {
        page.deliver(SessionUpdate::Opened { uri: UriComponents::remote("test", path), generation, text: "x".into(), language_id: "rust".into(), tab_width: 4 });
    }
    let s = super::shared();
    s.pending_focus.borrow_mut().take();
    let mut tab_menu = s.tab_menu;
    let mut choose = |page: &mut Page, path: &str, item: usize| {
        tab_menu.set(Some(super::TabMenu { path: path.into(), x: 340.0, y: 60.0, by_key: false }));
        page.redraw();
        let node = tab_menu_items(page)[item];
        page.dom.focus(node);
        s.pending_focus.borrow_mut().take();
        page.dom.click_node(node);
    };
    choose(&mut page, "/w/b.rs", 0);
    page.dom.render();
    assert_eq!(tab_order(), ["/w/a.rs", "/w/c.rs"]);
    assert_eq!(s.pending_focus.borrow_mut().take().as_deref(), Some("/w/a.rs"), "the editor of the current tab");

    // 모두 닫기 is the fourth item.
    choose(&mut page, "/w/a.rs", 3);
    page.dom.render();
    assert_eq!(tab_order(), Vec::<String>::new());
    page.press_chord(None, Action::Find, Code::KeyP);
    assert!(*s.palette_open.peek(), "the chord reaches the page");
}

// FR-L31.29 (#1673): the file tree's context menu has the keyboard while it is open. Escape closes it,
// in the menu and on the page, and the row it was opened on has the keyboard again.
#[test]
fn fr_l31_29_escape_closes_the_file_trees_menu_and_gives_the_row_the_keyboard_back() {
    use crate::app::ui::editor_tree_menu::{self as tm, TreeMenuAt};
    let _guard = crate::app::services::test_guard();
    let mut page = Page::open();
    page.click_row();
    let row = |page: &Page| page.find_where("the a.rs tree row", |id| page.attr(id, "role").as_deref() == Some("treeitem") && page.attr(id, "aria-label").as_deref() == Some("a.rs")).expect("the row");
    for (at, on_page) in [(TreeMenuAt::Keyboard, false), (TreeMenuAt::Pointer { x: 40.0, y: 200.0 }, false), (TreeMenuAt::Pointer { x: 40.0, y: 200.0 }, true)] {
        tm::open(at);
        page.redraw();
        let item = |page: &Page, label: &str| page.find("aria-label", label).unwrap_or_else(|| panic!("no item {label}"));
        assert_eq!(page.dom.focused(), Some(item(&page, "새 파일")), "{at:?}: the menu has the keyboard");
        page.dom.key_down(item(&page, "새 파일"), Key::ArrowDown, Code::ArrowDown, Modifiers::empty());
        page.dom.render();
        assert_eq!(page.dom.focused(), Some(item(&page, "새 폴더")), "{at:?}: Down");
        let node = if on_page { page.find("class", "ed").expect("the page's key listener (.ed)") } else { item(&page, "새 폴더") };
        page.dom.key_down(node, Key::Escape, Code::Escape, Modifiers::empty());
        page.dom.render();
        assert_eq!(tm::open_menu(), None, "{at:?}, on the page: {on_page}");
        assert_eq!(page.dom.focused(), Some(row(&page)), "{at:?}, on the page: {on_page}");
    }
    // 이름 바꾸기 opens a field, which keeps the keyboard.
    tm::open(TreeMenuAt::Keyboard);
    page.redraw();
    page.click("aria-label", "이름 바꾸기");
    let focused = page.dom.focused().expect("something has the keyboard");
    assert_ne!(focused, row(&page));
    assert!(super::shared().prompt.peek().is_some());
}

// FR-B5: two windows of one editor share the documents, so which one a window shows is its own
// tabs' business, not that of the document the session opened last.
#[test]
fn fr_b5_the_document_a_window_shows_is_the_one_of_its_current_tab() {
    let _guard = crate::app::services::test_guard();
    let mut page = page_with_three_tabs();
    for (generation, path) in [(1, "/w/a.rs"), (2, "/w/b.rs")] {
        page.deliver(SessionUpdate::Opened {
            uri: UriComponents::remote("test", path),
            generation,
            text: String::new(),
            language_id: "rust".into(),
            tab_width: 4,
        });
    }
    let s = super::shared();
    let shown = |s: &super::Shared| s.current_document(&s.bridge.borrow()).map(|d| d.uri.path.clone());
    assert_eq!(shown(&s).as_deref(), Some("/w/a.rs"), "b.rs opened last, a.rs is the current tab");
    let mut tabs = s.tabs;
    tabs.write().activate("/w/b.rs");
    assert_eq!(shown(&s).as_deref(), Some("/w/b.rs"));
    tabs.write().activate("/w/c.rs");
    assert_eq!(shown(&s), None, "c.rs is not open in the session");
}

/// The windows of an editor under test: the page (window 0 without a renderer) as the main one, and a
/// second window torn off it that shares its state and has no tab yet.
struct TwoWindows {
    page: Page,
    torn: super::Shared,
}

const TORN: u32 = 9_702;

impl TwoWindows {
    fn open() -> Self {
        use crate::app::open_editors;
        let mut page = page_with_three_tabs();
        for (generation, path) in [(1, "/w/a.rs"), (2, "/w/b.rs"), (3, "/w/c.rs")] {
            page.deliver(SessionUpdate::Opened { uri: UriComponents::remote("test", path), generation, text: "x".into(), language_id: "rust".into(), tab_width: 4 });
        }
        let _ = page.dom.layout(1280.0, 820.0, 1.0);
        let ui = crate::app::ui::coexist::shared_ui();
        let main = open_editors::OpenEditor::new(target());
        let second = main.torn_off(None);
        ui.editors.set(vec![main.clone(), second.clone()]);
        open_editors::register(0, main);
        open_editors::register(TORN, second);
        let torn = page.dom.virtual_dom_mut().in_scope(ScopeId::ROOT, || super::Shared {
            window: TORN,
            tabs: dioxus_compose::prelude::Signal::new_in_scope(crate::app::ui::editor::EditorTabs::default(), ScopeId::ROOT),
            pending_focus: Default::default(),
            ..super::shared()
        });
        super::SHARED.with_in(TORN, |s| *s.borrow_mut() = Some(torn.clone()));
        page.sent();
        Self { page, torn }
    }

    fn torn_tabs(&self) -> Vec<String> {
        self.torn.tabs.peek().paths().into_iter().map(str::to_owned).collect()
    }

    /// The keys of the windows the shell keeps.
    fn open_windows() -> usize {
        crate::app::ui::coexist::shared_ui().editors.get_untracked().len()
    }
}

impl Drop for TwoWindows {
    fn drop(&mut self) {
        crate::app::ui::coexist::shared_ui().editors.set(Vec::new());
        crate::app::open_editors::unregister(TORN);
        crate::app::open_editors::unregister(0);
    }
}

/// The torn-off window's page, drawn with the state it has.
fn torn_page(torn: &super::Shared) -> Page {
    super::SHARED.with(|s| *s.borrow_mut() = Some(torn.clone()));
    let mut dom = HtmlDom::new(super::page::torn_off_page);
    dom.render();
    Page { dom, commands: EditorHost::fake().1 }
}

// FR-L31.42, FR-B5: the menu beside the line numbers opens in the window that shows the file.
#[test]
fn fr_l31_42_a_torn_off_window_shows_the_breakpoint_menu_of_its_file() {
    let _guard = crate::app::services::test_guard();
    let mut w = TwoWindows::open();
    let main = super::shared();
    let moved = { let mut tabs = main.tabs; let tab = tabs.write().take("/w/b.rs"); tab.expect("b.rs") };
    { let mut tabs = w.torn.tabs; tabs.write().put(moved, 0); }
    crate::app::ui::editor_debug::open_gutter_menu(&w.torn, &UriComponents::remote("test", "/w/b.rs"), 1, 10.0, 10.0);
    w.page.redraw();
    assert_eq!(w.page.find("id", "debug-gutter-menu"), None, "the main window does not show that file");
    let torn = torn_page(&w.torn);
    super::SHARED.with(|s| *s.borrow_mut() = Some(main));
    assert!(torn.find("id", "debug-gutter-menu").is_some());
}

// FR-L31.29, FR-B5 (#1567): so has a torn-off window.
#[test]
fn fr_l31_29_a_torn_off_window_has_the_keyboard_before_any_press() {
    let _guard = crate::app::services::test_guard();
    let w = TwoWindows::open();
    let main = super::shared();
    let mut torn = torn_page(&w.torn);
    torn.press_chord(None, Action::Find, Code::KeyP);
    let opened = *w.torn.palette_open.peek();
    super::SHARED.with(|s| *s.borrow_mut() = Some(main));
    assert!(opened, "the chord reaches the page");
}

// NFR-L3 (#1585): a torn-off window's page shows the app's theme when it is drawn again.
#[test]
fn nfr_l3_a_torn_off_page_shows_the_apps_theme() {
    use crate::app::ui::theme::ThemePref;
    let _guard = crate::app::services::test_guard();
    let ui = crate::app::ui::coexist::shared_ui();
    let before = ui.theme_pref.get_untracked();
    ui.theme_pref.set(ThemePref::Light);
    let w = TwoWindows::open();
    let main = super::shared();
    let mut torn = torn_page(&w.torn);
    ui.theme_pref.set(ThemePref::Dark);
    torn.redraw();
    let page = torn.find_where("the page grid (.ed)", |id| torn.attr(id, "data-theme").is_some()).expect("the page grid (.ed)");
    assert_eq!(torn.attr(page, "data-theme").as_deref(), Some("dark"));
    super::SHARED.with(|s| *s.borrow_mut() = Some(main));
    ui.theme_pref.set(before);
}

impl TwoWindows {
    /// Moves the tab of `path` from the main window to the torn-off one.
    fn tear(&self, path: &str) {
        let tab = { let mut tabs = super::shared().tabs; let tab = tabs.write().take(path); tab.expect("the tab") };
        let mut tabs = self.torn.tabs;
        tabs.write().put(tab, 9);
    }

    /// The language features take `update`, as the host gives it to them.
    fn language(&mut self, update: crate::editor::language::LanguageUpdate) {
        self.page.host().state.lock().unwrap().language.apply(&SessionUpdate::Language(update));
        self.page.redraw();
    }

    /// Runs `check` on the torn-off window's page as it is now.
    fn torn_shows<R>(&self, check: impl FnOnce(&Page) -> R) -> R {
        let main = super::shared();
        // The page runs in window 0 here, so the two states change places while it is drawn.
        super::SHARED.with_in(TORN, |s| *s.borrow_mut() = Some(main.clone()));
        let page = torn_page(&self.torn);
        super::SHARED.with_in(TORN, |s| *s.borrow_mut() = Some(self.torn.clone()));
        super::SHARED.with(|s| *s.borrow_mut() = Some(main.clone()));
        let shown = check(&page);
        // The page takes window 0's state with it when it goes, so the main window's comes after.
        drop(page);
        super::SHARED.with(|s| *s.borrow_mut() = Some(main));
        shown
    }
}

fn place(path: &str) -> crate::editor::language::Location {
    let uri = serde_json::to_value(UriComponents::remote("test", path)).expect("a uri");
    crate::editor::language::Location::from_json(&serde_json::json!({
        "uri": uri, "range": {"startLineNumber": 1, "startColumn": 1, "endLineNumber": 1, "endColumn": 2}
    }))
    .expect("a location")
}

fn references_in(path: &str) -> crate::editor::language::LanguageUpdate {
    crate::editor::language::LanguageUpdate::Locations {
        uri: UriComponents::remote("test", path),
        feature: crate::editor::language::Feature::References,
        origin: Default::default(),
        locations: vec![place("/w/a.rs"), place("/w/b.rs")],
    }
}

// FR-B5: a list asked for in a torn-off window opens there only. In the main window it would take
// the keyboard from the code and cover the page.
#[test]
fn fr_b5_a_list_asked_for_in_a_torn_off_window_opens_there_only() {
    let _guard = crate::app::services::test_guard();
    let mut w = TwoWindows::open();
    w.tear("/w/b.rs");
    w.language(references_in("/w/b.rs"));
    assert_eq!(w.page.find("role", "dialog"), None, "the main window shows no list");
    assert!(w.torn_shows(|page| page.find("role", "dialog").is_some()));
}

#[test]
fn fr_b5_a_list_asked_for_in_the_main_window_opens_there_only() {
    let _guard = crate::app::services::test_guard();
    let mut w = TwoWindows::open();
    w.tear("/w/b.rs");
    w.language(references_in("/w/a.rs"));
    assert!(w.page.find("role", "dialog").is_some());
    assert_eq!(w.torn_shows(|page| page.find("role", "dialog")), None, "the torn-off window shows no list");
}

#[test]
fn fr_b5_the_parameter_hint_and_its_escape_belong_to_the_window_of_its_file() {
    use crate::app::ui::editor_language::{view::dismiss_hint, LanguageState};
    let _guard = crate::app::services::test_guard();
    let mut w = TwoWindows::open();
    w.tear("/w/b.rs");
    w.language(crate::editor::language::LanguageUpdate::SignatureHelp {
        uri: UriComponents::remote("test", "/w/b.rs"),
        help: LanguageState::sample_signature(),
    });
    assert_eq!(w.page.find("aria-label", "매개변수 정보"), None, "the main window shows no hint");
    assert!(w.torn_shows(|page| page.find("aria-label", "매개변수 정보").is_some()));
    assert!(!dismiss_hint(&super::shared()), "Escape in the main window leaves the other window's hint");
    assert!(dismiss_hint(&w.torn));
}

#[test]
fn fr_b5_a_definition_opens_in_the_window_it_was_asked_from() {
    let _guard = crate::app::services::test_guard();
    let mut w = TwoWindows::open();
    w.tear("/w/b.rs");
    w.language(crate::editor::language::LanguageUpdate::Locations {
        uri: UriComponents::remote("test", "/w/b.rs"),
        feature: crate::editor::language::Feature::Definition,
        origin: Default::default(),
        locations: vec![place("/w/new.rs")],
    });
    assert_eq!(w.torn_tabs(), ["/w/b.rs", "/w/new.rs"]);
    assert_eq!(tab_order(), ["/w/a.rs", "/w/c.rs"]);
}

// FR-L31.42, FR-B5: the answer to a debug hover comes to the main window's page, which applies the
// session's updates, and goes from there to the window whose pointer asked.
#[test]
fn fr_l31_42_a_torn_off_window_shows_the_debug_hover_of_its_file() {
    use crate::app::ui::editor_debug_hover::view;
    use crate::editor::debugger::{DebugRequest, DebugUpdate, EvalResult, FrameInfo, SessionInfo, SessionState};
    let _guard = crate::app::services::test_guard();
    let mut w = TwoWindows::open();
    w.tear("/w/b.rs");
    let file = UriComponents::remote("test", "/w/b.rs");
    let session = SessionInfo {
        id: "s".into(),
        name: "test".into(),
        debug_type: "lldb".into(),
        request: "launch".into(),
        parent: None,
        state: SessionState::Stopped { reason: "breakpoint".into(), thread_id: Some(1), description: None, text: None },
        thread_id: Some(1),
        frame_id: Some(10),
        can_set_variables: false,
        no_debug: false,
    };
    w.page.deliver(SessionUpdate::Debug(DebugUpdate::Sessions { sessions: vec![session], active: Some("s".into()) }));
    let frame = FrameInfo { id: 10, name: "main".into(), uri: Some(file.clone()), source_name: None, line: 1, column: 1, hint: None };
    w.page.deliver(SessionUpdate::Debug(DebugUpdate::CallStack { session: "s".into(), thread_id: 1, frames: vec![frame], total_frames: Some(1) }));
    w.page.sent();

    let rest = crate::editor::widget::HoverPhase::Rest;
    assert!(view::code_hover(&w.torn, &file, 0, crate::editor::WidgetPos::new(0, 0), rest, false), "the debug hover takes the rest");
    let mut asked = None;
    while let Ok(command) = w.page.commands.try_recv() {
        if let HostCommand::Debug(DebugRequest::Hover { id, .. }) = command {
            asked = Some(id);
        }
    }
    let result = Ok(EvalResult { result: "42".into(), type_name: None, variables_reference: 0 });
    w.page.deliver(SessionUpdate::Debug(DebugUpdate::Evaluated { id: asked.expect("a hover request"), session: "s".into(), result }));
    for window in [0, TORN] {
        view::placed(window, compose_rust::code::CodeRect::new(40.0, 60.0, 2.0, 18.0));
    }
    w.page.redraw();
    assert_eq!(w.page.find("id", "debug-hover"), None, "the main window's pointer asked for nothing");
    assert!(w.torn_shows(|page| page.find("id", "debug-hover").is_some() && page.text().contains("42")));

    // Alt: the key alone leaves the card, and the rest the editor says again with it takes it away.
    let alt = compose_rust::KeyEvent::new(compose_rust::Key::Other, false, false, true, false).with_details(false, 0xE2, "Alt");
    view::code_key(&w.torn, &alt);
    assert!(w.torn_shows(|page| page.find("id", "debug-hover").is_some()));
    assert!(!view::code_hover(&w.torn, &file, 0, crate::editor::WidgetPos::new(0, 0), rest, true), "the language hover takes it");
    assert_eq!(w.torn_shows(|page| page.find("id", "debug-hover")), None);
}

#[test]
fn fr_b5_a_drag_past_the_strip_moves_the_tab_to_a_window_under_the_pointer() {
    let _guard = crate::app::services::test_guard();
    let mut w = TwoWindows::open();
    let _ = drag_tab(&mut w.page, "/w/b.rs", 0.0, 300.0);
    assert_eq!(tab_order(), ["/w/a.rs", "/w/c.rs"]);
    let editors = crate::app::ui::coexist::shared_ui().editors.get_untracked();
    let opened = editors.last().expect("the new window");
    let auxiliary = opened.auxiliary.as_ref().expect("a torn-off window");
    assert_eq!(auxiliary.main, editors[0].key);
    let drag = auxiliary.drag.expect("the window follows the pointer");
    assert_eq!(drag.pointer_id, 1);
    assert!(drag.anchor_x > 10.0 && drag.anchor_y > 10.0, "the pointer stays on the tab: {drag:?}");
    let handed = crate::app::ui::editor_torn::take_handed(opened.key).expect("the tab waits for its window");
    assert_eq!(handed.tab.path(), "/w/b.rs");
    assert!(!w.page.sent().contains(&"close /w/b.rs".to_owned()), "the document stays open in the session");
}

#[test]
fn fr_b5_the_only_tab_of_the_main_window_stays() {
    let _guard = crate::app::services::test_guard();
    let _w = TwoWindows::open();
    let s = super::shared();
    let mut tabs = s.tabs;
    tabs.write().close("/w/b.rs");
    tabs.write().close("/w/c.rs");
    assert!(!crate::app::ui::editor_torn::tear_off(&s, "/w/a.rs", Some((1, crate::app::ui::editor_windows::Point::new(1.0, 1.0)))));
    assert_eq!(tab_order(), ["/w/a.rs"]);
    assert_eq!(TwoWindows::open_windows(), 2);
}

#[test]
fn fr_b6_a_window_dropped_on_the_strip_gives_its_tab_and_closes() {
    use compose_rust::windows::{WindowDragOver, WindowDragOverKind};
    let _guard = crate::app::services::test_guard();
    let mut w = TwoWindows::open();
    let moved = { let mut tabs = super::shared().tabs; let tab = tabs.write().take("/w/c.rs"); tab.expect("c.rs") };
    { let mut tabs = w.torn.tabs; tabs.write().put(moved, 0); }
    w.page.redraw();
    let _ = w.page.dom.layout(1280.0, 820.0, 1.0);
    let (strip, tabs) = super::page::strip_boxes(0, 2).expect("the strip is laid out");
    let over = |kind, x: f64, y: f64| crate::app::ui::editor_torn::dragged_over(0, WindowDragOver { kind, window: TORN, x: x as f32, y: y as f32 });
    let y = strip.top + 10.0;

    over(WindowDragOverKind::Move, tabs[0].left + 1.0, y);
    assert_eq!(*super::shared().tab_drop.peek(), Some(0));
    over(WindowDragOverKind::Leave, 0.0, 0.0);
    assert_eq!(*super::shared().tab_drop.peek(), None);
    over(WindowDragOverKind::Drop, tabs[0].left + 1.0, strip.bottom + 200.0);
    assert_eq!(w.torn_tabs(), ["/w/c.rs"], "a drop beside the strip changes nothing");

    over(WindowDragOverKind::Drop, tabs[0].left + 1.0, y);
    assert_eq!(tab_order(), ["/w/c.rs", "/w/a.rs", "/w/b.rs"]);
    assert_eq!(super::shared().tabs.peek().current_path(), Some("/w/c.rs"));
    assert_eq!(TwoWindows::open_windows(), 1, "the emptied window closed");
}

#[test]
fn fr_b5_closing_a_torn_off_window_gives_its_unsaved_tabs_back() {
    let _guard = crate::app::services::test_guard();
    let mut w = TwoWindows::open();
    for path in ["/w/b.rs", "/w/c.rs"] {
        let tab = { let mut tabs = super::shared().tabs; let tab = tabs.write().take(path); tab.expect("the tab") };
        let mut tabs = w.torn.tabs;
        tabs.write().put(tab, 9);
    }
    w.page.deliver(SessionUpdate::Dirty { uri: UriComponents::remote("test", "/w/c.rs"), dirty: true });
    w.page.sent();
    crate::app::ui::coexist::shared_ui().close_editor(TORN);
    assert_eq!(tab_order(), ["/w/a.rs", "/w/c.rs"]);
    let sent = w.page.sent();
    assert!(sent.contains(&"close /w/b.rs".to_owned()) && !sent.contains(&"close /w/c.rs".to_owned()), "{sent:?}");
    assert_eq!(TwoWindows::open_windows(), 1);
}

#[test]
fn fr_b5_closing_the_main_window_closes_its_torn_off_windows() {
    let _guard = crate::app::services::test_guard();
    let _w = TwoWindows::open();
    crate::app::ui::coexist::shared_ui().close_editor(0);
    assert_eq!(TwoWindows::open_windows(), 0);
}

#[test]
fn fr_b5_a_file_open_in_another_window_is_shown_there() {
    let _guard = crate::app::services::test_guard();
    let w = TwoWindows::open();
    let tab = { let mut tabs = super::shared().tabs; let tab = tabs.write().take("/w/b.rs"); tab.expect("b.rs") };
    { let mut tabs = w.torn.tabs; tabs.write().put(tab, 0); }
    super::shared().pending_focus.borrow_mut().take();
    let shown = super::page::open_tab_file(&super::shared(), "/w/b.rs");
    assert_eq!(shown.window, TORN);
    // FR-L31.29: the keyboard is asked for in the window that shows the file, not in this one.
    assert_eq!(w.torn.pending_focus.borrow().as_deref(), Some("/w/b.rs"));
    assert_eq!(super::shared().pending_focus.borrow().as_deref(), None);
    // FR-L31.42: 편집 on a breakpoint of that file leaves the keyboard to the condition field.
    let edit = crate::app::ui::editor_debug_view::ViewAction::EditBreakpoint { id: "bp".into(), uri: UriComponents::remote("test", "/w/b.rs"), line: 1 };
    crate::app::ui::editor_debug_view::act(&super::shared(), edit);
    assert_eq!(w.torn.pending_focus.borrow().as_deref(), None, "the file's editor does not take the keyboard");
    assert_eq!(tab_order(), ["/w/a.rs", "/w/c.rs"], "one tab per file in the whole editor");
}

#[test]
fn fr_b7_the_tab_menu_offers_what_the_window_can_do() {
    use crate::app::ui::editor::TabMenuItem;
    let _guard = crate::app::services::test_guard();
    let w = TwoWindows::open();
    let main = super::shared();
    assert_eq!(crate::app::ui::editor_torn::menu_items(&main, "/w/b.rs"), [(TabMenuItem::NewWindow, true)]);
    let tab = { let mut tabs = main.tabs; let tab = tabs.write().take("/w/b.rs"); tab.expect("b.rs") };
    { let mut tabs = w.torn.tabs; tabs.write().put(tab, 0); }
    assert_eq!(
        crate::app::ui::editor_torn::menu_items(&w.torn, "/w/b.rs"),
        [(TabMenuItem::NewWindow, false), (TabMenuItem::MainWindow, true)]
    );
    assert!(crate::app::ui::editor_torn::merge_into_main(&w.torn, "/w/b.rs"));
    assert_eq!(main.pending_focus.borrow().as_deref(), Some("/w/b.rs"), "the keyboard goes with the tab (FR-L31.29)");
    assert_eq!(tab_order(), ["/w/a.rs", "/w/c.rs", "/w/b.rs"]);
    assert_eq!(TwoWindows::open_windows(), 1);
}

// The terminal is in the main window only. Its cursor is an outline while a torn-off window has the
// keys, and its paste question stops nothing in that window.
#[test]
fn fr_l31_21_a_torn_off_window_leaves_the_terminal_to_the_main_one() {
    use crate::app::open_editors;
    let _guard = crate::app::services::test_guard();
    let _w = TwoWindows::open();
    let main = super::shared();
    let editors = crate::app::ui::coexist::shared_ui().editors.get_untracked();
    let (main_key, torn_key) = (editors[0].key, editors[1].key);
    open_editors::set_active(main_key, false);
    open_editors::set_active(torn_key, true);
    assert!(!open_editors::is_active(), "the torn-off window has the keys, not the terminal's");
    open_editors::set_active(torn_key, false);
    assert!(!open_editors::is_active(), "the state of one window is not the other's");
    open_editors::set_active(main_key, true);
    assert!(open_editors::is_active());

    // The state the torn-off page starts with, made as its own first render makes it.
    let mut dom = dioxus_core::VirtualDom::new(|| {
        let torn = crate::app::ui::coexist::shared_ui().editors.get_untracked()[1].clone();
        assert!(super::init_torn_off(&torn));
        dioxus_core::VNode::empty()
    });
    dom.rebuild_in_place();
    let torn = super::shared();
    super::SHARED.with(|s| *s.borrow_mut() = Some(main.clone()));
    let mut question = main.term_paste_confirm;
    question.write().ask("one\ntwo".into());
    assert!(super::page::modal_up(&main));
    assert!(!super::page::modal_up(&torn), "its menu still opens");
}
