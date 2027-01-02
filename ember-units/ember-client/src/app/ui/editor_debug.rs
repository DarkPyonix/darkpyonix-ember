//! The editor's launch picker, debug controls and source breakpoint gutter (FR-L31.42).
//!
//! The top bar keeps the task runner's 실행 and puts 디버깅 시작 beside it, as Code-OSS keeps
//! Run Task and Start Debugging apart: 디버깅 시작 (F5) starts the configuration chosen in the
//! 실행 구성 picker, and F5 on a stopped session continues it. The sessions, the stopped line
//! and the breakpoints come from the widget bridge ([`crate::editor::DebugView`]), which keeps
//! them from the session's debug updates.
//!
//! A thread that stops opens the file of its top frame, scrolls to the line and tints it
//! ([`stopped_line_decorations`]), as Code-OSS's `focusStackFrame` and its
//! `debug-top-stack-frame-line` decoration do; a frame selected below the top one gets a tint
//! and an arrow of its own (`debug-focused-stack-frame-line`). F5, Shift+F5 and Ctrl+F5 (Run
//! Without Debugging, a start with `noDebug`) also come from the focused code editor
//! ([`code_key_action`]), which keeps the keys it does not pass on. The `preLaunchTask` and
//! `postDebugTask` go through the task runner ([`super::editor_debug_tasks`]).
//!
//! The breakpoint registry is kept per workspace as it changes ([`store`], Code-OSS's
//! `DebugStorage`), and put back when the session connects. The debug hover is
//! [`super::editor_debug_hover`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use compose_rust::PointerKind;
use compose_rust::code::{CodePointer, CodeRect, Decoration, Decorations, GutterDecoration, GutterDecorations};
use compose_rust::schema::ColorRole;
use dioxus_compose::html::prelude::dioxus_elements::Key;
use dioxus_compose::html::prelude::*;
use dioxus_compose::prelude::{Props, component};
use dioxus_core::{EventHandler, use_hook};
use dioxus_signals::{ReadableExt, Signal, WritableExt};
use crate::editor::settings::KeybindingRule;
use crate::editor::{DebugView, StoppedLocation};
use crate::editor::debugger::{
    ConfigInfo, ConfigSelector, DebugRequest, DebugUpdate, SessionInfo, SessionState,
    SourceBreakpoint,
};
use crate::editor::debugger::storage::StoredBreakpoints;
use crate::editor_conn::uri::UriComponents;

use super::editor_language::PaneBox;
use super::editor_settings::{KeyResolution, resolve_key};
use super::editor_workbench::{Shared, page::icon_tone};
use super::keymap::{Action, Keymap, Os};
use super::workspace_trust::{Restricted, view::blocked};
use crate::app::editor_host::{BreakpointLine, HostCommand, source_line};

/// What the breakpoint editor edits.
#[derive(Debug, Clone, PartialEq)]
enum Editing {
    /// The breakpoint with this id.
    Breakpoint(String),
    /// A breakpoint that is added when the editor is saved (Code-OSS Add Conditional Breakpoint,
    /// Add Logpoint and Add Triggered Breakpoint), with the keyboard in the field `first`. `line`
    /// is counted from 1.
    New { uri: UriComponents, line: u32, first: Field },
}

/// The fields of the breakpoint editor (Code-OSS `BreakpointWidgetContext`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Condition,
    HitCount,
    Log,
    Trigger,
}

impl Field {
    /// The one a breakpoint's editor opens in: what the breakpoint uses.
    fn of(breakpoint: &SourceBreakpoint) -> Self {
        let (condition, hit) = (breakpoint.condition.is_some(), breakpoint.hit_condition.is_some());
        if !condition && !hit && breakpoint.log_message.is_some() {
            Self::Log
        } else if !condition && hit {
            Self::HitCount
        } else if breakpoint.triggered_by.is_some() {
            Self::Trigger
        } else {
            Self::Condition
        }
    }
}

/// A breakpoint another one can wait for.
#[derive(Debug, Clone, PartialEq)]
struct TriggerChoice {
    id: String,
    uri: UriComponents,
    line: u32,
}

impl TriggerChoice {
    /// Every breakpoint without a log message, except `own`.
    fn all(breakpoints: &[SourceBreakpoint], own: Option<&str>) -> Vec<Self> {
        breakpoints
            .iter()
            .filter(|b| b.log_message.is_none() && Some(b.id.as_str()) != own)
            .map(|b| Self { id: b.id.clone(), uri: b.uri.clone(), line: b.adapter_line.unwrap_or(b.line) })
            .collect()
    }

    /// Its file, from the folder on when it is inside it, and its line.
    fn label(&self, folder: &str) -> String {
        let inside = self.uri.path.strip_prefix(folder.trim_end_matches('/')).and_then(|rest| rest.strip_prefix('/'));
        format!("{}:{}", inside.unwrap_or(&self.uri.path), self.line)
    }

    /// The text of its line, or what stands there while there is none (`buildBreakpointOptions`).
    fn source(&self, lines: &HashMap<String, Option<String>>) -> String {
        match lines.get(&self.id) {
            Some(Some(text)) => text.clone(),
            Some(None) => "소스를 읽지 못했습니다".to_owned(),
            None => "불러오는 중...".to_owned(),
        }
    }
}

/// The lines of `triggers` that have no text in `open`.
fn lines_to_read(triggers: &[TriggerChoice], open: &HashMap<String, Option<String>>) -> Vec<BreakpointLine> {
    triggers
        .iter()
        .filter(|t| !open.contains_key(&t.id))
        .map(|t| BreakpointLine { id: t.id.clone(), uri: t.uri.clone(), line: t.line })
        .collect()
}

/// What is known of the lines `asked`: their text in `read`, by breakpoint and line, and `None` for
/// the others while there is no connection to read them over. One that is left out is being read.
fn read_lines(asked: &[BreakpointLine], read: &HashMap<(String, u32), Option<String>>, connected: bool) -> HashMap<String, Option<String>> {
    asked
        .iter()
        .filter_map(|a| {
            let text = read.get(&(a.id.clone(), a.line)).cloned();
            text.or_else(|| (!connected).then_some(None)).map(|text| (a.id.clone(), text))
        })
        .collect()
}

/// The values the breakpoint editor opens with.
#[derive(Debug, Clone, PartialEq)]
struct BreakpointDraft {
    /// The breakpoint to change, or `None` to add one.
    id: Option<String>,
    uri: UriComponents,
    line: u32,
    /// The line it stands under: where the adapter put the breakpoint, else `line`.
    shown_line: u32,
    condition: Option<String>,
    hit_condition: Option<String>,
    log_message: Option<String>,
    /// The breakpoint it waits for.
    triggered_by: Option<String>,
    /// The ones it can wait for.
    triggers: Vec<TriggerChoice>,
    enabled: bool,
    /// The field that has the keyboard as the editor opens.
    first: Field,
}

