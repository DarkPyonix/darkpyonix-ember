//! What is typed in the editor's terminal panel reaches the shell (#1491), from the reports a
//! renderer sends to the bytes on the attach socket: a press on the panel asks the renderer to
//! focus it, and the keys and the text the renderer then reports on that box are sent. The server is a mock of
//! the terminal routes that keeps the bytes it is sent.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::routing::get;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use dioxus_compose::Host;
use dioxus_compose::html::prelude::*;
use dioxus_compose::html::prelude::dioxus_signals::ReadableExt;
use dioxus_compose::protocol::{HostEvent, Mutation, PropertyValue, decode_batch};
use dioxus_compose::schema::{EventPayload, Key as WireKey, Modifier, PointerKind, PointerType, PropertyKind, WheelDeltaMode};
use serde_json::json;

use crate::app::editor_host::EditorHost;
use crate::app::terminal_input::{WARN_CANCEL, WARN_PASTE, WARN_SINGLE_LINE};
use crate::app::ui::editor::EditorTarget;

const FOLDER: &str = "/w";
const PROMPT: &str = "ready$";

thread_local! {
    static HOST: RefCell<Option<EditorHost>> = const { RefCell::new(None) };
    static URL: RefCell<String> = const { RefCell::new(String::new()) };
}

/// The terminal panel alone, in the page's shared state and with the page's own handlers.
fn app() -> Element {
    super::init(EditorTarget {
        project: String::new(),
        folder: FOLDER.into(),
        endpoint: String::new(),
        ose_path: String::new(),
        ticket: String::new(),
        server_url: URL.with(|u| u.borrow().clone()),
        computer: "local".into(),
        relay: String::new(),
        session: String::new(),
        vscode: false,
    });
    let fake = HOST.with(|h| h.borrow().clone()).expect("fake host installed");
    super::SHARED.with(|s| s.borrow_mut().as_mut().expect("workbench initialized").host = fake);
    let shared = super::shared();
    // The panel is drawn again when a frame of the terminal arrives, as in the page.
    let _ = *shared.revision.read();
    rsx! {
        div { style: "position:absolute; left:0; top:0; width:600px; height:400px; display:flex; flex-direction:column;",
            {super::page::terminal_body(&shared)}
        }
        {super::page::paste_confirm_sheet(&shared)}
    }
}

/// Starts the mock server and returns the bytes its shell was sent.
fn shell() -> Arc<Mutex<Vec<u8>>> {
    shell_with(Vec::new(), false)
}

/// The mock server, which sends `frames` after the screen and then, with `drops`, ends the stream.
fn shell_with(frames: Vec<serde_json::Value>, drops: bool) -> Arc<Mutex<Vec<u8>>> {
    let typed: Arc<Mutex<Vec<u8>>> = Arc::default();
    let log = typed.clone();
    let key = crate::app::terminal_list::tab_key("", FOLDER, 0);
    let list = json!([{
        "id": "t1", "title": "zsh", "origin": crate::app::terminal_list::EDITOR_ORIGIN,
        "state": "running", "key": key, "size": { "rows": 24, "cols": 80 },
    }]);
    let router = axum::Router::new()
        .route("/api/computers/local/terms", get(move || async move { axum::Json(list) }))
        .route(
            "/api/computers/local/terms/t1/attach",
            get(move |ws: WebSocketUpgrade| async move {
                ws.on_upgrade(move |mut socket| async move {
                    let size = json!({ "rows": 24, "cols": 80 });
                    let screen = STANDARD.encode(PROMPT);
                    let first = [
                        json!({ "type": "attached", "client": 1, "term": { "size": size } }),
                        json!({ "type": "snapshot", "size": size, "data": screen }),
                    ];
                    for frame in first.into_iter().chain(frames) {
                        if socket.send(Message::Text(frame.to_string().into())).await.is_err() {
                            return;
                        }
                    }
                    if drops {
                        return;
                    }
                    while let Some(Ok(message)) = socket.recv().await {
                        let Message::Text(text) = message else { continue };
                        let frame: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
                        if frame["type"] == "input" {
                            let bytes = STANDARD.decode(frame["data"].as_str().unwrap()).unwrap();
                            log.lock().unwrap().extend(bytes);
                        }
                    }
                })
            }),
        );
    let rt = &crate::app::services::services().rt;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    URL.with(|u| *u.borrow_mut() = format!("http://{}", listener.local_addr().unwrap()));
    rt.spawn(async move { axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), router).await });
    HOST.with(|h| *h.borrow_mut() = Some(EditorHost::fake().0));
    typed
}

