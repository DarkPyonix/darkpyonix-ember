//! The debug hover of the code editor (FR-L31.42), Code-OSS's `DebugHoverWidget`
//! (`debugHover.ts`) and the hover part of `debugEditorContribution.ts`.
//!
//! While the shown session is stopped, a pointer that rests on an expression in the file of the
//! focused frame shows the expression's value instead of the language hover: the expression is
//! the one a language extension's `EvaluatableExpressionProvider` gives, which the session core
//! asks first ([`DebugUpdate::HoverExpression`](crate::editor::debugger::DebugUpdate)), else the
//! one `getExactExpressionStartAndEnd` finds ([`crate::editor::debugger::hover`]); the
//! session layer evaluates it in the `hover` context or looks it up in the frame's scopes, and a
//! structured value opens as a tree whose children load as it expands (`variablesReference`).
//! Where there is no expression, or it has no value there, the language hover shows, as
//! `showHover` falls back to `showEditorHover`. Alt (Option on macOS) switches a shown debug
//! hover to the language hover (#84561), and the card says so. A key other than Ctrl, Cmd and
//! Alt, or a press in the editor, hides it (`onKeyDown`, `onEditorMouseDown`). The card stays
//! while the pointer moves onto it (`editor.hover.sticky`), and goes `editor.hover.hidingDelay`
//! (300 ms) after the pointer left the expression for somewhere else.
//!
//! The pure part is [`DebugHover`]; [`view`] holds one per window and draws its card.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use compose_rust::code::{CodeRange, Decoration};
use compose_rust::schema::ColorRole;
use dioxus_compose::html::prelude::*;
use dioxus_compose::prelude::{Props, component};
use dioxus_core::EventHandler;
use crate::editor::DebugView;
use crate::editor::coords::WidgetPos;
use crate::editor::debugger::hover::expression_at;
use crate::editor::debugger::source::same_resource;
use crate::editor::debugger::{DebugRequest, EvalResult, VariableInfo};
use crate::editor_conn::uri::UriComponents;

/// Hover ids start here, apart from those of the Run and Debug window (`1 << 40`).
const HOVER_EVAL_BASE: u64 = 1 << 41;
/// The next hover's id: one count for every window, because an answer names only the id.
static NEXT_HOVER: AtomicU64 = AtomicU64::new(HOVER_EVAL_BASE);
/// Code-OSS's `editor.hover.hidingDelay` default: how long a card waits after the pointer left
/// its expression before it goes, so the pointer can reach it.
pub(crate) const HIDING_DELAY: Duration = Duration::from_millis(300);
/// Separates the parts of a tree row's path.
const SEP: char = '\u{1f}';

/// What a hover is over: the expression's range in a document, in widget coordinates (0-based
/// lines, 0-based UTF-16 columns, `end` exclusive), and where the pointer rested. Until a
/// provider answers, the range is the word rule's on `line` (empty, at the pointer, where the
/// word rule finds nothing).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HoverTarget {
    pub uri: UriComponents,
    pub line: u32,
    pub start: u32,
    pub end_line: u32,
    pub end: u32,
    pub expression: String,
    /// The range came from an `EvaluatableExpressionProvider`: a rest anywhere in it keeps it.
    pub provided: bool,
    pub session: String,
    pub frame_id: i64,
    pub pointer: WidgetPos,
    /// The hover anchor under the pointer, passed on when the language hover shows instead.
    pub decoration: u64,
}

impl HoverTarget {
    fn same_place(&self, other: &HoverTarget) -> bool {
        self.uri == other.uri
            && (self.line, self.start, self.end_line, self.end) == (other.line, other.start, other.end_line, other.end)
            && self.session == other.session
            && self.frame_id == other.frame_id
    }

    /// A provider's range holds `other`'s pointer, in the same frame.
    fn holds(&self, other: &HoverTarget) -> bool {
        let at = (other.pointer.line, other.pointer.col);
        self.provided
            && self.uri == other.uri
            && self.session == other.session
            && self.frame_id == other.frame_id
            && (self.line, self.start) <= at
            && at < (self.end_line, self.end)
    }
}