impl BreakpointDraft {
    /// `all` are the breakpoints of the window.
    fn of(breakpoint: &SourceBreakpoint, all: &[SourceBreakpoint]) -> Self {
        Self {
            id: Some(breakpoint.id.clone()),
            uri: breakpoint.uri.clone(),
            line: breakpoint.line,
            shown_line: breakpoint.adapter_line.unwrap_or(breakpoint.line),
            condition: breakpoint.condition.clone(),
            hit_condition: breakpoint.hit_condition.clone(),
            log_message: breakpoint.log_message.clone(),
            triggered_by: breakpoint.triggered_by.clone(),
            triggers: TriggerChoice::all(all, Some(&breakpoint.id)),
            enabled: breakpoint.enabled,
            first: Field::of(breakpoint),
        }
    }

    /// A new one. A triggered breakpoint starts with the first it can wait for, as Code-OSS's.
    fn new(uri: &UriComponents, line: u32, first: Field, all: &[SourceBreakpoint]) -> Self {
        let triggers = TriggerChoice::all(all, None);
        Self {
            id: None,
            uri: uri.clone(),
            line,
            shown_line: line,
            condition: None,
            hit_condition: None,
            log_message: None,
            triggered_by: triggers.first().filter(|_| first == Field::Trigger).map(|t| t.id.clone()),
            triggers,
            enabled: true,
            first,
        }
    }

    /// Tells one opening of the editor from another.
    fn key(&self) -> String {
        match &self.id {
            Some(id) => format!("breakpoint {id}"),
            None => format!("new {:?} {} {}", self.first, self.line, self.uri.path),
        }
    }

    /// What saving sends. An empty field is none, and a breakpoint that waits for another has
    /// nothing else (`breakpointWidget.close`).
    fn save(&self, condition: &str, hit_count: &str, log: &str, triggered_by: Option<String>) -> DebugRequest {
        let filled = |text: &str| (triggered_by.is_none() && !text.trim().is_empty()).then(|| text.to_owned());
        let (condition, hit_condition, log_message) = (filled(condition), filled(hit_count), filled(log));
        match &self.id {
            Some(id) => DebugRequest::EditBreakpoint {
                id: id.clone(),
                condition,
                hit_condition,
                log_message,
                triggered_by,
                enabled: self.enabled,
            },
            None => DebugRequest::AddBreakpoint {
                uri: self.uri.clone(),
                line: self.line,
                column: None,
                condition,
                hit_condition,
                log_message,
                triggered_by,
            },
        }
    }
}

/// The request that turns a breakpoint on or off and keeps the rest of it.
fn turned(breakpoint: &SourceBreakpoint) -> DebugRequest {
    DebugRequest::EditBreakpoint {
        id: breakpoint.id.clone(),
        condition: breakpoint.condition.clone(),
        hit_condition: breakpoint.hit_condition.clone(),
        log_message: breakpoint.log_message.clone(),
        triggered_by: breakpoint.triggered_by.clone(),
        enabled: !breakpoint.enabled,
    }
}

/// Where the menu beside the line numbers is open: the line it is for, counted from 1, and the
/// pointer's place in the window.
#[derive(Debug, Clone, PartialEq)]
struct GutterMenuAt {
    uri: UriComponents,
    line: u32,
    x: f32,
    y: f32,
}

/// What an item of that menu does.
#[derive(Debug, Clone, PartialEq)]
enum GutterChoice {
    Send(Box<DebugRequest>),
    Edit(Editing),
}

/// A row of that menu.
#[derive(Debug, Clone, PartialEq)]
enum GutterRow {
    Item(String, GutterChoice),
    /// A submenu.
    Group(String, Vec<(String, GutterChoice)>),
    Separator,
}

#[derive(Default)]
pub(crate) struct DebugControls {
    configurations: Vec<ConfigInfo>,
    selected: Option<String>,
    configuration_error: Option<String>,
    /// The bridge's view as of the last debug update, here so the page renders when it changes.
    view: DebugView,
    /// What the condition and log-message editor is open for (Code-OSS `breakpointWidget.ts`):
    /// set only when the user asks for it, never by the caret.
    editing: Option<Editing>,
    /// The menu beside the line numbers, while it is open.
    gutter_menu: Option<GutterMenuAt>,
    /// The question of a failed `preLaunchTask`, while it is open.
    pub(crate) task_prompt: Option<super::editor_debug_tasks::TaskPrompt>,
}

impl DebugControls {
    /// Take one debug update: the launch picker's configurations from the update itself, the rest
    /// from the bridge's `view`, which has already taken it.
    fn apply(&mut self, update: &DebugUpdate, view: &DebugView) {
        if let DebugUpdate::Configurations {
            configurations,
            error,
        } = update
        {
            self.configuration_error.clone_from(error);
            self.configurations.clone_from(configurations);
            if !self
                .configurations
                .iter()
                .any(|c| Some(&c.name) == self.selected.as_ref())
            {
                self.selected = self.configurations.first().map(|c| c.name.clone());
            }
        }
        self.view.clone_from(view);
    }

    fn active(&self) -> Option<&SessionInfo> {
        self.view.active_session()
    }

    /// F5 (`workbench.action.debug.start`, or `.continue` while stopped): continue the shown
    /// session when it is stopped, start the chosen configuration when none runs, and nothing while
    /// one runs.
    fn f5_command(&self) -> Option<DebugRequest> {
        match self.active() {
            Some(session) => match session.state {
                SessionState::Stopped { thread_id, .. } => {
                    Some(DebugRequest::Continue {
                        session: session.id.clone(),
                        thread_id: session.thread_id.or(thread_id)?,
                    })
                }
                _ => None,
            },
            None => self.run_command(),
        }
    }

    /// Shift+F5 (`workbench.action.debug.stop`): the shown session; `None` when there is none, and
    /// the key then stops the running task instead.
    fn stop_command(&self) -> Option<DebugRequest> {
        self.active().map(|session| DebugRequest::Stop {
            session: Some(session.id.clone()),
        })
    }

    fn configuration_names(&self) -> Vec<String> {
        self.configurations.iter().map(|c| c.name.clone()).collect()
    }

    fn run_command(&self) -> Option<DebugRequest> {
        Some(DebugRequest::Start {
            selector: ConfigSelector::Name(self.selected.clone()?),
            no_debug: false,
        })
    }

    /// Ctrl+F5 (`workbench.action.debug.run`): the chosen configuration with `noDebug`, whether or
    /// not a session runs, as Code-OSS starts another one.
    fn run_without_debugging_command(&self) -> Option<DebugRequest> {
        Some(DebugRequest::Start {
            selector: ConfigSelector::Name(self.selected.clone()?),
            no_debug: true,
        })
    }

    /// What the open breakpoint editor shows in the file `uri`, if one is open there.
    fn editing_target(&self, uri: &UriComponents) -> Option<BreakpointDraft> {
        match self.editing.as_ref()? {
            Editing::Breakpoint(id) => self.view.breakpoints_in(uri).find(|bp| bp.id == *id).map(|bp| BreakpointDraft::of(bp, &self.view.breakpoints)),
            Editing::New { uri: of, line, first } => (of == uri).then(|| BreakpointDraft::new(of, *line, *first, &self.view.breakpoints)),
        }
    }
}