/// Waits until the shell was sent exactly `want` since the test began.
#[track_caller]
fn sent(typed: &Mutex<Vec<u8>>, want: &[u8]) {
    let end = Instant::now() + Duration::from_secs(10);
    while typed.lock().unwrap().len() < want.len() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    let got = typed.lock().unwrap().clone();
    assert_eq!(String::from_utf8_lossy(&got), String::from_utf8_lossy(want));
}

/// The values kept per window go with the page, as when its window closes.
struct Window;

impl Drop for Window {
    fn drop(&mut self) {
        crate::app::open_editors::release(crate::app::open_editors::current());
    }
}

/// The host of the panel, and what its batches told the renderer.
struct Panel {
    host: Host,
    frame: u64,
    handlers: BTreeMap<(u32, u32), (PropertyKind, u64)>,
    drawn: String,
    /// The click handler of each node that takes clicks.
    clickable: BTreeMap<u32, u64>,
    parents: BTreeMap<u32, u32>,
    /// The text or the accessible name of a node.
    names: Vec<(u32, String)>,
    focus: Vec<u32>,
    clipboard: Vec<u32>,
    _window: Window,
}

impl Panel {
    /// The panel once its terminal is attached and drawn.
    fn open() -> Panel {
        let mut host = Host::html(app, super::page::config);
        let first = host.rebuild().expect("rebuild").to_vec();
        let mut panel = Panel {
            host,
            frame: 0,
            handlers: BTreeMap::new(),
            drawn: String::new(),
            clickable: BTreeMap::new(),
            parents: BTreeMap::new(),
            names: Vec::new(),
            focus: Vec::new(),
            clipboard: Vec::new(),
            _window: Window,
        };
        panel.read(&first);
        panel.draw_until(PROMPT);
        panel
    }

    fn read(&mut self, batch: &[u8]) {
        for record in decode_batch(batch).expect("decode") {
            self.drawn.push_str(&format!("{record:?}\n"));
            match record {
                Mutation::Insert { parent_id, node_id, .. } => {
                    self.parents.insert(node_id, parent_id);
                }
                Mutation::SetProp { node_id, property: PropertyKind::Text | PropertyKind::AccessibleName, value: PropertyValue::String(name) } => {
                    self.names.push((node_id, name.to_owned()));
                }
                Mutation::SetProp { node_id, property, value } => {
                    let slot = (node_id, property as u32);
                    match value {
                        PropertyValue::Integer(value) => self.handlers.insert(slot, (property, value as u64)),
                        _ => self.handlers.remove(&slot),
                    };
                }
                Mutation::SetModifier { node_id, modifier: Modifier::Clickable { handler_id }, .. } => {
                    self.clickable.insert(node_id, handler_id);
                }
                Mutation::RequestFocus { node_id } => self.focus.push(node_id),
                Mutation::ReadClipboard { request } => self.clipboard.push(request),
                _ => {}
            }
        }
    }

    /// Draws frames until a batch since the last call holds `text`.
    #[track_caller]
    fn draw_until(&mut self, text: &str) {
        let end = Instant::now() + Duration::from_secs(10);
        while !self.drawn.contains(text) {
            assert!(Instant::now() < end, "{text:?} is not drawn");
            std::thread::sleep(Duration::from_millis(5));
            self.frame += 16_000_000;
            let batch = self.host.render_frame(self.frame).expect("render").to_vec();
            self.read(&batch);
        }
    }

    /// Draws frames until the renderer is asked to focus `node`.
    #[track_caller]
    fn focus_until(&mut self, node: u32) {
        let end = Instant::now() + Duration::from_secs(10);
        while self.focus.last() != Some(&node) {
            assert!(Instant::now() < end, "the focus is asked for {:?}, not {node}", self.focus);
            std::thread::sleep(Duration::from_millis(5));
            self.frame += 16_000_000;
            let batch = self.host.render_frame(self.frame).expect("render").to_vec();
            self.read(&batch);
        }
    }

    /// Whether the text or the name `name` is drawn inside `ancestor`.
    #[track_caller]
    fn is_inside(&self, name: &str, ancestor: u32) -> bool {
        let (node, _) = self.names.iter().rev().find(|(_, n)| n.contains(name)).unwrap_or_else(|| panic!("{name} is not drawn"));
        std::iter::successors(Some(*node), |node| self.parents.get(node).copied()).any(|node| node == ancestor)
    }

