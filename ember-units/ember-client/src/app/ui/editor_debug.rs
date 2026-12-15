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

use compose_rust::code::{CodePointer, CodeRect, Decoration, Decorations, GutterDecoration, GutterDecorations, Position, ViewZone, ViewZones, VisibleRange};
use compose_rust::schema::{ColorRole, PointerKind};
use dioxus_compose::CodeEditorHandle;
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

use super::editor_settings::{KeyResolution, resolve_key};
use super::editor_workbench::{Shared, page::icon_tone};
use super::keymap::{Action, Keymap, Os};
use super::workspace_trust::{Restricted, view::blocked};
use crate::app::editor_host::HostCommand;

#[derive(Default)]
pub(crate) struct DebugControls {
    configurations: Vec<ConfigInfo>,
    selected: Option<String>,
    configuration_error: Option<String>,
    /// The bridge's view as of the last debug update, here so the page renders when it changes.
    view: DebugView,
    breakpoint_menu: Option<(String, CodeRect)>,
    breakpoint_edit: Option<(String, Option<CodeRect>)>,
    breakpoint_menu_request: u64,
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
        if self.breakpoint_edit.as_ref().is_some_and(|(id, _)| self.breakpoint(id).is_none()) {
            self.breakpoint_edit = None;
        }
        if self.breakpoint_menu.as_ref().is_some_and(|(id, _)| self.breakpoint(id).is_none()) {
            self.breakpoint_menu = None;
        }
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

    fn breakpoint(&self, id: &str) -> Option<&SourceBreakpoint> {
        self.view.breakpoints.iter().find(|bp| bp.id == id)
    }