/// A debug update the widget bridge passed on (`BridgeAction::Debug`), after it took it.
pub(crate) fn on_debug(s: &Shared, update: &DebugUpdate) {
    if super::editor_debug_tasks::on_debug(s, update) {
        return;
    }
    if let DebugUpdate::StartFailed { message } = update {
        crate::app::ui::cr::notice::post(format!("디버깅을 시작하지 못했습니다: {message}"));
        return;
    }
    let view = s.bridge.borrow().debug().clone();
    let mut debug = s.debug;
    let before = debug.peek().view.stopped_at.clone();
    debug.write().apply(update, &view);
    if let Some(at) = reveal_target(before.as_ref(), view.stopped_at.as_ref()) {
        super::editor_debug_view::reveal(s, &at.uri, at.line, at.column);
    }
    // The workspace keeps the registry as it changes, as Code-OSS's `storeBreakpoints` does.
    if let DebugUpdate::Breakpoints { source, functions, exception_filters } = update {
        let stored = StoredBreakpoints::from_lists(source, functions, exception_filters);
        store(s, |d| d.breakpoints = stored);
    }
    super::editor_debug_hover::view::on_debug(s, update);
}

/// Change what this workspace keeps of its debugger across a reopen (FR-L31.42, Code-OSS's
/// `DebugStorage`, per computer and folder) and write the prefs file only when it changed: the
/// registry is reported again for every answer of an adapter.
pub(crate) fn store(s: &Shared, f: impl FnOnce(&mut crate::app::prefs::DebugStore)) {
    let ui = &crate::app::services::services().ui;
    let mut probe = ui.prefs.get_untracked();
    if probe.update_debug_store(&s.computer, &s.folder, f) {
        let kept = probe.debug_storage;
        ui.update_prefs(move |p| p.debug_storage = kept);
    }
}

/// The stopped location to open and scroll to: a new one, each time a thread stops (Code-OSS
/// `focusStackFrame` with `debug.focusEditorOnBreak`). The same stop reported again, by a later
/// call stack or a session list, is not revealed again, so the reader's own scrolling is kept.
fn reveal_target<'a>(
    before: Option<&StoppedLocation>,
    after: Option<&'a StoppedLocation>,
) -> Option<&'a StoppedLocation> {
    after.filter(|at| before != Some(*at))
}

/// The focused frame's arrow, apart from the top frame's (Code-OSS `debugStackframeFocused`).
const FOCUSED_FRAME_ARROW: ColorRole = ColorRole::Secondary;

/// The document's own decorations with the stopped line's tint after them, so it covers a diff
/// tint on the same line (the renderer draws the last line background sent). The top frame's line
/// is Code-OSS's `editor.stackFrameHighlightBackground`, and a frame the window focuses below it is
/// `editor.focusedStackFrameHighlightBackground`.
fn stopped_line_decorations(
    uri: &UriComponents,
    version: u32,
    view: &DebugView,
    existing: Decorations,
) -> Decorations {
    let top = view
        .stopped_line(uri)
        .and_then(|line| line.checked_sub(1))
        .map(|line| Decoration::line_background(version, line, line, ColorRole::StackFrameHighlight));
    let focused = view
        .focused_line(uri)
        .and_then(|line| line.checked_sub(1))
        .map(|line| Decoration::line_background(version, line, line, ColorRole::FocusedStackFrameHighlight));
    if top.is_none() && focused.is_none() {
        return existing;
    }
    Decorations::new(existing.decorations().into_iter().chain(top).chain(focused))
}

pub(crate) fn decorations(
    s: &Shared,
    uri: &UriComponents,
    version: u32,
    existing: Decorations,
) -> Decorations {
    let tinted = stopped_line_decorations(uri, version, &s.debug.read().view, existing);
    // The debug hover's expression (Code-OSS `hoverHighlight`).
    match super::editor_debug_hover::view::highlight(s, uri, version) {
        Some(hover) => Decorations::new(tinted.decorations().into_iter().chain([hover])),
        None => tinted,
    }
}

/// The name a key offered by the focused code editor has in the keymap table: the function keys
/// are named keys (compose-rust#554), the rest come as their DOM key string.
fn code_key_name(key: compose_rust::Key, text: &str) -> &str {
    use compose_rust::Key;
    match key {
        Key::F1 => "F1",
        Key::F2 => "F2",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F7 => "F7",
        Key::F8 => "F8",
        Key::F9 => "F9",
        Key::F10 => "F10",
        Key::F11 => "F11",
        Key::F12 => "F12",
        _ => text,
    }
}

/// The debug action a key offered by the focused code editor (`on_key_preview`) asks for:
/// [`Action::Debug`], [`Action::Stop`], [`Action::RunConfig`] or [`Action::ToggleBreakpoint`] (F5,
/// Shift+F5, Ctrl+F5 and F9 in the VS Code keymap), read from the keymap and then the user's keybindings.json as the page's key handler reads them. Code-OSS
/// binds both in every editor context, so they work while typing. Any other action is left to
/// the code editor and the page.
#[allow(clippy::too_many_arguments)]
pub(crate) fn code_key_action(
    keymap: Keymap,
    os: Os,
    rules: &[KeybindingRule],
    key: compose_rust::Key,
    text: &str,
    ctrl: bool,
    shift: bool,
    alt: bool,
    meta: bool,
) -> Option<Action> {
    let name = code_key_name(key, text);
    if name.is_empty() {
        return None;
    }
    let default = crate::app::ui::editor::action_for_key(keymap, os, name, ctrl, shift, alt, meta);
    let action = if rules.is_empty() {
        default
    } else {
        let chord = crate::app::ui::editor::chord_from_key(name, ctrl, shift, alt, meta);
        match resolve_key(rules, &chord, default) {
            KeyResolution::Default => default,
            KeyResolution::Action(action) => Some(action),
            KeyResolution::Unbound | KeyResolution::Command(_) => None,
        }
    };
    action.filter(|a| matches!(a, Action::Debug | Action::Stop | Action::RunConfig | Action::ToggleBreakpoint))
}

/// The focused code editor's key, when [`code_key_action`] knows it: consumed and run as the page's key
/// handler runs it. Returns whether it was.
pub(crate) fn code_key(s: &Shared, event: &compose_rust::KeyEvent) -> bool {
    let keymap = *s.keymap.peek();
    let rules = s.host.state.lock().unwrap().settings.keybindings.clone();
    let action = code_key_action(
        keymap,
        Os::current(),
        &rules,
        event.key(),
        event.text(),
        event.ctrl_key(),
        event.shift_key(),
        event.alt_key(),
        event.meta_key(),
    );
    match action {
        Some(Action::Debug) => start_or_continue(s),
        Some(Action::Stop) => stop(s),
        Some(Action::RunConfig) => run_without_debugging(s),
        Some(Action::ToggleBreakpoint) => toggle_at_caret(s),
        _ => return false,
    }
    event.consume();
    true
}