    /// Clicks the button named `name`, drawn since the last paste. A button is found by its name and
    /// not by its place: a node whose modifiers move, as when it takes the focus, is told to the
    /// renderer again.
    #[track_caller]
    fn click(&mut self, name: &str) {
        let button = self.names.iter().filter(|(_, n)| n == name).find_map(|(node, _)| {
            std::iter::successors(Some(*node), |node| self.parents.get(node).copied())
                .find_map(|node| self.clickable.get(&node).map(|handler| (node, *handler)))
        });
        let (node, handler) = button.unwrap_or_else(|| panic!("no button is named {name}"));
        self.send(node, handler, EventPayload::Clicked);
    }

    /// Sends a report and returns the page's answer: 1 when it used the event.
    fn send(&mut self, node: u32, handler: u64, payload: EventPayload<'_>) -> i64 {
        let (batch, answer) = self.host.dispatch(HostEvent::new(node, handler, payload)).expect("dispatch");
        let batch = batch.to_vec();
        self.read(&batch);
        answer
    }

    /// Presses the panel's output area and returns the box the renderer is asked to focus.
    #[track_caller]
    fn press(&mut self) -> u32 {
        // The page's stylesheets use `:hover`, so its root also hears the pointer enter and leave.
        let kinds = [PointerKind::Enter, PointerKind::Leave, PointerKind::Down, PointerKind::Up, PointerKind::Cancel];
        let mask = kinds.iter().fold(0, |mask, kind| mask | 1 << (*kind as u32 - 1));
        let roots: Vec<u32> = self
            .handlers
            .iter()
            .filter(|(_, (property, held))| *property == PropertyKind::PointerKinds && held & mask == mask)
            .map(|((node, _), _)| *node)
            .collect();
        assert_eq!(roots.len(), 1, "the page's root takes the presses that move the focus");
        let handler = self.handlers[&(roots[0], PropertyKind::OnPointer as u32)].1;
        self.focus.clear();
        self.send(
            roots[0],
            handler,
            EventPayload::Pointer {
                kind: PointerKind::Down,
                pointer_id: 1,
                pointer_type: PointerType::Mouse,
                x: 300.0,
                y: 300.0,
                buttons: 1,
                button: 1,
                modifiers: 0,
                click_count: 1,
                delta_x: 0.0,
                delta_y: 0.0,
                delta_mode: WheelDeltaMode::Pixel,
                timestamp_nanos: 0,
            },
        );
        assert_eq!(self.focus.len(), 1, "a press on the panel focuses it");
        self.focus[0]
    }

    /// A key as the renderer reports it on the box it gave the focus.
    fn key(&mut self, node: u32, key: WireKey, text: &str, meta_key: bool) -> i64 {
        let handler = self.handlers.get(&(node, PropertyKind::OnKeyDown as u32)).expect("the focused box takes keys").1;
        let payload = EventPayload::KeyDown { key, shift_key: false, ctrl_key: false, alt_key: false, meta_key, repeat: false, code: 0, text };
        self.send(node, handler, payload)
    }

    /// What the input method of the focused box reports: 0 a composition starts, 1 it changes, 2 it
    /// ends with `text`, 3 `text` without a composition.
    fn input_method(&mut self, node: u32, phase: u32, text: &str) {
        let handler = self.handlers.get(&(node, PropertyKind::OnTextInput as u32)).expect("the focused box takes text").1;
        self.send(node, handler, EventPayload::TextInput { phase, text });
    }

    /// A typed letter: its key goes on to the input method, which gives the letter back.
    #[track_caller]
    fn letter(&mut self, node: u32, letter: &str) {
        assert_eq!(self.key(node, WireKey::Other, letter, false), 0, "the key goes on to the input method");
        self.input_method(node, 3, letter);
    }

    /// ⌘V with `text` on the clipboard.
    #[track_caller]
    fn paste(&mut self, node: u32, text: &str) {
        self.clipboard.clear();
        self.key(node, WireKey::Other, "v", true);
        assert_eq!(self.clipboard.len(), 1, "the chord reads the clipboard once");
        let request = self.clipboard[0];
        self.drawn.clear();
        self.clickable.clear();
        self.names.clear();
        let status = dioxus_compose::clipboard::read_status::TEXT;
        self.send(0, 0, EventPayload::ClipboardText { request, status, len: text.len() as u32, text });
    }
}