/// What a resting pointer does.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RestStep {
    /// The language hover shows, as without a debugger.
    Language,
    /// The debug hover asks for the value; the language hover is hidden meanwhile
    /// (`preventDefaultEditorHover`).
    Debug(Box<DebugRequest>),
    /// The same expression is shown or asked for already (`ShowDebugHoverResult.NOT_CHANGED`).
    Keep,
}

/// What the answer to a hover does.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AnswerStep {
    /// Not this hover's answer.
    Ignore,
    /// Draw the card; for a structured value, the children of its root are asked for.
    Show(Option<DebugRequest>),
    /// No value (`NOT_AVAILABLE`): the language hover shows at the target's pointer.
    Fallback(HoverTarget),
}

/// One row of a structured value's tree.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HoverRow {
    pub path: String,
    pub depth: usize,
    pub name: String,
    pub value: String,
    pub type_name: Option<String>,
    pub reference: i64,
    pub expanded: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
struct Shown {
    target: HoverTarget,
    result: EvalResult,
    children: HashMap<i64, Result<Vec<VariableInfo>, String>>,
    expanded: HashSet<String>,
}

/// What the card draws.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CardModel {
    pub expression: String,
    pub value: String,
    pub type_name: Option<String>,
    /// A structured value: a title and a tree of `rows`, else the value alone.
    pub complex: bool,
    pub rows: Vec<HoverRow>,
}

/// The debug hover of one window.
#[derive(Debug, Clone, Default)]
pub(crate) struct DebugHover {
    pending: Option<(u64, HoverTarget)>,
    shown: Option<Shown>,
    /// Alt was pressed over this pointer: the language hover shows there until the pointer rests
    /// somewhere else. Code-OSS waits for the key's release instead, which the code editor does
    /// not report (a toolkit gap, see the module's notes in SPEC FR-L31.42).
    alt_at: Option<(UriComponents, WidgetPos)>,
    on_card: bool,
    left_at: Option<Instant>,
}

impl DebugHover {
    /// The pointer rests at `pos` of `uri`, whose line is `line_text`.
    pub fn rest(
        &mut self,
        view: &DebugView,
        uri: &UriComponents,
        line_text: &str,
        pos: WidgetPos,
        decoration: u64,
    ) -> RestStep {
        self.left_at = None;
        if let Some((at_uri, at)) = &self.alt_at {
            if at_uri == uri && *at == pos {
                return RestStep::Language;
            }
            self.alt_at = None;
        }
        // Only while a thread is stopped, and only in the file of the focused frame
        // (`showHover`: `sf.source.uri` is the model's).
        let Some(focus) = view.focused_location().filter(|f| same_resource(&f.uri, uri)) else {
            self.hide();
            return RestStep::Language;
        };
        // The word rule's expression; the session core asks a language extension's
        // `EvaluatableExpressionProvider` first, so a rest with none still asks.
        let found = expression_at(line_text, pos.col + 1);
        let (start, end, expression) = match &found {
            Some(f) => (f.start_column - 1, f.end_column - 1, Some(f.expression.clone())),
            None => (pos.col, pos.col, None),
        };
        let target = HoverTarget {
            uri: uri.clone(),
            line: pos.line,
            start,
            end_line: pos.line,
            end,
            expression: expression.clone().unwrap_or_default(),
            provided: false,
            session: focus.session.clone(),
            frame_id: focus.frame_id,
            pointer: pos,
            decoration,
        };
        let same_shown = self
            .shown
            .as_ref()
            .is_some_and(|s| s.target.same_place(&target) || s.target.holds(&target));
        let same_pending = self
            .pending
            .as_ref()
            .is_some_and(|(_, t)| t.same_place(&target) || t.holds(&target));
        if same_shown || same_pending {
            return RestStep::Keep;
        }
        let id = NEXT_HOVER.fetch_add(1, Ordering::Relaxed);
        let request = DebugRequest::Hover {
            id,
            session: target.session.clone(),
            frame_id: target.frame_id,
            uri: uri.clone(),
            line: target.line + 1,
            column: target.start + 1,
            pointer_column: pos.col + 1,
            expression,
        };
        self.pending = Some((id, target));
        RestStep::Debug(Box::new(request))
    }