/// The session updates other than debugging ones that the controls follow.
pub(crate) fn on_update(s: &Shared, update: &crate::editor::SessionUpdate) {
    let mut debug = s.debug;
    match update {
        crate::editor::SessionUpdate::ConnectionLost { .. } => {
            debug.set(DebugControls::default());
            super::editor_debug_hover::view::hide(s);
        }
        crate::editor::SessionUpdate::Saved { uri }
            if uri.path == format!("{}/.vscode/launch.json", s.folder.trim_end_matches('/')) =>
        {
            s.host
                .send(HostCommand::Debug(DebugRequest::ListConfigurations));
        }
        _ => {}
    }
}

// The renderer reports a gutter mark's ID and uses its own row map to do the hit testing.
// These action IDs use a separate prefix from the session's decoration IDs.
const BREAKPOINT_ACTION: u64 = 0x4250_0000_0000_0000;

fn toggle_from_gutter(uri: &UriComponents, id: u64) -> Option<DebugRequest> {
    let line = id as u32;
    (id >> 32 == BREAKPOINT_ACTION >> 32 && line != 0).then(|| DebugRequest::ToggleBreakpoint {
        uri: uri.clone(),
        line,
    })
}

fn breakpoint_gutter(
    uri: &UriComponents,
    text: &str,
    version: u32,
    view: &DebugView,
    existing: GutterDecorations,
) -> GutterDecorations {
    let by_line: std::collections::HashMap<_, _> =
        view.breakpoints_in(uri).map(|bp| (bp.line, bp)).collect();
    let stopped = view.stopped_line(uri);
    let focused = view.focused_line(uri);
    // While a session runs, a breakpoint its adapter did not verify is hollow, as in Code-OSS.
    let in_session = view.active_session().is_some();
    // A blank glyph supplies a hit target on lines without a breakpoint. The other marks
    // share this gutter, including source-control bars and the renderer's fold column.
    let glyphs = (1_u32..).zip(text.split('\n')).map(|(line, _)| {
        let (glyph, color) = match by_line.get(&line) {
            // The stopped line's arrow covers its breakpoint; a click still toggles it.
            _ if stopped == Some(line) => ('▶', ColorRole::Tertiary),
            _ if focused == Some(line) => ('▶', FOCUSED_FRAME_ARROW),
            None => (' ', ColorRole::Background),
            Some(bp) if !bp.enabled => ('●', ColorRole::Outline),
            Some(bp) if in_session && !bp.verified => ('○', ColorRole::Outline),
            Some(bp) if bp.triggered_by.is_some() => ('◇', ColorRole::Error),
            Some(bp) if bp.log_message.is_some() => ('▰', ColorRole::Error),
            Some(bp) if bp.condition.is_some() || bp.hit_condition.is_some() => ('◆', ColorRole::Error),
            Some(_) => ('●', ColorRole::Error),
        };
        GutterDecoration::glyph(
            version,
            line - 1,
            glyph,
            BREAKPOINT_ACTION | u64::from(line),
        )
        .with_color(color)
    });
    GutterDecorations::new(existing.decorations().into_iter().chain(glyphs))
}

pub(crate) fn gutter(
    s: &Shared,
    uri: &UriComponents,
    text: &str,
    version: u32,
    existing: GutterDecorations,
) -> GutterDecorations {
    breakpoint_gutter(uri, text, version, &s.debug.read().view, existing)
}

pub(crate) fn activate_gutter(s: &Shared, uri: &UriComponents, id: u64) -> bool {
    let Some(request @ DebugRequest::ToggleBreakpoint { .. }) = toggle_from_gutter(uri, id)
    else {
        return false;
    };
    if s.host.state.lock().unwrap().connected {
        s.host.send(HostCommand::Debug(request));
    }
    true
}

/// The line, counted from 1, whose gutter menu a pointer event asks for: a menu request over the
/// gutter, on a line with or without a breakpoint.
fn gutter_menu_line(pointer: &CodePointer) -> Option<u32> {
    (pointer.event.kind() == PointerKind::ContextMenu).then_some(pointer.gutter_line)?.map(|line| line + 1)
}

/// A pointer event of the code editor of `uri`: open the menu beside the line numbers when it asks
/// for it (Code-OSS `breakpointEditorContribution.ts`). `true` when the event was for the menu.
pub(crate) fn gutter_pointer(s: &Shared, uri: &UriComponents, pointer: &CodePointer) -> bool {
    let Some(line) = gutter_menu_line(pointer) else { return false };
    pointer.event.consume();
    if !s.host.state.lock().unwrap().connected {
        crate::app::ui::cr::notice::post("서버에 연결되어 있지 않아 중단점을 바꿀 수 없습니다.");
        return true;
    }
    // The event counts from the code editor's corner, which is the pane's.
    let (left, top) = super::editor_language::view::pane_box().map_or((0.0, 0.0), |pane| (pane.x, pane.y));
    open_gutter_menu(s, uri, line, left + pointer.event.x(), top + pointer.event.y());
    true
}

/// Open the menu of `line`, counted from 1, at a place in the window.
pub(crate) fn open_gutter_menu(s: &Shared, uri: &UriComponents, line: u32, x: f32, y: f32) {
    let mut debug = s.debug;
    debug.write().gutter_menu = Some(GutterMenuAt { uri: uri.clone(), line, x, y });
}

/// The line whose menu is open.
#[cfg(test)]
pub(crate) fn gutter_menu_shown(s: &Shared) -> Option<u32> {
    s.debug.peek().gutter_menu.as_ref().map(|at| at.line)
}

/// The menu's rows for a line, in Code-OSS's order (`getContextMenuActions`).
fn gutter_menu_rows(view: &DebugView, uri: &UriComponents, line: u32) -> Vec<GutterRow> {
    let mut there: Vec<&SourceBreakpoint> = view.breakpoints_in(uri).filter(|bp| bp.line == line).collect();
    there.sort_by_key(|bp| bp.column);
    let remove = |bp: &SourceBreakpoint| GutterChoice::Send(Box::new(DebugRequest::RemoveBreakpoint { id: bp.id.clone() }));
    let edit = |bp: &SourceBreakpoint| GutterChoice::Edit(Editing::Breakpoint(bp.id.clone()));
    let turn = |bp: &SourceBreakpoint| GutterChoice::Send(Box::new(turned(bp)));
    let mut rows = match there[..] {
        [] => {
            let new = |first| GutterChoice::Edit(Editing::New { uri: uri.clone(), line, first });
            let plain = BreakpointDraft::new(uri, line, Field::Condition, &[]).save("", "", "", None);
            vec![
                GutterRow::Item("중단점 추가".into(), GutterChoice::Send(Box::new(plain))),
                GutterRow::Item("조건부 중단점 추가".into(), new(Field::Condition)),
                GutterRow::Item("로그포인트 추가".into(), new(Field::Log)),
                GutterRow::Item("트리거된 중단점 추가".into(), new(Field::Trigger)),
            ]
        }
        [bp] => {
            // Code-OSS names a breakpoint with a log message a logpoint.
            let kind = if bp.log_message.is_some() { "로그포인트" } else { "중단점" };
            let on = if bp.enabled { "사용 안 함" } else { "사용" };
            vec![
                GutterRow::Item(format!("{kind} 제거"), remove(bp)),
                GutterRow::Item(format!("{kind} 편집"), edit(bp)),
                GutterRow::Item(format!("{kind} {on}"), turn(bp)),
            ]
        }
        _ => {
            let each = |what: &dyn Fn(&SourceBreakpoint) -> &'static str, choice: &dyn Fn(&SourceBreakpoint) -> GutterChoice| {
                let item = |bp: &&SourceBreakpoint| {
                    let place = bp.column.map_or("줄 중단점".to_owned(), |column| format!("{column}열의 인라인 중단점"));
                    (format!("{place} {}", what(bp)), choice(bp))
                };
                there.iter().map(item).collect::<Vec<_>>()
            };
            vec![
                GutterRow::Group("중단점 제거".into(), each(&|_| "제거", &remove)),
                GutterRow::Group("중단점 편집".into(), each(&|_| "편집", &edit)),
                GutterRow::Group("중단점 사용/사용 안 함".into(), each(&|bp| if bp.enabled { "사용 안 함" } else { "사용" }, &turn)),
            ]
        }
    };
    if view.active_session().is_some_and(|s| matches!(s.state, SessionState::Stopped { .. })) {
        rows.push(GutterRow::Separator);
        rows.push(GutterRow::Item("줄까지 실행".into(), GutterChoice::Send(Box::new(DebugRequest::RunToLine { uri: uri.clone(), line }))));
    }
    rows
}