#[test]
fn fr_l31_21_a_press_focuses_the_terminal_and_typed_keys_reach_the_shell() {
    let _guard = crate::app::services::test_guard();
    let typed = shell();
    let mut panel = Panel::open();
    let terminal = panel.press();
    for letter in ["l", "s"] {
        panel.letter(terminal, letter);
    }
    panel.key(terminal, WireKey::Enter, "Enter", false);
    sent(&typed, b"ls\r");
}

#[test]
fn fr_l31_21_a_paste_reaches_the_shell_and_several_lines_ask_first() {
    let _guard = crate::app::services::test_guard();
    let typed = shell();
    let mut panel = Panel::open();
    let terminal = panel.press();
    panel.paste(terminal, "echo 한글");
    sent(&typed, "echo 한글".as_bytes());

    panel.paste(terminal, "one\ntwo");
    panel.draw_until("터미널에 텍스트 2줄을 붙여넣으시겠습니까?");
    sent(&typed, "echo 한글".as_bytes());
    panel.click(WARN_PASTE);
    sent(&typed, "echo 한글one\rtwo".as_bytes());
}

/// A Korean composition reaches the shell as its committed text, once: the key that starts it is
/// left to the input method, and neither the letters on the way nor the keys during it are sent.
#[test]
fn fr_l31_21_a_korean_composition_sends_only_the_committed_text() {
    let _guard = crate::app::services::test_guard();
    let typed = shell();
    let mut panel = Panel::open();
    let terminal = panel.press();
    assert_eq!(panel.key(terminal, WireKey::Other, "g", false), 0, "the key goes on to the input method");
    panel.input_method(terminal, 0, "");
    for text in ["ㅎ", "하", "한"] {
        panel.input_method(terminal, 1, text);
    }
    panel.key(terminal, WireKey::Other, "s", false);
    panel.input_method(terminal, 2, "한");
    panel.letter(terminal, "!");
    assert_eq!(panel.key(terminal, WireKey::Enter, "Enter", false), 1, "Return is the terminal's own");
    sent(&typed, "한!\r".as_bytes());
}

/// The text being composed is drawn as it changes, and is gone once the composition ended.
#[test]
fn fr_l31_21_the_composed_text_is_drawn_while_it_changes() {
    let _guard = crate::app::services::test_guard();
    let typed = shell();
    let mut panel = Panel::open();
    let terminal = panel.press();
    panel.input_method(terminal, 0, "");
    for text in ["ㅎ", "하", "한"] {
        panel.drawn.clear();
        panel.input_method(terminal, 1, text);
        panel.draw_until(text);
    }
    assert!(typed.lock().unwrap().is_empty(), "nothing is sent while composing");
    panel.input_method(terminal, 2, "한");
    sent(&typed, "한".as_bytes());
}

/// The question takes the focus from the terminal, and each answer gives it back.
#[test]
fn fr_l31_21_every_answer_to_the_paste_question_focuses_the_terminal_again() {
    let _guard = crate::app::services::test_guard();
    let typed = shell();
    let mut panel = Panel::open();
    let terminal = panel.press();
    assert!(super::page::terminal_has_focus());
    for (button, sends) in [(WARN_PASTE, "one\rtwo"), (WARN_SINGLE_LINE, "onetwo"), (WARN_CANCEL, "")] {
        typed.lock().unwrap().clear();
        panel.paste(terminal, "one\ntwo");
        panel.draw_until("터미널에 텍스트 2줄을 붙여넣으시겠습니까?");
        assert!(!super::page::terminal_has_focus(), "the question has the focus");
        panel.focus.clear();
        panel.click(button);
        panel.focus_until(terminal);
        assert!(super::page::terminal_has_focus());
        sent(&typed, sends.as_bytes());
    }
}

/// The notices are beside the terminal's rows and not among them, so none of the rows is pushed
/// out of the panel (FR-L31.20).
#[test]
fn fr_l31_20_the_control_and_the_connection_notices_are_not_in_the_panel() {
    let _guard = crate::app::services::test_guard();
    let control = json!({ "type": "control", "controller": { "client": 2, "device": "맥북" } });
    for (frames, drops, text) in [(vec![control], false, "다른 기기가 입력 중입니다: 맥북"), (Vec::new(), true, "터미널 연결이 끊어졌습니다")] {
        let _typed = shell_with(frames, drops);
        let mut panel = Panel::open();
        panel.draw_until(text);
        let terminal = panel.press();
        assert!(panel.is_inside(PROMPT, terminal), "the rows are in the panel");
        assert!(!panel.is_inside(text, terminal), "{text}");
    }
}