    /// An `EvaluatableExpressionProvider` gave hover `id` its expression and 1-based range
    /// (`end_column` exclusive): the card shows it and the highlight covers it.
    pub fn expression_given(
        &mut self,
        id: u64,
        expression: &str,
        (start_line, start_column): (u32, u32),
        (end_line, end_column): (u32, u32),
    ) {
        let Some((_, target)) = self.pending.as_mut().filter(|p| p.0 == id) else {
            return;
        };
        target.expression = expression.to_owned();
        target.line = start_line.saturating_sub(1);
        target.start = start_column.saturating_sub(1);
        target.end_line = end_line.saturating_sub(1);
        target.end = end_column.saturating_sub(1);
        target.provided = true;
    }

    /// The answer to a hover request: the value, or why there is none.
    pub fn evaluated(&mut self, id: u64, result: &Result<EvalResult, String>) -> AnswerStep {
        let Some((pending, target)) = self.pending.take() else {
            return AnswerStep::Ignore;
        };
        if pending != id {
            self.pending = Some((pending, target));
            return AnswerStep::Ignore;
        }
        match result {
            Ok(value) => {
                let children = (value.variables_reference > 0).then(|| DebugRequest::Variables {
                    session: target.session.clone(),
                    reference: value.variables_reference,
                });
                self.shown = Some(Shown {
                    target,
                    result: value.clone(),
                    children: HashMap::new(),
                    expanded: HashSet::new(),
                });
                self.on_card = false;
                AnswerStep::Show(children)
            }
            Err(_) => {
                self.shown = None;
                AnswerStep::Fallback(target)
            }
        }
    }

    /// Variables of `reference` came; returns whether they belong to the shown tree.
    pub fn variables(
        &mut self,
        session: &str,
        reference: i64,
        variables: &[VariableInfo],
        error: Option<&String>,
    ) -> bool {
        let Some(shown) = self.shown.as_mut().filter(|s| s.target.session == session) else {
            return false;
        };
        let wanted = reference == shown.result.variables_reference
            || shown.children.values().any(|c| {
                c.as_ref()
                    .is_ok_and(|vars| vars.iter().any(|v| v.variables_reference == reference))
            });
        if !wanted {
            return false;
        }
        let value = match error {
            Some(e) => Err(e.clone()),
            None => Ok(variables.to_vec()),
        };
        shown.children.insert(reference, value);
        true
    }

    /// Expand or collapse a row; a row opened for the first time asks for its children.
    pub fn toggle(&mut self, row: &HoverRow) -> Option<DebugRequest> {
        let shown = self.shown.as_mut()?;
        if row.reference <= 0 {
            return None;
        }
        if shown.expanded.remove(&row.path) {
            return None;
        }
        shown.expanded.insert(row.path.clone());
        (!shown.children.contains_key(&row.reference)).then(|| DebugRequest::Variables {
            session: shown.target.session.clone(),
            reference: row.reference,
        })
    }

    /// Alt went down: a shown debug hover gives way to the language hover at its pointer, which
    /// is returned (`altListener`). A hover still being asked for is dropped.
    pub fn alt_pressed(&mut self) -> Option<HoverTarget> {
        let target = self
            .shown
            .as_ref()
            .map(|s| s.target.clone())
            .or_else(|| self.pending.as_ref().map(|(_, t)| t.clone()))?;
        let was_shown = self.shown.is_some();
        self.alt_at = Some((target.uri.clone(), target.pointer));
        self.hide();
        was_shown.then_some(target)
    }

    /// The pointer left the expression (`CodeHover` `Leave`): the card goes after
    /// [`HIDING_DELAY`] unless the pointer is on it.
    pub fn leave(&mut self, now: Instant) {
        if self.shown.is_some() || self.pending.is_some() {
            self.left_at = Some(now);
        }
    }

    pub fn enter_card(&mut self) {
        self.on_card = true;
        self.left_at = None;
    }