/// The width of the menu and of its submenus.
const GUTTER_MENU_WIDTH: f32 = 240.0;
/// The height of the first `n` rows.
fn gutter_rows_height(rows: &[GutterRow], n: usize) -> f32 {
    let height = |row: &GutterRow| if *row == GutterRow::Separator { super::editor_menu::SEP_H } else { super::editor_menu::ROW_H };
    rows.iter().take(n).map(height).sum()
}

/// A place kept inside the code area, for a box this high.
fn inside_pane(x: f32, y: f32, height: f32, pane: Option<PaneBox>) -> (f32, f32) {
    match pane {
        Some(pane) => (
            x.min(pane.x + pane.width - GUTTER_MENU_WIDTH).max(pane.x),
            y.min(pane.y + pane.height - height).max(pane.y),
        ),
        None => (x, y),
    }
}

/// The menu opens at the pointer and stays inside the code area.
fn gutter_menu_place(x: f32, y: f32, rows: &[GutterRow], pane: Option<PaneBox>) -> (f32, f32) {
    let empty = super::editor_menu::menu_height(0);
    inside_pane(x, y, gutter_rows_height(rows, rows.len()) + empty, pane)
}

/// The submenu of row `row`, which has `items` items, opens level with it: right of the menu at
/// `menu`, or left of it where the right has no room.
fn gutter_submenu_place(menu: (f32, f32), rows: &[GutterRow], row: usize, items: usize, pane: Option<PaneBox>) -> (f32, f32) {
    let right = menu.0 + GUTTER_MENU_WIDTH;
    let fits = pane.is_none_or(|pane| right + GUTTER_MENU_WIDTH <= pane.x + pane.width);
    let x = if fits { right } else { menu.0 - GUTTER_MENU_WIDTH };
    inside_pane(x, menu.1 + gutter_rows_height(rows, row), super::editor_menu::menu_height(items), pane)
}

fn gutter_menu_style((x, y): (f32, f32)) -> String {
    format!("position:fixed; left:{x:.0}px; top:{y:.0}px; right:auto; width:{GUTTER_MENU_WIDTH:.0}px;")
}