    fn editing_target(&self, uri: &UriComponents) -> Option<&SourceBreakpoint> {
        let (id, _) = self.breakpoint_edit.as_ref()?;
        self.view.breakpoints_in(uri).find(|bp| bp.id == *id)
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

/// The colour of a focused frame below the top one: Code-OSS's
/// `editor.focusedStackFrameHighlightBackground` has no role of its own yet (compose-rust#1082),
/// so it is the quiet fill of the top frame's accent.
const FOCUSED_FRAME_TINT: ColorRole = ColorRole::TertiaryContainer;
/// The focused frame's arrow, apart from the top frame's (Code-OSS `debugStackframeFocused`).
const FOCUSED_FRAME_ARROW: ColorRole = ColorRole::Secondary;

/// The document's own decorations with the stopped line's tint after them, so it covers a diff
/// tint on the same line (the renderer draws the last line background sent). Code-OSS draws the
/// line in `editor.stackFrameHighlightBackground`; here it is the role of the gutter's arrow. A
/// frame the window focuses below the top one is tinted apart ([`FOCUSED_FRAME_TINT`]).
fn stopped_line_decorations(
    uri: &UriComponents,
    version: u32,
    view: &DebugView,
    existing: Decorations,
) -> Decorations {
    let top = view
        .stopped_line(uri)
        .and_then(|line| line.checked_sub(1))
        .map(|line| Decoration::line_background(version, line, line, ColorRole::Tertiary));
    let focused = view
        .focused_line(uri)
        .and_then(|line| line.checked_sub(1))
        .map(|line| Decoration::line_background(version, line, line, FOCUSED_FRAME_TINT));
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
    match super::editor_debug_hover::view::highlight(uri, version) {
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
/// [`Action::Debug`] or [`Action::Stop`] (F5 and Shift+F5 in the VS Code keymap), read from the
/// keymap and then the user's keybindings.json as the page's key handler reads them. Code-OSS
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
    action.filter(|a| matches!(a, Action::Debug | Action::Stop | Action::RunConfig))
}

/// The focused code editor's key, when it is F5 or Shift+F5: consumed and run as the page's key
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
            Some(bp) if bp.log_message.is_some() => ('▰', ColorRole::Error),
            Some(bp) if bp.condition.is_some() => ('◆', ColorRole::Error),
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
    let Some(request) = toggle_from_gutter(uri, id)
    else {
        return false;
    };
    if s.host.state.lock().unwrap().connected {
        s.host.send(HostCommand::Debug(request));
    }
    true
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
                {icon_tone("play", 16, "text")} span { class: "ellipsis", "{label}" } {icon_tone("chev-dn", 12, "muted")}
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

#[component]
fn BreakpointEditor(
    breakpoint: SourceBreakpoint,
    send: EventHandler<DebugRequest>,
    close: EventHandler<()>,
) -> Element {
    let mut condition = use_hook(|| Signal::new(breakpoint.condition.clone().unwrap_or_default()));
    let mut hit = use_hook(|| Signal::new(breakpoint.hit_condition.clone().unwrap_or_default()));
    let mut log = use_hook(|| Signal::new(breakpoint.log_message.clone().unwrap_or_default()));
    rsx! {
        form { class: "ed-breakpoint-form", "aria-label": "중단점 편집",
            onkeydown: move |event| {
                if event.key() == dioxus_elements::Key::Escape {
                    event.stop_propagation();
                    close.call(());
                }
            },
            onsubmit: move |event| {
                event.prevent_default();
                let condition = condition.read().clone();
                let hit = hit.read().clone();
                let log = log.read().clone();
                send.call(DebugRequest::EditBreakpoint {
                    id: breakpoint.id.clone(),
                    condition: (!condition.trim().is_empty()).then_some(condition),
                    hit_condition: (!hit.trim().is_empty()).then_some(hit),
                    log_message: (!log.trim().is_empty()).then_some(log),
                    enabled: breakpoint.enabled,
                });
                close.call(());
            },
            label { "for": "debug-breakpoint-condition", "조건" }
            input { id: "debug-breakpoint-condition", autofocus: true, value: "{condition}", oninput: move |e| condition.set(e.value()) }
            label { "for": "debug-breakpoint-hit", "적중 횟수" }
            input { id: "debug-breakpoint-hit", value: "{hit}", oninput: move |e| hit.set(e.value()) }
            label { "for": "debug-breakpoint-log", "로그 메시지" }
            input { id: "debug-breakpoint-log", value: "{log}", oninput: move |e| log.set(e.value()) }
            div { class: "ed-breakpoint-actions",
                button { id: "debug-save-breakpoint", r#type: "submit", class: "ed-pj", "저장" }
                button { r#type: "button", class: "ed-pj", onclick: move |_| close.call(()), "취소" }
            }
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

/// The native CodeEditor leaves CodePointer.position unset over the gutter. Use the
/// renderer's rectangle for the first text row to account for scroll, wrapping and folds.
fn gutter_hit(x: f32, y: f32, rect: CodeRect) -> bool {
    (0.0..rect.height).contains(&x) && (rect.y..rect.bottom()).contains(&y)
}

pub(crate) fn gutter_context(
    s: &Shared,
    uri: &UriComponents,
    handle: CodeEditorHandle,
    visible: Option<VisibleRange>,
    pointer: &CodePointer,
) {
    let event = &pointer.event;
    if event.kind() != PointerKind::ContextMenu || pointer.position.is_some()
        || event.button() == 0 || !(0.0..crate::ui::fonts::CODE_LINE_HEIGHT).contains(&event.x())
        || !s.host.state.lock().unwrap().connected
    {
        return;
    }
    let (Some(visible), Some(pane)) = (visible, super::editor_language::view::pane_box()) else { return };
    let mut debug = s.debug;
    let candidates: Vec<_> = debug.peek().view.breakpoints_in(uri)
        .filter_map(|bp| {
            let line = bp.line.checked_sub(1)?;
            (visible.first_line..=visible.last_line).contains(&line).then(|| (bp.id.clone(), line))
        })
        .collect();
    if candidates.is_empty() {
        return;
    }
    event.consume();
    dismiss_breakpoint_menu(debug);
    let request = debug.peek().breakpoint_menu_request;
    let (x, y) = (event.x(), pane.y + event.y());
    for (id, line) in candidates {
        handle.query_position_rect(Position::new(line, 0), move |rect| {
            let Some(rect) = rect.filter(|rect| gutter_hit(x, y, *rect)) else { return };
            if debug.peek().breakpoint_menu_request == request {
                debug.write().breakpoint_menu = Some((id, rect));
            }
        });
    }
}

pub(crate) fn dismiss_breakpoint_menu(mut debug: Signal<DebugControls>) {
    let mut state = debug.write();
    state.breakpoint_menu = None;
    state.breakpoint_menu_request = state.breakpoint_menu_request.wrapping_add(1);
}

pub(crate) fn edit_source_breakpoint(s: &Shared, id: String) {
    let mut debug = s.debug;
    let Some(bp) = debug.peek().breakpoint(&id).cloned() else { return };
    dismiss_breakpoint_menu(debug);
    debug.write().breakpoint_edit = Some((id, None));
    super::editor_debug_view::reveal(s, &bp.uri, bp.line, 1);
}

pub(crate) fn breakpoint_zone(s: &Shared, uri: &UriComponents) -> ViewZones {
    let state = s.debug.read();
    ViewZones::new(state.editing_target(uri)
        .and_then(|bp| bp.line.checked_sub(1))
        .map(|line| ViewZone::new(line, 6.0)))
}

pub(crate) fn position_breakpoint_editor(s: &Shared, uri: &UriComponents, caret: compose_rust::code::CaretRect) {
    let mut debug = s.debug;
    let state = debug.peek();
    let matches_line = state.editing_target(uri).is_some_and(|bp| bp.line == caret.position.line + 1);
    let needs_rect = state.breakpoint_edit.as_ref().is_some_and(|(_, rect)| *rect != Some(caret.rect));
    drop(state);
    if matches_line && needs_rect {
        if let Some((_, rect)) = debug.write().breakpoint_edit.as_mut() {
            *rect = Some(caret.rect);
        }
    }
}

#[component]
fn BreakpointMenu(edit: EventHandler<()>) -> Element {
    rsx! {
        button { id: "debug-edit-breakpoint", class: "ed-pj", role: "menuitem",
            onclick: move |_| edit.call(()), "중단점 편집" }
    }
}

pub(crate) fn breakpoint_overlay(s: &Shared, path: &str) -> Element {
    let mut debug = s.debug;
    let state = debug.read();
    let Some(uri) = s.uris.borrow().get(path).cloned() else { return rsx! {} };
    if let Some((id, rect)) = &state.breakpoint_menu {
        if let Some(bp) = state.breakpoint(id).filter(|bp| bp.uri == uri) {
            let id = bp.id.clone();
            let rect = *rect;
            let shared = s.clone();
            let style = format!("left:{}px;top:{}px;", rect.x, rect.bottom());
            return rsx! {
                div { class: "ed-scrim", onclick: move |_| dismiss_breakpoint_menu(debug),
                    oncontextmenu: move |event| { event.prevent_default(); dismiss_breakpoint_menu(debug); } }
                div { class: "ed-breakpoint-layer", role: "menu", style: "{style}",
                    BreakpointMenu { edit: move |_| edit_source_breakpoint(&shared, id.clone()) } }
            };
        }
    }
    let Some(breakpoint) = state.editing_target(&uri).cloned() else { return rsx! {} };
    let Some((_, Some(rect))) = state.breakpoint_edit else { return rsx! {} };
    let id = breakpoint.id.clone();
    let host = s.host.clone();
    let style = format!("left:{}px;top:{}px;", rect.x, rect.bottom());
    rsx! {
        div { class: "ed-breakpoint-layer", style: "{style}",
            BreakpointEditor { key: "{id}", breakpoint,
                send: move |request| { host.send(HostCommand::Debug(request)); },
                close: move |_| debug.write().breakpoint_edit = None }
        }
    }
}

#[cfg(test)]
#[path = "editor_debug/tests.rs"]
mod tests;