    pub fn leave_card(&mut self, now: Instant) {
        self.on_card = false;
        self.left_at = Some(now);
    }

    pub fn hide(&mut self) {
        self.pending = None;
        self.shown = None;
        self.on_card = false;
        self.left_at = None;
    }

    /// The session moved on: a hover of a frame that is no longer focused goes
    /// (`onFocusStackFrame`, and its references are gone once the thread runs).
    pub fn follow(&mut self, view: &DebugView) {
        let focus = view.focused_location();
        let live = |t: &HoverTarget| {
            focus
                .as_ref()
                .is_some_and(|f| f.session == t.session && f.frame_id == t.frame_id && same_resource(&f.uri, &t.uri))
        };
        if self.shown.as_ref().is_some_and(|s| !live(&s.target))
            || self.pending.as_ref().is_some_and(|(_, t)| !live(t))
        {
            self.hide();
        }
    }

    /// The shown hover's target while the card is up at `now`.
    pub fn visible(&self, now: Instant) -> Option<&HoverTarget> {
        let shown = self.shown.as_ref()?;
        let gone = !self.on_card && self.left_at.is_some_and(|t| now.duration_since(t) >= HIDING_DELAY);
        (!gone).then_some(&shown.target)
    }

    /// The expression of the card in the document `uri`, tinted as Code-OSS's `hoverHighlight`
    /// decoration does (`editor.hoverHighlightBackground`): translucent, so the text and the
    /// selection show through.
    pub fn highlight(&self, uri: &UriComponents, version: u32, now: Instant) -> Option<Decoration> {
        let t = self.visible(now).filter(|t| t.uri == *uri)?;
        Some(Decoration::range_background(version, CodeRange::of(t.line, t.start, t.end_line, t.end), ColorRole::HoverHighlight))
    }

    /// What the card draws at `now`.
    pub fn card(&self, now: Instant) -> Option<CardModel> {
        self.visible(now)?;
        let shown = self.shown.as_ref()?;
        let complex = shown.result.variables_reference > 0;
        let mut rows = Vec::new();
        if complex {
            self.rows(shown, shown.result.variables_reference, "", 0, &mut rows);
        }
        Some(CardModel {
            expression: shown.target.expression.clone(),
            value: shown.result.result.clone(),
            type_name: shown.result.type_name.clone(),
            complex,
            rows,
        })
    }

    fn rows(&self, shown: &Shown, reference: i64, path: &str, depth: usize, out: &mut Vec<HoverRow>) {
        match shown.children.get(&reference) {
            None => {}
            Some(Err(error)) => out.push(HoverRow {
                path: format!("{path}{SEP}!"),
                depth,
                name: String::new(),
                value: String::new(),
                type_name: None,
                reference: 0,
                expanded: false,
                error: Some(error.clone()),
            }),
            Some(Ok(vars)) => {
                for v in vars {
                    let child = format!("{path}{SEP}{}", v.name);
                    let expanded = v.variables_reference > 0 && shown.expanded.contains(&child);
                    out.push(HoverRow {
                        path: child.clone(),
                        depth,
                        name: v.name.clone(),
                        value: v.value.clone(),
                        type_name: v.type_name.clone(),
                        reference: v.variables_reference,
                        expanded,
                        error: None,
                    });
                    if expanded {
                        self.rows(shown, v.variables_reference, &child, depth + 1, out);
                    }
                }
            }
        }
    }
}

/// Whether a key is Alt alone, as the focused code editor offers it (`on_key_preview`).
pub(crate) fn is_alt_alone(key: compose_rust::Key, text: &str, alt: bool) -> bool {
    alt && key == compose_rust::Key::Other && text.is_empty()
}

/// Whether a key leaves the hover up: Ctrl or Cmd alone (the stop key of `onKeyDown`), or Alt,
/// which switches it instead.
pub(crate) fn keeps_hover(key: compose_rust::Key, text: &str, ctrl: bool, alt: bool, meta: bool) -> bool {
    key == compose_rust::Key::Other && text.is_empty() && (ctrl || alt || meta)
}