#[component]
fn GutterMenu(
    line: u32,
    rows: Vec<GutterRow>,
    x: f32,
    y: f32,
    pane: Option<PaneBox>,
    choose: EventHandler<GutterChoice>,
    close: EventHandler<()>,
) -> Element {
    // The row whose submenu is open.
    let mut open = use_hook(|| Signal::new(None::<usize>));
    let shown = *open.read();
    let place = gutter_menu_place(x, y, &rows, pane);
    let submenu = shown.and_then(|row| match rows.get(row) {
        Some(GutterRow::Group(label, items)) => {
            let style = gutter_menu_style(gutter_submenu_place(place, &rows, row, items.len(), pane));
            Some((label.clone(), items.clone(), style))
        }
        _ => None,
    });
    let style = gutter_menu_style(place);
    rsx! {
        div { class: "ed-scrim", onclick: move |_| close.call(()), oncontextmenu: move |event| { event.prevent_default(); close.call(()); } }
        div { id: "debug-gutter-menu", class: "ed-menu ed-tabmenu", role: "menu", "aria-label": "{line}행 중단점 메뉴", style: "{style}",
            onkeydown: move |event| if event.key() == Key::Escape { close.call(()); },
            for (i, row) in rows.into_iter().enumerate() {
                {
                    match row {
                        GutterRow::Separator => rsx! { div { key: "{i}", class: "ed-msep", role: "separator" } },
                        GutterRow::Item(label, choice) => rsx! {
                            button { key: "{i}", id: "debug-gutter-menu-{i}", role: "menuitem", autofocus: i == 0,
                                onclick: move |_| choose.call(choice.clone()),
                                span { class: "spacer", "{label}" }
                            }
                        },
                        GutterRow::Group(label, _) => {
                            let on = shown == Some(i);
                            rsx! {
                                button { key: "{i}", id: "debug-gutter-menu-{i}", role: "menuitem", autofocus: i == 0,
                                    "aria-haspopup": "menu", "aria-expanded": "{on}",
                                    style: if on { "background:var(--hover);" } else { "" },
                                    onclick: move |_| open.set((!on).then_some(i)),
                                    span { class: "spacer", "{label}" }
                                    {icon_tone("chev", 12, "")}
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some((label, items, style)) = submenu {
            div { id: "debug-gutter-submenu", class: "ed-menu ed-tabmenu", role: "menu", "aria-label": "{label}", style: "{style}",
                onkeydown: move |event| if event.key() == Key::Escape { close.call(()); },
                for (i, (label, choice)) in items.into_iter().enumerate() {
                    button { key: "{i}", id: "debug-gutter-submenu-{i}", role: "menuitem",
                        onclick: move |_| choose.call(choice.clone()),
                        span { class: "spacer", "{label}" }
                    }
                }
            }
        }
    }
}

/// The open menu beside the line numbers of the file at `path`, or nothing.
pub(crate) fn gutter_menu(s: &Shared, path: &str) -> Element {
    let Some(uri) = s.uris.borrow().get(path).cloned() else { return rsx! {} };
    let debug = s.debug.read();
    let Some(at) = debug.gutter_menu.clone().filter(|at| at.uri == uri) else { return rsx! {} };
    let rows = gutter_menu_rows(&debug.view, &uri, at.line);
    let pane = super::editor_language::view::pane_box();
    let host = s.host.clone();
    let mut debug = s.debug;
    let (chosen, closed) = (s.pending_focus.clone(), s.pending_focus.clone());
    let (chosen_path, closed_path) = (path.to_owned(), path.to_owned());
    rsx! {
        GutterMenu { line: at.line, rows, x: at.x, y: at.y, pane,
            choose: move |choice| {
                debug.write().gutter_menu = None;
                match choice {
                    GutterChoice::Send(request) => {
                        *chosen.borrow_mut() = Some(chosen_path.clone());
                        host.send(HostCommand::Debug(*request));
                    }
                    GutterChoice::Edit(editing) => debug.write().editing = Some(editing),
                }
            },
            close: move |_| {
                // The code editor has the keyboard again.
                *closed.borrow_mut() = Some(closed_path.clone());
                debug.write().gutter_menu = None;
            },
        }
    }
}

/// The debug toolbar of a live session (Code-OSS `debugToolBar`): 계속 while stopped and 일시 중지
/// while running in the first place, then the three steps, 다시 시작 and 디버깅 중지.
/// `pause_thread` is the thread a pause goes to ([`DebugView::pause_thread`]).
#[component]
fn DebugToolbar(session: SessionInfo, pause_thread: Option<i64>, send: EventHandler<DebugRequest>) -> Element {
    let id = &session.id;
    let stopped_thread = match session.state {
        SessionState::Stopped { thread_id, .. } => session.thread_id.or(thread_id),
        _ => None,
    };
    let stopped = matches!(session.state, SessionState::Stopped { .. });
    let thread_command = |request: fn(String, i64) -> DebugRequest| {
        stopped_thread.map(|thread| request(id.clone(), thread))
    };
    let first = if stopped {
        (
            "debug-continue",
            "계속",
            "▶",
            thread_command(|session, thread_id| DebugRequest::Continue { session, thread_id }),
        )
    } else {
        (
            "debug-pause",
            "일시 중지",
            "‖",
            pause_thread
                .filter(|_| session.state == SessionState::Running)
                .map(|thread_id| DebugRequest::Pause { session: id.clone(), thread_id }),
        )
    };
    let commands = [
        first,
        (
            "debug-over",
            "프로시저 단위 실행",
            "↷",
            thread_command(|session, thread_id| DebugRequest::StepOver { session, thread_id }),
        ),
        (
            "debug-into",
            "한 단계씩 실행",
            "↓",
            thread_command(|session, thread_id| DebugRequest::StepInto { session, thread_id }),
        ),
        (
            "debug-out",
            "프로시저 나가기",
            "↑",
            thread_command(|session, thread_id| DebugRequest::StepOut { session, thread_id }),
        ),
        (
            "debug-restart",
            "다시 시작",
            "↻",
            Some(DebugRequest::Restart {
                session: id.clone(),
            }),
        ),
        (
            "debug-stop",
            "디버깅 중지",
            "■",
            Some(DebugRequest::Stop {
                session: Some(id.clone()),
            }),
        ),
    ];
    rsx! {
        div { class: "ed-debug-toolbar", role: "toolbar", "aria-label": "디버깅",
            for (id, label, glyph, request) in commands {
                button { key: "{id}", id, class: "ed-ib", title: label, "aria-label": label,
                    disabled: request.is_none(),
                    onclick: move |_| {
                        if let Some(request) = &request { send.call(request.clone()); }
                    },
                    "{glyph}"
                }
            }
        }
    }
}

/// The 실행 구성 pill and the two start buttons: 실행 runs the default task (the task runner),
/// 디버깅 시작 starts the chosen launch configuration (`enabled` says whether there is one to start).
#[component]
fn RunPicker(
    configurations: Vec<String>,
    selected: Option<String>,
    error: Option<String>,
    enabled: bool,
    select: EventHandler<String>,
    run: EventHandler<()>,
    refresh: EventHandler<()>,
    tasks: EventHandler<()>,
    run_task: EventHandler<()>,
) -> Element {
    let mut open = use_hook(|| Signal::new(false));
    let expanded = *open.read();
    let label = selected.as_deref().unwrap_or("실행 구성");
    rsx! {
        div { class: "ed-debug-picker",
            button { id: "debug-configurations", class: "ed-pj", title: "실행 구성", "aria-label": "실행 구성",
                "aria-expanded": expanded,
                onclick: move |_| {
                    open.set(!expanded);
                    if !expanded { refresh.call(()); }
                },
                span { class: "ed-runname", {icon_tone("play", 16, "text")} span { class: "ellipsis", "{label}" } } {icon_tone("chev-dn", 12, "muted")}
            }
            button { id: "task-run", class: "ed-ib run", title: "실행", "aria-label": "실행", onclick: move |_| run_task.call(()), {icon_tone("play", 16, "green")} }
            button { id: "debug-run", class: "ed-ib run", title: "디버깅 시작", "aria-label": "디버깅 시작",
                disabled: !enabled, onclick: move |_| { if enabled { run.call(()); } },
                {icon_tone("bug", 16, "green")}
            }
            if expanded {
                div { class: "ed-debug-popup",
                    if let Some(error) = error { div { class: "ed-debug-error", "{error}" } }
                    for (index, name) in configurations.into_iter().enumerate() {
                        button { key: "{index}", id: "debug-config-{index}", class: "ed-pj",
                            "aria-pressed": selected.as_ref() == Some(&name),
                            onclick: {
                                let name = name.clone();
                                move |_| { select.call(name.clone()); open.set(false); }
                            },
                            "{name}"
                        }
                    }
                    button { class: "ed-pj", onclick: move |_| { tasks.call(()); open.set(false); }, "작업 보기" }
                    button { class: "ed-pj", onclick: move |_| { run_task.call(()); open.set(false); }, "기본 작업 실행" }
                }
            }
        }
    }
}

/// The editor of one breakpoint (Code-OSS `breakpointWidget.ts`): its condition, hit count and log
/// message, or the breakpoint it waits for. It is open from the moment it shows: it shows only when
/// asked for (FR-L31.42, #1158).
///
/// `lines` is the text of the lines it can wait for, by breakpoint. Each of `to_read` is given to
/// `read` once while the editor is open, also one that joins the list later.
#[component]
fn BreakpointEditor(
    breakpoint: BreakpointDraft,
    folder: String,
    style: String,
    lines: HashMap<String, Option<String>>,
    to_read: Vec<BreakpointLine>,
    read: EventHandler<Vec<BreakpointLine>>,
    send: EventHandler<DebugRequest>,
    close: EventHandler<()>,
) -> Element {
    let asked = use_hook(|| Rc::new(RefCell::new(HashSet::new())));
    let new: Vec<BreakpointLine> = to_read.into_iter().filter(|l| asked.borrow_mut().insert((l.id.clone(), l.line))).collect();
    if !new.is_empty() {
        read.call(new);
    }
    let field = |text: &Option<String>| {
        let text = text.clone().unwrap_or_default();
        use_hook(|| Signal::new(text))
    };
    let mut condition = field(&breakpoint.condition);
    let mut hit_count = field(&breakpoint.hit_condition);
    let mut log = field(&breakpoint.log_message);
    let initial_trigger = breakpoint.triggered_by.clone();
    let mut trigger = use_hook(|| Signal::new(initial_trigger));
    // One that was removed while the editor is open is no choice any more.
    let waits_for = trigger.read().clone().filter(|id| breakpoint.triggers.iter().any(|t| t.id == *id));
    let choices: Vec<(Option<String>, String, String)> = std::iter::once((None, "없음".to_owned(), String::new()))
        .chain(breakpoint.triggers.iter().map(|t| (Some(t.id.clone()), t.label(&folder), t.source(&lines))))
        .collect();
    let line = breakpoint.line;
    let action = if breakpoint.id.is_some() { "편집" } else { "추가" };
    let first = breakpoint.first;
    let saved_trigger = waits_for.clone();
    rsx! {
        form { id: "debug-breakpoint-editor", class: "ed-debug-popup", style: "{style}", "aria-label": "{line}행 중단점 {action}",
            onkeydown: move |event| if event.key() == Key::Escape { close.call(()); },
            onsubmit: move |event| {
                event.prevent_default();
                send.call(breakpoint.save(&condition.read(), &hit_count.read(), &log.read(), saved_trigger.clone()));
                close.call(());
            },
            if waits_for.is_none() {
                label { "for": "debug-breakpoint-condition", "조건" }
                input { id: "debug-breakpoint-condition", class: "ed-dbg-input", autofocus: first == Field::Condition, value: "{condition}", oninput: move |e| condition.set(e.value()) }
                label { "for": "debug-breakpoint-hit", "적중 횟수" }
                input { id: "debug-breakpoint-hit", class: "ed-dbg-input", autofocus: first == Field::HitCount, value: "{hit_count}", oninput: move |e| hit_count.set(e.value()) }
                label { "for": "debug-breakpoint-log", "로그 메시지" }
                input { id: "debug-breakpoint-log", class: "ed-dbg-input", autofocus: first == Field::Log, value: "{log}", oninput: move |e| log.set(e.value()) }
            }
            label { "기다릴 중단점" }
            for (i, (id, label, source)) in choices.into_iter().enumerate() {
                {
                    let on = id == waits_for;
                    rsx! {
                        button { key: "{i}", id: "debug-breakpoint-trigger-{i}", r#type: "button", class: "ed-pj ed-bp-choice", role: "radio", "aria-checked": "{on}",
                            autofocus: on && first == Field::Trigger,
                            onclick: move |_| trigger.set(id.clone()),
                            span { class: "ed-mchk", if on { {icon_tone("check", 14, "text")} } }
                            span { class: "ed-bp-from",
                                span { class: "ellipsis", "{label}" }
                                if !source.is_empty() {
                                    span { id: "debug-breakpoint-source-{i}", class: "ellipsis muted", "{source}" }
                                }
                            }
                        }
                    }
                }
            }
            button { id: "debug-save-breakpoint", r#type: "submit", class: "ed-pj", "저장" }
            button { id: "debug-cancel-breakpoint", r#type: "button", class: "ed-pj", onclick: move |_| close.call(()), "취소" }
        }
    }
}

pub(crate) fn run_picker(s: &Shared) -> Element {
    let mut debug = s.debug;
    let state = debug.read();
    let connected = s.host.state.lock().unwrap().connected;
    let run = s.clone();
    let refresh = s.host.clone();
    let tasks = s.clone();
    let run_task = s.clone();
    let stop = s.clone();
    rsx! {
        div { class: "ed-runcfg",
            RunPicker {
                configurations: state.configuration_names(),
                selected: state.selected.clone(),
                error: state.configuration_error.clone(),
                enabled: connected && state.run_command().is_some(),
                select: move |name| debug.write().selected = Some(name),
                run: move |_| {
                    if let Some(reason) = blocked(&run, Restricted::Debug) {
                        crate::app::ui::cr::notice::post(reason);
                    } else if let Some(request) = debug.peek().run_command() {
                        run.host.send(HostCommand::Debug(request));
                    }
                },
                refresh: move |_| { if connected { refresh.send(HostCommand::Debug(DebugRequest::ListConfigurations)); } },
                tasks: move |_| super::editor_tasks::view::open(&tasks),
                // The task runner's 실행 (and the picker's 기본 작업 실행): a task, so restricted
                // mode names it as one.
                run_task: move |_| {
                    if let Some(reason) = blocked(&run_task, Restricted::Task) {
                        crate::app::ui::cr::notice::post(reason);
                    } else {
                        super::editor_tasks::view::run_default(&run_task);
                    }
                },
            }
            if let Some(session) = state.active().filter(|_| connected) {
                DebugToolbar { session: session.clone(), pause_thread: state.view.pause_thread(), send: move |request| { stop.host.send(HostCommand::Debug(request)); } }
            } else {
                button { class: "ed-ib", title: "작업 중지", "aria-label": "작업 중지",
                    onclick: move |_| super::editor_tasks::view::stop(&stop),
                    {super::editor_workbench::page::icon("pause")}
                }
            }
        }
    }
}

/// F5 from the keymap (`Action::Debug`): continue the stopped session, or start the chosen
/// configuration, as 디버깅 시작 does.
pub(crate) fn start_or_continue(s: &Shared) {
    let Some(request) = s.debug.peek().f5_command() else {
        if s.debug.peek().active().is_none() {
            crate::app::ui::cr::notice::post("시작할 실행 구성이 없습니다. .vscode/launch.json에 구성을 추가하세요.");
        }
        return;
    };
    if !s.host.state.lock().unwrap().connected {
        crate::app::ui::cr::notice::post("서버에 연결되어 있지 않아 디버깅을 시작할 수 없습니다.");
        return;
    }
    if matches!(request, DebugRequest::Start { .. })
        && let Some(reason) = blocked(s, Restricted::Debug) {
            crate::app::ui::cr::notice::post(reason);
            return;
        }
    s.host.send(HostCommand::Debug(request));
}

/// Ctrl+F5 from the keymap (`Action::RunConfig`, `workbench.action.debug.run`): start the chosen
/// configuration with `noDebug`.
pub(crate) fn run_without_debugging(s: &Shared) {
    let Some(request) = s.debug.peek().run_without_debugging_command() else {
        crate::app::ui::cr::notice::post("시작할 실행 구성이 없습니다. .vscode/launch.json에 구성을 추가하세요.");
        return;
    };
    if !s.host.state.lock().unwrap().connected {
        crate::app::ui::cr::notice::post("서버에 연결되어 있지 않아 실행할 수 없습니다.");
        return;
    }
    if let Some(reason) = blocked(s, Restricted::Debug) {
        crate::app::ui::cr::notice::post(reason);
        return;
    }
    s.host.send(HostCommand::Debug(request));
}

/// Shift+F5 from the keymap (`Action::Stop`): the debug session, else the running task.
pub(crate) fn stop(s: &Shared) {
    match s.debug.peek().stop_command() {
        Some(request) => {
            s.host.send(HostCommand::Debug(request));
        }
        None => super::editor_tasks::view::stop(s),
    }
}

/// The request that toggles the breakpoint on the caret's line, counted from 1 as the status bar
/// and the gutter count it. `None` when no file is shown.
fn toggle_at(uri: Option<UriComponents>, caret_line: usize) -> Option<DebugRequest> {
    Some(DebugRequest::ToggleBreakpoint { uri: uri?, line: u32::try_from(caret_line).ok()? })
}

/// F9 from the keymap (`Action::ToggleBreakpoint`, `editor.debug.action.toggleBreakpoint`): add a
/// breakpoint on the caret's line of the shown file, or remove the one there, as its gutter does.
pub(crate) fn toggle_at_caret(s: &Shared) {
    let path = s.tabs.peek().current_path().map(str::to_owned);
    let uri = path.and_then(|path| s.uris.borrow().get(&path).cloned());
    let Some(request) = toggle_at(uri, s.position.peek().0) else {
        crate::app::ui::cr::notice::post("중단점을 넣을 파일이 열려 있지 않습니다.");
        return;
    };
    if !s.host.state.lock().unwrap().connected {
        crate::app::ui::cr::notice::post("서버에 연결되어 있지 않아 중단점을 바꿀 수 없습니다.");
        return;
    }
    s.host.send(HostCommand::Debug(request));
}

/// Open the condition and log-message editor of breakpoint `id` (Code-OSS Edit Breakpoint).
pub(crate) fn edit_breakpoint(s: &Shared, id: String) {
    let mut debug = s.debug;
    debug.write().editing = Some(Editing::Breakpoint(id));
}

/// The room the breakpoint editor needs under its line: its three fields, the list with one
/// choice, two buttons and padding. A longer list scrolls.
const BREAKPOINT_EDITOR_ROOM: f32 = 300.0;
/// The most it takes, and its width as `.ed-debug-popup` draws it.
const BREAKPOINT_EDITOR_MAX: f32 = 400.0;
const BREAKPOINT_EDITOR_WIDTH: f32 = 240.0;

/// Where the breakpoint editor stands (#1542): under its breakpoint's line, as Code-OSS's
/// `breakpointWidget.ts`, or above it when only there is room. `line` is the start of that line in
/// the window and `pane` the code area. While the line is scrolled away, folded or not yet drawn it
/// is hidden and keeps what was typed.
fn breakpoint_editor_style(line: Option<CodeRect>, pane: Option<PaneBox>) -> String {
    const HIDDEN: &str = "display:none;";
    let (Some(line), Some(pane)) = (line, pane) else { return HIDDEN.into() };
    let (top, bottom) = (pane.y, pane.y + pane.height);
    // Only up and down: a file scrolled sideways has its line's start left of the pane.
    if line.bottom() <= top || line.y >= bottom {
        return HIDDEN.into();
    }
    let right = (pane.x + pane.width - BREAKPOINT_EDITOR_WIDTH).max(pane.x);
    let left = line.x.clamp(pane.x, right);
    let (below, above) = (bottom - line.bottom(), line.y - top);
    let (vertical, room) = if below >= BREAKPOINT_EDITOR_ROOM || below >= above {
        (format!("top:{:.0}px; bottom:auto;", line.bottom()), below)
    } else {
        (format!("top:auto; bottom:calc(100vh - {:.0}px);", line.y), above)
    };
    format!("position:fixed; left:{left:.0}px; {vertical} max-height:{:.0}px;", room.clamp(0.0, BREAKPOINT_EDITOR_MAX))
}

/// The breakpoint whose editor is open and where its line is drawn, as the code editor answered.
type EditorLine = Option<(String, Option<CodeRect>)>;
static EDITOR_LINE: crate::app::open_editors::PerWindow<RefCell<EditorLine>> =
    crate::app::open_editors::PerWindow::new(|| RefCell::new(None));

/// Ask the code editor of `uri` where the line of the open breakpoint editor is drawn. Asked on
/// every draw of the pane; the window draws again only when the answer moved.
pub(crate) fn place_breakpoint_editor(s: &Shared, uri: &UriComponents, handle: &dioxus_compose::CodeEditorHandle) {
    let target = s.debug.read().editing_target(uri).map(|b| (b.key(), b.shown_line));
    let Some((id, line)) = target else {
        EDITOR_LINE.with(|at| *at.borrow_mut() = None);
        return;
    };
    let revision = s.revision;
    handle.query_position_rect(compose_rust::code::Position::new(line.saturating_sub(1), 0), move |rect| {
        let next = Some((id, rect));
        let moved = EDITOR_LINE.with(|at| {
            let mut at = at.borrow_mut();
            let moved = *at != next;
            *at = next;
            moved
        });
        if moved {
            crate::app::editor_host::redraw(revision);
        }
    });
}

/// Whether a breakpoint's editor is open: it follows its line when the code scrolls.
pub(crate) fn breakpoint_editor_open(s: &Shared) -> bool {
    s.debug.peek().editing.is_some()
}

/// The open breakpoint editor of the file at `path`, or nothing: the caret never opens it.
pub(crate) fn breakpoint_editor(s: &Shared, path: &str) -> Element {
    let Some(uri) = s.uris.borrow().get(path).cloned() else { return rsx! {} };
    let Some(breakpoint) = s.debug.read().editing_target(&uri) else { return rsx! {} };
    let id = breakpoint.key();
    let line = EDITOR_LINE.with(|at| at.borrow().as_ref().filter(|(of, _)| *of == id).and_then(|(_, rect)| *rect));
    let style = breakpoint_editor_style(line, super::editor_language::view::pane_box());
    let host = s.host.clone();
    let mut debug = s.debug;
    let (focus, path) = (s.pending_focus.clone(), path.to_owned());
    // An open file gives its lines as they are in the window, unsaved ones too, as Code-OSS's
    // text model does. The rest is read from the server.
    let open: HashMap<String, Option<String>> = {
        let bridge = s.bridge.borrow();
        let line = |t: &TriggerChoice| bridge.document(&t.uri).map(|doc| (t.id.clone(), source_line(&doc.text, t.line)));
        breakpoint.triggers.iter().filter_map(line).collect()
    };
    let mut to_read = lines_to_read(&breakpoint.triggers, &open);
    let mut lines = open;
    {
        let state = host.state.lock().unwrap();
        lines.extend(read_lines(&to_read, &state.breakpoint_lines, state.connected));
        // Without a connection nothing answers. They are read once it is back.
        if !state.connected {
            to_read.clear();
        }
    }
    let (reader, revision) = (s.host.clone(), s.revision);
    rsx! {
        BreakpointEditor { key: "{id}", breakpoint, folder: s.folder.clone(), style, lines, to_read,
            read: move |asked: Vec<BreakpointLine>| {
                let none = asked.iter().map(|a| ((a.id.clone(), a.line), None)).collect::<Vec<_>>();
                if !reader.send(HostCommand::ReadBreakpointLines(asked)) {
                    // The session has ended, so nothing will answer.
                    reader.state.lock().unwrap().breakpoint_lines.extend(none);
                    crate::app::editor_host::redraw(revision);
                }
            },
            send: move |request| { host.send(HostCommand::Debug(request)); },
            close: move |_| {
                // The code editor has the keyboard again, as Code-OSS's widget gives it back.
                *focus.borrow_mut() = Some(path.clone());
                debug.write().editing = None;
            },
        }
    }
}

#[cfg(test)]
#[path = "editor_debug/tests.rs"]
mod tests;