/// The card's tip (Code-OSS `quickTip`).
pub(crate) fn tip(mac: bool) -> String {
    let key = if mac { "Option" } else { "Alt" };
    format!("{key} 키를 누르면 편집기 언어 호버로 바뀝니다")
}

#[component]
pub(crate) fn DebugHoverCard(
    model: CardModel,
    style: String,
    mac: bool,
    toggle: EventHandler<HoverRow>,
    enter: EventHandler<()>,
    leave: EventHandler<()>,
) -> Element {
    let title = match &model.type_name {
        Some(t) if !t.is_empty() => format!("{}: {t}", model.expression),
        _ => model.expression.clone(),
    };
    let tip = tip(mac);
    rsx! {
        div { id: "debug-hover", class: "ed-menu ed-dbg-hover", role: "tooltip", "aria-label": "디버그 호버", "data-ed": "debug-hover", style: "{style}",
            onmouseenter: move |_| enter.call(()),
            onmouseleave: move |_| leave.call(()),
            if model.complex {
                div { id: "debug-hover-title", class: "ed-dbg-htitle", title: "{title}",
                    span { class: "ed-dbg-val", "{model.value}" }
                }
                div { class: "ed-dbg-htree", role: "tree", "aria-label": "{model.expression}",
                    for (i, row) in model.rows.into_iter().enumerate() {
                        {
                            let label = match (&row.error, row.value.is_empty()) {
                                (Some(e), _) => e.clone(),
                                (None, true) => row.name.clone(),
                                (None, false) => format!("{} = {}", row.name, row.value),
                            };
                            let row_title = row.type_name.clone().unwrap_or_default();
                            let depth = row.depth;
                            let expandable = row.reference > 0;
                            let expanded = row.expanded;
                            let clicked = row.clone();
                            rsx! {
                                div { key: "{row.path}", id: "debug-hover-row-{i}", class: "ed-tn ed-dbg-var", role: "treeitem",
                                    "aria-expanded": if expandable { "{expanded}" } else { "" },
                                    "aria-label": "{label}", title: "{row_title}", style: "--d:{depth}",
                                    onclick: move |_| { if expandable { toggle.call(clicked.clone()); } },
                                    if expandable { {super::editor_debug_view::chevron(expanded)} } else { span { class: "chev-sp" } }
                                    if let Some(error) = &row.error {
                                        span { class: "ed-dbg-err ellipsis", "{error}" }
                                    } else {
                                        span { class: "ed-dbg-name", "{row.name}" }
                                        if !row.value.is_empty() {
                                            span { class: "ed-dbg-val ellipsis", "{row.value}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { id: "debug-hover-tip", class: "ed-dbg-tip ed-dbg-muted", "{tip}" }
            } else {
                div { id: "debug-hover-value", class: "ed-dbg-hval ed-dbg-val", title: "{title}", "{model.value}" }
            }
        }
    }
}

/// The window's debug hover: one [`DebugHover`] per window thread, its card and its highlight.
pub(crate) mod view {
    use std::cell::{Cell, RefCell};
    use std::time::Instant;

    use compose_rust::code::Decoration;
    use dioxus_compose::html::prelude::*;
    use dioxus_compose::html::prelude::dioxus_signals::WritableExt;
    use crate::editor::coords::WidgetPos;
    use crate::editor::debugger::DebugUpdate;
    use crate::editor::widget::HoverPhase;
    use crate::editor_conn::uri::UriComponents;

    use super::{AnswerStep, DebugHover, DebugHoverCard, HIDING_DELAY, HoverTarget, RestStep};
    use crate::app::editor_host::HostCommand;
    use crate::app::ui::editor_workbench::Shared;

    static HOVER: crate::app::open_editors::PerWindow<RefCell<DebugHover>> = crate::app::open_editors::PerWindow::new(|| RefCell::new(DebugHover::default()));
    /// The card's anchor (document key, line, start) the editor was asked to place.
    static ASKED: crate::app::open_editors::PerWindow<RefCell<Option<(String, u32, u32)>>> = crate::app::open_editors::PerWindow::new(|| RefCell::new(None));
    static RECT: crate::app::open_editors::PerWindow<Cell<Option<compose_rust::code::CodeRect>>> = crate::app::open_editors::PerWindow::new(|| Cell::new(None));

    /// Runs `f` with the hover of the window `s` is the state of. The main window's page takes the
    /// debugger's answers for every window of the editor (FR-B5), so it is not always the caller's.
    fn hover<R>(s: &Shared, f: impl FnOnce(&mut DebugHover) -> R) -> R {
        HOVER.with_in(s.window, |cell| f(&mut cell.borrow_mut()))
    }

    fn redraw(s: &Shared) {
        let mut revision = s.revision;
        *revision.write() += 1;
    }

    fn send(s: &Shared, request: crate::editor::debugger::DebugRequest) {
        s.host.send(HostCommand::Debug(request));
    }

    /// The language hover's own event at `pos`, as the code editor would have sent it.
    fn language(s: &Shared, uri: &UriComponents, decoration: u64, pos: WidgetPos, phase: HoverPhase) {
        let event = s.bridge.borrow().on_code_hovered(uri, decoration, pos, phase);
        if let Some((uri, generation, event)) = event {
            s.host.send(HostCommand::Widget(uri, generation, event));
        }
    }

    fn show_language(s: &Shared, target: &HoverTarget) {
        language(s, &target.uri, target.decoration, target.pointer, HoverPhase::Rest);
    }

    /// The code editor's hover event. Returns `true` when the debug hover took it, so the
    /// language hover does not see it.
    pub fn code_hover(s: &Shared, uri: &UriComponents, decoration: u64, pos: WidgetPos, phase: HoverPhase) -> bool {
        if phase == HoverPhase::Leave {
            hover(s, |h| h.leave(Instant::now()));
            // Wake the window when the card's time is up.
            let revision = s.revision;
            crate::app::services::services().rt.spawn(async move {
                tokio::time::sleep(HIDING_DELAY + std::time::Duration::from_millis(20)).await;
                crate::app::editor_host::redraw(revision);
            });
            return false;
        }
        let line_text = {
            let bridge = s.bridge.borrow();
            let Some(doc) = bridge.document(uri) else { return false };
            doc.text.split('\n').nth(pos.line as usize).unwrap_or("").to_owned()
        };
        let view = s.bridge.borrow().debug().clone();
        let step = hover(s, |h| h.rest(&view, uri, &line_text, pos, decoration));
        match step {
            RestStep::Language => {
                redraw(s);
                false
            }
            RestStep::Keep => true,
            RestStep::Debug(request) => {
                // `preventDefaultEditorHover`: the language hover goes while the value is asked for.
                language(s, uri, decoration, pos, HoverPhase::Leave);
                send(s, *request);
                true
            }
        }
    }

    /// A debug update, after the bridge took it: each window of the editor looks for its own hover.
    pub fn on_debug(s: &Shared, update: &DebugUpdate) {
        for window in s.windows() {
            answer(&window, update);
        }
    }

    fn answer(s: &Shared, update: &DebugUpdate) {
        let changed = match update {
            DebugUpdate::Evaluated { id, result, .. } => {
                match hover(s, |h| h.evaluated(*id, result)) {
                    AnswerStep::Ignore => false,
                    AnswerStep::Show(children) => {
                        if let Some(request) = children {
                            send(s, request);
                        }
                        true
                    }
                    AnswerStep::Fallback(target) => {
                        show_language(s, &target);
                        true
                    }
                }
            }
            DebugUpdate::HoverExpression { id, expression, start_line, start_column, end_line, end_column } => {
                hover(s, |h| {
                    h.expression_given(*id, expression, (*start_line, *start_column), (*end_line, *end_column))
                });
                false
            }
            DebugUpdate::Variables { session, reference, variables, error } => {
                hover(s, |h| h.variables(session, *reference, variables, error.as_ref()))
            }
            DebugUpdate::Sessions { .. } | DebugUpdate::CallStack { .. } => {
                let view = s.bridge.borrow().debug().clone();
                hover(s, |h| {
                    let before = h.visible(Instant::now()).is_some();
                    h.follow(&view);
                    before != h.visible(Instant::now()).is_some()
                })
            }
            _ => false,
        };
        if changed {
            redraw(s);
        }
    }

    pub fn hide(s: &Shared) {
        let was = hover(s, |h| h.visible(Instant::now()).is_some());
        hover(s, |h| h.hide());
        if was {
            redraw(s);
        }
    }

    /// A key the focused code editor offers: Alt switches to the language hover, Ctrl and Cmd
    /// keep the hover, any other key hides it. The key goes on either way.
    pub fn code_key(s: &Shared, event: &compose_rust::KeyEvent) {
        if super::is_alt_alone(event.key(), event.text(), event.alt_key()) {
            if let Some(target) = hover(s, |h| h.alt_pressed()) {
                show_language(s, &target);
            }
            redraw(s);
            return;
        }
        if !super::keeps_hover(event.key(), event.text(), event.ctrl_key(), event.alt_key(), event.meta_key()) {
            hide(s);
        }
    }

    /// [`DebugHover::highlight`] of the window's hover.
    pub fn highlight(s: &Shared, uri: &UriComponents, version: u32) -> Option<Decoration> {
        hover(s, |h| h.highlight(uri, version, Instant::now()))
    }

    /// Ask the editor where the card's expression is drawn, once per card.
    pub fn place(s: &Shared, uri: &UriComponents, handle: &dioxus_compose::CodeEditorHandle) {
        let at = hover(s, |h| {
            h.visible(Instant::now()).filter(|t| t.uri == *uri).map(|t| (uri.key(), t.line, t.start))
        });
        let Some(at) = at else {
            ASKED.with_in(s.window, |a| *a.borrow_mut() = None);
            return;
        };
        if ASKED.with_in(s.window, |a| a.borrow().as_ref() == Some(&at)) {
            return;
        }
        ASKED.with_in(s.window, |a| *a.borrow_mut() = Some(at.clone()));
        RECT.with_in(s.window, |r| r.set(None));
        let (revision, window) = (s.revision, s.window);
        handle.query_position_rect(compose_rust::code::Position::new(at.1, at.2), move |rect| {
            RECT.with_in(window, |r| r.set(rect));
            let mut revision = revision;
            *revision.write() += 1;
        });
    }

    /// Where the editor of `window` drew the card's expression, for a test without a renderer.
    #[cfg(test)]
    pub fn placed(window: u32, rect: compose_rust::code::CodeRect) {
        RECT.with_in(window, |r| r.set(Some(rect)));
    }

    /// The card over the editor, while a value is shown and its place is known.
    pub fn card(s: &Shared) -> Element {
        let Some(model) = hover(s, |h| h.card(Instant::now())) else { return rsx! {} };
        let Some(rect) = RECT.with_in(s.window, |r| r.get()) else { return rsx! {} };
        let height = crate::app::ui::window_size::current_window_size().height_dp;
        let style = crate::app::ui::editor::hover_card_style(rect, height);
        let mac = crate::app::ui::keymap::Os::current() == crate::app::ui::keymap::Os::Mac;
        let (toggle_s, enter_s, leave_s) = (s.clone(), s.clone(), s.clone());
        rsx! {
            DebugHoverCard { model, style, mac,
                toggle: move |row| {
                    let request = hover(&toggle_s, |h| h.toggle(&row));
                    if let Some(request) = request { send(&toggle_s, request); }
                    redraw(&toggle_s);
                },
                enter: move |_| hover(&enter_s, |h| h.enter_card()),
                leave: move |_| {
                    hover(&leave_s, |h| h.leave_card(Instant::now()));
                    let revision = leave_s.revision;
                    crate::app::services::services().rt.spawn(async move {
                        tokio::time::sleep(HIDING_DELAY + std::time::Duration::from_millis(20)).await;
                        crate::app::editor_host::redraw(revision);
                    });
                },
            }
        }
    }
}

#[cfg(test)]
#[path = "editor_debug_hover/tests.rs"]
mod tests;
