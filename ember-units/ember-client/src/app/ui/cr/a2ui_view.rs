//! An A2UI surface drawn inside a conversation turn with the widgets the rest of Ember uses.
//!
//! The conversation's surfaces are rebuilt from its messages ([`A2uiTurns::build`]); a fenced
//! `a2ui` block draws the surfaces it was the last block to touch, and an earlier block for the
//! same surface draws a one-line note instead. What the person changes in an input lives in a
//! per-surface state on top of what the messages say, until a later message changes that path.
//! A component the toolkit cannot draw yet is a labelled placeholder naming its type, never
//! dropped.

#![allow(non_snake_case)]

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use chrono::{NaiveDate, NaiveTime, Timelike};
use compose_rust::runtime::{MutableState, key, mutable_state_of, remember, remember_with_key};
use compose_rust::ui as cu;
use compose_rust::schema::MediaErrorCode;
use compose_rust::ui::Modifier;
use compose_rust::{
    Alignment, Arrangement, ContentScale, IconRole, ShapeRole, TextInputKind, TextOverflow, TypeRole,
};
use serde_json::{Value, json};

use super::compat::{MdBlock, MessageText, parse_markdown_blocks};
use super::components::{
    AppButton, ButtonKind, EmberField, FieldOptions, NamedClickableOn, NamedDisabled, Txt,
    button_style_for,
};
use super::theme::*;
use crate::app::a2ui::{
    ACTION_LANG, Children, Component, ComponentKind, Message, Press, Surface, SurfaceStore,
    is_a2ui_action_lang, is_a2ui_lang, parse_action, parse_block, pointer,
};
use crate::app::services::services;
use crate::core::transcript::TranscriptItem;

/// The placeholder text for a picture whose bytes are no format the toolkit draws.
pub const IMAGE_UNSUPPORTED: &str = "Image: 지원하지 않는 그림 형식";

/// Whether a player may open `url`: `http` and `https` only. The toolkit's player also opens
/// `file:`, and a surface comes from an agent, so it must not reach this device's files.
pub fn media_url_allowed(url: &str) -> bool {
    url.split_once(':').is_some_and(|(s, _)| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))
}

/// The placeholder text for a Video or AudioPlayer whose URL is refused.
pub fn media_refused(type_name: &str) -> String {
    format!("{type_name}: http, https 주소만 재생할 수 있습니다")
}

/// The placeholder text for a Video or AudioPlayer whose player failed.
pub fn media_failed(type_name: &str, code: MediaErrorCode) -> String {
    let why = match code {
        MediaErrorCode::Network => "주소에서 받지 못했습니다",
        MediaErrorCode::Decode => "파일을 읽지 못했습니다",
        MediaErrorCode::Unsupported => "이 기기에서 지원하지 않는 형식입니다",
        MediaErrorCode::Unavailable => "이 기기에는 재생기가 없습니다",
        MediaErrorCode::NotAllowed => "이 기기가 재생을 막았습니다",
    };
    format!("{type_name}: {why}")
}

/// The placeholder text for an Image whose picture the renderer could not draw.
pub fn image_failed(code: cu::ImageErrorCode) -> &'static str {
    match code {
        cu::ImageErrorCode::Unreadable => "Image: 그림을 읽지 못했습니다",
        cu::ImageErrorCode::TooLarge => "Image: 그림이 너무 큽니다",
        cu::ImageErrorCode::Unsupported => "Image: 이 기기에서 지원하지 않는 형식입니다",
    }
}

/// The placeholder text for a type outside the basic catalog.
pub fn unknown_label(type_name: &str) -> String {
    format!("{type_name}: 알 수 없는 컴포넌트")
}

/// The line a block shows while it is still arriving.
pub const RECEIVING: &str = "UI 받는 중";

/// The note an earlier block draws for a surface a later block updated.
pub fn updated_note(surface_id: &str) -> String {
    format!("UI \"{surface_id}\" 업데이트됨: 최신 상태는 아래에 있습니다")
}

/// The note a block draws for a surface that was closed (`deleteSurface`).
pub fn closed_note(surface_id: &str) -> String {
    format!("UI \"{surface_id}\" 닫힘")
}

/// The line a block that failed shows.
pub fn error_line(error: &str) -> String {
    format!("UI 오류: {error}")
}

// ---- the conversation's surfaces --------------------------------------------------------------

/// One closed `a2ui` block of a message: the surfaces it touched and why it failed, if it did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BlockInfo {
    pub surfaces: Vec<String>,
    pub error: Option<String>,
    /// Surfaces this block deleted and did not create again: their pictures can be let go.
    pub deleted: Vec<String>,
}

#[derive(Debug, Default)]
struct TurnsInner {
    sid: String,
    store: SurfaceStore,
    /// Keyed by (message seq, index of the `a2ui` block within the message).
    blocks: HashMap<(i64, usize), BlockInfo>,
    /// The block that last touched each surface.
    last: HashMap<String, (i64, usize)>,
    /// The block that created each surface as it is now.
    created: HashMap<String, (i64, usize)>,
    /// The line each `a2ui-action` block of the person draws, keyed by (message seq, index of the
    /// `a2ui-action` block within the message).
    actions: HashMap<(i64, usize), String>,
    /// The bodies of the blocks applied, so a sent edit can tell when it has come back.
    bodies: HashSet<String>,
}

thread_local! {
    /// The deletes whose pictures were released: (conversation, seq, block index, surface).
    static RELEASED: RefCell<HashSet<(String, i64, usize, String)>> = RefCell::new(HashSet::new());
}

/// What the person did to one surface. The conversation holds it, not the row that draws the
/// surface, so it is there when the row scrolls away and comes back (NFR-L7).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceState {
    /// Whether the 편집 sheet is open.
    editing: MutableState<bool>,
    /// What is typed in the 편집 sheet and not applied yet.
    draft: MutableState<Option<String>>,
    pending: MutableState<Option<PendingEdit>>,
    overrides: MutableState<Vec<Override>>,
    /// What is chosen in single components, by component and data path.
    parts: MutableState<HashMap<String, Part>>,
}

/// What is chosen in one component, apart from the surface's data.
#[derive(Debug, Clone, Default, PartialEq)]
struct Part {
    /// The chosen tab of a Tabs.
    tab: usize,
    /// Whether a Modal is open.
    open: bool,
    /// The filter typed in a ChoicePicker.
    filter: String,
    /// The text typed in a field that is not bound to the data, after the value it had then.
    typed: Option<(String, String)>,
    /// The address a player or a picture failed with, and the words shown in its place.
    failed: Option<(String, String)>,
}

impl SurfaceState {
    /// A new state. A composable: it lives as long as the caller remembers it.
    pub fn remember() -> Self {
        remember(|| Self {
            editing: mutable_state_of(false),
            draft: mutable_state_of(None),
            pending: mutable_state_of(None),
            overrides: mutable_state_of(Vec::new()),
            parts: mutable_state_of(HashMap::new()),
        })
    }

    fn part(&self, id: &str) -> Part {
        self.parts.with(|parts| parts.get(id).cloned().unwrap_or_default())
    }

    /// What to show in the place of the component `id` when `url` failed there.
    fn failed(&self, id: &str, url: &str) -> Option<String> {
        self.part(id).failed.filter(|(tried, _)| tried == url).map(|(_, why)| why)
    }

    /// What a field without a binding shows when the surface gives it `value`: what the person
    /// typed over that value, if anything.
    fn typed(&self, id: &str, value: String) -> String {
        match self.part(id).typed {
            Some((over, typed)) if over == value => typed,
            _ => value,
        }
    }

    fn set_part(&self, id: &str, change: impl FnOnce(&mut Part)) {
        self.parts.update(|parts| change(parts.entry(id.to_string()).or_default()));
    }
}

/// The surfaces of one conversation, rebuilt from its messages, which block draws each, and what
/// the person did to each, by surface id.
#[derive(Debug, Clone, Default)]
pub struct A2uiTurns(Rc<TurnsInner>, Rc<HashMap<String, SurfaceState>>);

impl A2uiTurns {
    /// Replay every closed `a2ui` block of the conversation's user and assistant messages in
    /// order. A block still open (a reply streaming in) is not applied.
    pub fn build(sid: &str, items: &[TranscriptItem]) -> Self {
        let mut inner = TurnsInner { sid: sid.to_string(), ..Default::default() };
        for item in items {
            let (seq, text) = match item {
                TranscriptItem::User { seq, text } | TranscriptItem::Assistant { seq, text, .. } => {
                    (*seq, text)
                }
                _ => continue,
            };
            let from_person = matches!(item, TranscriptItem::User { .. });
            let mut index = 0;
            let mut action_index = 0;
            for block in parse_markdown_blocks(text) {
                let MdBlock::Code { lang: Some(lang), code, closed } = block else { continue };
                if is_a2ui_action_lang(&lang) {
                    if from_person && let Some(action) = parse_action(&code) {
                        let label = inner
                            .store
                            .get(&action.surface_id)
                            .and_then(|s| s.text_under(&action.component_id));
                        inner.actions.insert((seq, action_index), action.line(label.as_deref()));
                    }
                    action_index += 1;
                    continue;
                }
                if !is_a2ui_lang(&lang) {
                    continue;
                }
                let key = (seq, index);
                index += 1;
                if !closed {
                    continue;
                }
                let mut info = BlockInfo::default();
                match parse_block(&code) {
                    Ok(messages) => {
                        for m in &messages {
                            let id = m.surface_id().to_string();
                            if !info.surfaces.contains(&id) {
                                info.surfaces.push(id);
                            }
                        }
                        if let Err(e) = inner.store.apply_block(&code) {
                            info.error = Some(e.to_string());
                        }
                        for m in &messages {
                            if let Message::CreateSurface { surface_id, .. } = m {
                                inner.created.insert(surface_id.clone(), key);
                            }
                            if let Message::DeleteSurface { surface_id } = m
                                && inner.store.get(surface_id).is_none()
                                && !info.deleted.contains(surface_id)
                            {
                                info.deleted.push(surface_id.clone());
                            }
                        }
                        inner.bodies.insert(code.clone());
                    }
                    Err(e) => info.error = Some(e.to_string()),
                }
                for id in &info.surfaces {
                    inner.last.insert(id.clone(), key);
                }
                inner.blocks.insert(key, info);
            }
        }
        Self(Rc::new(inner), Rc::default())
    }

    /// [`A2uiTurns::build`] for the screen: the pictures of surfaces deleted since the last
    /// build are released, once per deleting block.
    pub fn for_view(sid: &str, items: &[TranscriptItem]) -> Self {
        let turns = Self::build(sid, items);
        turns.release_deleted(&mut |key: &str| crate::app::a2ui_assets::release_surface(key));
        turns
    }

    /// These surfaces with a [`SurfaceState`] for each. A composable: a state lives as long as
    /// its surface is in the conversation. An update keeps it, and a surface created again starts
    /// clean.
    pub fn remember_states(self) -> Self {
        let states = self
            .store()
            .surfaces()
            .iter()
            .map(|s| (s.id.clone(), key(self.state_key(&s.id), SurfaceState::remember)))
            .collect();
        Self(self.0, Rc::new(states))
    }

    /// The key of the person's state of `surface_id`. It names the block that created the surface.
    fn state_key(&self, surface_id: &str) -> String {
        let (seq, index) = self.0.created.get(surface_id).copied().unwrap_or_default();
        format!("{}\u{1f}{seq}\u{1f}{index}", model_key(&self.0.sid, surface_id))
    }

    /// Whether an 편집 sheet or a Modal of a surface is open.
    pub fn dialog_open(&self) -> bool {
        self.1.values().any(|s| s.editing.get() || s.parts.with(|parts| parts.values().any(|p| p.open)))
    }

    /// Call `release` with the surface key ([`model_key`]) of every surface a block deleted, the
    /// first time that block is seen on this thread. A rebuild of the same transcript releases
    /// nothing again.
    pub fn release_deleted(&self, release: &mut dyn FnMut(&str)) {
        for (&(seq, index), info) in &self.0.blocks {
            for id in &info.deleted {
                let mark = (self.0.sid.clone(), seq, index, id.clone());
                if RELEASED.with(|r| r.borrow_mut().insert(mark)) {
                    release(&model_key(&self.0.sid, id));
                }
            }
        }
    }

    /// Whether a block with this body has been applied.
    pub fn applied(&self, body: &str) -> bool {
        self.0.bodies.contains(body)
    }

    pub fn sid(&self) -> &str {
        &self.0.sid
    }

    pub fn store(&self) -> &SurfaceStore {
        &self.0.store
    }

    pub fn block(&self, seq: i64, index: usize) -> Option<&BlockInfo> {
        self.0.blocks.get(&(seq, index))
    }

    /// The line for the person's `a2ui-action` block `index` of message `seq`; `None` for an
    /// agent's block and one that does not parse, which stay code.
    pub fn action_line(&self, seq: i64, index: usize) -> Option<&str> {
        self.0.actions.get(&(seq, index)).map(String::as_str)
    }

    /// Whether the block at (`seq`, `index`) is the one that draws `surface_id`.
    pub fn draws(&self, surface_id: &str, seq: i64, index: usize) -> bool {
        self.0.last.get(surface_id) == Some(&(seq, index))
    }
}

/// Send `text` to the conversation as the person's next message, through the outbox.
pub fn send_to_conversation(sid: &str, text: String) {
    let s = services();
    s.outbox.lock().unwrap().push(sid, text);
    s.bump_outbox();
    s.drive_outbox(sid);
}

/// The transport key the surface's data model rides under, beside the action message.
pub const RENDERER_DATA_MODEL_KEY: &str = "a2uiRendererDataModel";

/// The message that carries a pressed Button's action to the agent: the A2UI `action` message on
/// the first line and, for a surface created with `sendDataModel`, the transport metadata
/// `{"a2uiRendererDataModel": ...}` on the second.
pub fn action_message(action: &Value, data_model: Option<&Value>) -> String {
    match data_model {
        Some(model) => {
            let mut meta = serde_json::Map::new();
            meta.insert(RENDERER_DATA_MODEL_KEY.into(), model.clone());
            let meta = Value::Object(meta);
            format!("```{ACTION_LANG}\n{action}\n{meta}\n```")
        }
        None => format!("```{ACTION_LANG}\n{action}\n```"),
    }
}

/// What pressing a Button does.
#[derive(Debug, Clone, PartialEq)]
pub enum ButtonAction {
    /// An `event` action: this message goes to the conversation.
    Send(String),
    /// The `openUrl` client function: open this link in the person's browser.
    OpenUrl(String),
    /// The press cannot run; this line is drawn under the button so it is not silently lost.
    Note(String),
    /// Nothing to do: no action, or a local function call that ran.
    None,
}

/// The line drawn under a button whose press failed.
pub fn press_error(error: &str) -> String {
    format!("동작 오류: {error}")
}

/// What pressing `component_id` does now, from [`Surface::press_now`]. An `event` action becomes
/// the message to send, with the surface's data model when it asked for that; `openUrl` gives an
/// `http` or `https` link to open; any other function call runs locally and shows nothing.
pub fn button_action(surface: &Surface, component_id: &str, base: Option<&str>) -> ButtonAction {
    if surface.component(component_id).and_then(|c| c.prop("action")).is_none() {
        return ButtonAction::None;
    }
    match surface.press_now(component_id, base) {
        Ok(Press::Send(action)) => {
            ButtonAction::Send(action_message(&action, surface.renderer_data_model().as_ref()))
        }
        Ok(Press::OpenUrl(url)) => ButtonAction::OpenUrl(url),
        Ok(Press::Ran(_)) => ButtonAction::None,
        Err(e) => ButtonAction::Note(press_error(&e.to_string())),
    }
}

/// Open a link from an `openUrl` action with the OS handler.
fn open_url(url: &str) {
    if let Err(err) = ember_platform::open::url(url) {
        tracing::warn!(url = %url, error = %err, "failed to open an A2UI link");
    }
}

/// One `a2ui` block in a turn: a quiet line while it arrives, its error, and the surfaces it is
/// the last block to touch (earlier blocks for the same surface draw a one-line note).
pub fn A2uiBlock(turns: &A2uiTurns, seq: i64, index: usize, closed: bool) {
    let p = ember_theme().palette;
    let muted = Some(paint(p.muted));
    if !closed {
        Txt(RECEIVING, TypeRole::Caption, muted, Some(1), None, None, None);
        return;
    }
    let Some(info) = turns.block(seq, index) else { return };
    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
        if let Some(error) = &info.error {
            Txt(&error_line(error), TypeRole::Caption, Some(paint(p.red.strong)), None, None, None, None);
        }
        for id in &info.surfaces {
            if !turns.draws(id, seq, index) {
                Txt(&updated_note(id), TypeRole::Caption, muted, Some(1), Some(TextOverflow::Ellipsis), None, None);
                continue;
            }
            match turns.store().get(id) {
                Some(surface) => {
                    if let Some(state) = turns.1.get(id) {
                        A2uiSurfaceEditable(turns, surface, *state);
                    }
                }
                None => Txt(&closed_note(id), TypeRole::Caption, muted, Some(1), None, None, None),
            }
        }
    }) };
}

/// A surface with its 편집 sheet wired: actions and applied edits go to the conversation.
fn A2uiSurfaceEditable(turns: &A2uiTurns, surface: &Surface, state: SurfaceState) {
    let sid = turns.sid().to_string();
    let SurfaceState { editing, draft, pending, overrides, .. } = state;
    let shown = shown_surface(turns, surface, pending.get().as_ref());
    let on_action: Rc<dyn Fn(String)> = {
        let sid = sid.clone();
        Rc::new(move |text: String| send_to_conversation(&sid, text))
    };
    let on_edit: Rc<dyn Fn(String)> = Rc::new(move |_id: String| {
        draft.set(None);
        editing.set(true);
    });
    SurfaceBody(&sid, &shown, state, on_action, on_edit);
    if editing.get() {
        let initial = effective_surface(&shown, &overrides.get_untracked()).to_edit_json();
        // Read once to start the sheet's field: what is typed must not draw the row again.
        let written = draft.get_untracked().unwrap_or_else(|| initial.clone());
        super::a2ui_edit::A2uiEditSheet(
            initial,
            written,
            move |text: String| draft.set(Some(text)),
            move |text: String| {
                if let Ok(edited) = shown.parse_edit(&text) {
                    let block = edited.recreate_block();
                    pending.set(Some(PendingEdit { body: block_body(&block), surface: edited }));
                    overrides.set(Vec::new());
                    editing.set(false);
                    send_to_conversation(&sid, block);
                }
            },
            move || editing.set(false),
        );
    }
}

/// A structure edit the person applied and sent, drawn at once while its message is on the
/// way. `body` is the sent block's body: once a block with that body is in the transcript the
/// transcript's surface is the edited one, and this is no longer used.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingEdit {
    pub body: String,
    pub surface: Surface,
}

/// The body of the first fenced block of `block`.
pub fn block_body(block: &str) -> String {
    parse_markdown_blocks(block)
        .into_iter()
        .find_map(|b| match b {
            MdBlock::Code { code, .. } => Some(code),
            _ => None,
        })
        .unwrap_or_default()
}

/// The surface to draw: a sent edit until its message has come back, else the transcript's.
/// The edit is never applied on top of its own returned message.
pub fn shown_surface(turns: &A2uiTurns, surface: &Surface, pending: Option<&PendingEdit>) -> Surface {
    match pending {
        Some(p) if p.surface.id == surface.id && !turns.applied(&p.body) => p.surface.clone(),
        _ => surface.clone(),
    }
}

// ---- the person's edits ------------------------------------------------------------------------

/// A value the person set at `path`, over the value the messages had there (`base`). When a
/// later message changes that path the edit gives way.
#[derive(Debug, Clone, PartialEq)]
pub struct Override {
    pub path: String,
    pub base: Value,
    pub value: Value,
}

/// The key of a surface's person-side state: the conversation and the surface.
pub fn model_key(sid: &str, surface_id: &str) -> String {
    format!("{sid}\u{1f}{surface_id}")
}

/// The surface as the person sees it: the messages' surface with the person's edits on top,
/// except where a message changed the path since.
pub fn effective_surface(surface: &Surface, overrides: &[Override]) -> Surface {
    let mut out = surface.clone();
    for o in overrides {
        let now = surface.data(&o.path).cloned().unwrap_or(Value::Null);
        if now == o.base {
            let _ = out.set_data(&o.path, o.value.clone());
        }
    }
    out
}

/// `overrides` with the person's new value at `path`.
pub fn with_override(surface: &Surface, overrides: &[Override], path: &str, value: Value) -> Vec<Override> {
    let mut out: Vec<Override> = overrides.iter().filter(|o| o.path != path).cloned().collect();
    let base = surface.data(path).cloned().unwrap_or(Value::Null);
    out.push(Override { path: path.to_string(), base, value });
    out
}

/// Whether a text field on screen needs the model's value pushed into it: only when the model
/// says something other than what the field itself last reported, so the person's own typing
/// (and the input method's composition) never echoes back.
pub fn field_needs_text(last_reported: Option<&str>, model: &str) -> bool {
    last_reported.is_some_and(|last| last != model)
}

// ---- drawing -----------------------------------------------------------------------------------

#[derive(Clone)]
struct Ctx {
    key: String,
    base: Rc<Surface>,
    eff: Rc<Surface>,
    state: SurfaceState,
    on_action: Rc<dyn Fn(String)>,
    depth: usize,
}

const MAX_DEPTH: usize = 32;

/// The key of a component's [`Part`]: a component drawn for each entry of a list has one per entry.
fn part_id(id: &str, base: Option<&str>) -> String {
    format!("{id}/{}", base.unwrap_or_default())
}

impl Ctx {
    fn write(&self, path: &str, value: Value) {
        let next = with_override(&self.base, &self.state.overrides.get_untracked(), path, value);
        self.state.overrides.set(next);
    }

    fn deeper(&self) -> Self {
        Self { depth: self.depth + 1, ..self.clone() }
    }

    fn resolved(&self, c: &Component, prop: &str, base: Option<&str>) -> Value {
        match c.prop(prop) {
            Some(v) => self.eff.resolve(v, base).unwrap_or(Value::Null),
            None => Value::Null,
        }
    }

    fn text(&self, c: &Component, prop: &str, base: Option<&str>) -> String {
        as_text(&self.resolved(c, prop, base))
    }

    /// A boolean property, coerced the way A2UI coerces booleans; `default` when it is absent
    /// or cannot be resolved.
    fn flag(&self, c: &Component, prop: &str, base: Option<&str>, default: bool) -> bool {
        match c.prop(prop) {
            Some(v) => self.eff.resolve_bool(v, base).unwrap_or(default),
            None => default,
        }
    }

    fn checks(&self, id: &str, base: Option<&str>) -> Vec<String> {
        self.eff.run_checks(id, base).unwrap_or_else(|e| vec![e.to_string()])
    }
}

fn as_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The data path a property is bound to, as an absolute pointer.
fn bound_path(c: &Component, prop: &str, base: Option<&str>) -> Option<String> {
    let path = c.prop(prop)?.get("@path")?.as_str()?;
    Some(pointer::join(base, path))
}

/// The children of a container, each with the item path it is drawn for.
fn child_list(ctx: &Ctx, c: &Component, base: Option<&str>) -> Vec<(String, Option<String>)> {
    match c.children() {
        Children::None => Vec::new(),
        Children::Ids(ids) => ids.into_iter().map(|id| (id, base.map(str::to_string))).collect(),
        Children::Template { path, component_id } => {
            let full = pointer::join(base, &path);
            let n = ctx.eff.data(&full).and_then(Value::as_array).map_or(0, Vec::len);
            (0..n).map(|i| (component_id.clone(), Some(format!("{full}/{i}")))).collect()
        }
    }
}

/// One surface, drawn from its root under a small header with 편집.
pub fn A2uiSurfaceView(sid: &str, surface: &Surface, on_action: Rc<dyn Fn(String)>, on_edit: Rc<dyn Fn(String)>) {
    let state = key(model_key(sid, &surface.id), SurfaceState::remember);
    SurfaceBody(sid, surface, state, on_action, on_edit);
}

/// [`A2uiSurfaceView`] over a person-side state the caller holds.
fn SurfaceBody(
    sid: &str,
    surface: &Surface,
    state: SurfaceState,
    on_action: Rc<dyn Fn(String)>,
    on_edit: Rc<dyn Fn(String)>,
) {
    let p = ember_theme().palette;
    let key = model_key(sid, &surface.id);
    let eff = Rc::new(effective_surface(surface, &state.overrides.get()));
    let ctx = Ctx { key, base: Rc::new(surface.clone()), eff, state, on_action, depth: 0 };
    let surface_id = surface.id.clone();
    { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new()
            .fill_max_width()
            .border(1.0, paint(p.line))
            .squircle(CORNER_MD)
            .padding(SP[2]), {
        { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
            Txt(&surface_id, TypeRole::Caption, Some(paint(p.muted)), Some(1), Some(TextOverflow::Ellipsis), Some(1.0), None);
            let id = surface_id.clone();
            AppButton("편집", None, ButtonKind::Default, true, true, false, move || on_edit(id.clone()));
        }) };
        if ctx.eff.root().is_some() {
            draw(&ctx, "root", None);
        } else {
            Txt(RECEIVING, TypeRole::Caption, Some(paint(p.muted)), Some(1), None, None, None);
        }
    }) };
}

fn placeholder(text: &str) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new()
            .fill_max_width()
            .background(paint(p.surface_2))
            .squircle(CORNER_SM)
            .padding(SP[2])
            .label(text), {
        Txt(text, TypeRole::Caption, Some(paint(p.muted)), None, None, None, None);
    }) };
}

fn check_lines(failed: &[String]) {
    let p = ember_theme().palette;
    for message in failed {
        Txt(message, TypeRole::Caption, Some(paint(p.red.strong)), None, None, None, None);
    }
}

/// A child of a Row or Column, with its `weight` when it has one.
fn draw_weighted(ctx: &Ctx, id: &str, base: Option<&str>) {
    let weight = ctx.eff.component(id).and_then(|c| c.prop("weight")).and_then(Value::as_f64);
    match weight {
        Some(w) if w > 0.0 => {
            { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().weight(w as f32), {
                draw(ctx, id, base);
            }) };
        }
        _ => draw(ctx, id, base),
    }
}

fn arrangement(justify: &str) -> Option<Arrangement> {
    match justify {
        "start" => Some(Arrangement::Start),
        "center" => Some(Arrangement::Center),
        "end" => Some(Arrangement::End),
        "spaceBetween" => Some(Arrangement::SpaceBetween),
        "spaceAround" => Some(Arrangement::SpaceAround),
        "spaceEvenly" => Some(Arrangement::SpaceEvenly),
        _ => None,
    }
}

fn row_alignment(align: &str) -> Alignment {
    match align {
        "start" => Alignment::TopStart,
        "end" => Alignment::BottomStart,
        _ => Alignment::CenterStart,
    }
}

fn column_alignment(align: &str) -> Alignment {
    match align {
        "center" => Alignment::TopCenter,
        "end" => Alignment::TopEnd,
        _ => Alignment::TopStart,
    }
}

/// The IconRole an A2UI icon name maps to. Every name of the basic catalog has one; `None` is a
/// name outside it.
pub fn icon_role(name: &str) -> Option<IconRole> {
    Some(match name {
        "accountCircle" => IconRole::AccountCircle,
        "add" => IconRole::Add,
        "arrowBack" => IconRole::Back,
        "arrowForward" => IconRole::Forward,
        "attachFile" => IconRole::AttachFile,
        "calendarToday" => IconRole::CalendarToday,
        "call" => IconRole::Call,
        "camera" => IconRole::Camera,
        "check" => IconRole::Check,
        "close" => IconRole::Close,
        "delete" => IconRole::Delete,
        "download" => IconRole::Download,
        "edit" => IconRole::Edit,
        "event" => IconRole::Event,
        "error" => IconRole::Error,
        "fastForward" => IconRole::FastForward,
        "favorite" => IconRole::Favorite,
        "favoriteOff" => IconRole::FavoriteOff,
        "folder" => IconRole::Folder,
        "help" => IconRole::Help,
        "home" => IconRole::Home,
        "info" => IconRole::Info,
        "locationOn" => IconRole::LocationOn,
        "lock" => IconRole::Lock,
        "lockOpen" => IconRole::LockOpen,
        "mail" => IconRole::Mail,
        "menu" => IconRole::Menu,
        "moreVert" => IconRole::MoreVert,
        "moreHoriz" => IconRole::More,
        "notificationsOff" => IconRole::NotificationsOff,
        "notifications" => IconRole::Bell,
        "pause" => IconRole::Pause,
        "payment" => IconRole::Payment,
        "person" => IconRole::Person,
        "phone" => IconRole::Phone,
        "photo" => IconRole::Image,
        "play" => IconRole::Play,
        "print" => IconRole::Print,
        "refresh" => IconRole::Refresh,
        "rewind" => IconRole::Rewind,
        "search" => IconRole::Search,
        "send" => IconRole::Send,
        "settings" => IconRole::Settings,
        "share" => IconRole::Share,
        "shoppingCart" => IconRole::Bag,
        "skipNext" => IconRole::SkipNext,
        "skipPrevious" => IconRole::SkipPrevious,
        "star" => IconRole::Star,
        "starHalf" => IconRole::StarHalf,
        "starOff" => IconRole::StarOff,
        "stop" => IconRole::Stop,
        "upload" => IconRole::Upload,
        "visibility" => IconRole::Visibility,
        "visibilityOff" => IconRole::VisibilityOff,
        "volumeDown" => IconRole::VolumeDown,
        "volumeMute" => IconRole::VolumeMute,
        "volumeOff" => IconRole::VolumeOff,
        "volumeUp" => IconRole::VolumeUp,
        "warning" => IconRole::Warning,
        _ => return None,
    })
}

/// The placeholder text for an icon name outside the basic catalog.
pub fn unknown_icon_label(name: &str) -> String {
    format!("Icon \"{name}\": 알 수 없는 아이콘")
}

const EPOCH: NaiveDate = match NaiveDate::from_ymd_opt(1970, 1, 1) {
    Some(d) => d,
    None => panic!("epoch"),
};

/// An ISO 8601 date, time or date-time split into days since 1970-01-01 and minutes since
/// midnight.
pub fn parse_date_time(value: &str) -> (Option<i64>, Option<u32>) {
    let (date, time) = match value.split_once('T') {
        Some((d, t)) => (Some(d), Some(t)),
        None if value.contains(':') => (None, Some(value)),
        None => (Some(value), None),
    };
    let days = date
        .and_then(|d| NaiveDate::parse_from_str(d.get(..10).unwrap_or(d), "%Y-%m-%d").ok())
        .map(|d| (d - EPOCH).num_days());
    let minutes = time
        .and_then(|t| NaiveTime::parse_from_str(t.get(..5).unwrap_or(t), "%H:%M").ok())
        .map(|t| t.hour() * 60 + t.minute());
    (days, minutes)
}

/// The ISO form written back: the date, the time, or both, as the input shows them.
pub fn format_date_time(days: Option<i64>, minutes: Option<u32>) -> String {
    let date = days.map(|d| (EPOCH + chrono::Duration::days(d)).format("%Y-%m-%d").to_string());
    let time = minutes.map(|m| format!("{:02}:{:02}", m / 60, m % 60));
    match (date, time) {
        (Some(d), Some(t)) => format!("{d}T{t}:00"),
        (Some(d), None) => d,
        (None, Some(t)) => t,
        (None, None) => String::new(),
    }
}

fn draw(ctx: &Ctx, id: &str, base: Option<&str>) {
    let p = ember_theme().palette;
    let Some(c) = ctx.eff.component(id).cloned() else {
        placeholder(&format!("\"{id}\": 없는 컴포넌트"));
        return;
    };
    if ctx.depth > MAX_DEPTH {
        placeholder(&format!("{}: 너무 깊이 중첩됨", c.kind.name()));
        return;
    }
    let inner = ctx.deeper();
    let label_of = |prop: &str| ctx.text(&c, prop, base);
    match &c.kind {
        ComponentKind::Text => {
            let text = label_of("text");
            if c.prop("variant").and_then(Value::as_str) == Some("caption") {
                Txt(&text, TypeRole::Caption, None, None, None, None, None);
            } else {
                MessageText(&text, None);
            }
        }
        ComponentKind::Row | ComponentKind::Column => {
            let kids = child_list(ctx, &c, base);
            let justify = c.prop("justify").and_then(Value::as_str).unwrap_or("start");
            let align = c.prop("align").and_then(Value::as_str).unwrap_or("start");
            let arr = arrangement(justify);
            let stretch = justify == "stretch";
            let body = || {
                for (kid, kid_base) in &kids {
                    if stretch {
                        { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().weight(1.0), {
                            draw(&inner, kid, kid_base.as_deref());
                        }) };
                    } else {
                        draw_weighted(&inner, kid, kid_base.as_deref());
                    }
                }
            };
            if c.kind == ComponentKind::Row {
                { use ::compose_rust::ui::Row; Row!(arrangement = arr, alignment = row_alignment(align), spacing = SP[1], modifier = Modifier::new().fill_max_width(), content = body) };
            } else {
                { use ::compose_rust::ui::Column; Column!(arrangement = arr, alignment = column_alignment(align), spacing = SP[1], modifier = Modifier::new().fill_max_width(), content = body) };
            }
        }
        ComponentKind::List => {
            let kids = Rc::new(child_list(ctx, &c, base));
            let count = kids.len();
            let horizontal = c.prop("direction").and_then(Value::as_str) == Some("horizontal");
            let (k1, k2, ctx2) = (kids.clone(), kids, inner.clone());
            let key = move |i: usize| format!("{i}/{}", k1[i].0);
            let item = move |i: usize| {
                let (kid, kid_base) = &k2[i];
                draw(&ctx2, kid, kid_base.as_deref());
            };
            if horizontal {
                { use ::compose_rust::ui::LazyRow; LazyRow!(modifier = Modifier::new().fill_max_width(), content = |scope| {
                    scope.items_keyed(count, key, item);
                }) };
            } else {
                { use ::compose_rust::ui::LazyColumn; LazyColumn!(modifier = Modifier::new().fill_max_width().max_height(LIST_MAX_HEIGHT), content = |scope| {
                    scope.items_keyed(count, key, item);
                }) };
            }
        }
        ComponentKind::Card => {
            let kids = child_list(ctx, &c, base);
            { use ::compose_rust::ui::Card; Card!(modifier = Modifier::new().fill_max_width(), {
                { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width().padding(SP[2]), {
                    for (kid, kid_base) in &kids {
                        draw(&inner, kid, kid_base.as_deref());
                    }
                }) };
            }) };
        }
        ComponentKind::Tabs => {
            let tabs: Vec<(String, String)> = c
                .prop("tabs")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .map(|t| {
                            let title = t.get("title").map(|v| as_text(&ctx.eff.resolve(v, base).unwrap_or(Value::Null))).unwrap_or_default();
                            let child = t.get("child").and_then(Value::as_str).unwrap_or_default().to_string();
                            (title, child)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let (state, part) = (ctx.state, part_id(&c.id, base));
            let current = state.part(&part).tab.min(tabs.len().saturating_sub(1));
            { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                { use ::compose_rust::ui::Tabs; Tabs!(current, modifier = Modifier::new().fill_max_width(), color = paint(p.ink), {
                    for (i, (title, _)) in tabs.iter().enumerate() {
                        let part = part.clone();
                        // The colours of a chosen chip (`FilterChip`): the toolkit's own mark is the
                        // surface's colour, which a surface does not show.
                        let ink = if i == current { p.ink_text } else { p.text_2 };
                        { use ::compose_rust::ui::Box; Box!(on_click = Some(move || state.set_part(&part, |p| p.tab = i)), modifier = Modifier::new().padding(SP[2]).selected(i == current), {
                            Txt(title, TypeRole::Body, Some(paint(ink)), Some(1), None, None, None);
                        }) };
                    }
                }) };
                if let Some((_, child)) = tabs.get(current) {
                    draw(&inner, child, base);
                }
            }) };
        }
        ComponentKind::Modal => {
            let trigger = c.prop("trigger").and_then(Value::as_str).unwrap_or_default().to_string();
            let body = c.prop("content").and_then(Value::as_str).unwrap_or_default().to_string();
            let (state, part) = (ctx.state, part_id(&c.id, base));
            let to_open = part.clone();
            { use ::compose_rust::ui::Box; Box!(on_click = Some(move || state.set_part(&to_open, |p| p.open = true)), {
                draw(&inner, &trigger, base);
            }) };
            // NFR-L6: a closed dialog is not built.
            if state.part(&part).open {
                { use ::compose_rust::ui::Dialog; Dialog!(true, move || state.set_part(&part, |p| p.open = false), content = || {
                    { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().padding(SP[4]), {
                        draw(&inner, &body, base);
                    }) };
                }) };
            }
        }
        ComponentKind::Divider => {
            let vertical = c.prop("axis").and_then(Value::as_str) == Some("vertical");
            { use ::compose_rust::ui::Divider; Divider!(vertical = vertical) };
        }
        ComponentKind::Button => {
            let child = match c.children() {
                Children::Ids(ids) => ids.into_iter().next(),
                _ => None,
            };
            let child_c = child.as_deref().and_then(|k| ctx.eff.component(k)).cloned();
            let (text, icon) = match &child_c {
                Some(k) if k.kind == ComponentKind::Text => (ctx.text(k, "text", base), None),
                Some(k) if k.kind == ComponentKind::Icon => {
                    let name = ctx.text(k, "name", base);
                    match icon_role(&name) {
                        Some(role) => (String::new(), Some(role)),
                        None => (unknown_icon_label(&name), None),
                    }
                }
                _ => (String::new(), None),
            };
            let failed = ctx.checks(&c.id, base);
            let enabled = failed.is_empty();
            // Ember's pills have no borderless kind: a borderless A2UI button is a default pill.
            let kind = match c.prop("variant").and_then(Value::as_str) {
                Some("primary") => ButtonKind::Primary,
                _ => ButtonKind::Default,
            };
            let note = match button_action(&ctx.eff, &c.id, base) {
                ButtonAction::Note(note) => Some(note),
                _ => None,
            };
            let (eff, on_action, id, item) = (ctx.eff.clone(), ctx.on_action.clone(), c.id.clone(), base.map(str::to_string));
            let click = move || match button_action(&eff, &id, item.as_deref()) {
                ButtonAction::Send(text) => on_action(text),
                ButtonAction::OpenUrl(url) => open_url(&url),
                ButtonAction::Note(_) | ButtonAction::None => {}
            };
            if !text.is_empty() {
                // A text label is the button's name.
                AppButton(&text, None, kind, false, enabled, false, click);
            } else {
                // The rest are named pills: an icon alone is drawn as the icon in a circle, as
                // IconButton is, any other child (a Row of an icon and a text, say) inside a pill.
                // The name is the first text under the child, failing that its first icon name, then
                // the action's event name, then the component id.
                let name = child
                    .as_deref()
                    .and_then(|k| button_name(ctx, k, base, 0))
                    .or_else(|| {
                        c.prop("action")
                            .and_then(|a| a.get("event"))
                            .and_then(|e| e.get("name"))
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| c.id.clone());
                let s = button_style_for(kind, false, enabled, p);
                let frame = Modifier::new()
                    .background(paint(s.fill))
                    .border(1.0, paint(s.border))
                    .shape_role(ShapeRole::Full);
                let frame = match icon {
                    Some(_) => frame.size(H_BTN, H_BTN).min_touch_target(super::vcs::ICON_TOUCH_TARGET),
                    None => frame.height(s.height).padding_xy(SP[3], 0.0),
                };
                let (inner2, child) = (inner.clone(), child.clone());
                let content = move || match (icon, &child) {
                    (Some(role), _) => {
                        let color = if kind == ButtonKind::Primary { s.text } else { p.text_2 };
                        { use ::compose_rust::ui::RoleIcon; RoleIcon!(role, color = paint(color)) };
                    }
                    (None, Some(k)) => draw(&inner2, k, base),
                    (None, None) => {}
                };
                if enabled {
                    NamedClickableOn(&name, frame, Some(s.fill), Alignment::Center, click, content);
                } else {
                    NamedDisabled(&name, frame, Alignment::Center, content);
                }
            }
            if let Some(note) = &note {
                Txt(note, TypeRole::Caption, Some(paint(p.muted)), None, None, None, None);
            }
            check_lines(&failed);
        }
        ComponentKind::CheckBox => {
            let label = label_of("label");
            let checked = ctx.flag(&c, "value", base, false);
            let path = bound_path(&c, "value", base);
            let failed = ctx.checks(&c.id, base);
            let w = ctx.clone();
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[1], {
                { use ::compose_rust::ui::Checkbox; Checkbox!(checked, move |v: bool| {
                    if let Some(path) = &path {
                        w.write(path, Value::Bool(v));
                    }
                }, accessible_name = label.as_str()) };
                Txt(&label, TypeRole::Body, None, None, None, None, None);
            }) };
            check_lines(&failed);
        }
        ComponentKind::TextField => {
            let variant = c.prop("variant").and_then(Value::as_str).unwrap_or("shortText");
            let label = label_of("label");
            let value = label_of("value");
            let placeholder_text = label_of("placeholder");
            let path = bound_path(&c, "value", base);
            let (state, part) = (ctx.state, part_id(&c.id, base));
            let given = value;
            let value = if path.is_none() { state.typed(&part, given.clone()) } else { given.clone() };
            let failed = ctx.checks(&c.id, base);
            let field_key = format!("{}/{}/{base:?}", ctx.key, c.id);
            let handle = remember_with_key(field_key.clone(), cu::TextFieldHandle::new);
            let last = remember_with_key(field_key, || Rc::new(RefCell::new(None::<String>)));
            let push = field_needs_text(last.borrow().as_deref(), &value);
            if push {
                handle.set_text(&value);
            }
            if push || last.borrow().is_none() {
                *last.borrow_mut() = Some(value.clone());
            }
            Txt(&label, TypeRole::Caption, Some(paint(p.muted)), None, None, None, None);
            let w = ctx.clone();
            let reported = last.clone();
            EmberField(FieldOptions {
                fill_max_width: true,
                text: Some(value),
                placeholder: placeholder_text,
                multiline: variant == "longText",
                obscured: variant == "obscured",
                // A catalog number may have a fraction.
                input_kind: if variant == "number" { TextInputKind::Decimal } else { TextInputKind::Text },
                text_handle: Some(handle),
                on_value_change: Some(Box::new(move |v: String| {
                    *reported.borrow_mut() = Some(v.clone());
                    match &path {
                        Some(path) => w.write(path, Value::String(v)),
                        None => state.set_part(&part, |p| p.typed = Some((given.clone(), v))),
                    }
                })),
                ..Default::default()
            });
            check_lines(&failed);
        }
        ComponentKind::ChoicePicker => draw_choice_picker(ctx, &c, base),
        ComponentKind::Slider => {
            let min = c.prop("min").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let max = c.prop("max").and_then(Value::as_f64).unwrap_or(1.0) as f32;
            let steps = c.prop("steps").and_then(Value::as_u64).map_or(0, |n| n.saturating_sub(1) as u32);
            let value = ctx.resolved(&c, "value", base).as_f64().unwrap_or(min as f64) as f32;
            let label = label_of("label");
            let path = bound_path(&c, "value", base);
            let failed = ctx.checks(&c.id, base);
            let w = ctx.clone();
            if !label.is_empty() {
                Txt(&label, TypeRole::Caption, Some(paint(p.muted)), None, None, None, None);
            }
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
                { use ::compose_rust::ui::Slider; Slider!(value, move |x: f32| {
                    if let Some(path) = &path {
                        w.write(path, json!(x as f64));
                    }
                }, range = (min, max), steps = steps, accessible_name = label.as_str(), modifier = Modifier::new().weight(1.0)) };
                Txt(&format!("{value}"), TypeRole::Caption, None, Some(1), None, None, None);
            }) };
            check_lines(&failed);
        }
        ComponentKind::DateTimeInput => {
            let value = label_of("value");
            let (days, minutes) = parse_date_time(&value);
            let enable_date = ctx.flag(&c, "enableDate", base, days.is_some() || minutes.is_none());
            let enable_time = ctx.flag(&c, "enableTime", base, minutes.is_some());
            let (min_days, min_minutes) = parse_date_time(&label_of("min"));
            let (max_days, max_minutes) = parse_date_time(&label_of("max"));
            let label = label_of("label");
            let path = bound_path(&c, "value", base);
            let failed = ctx.checks(&c.id, base);
            if !label.is_empty() {
                Txt(&label, TypeRole::Caption, Some(paint(p.muted)), None, None, None, None);
            }
            let today = (chrono::Local::now().date_naive() - EPOCH).num_days();
            let shown_days = days.unwrap_or(today);
            let shown_minutes = minutes.unwrap_or(0);
            let keep_time = enable_time.then_some(shown_minutes);
            let keep_date = enable_date.then_some(shown_days);
            let (w1, w2, p1, p2) = (ctx.clone(), ctx.clone(), path.clone(), path);
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[2], {
                if enable_date {
                    { use ::compose_rust::ui::DatePicker; DatePicker!(shown_days, move |d: i64| {
                        if let Some(path) = &p1 {
                            w1.write(path, Value::String(format_date_time(Some(d), keep_time)));
                        }
                    }, min = min_days, max = max_days) };
                }
                if enable_time {
                    { use ::compose_rust::ui::TimePicker; TimePicker!(shown_minutes, move |m: u32| {
                        if let Some(path) = &p2 {
                            w2.write(path, Value::String(format_date_time(keep_date, Some(m))));
                        }
                    }, min = min_minutes, max = max_minutes) };
                }
            }) };
            check_lines(&failed);
        }
        ComponentKind::Image => {
            let url = label_of("url");
            let description = label_of("description");
            use crate::app::a2ui_assets::{asset_state, AssetState};
            // Kept with its URL, so an image that gets another one tries again.
            let (state, part) = (ctx.state, part_id(&c.id, base));
            if let Some(why) = state.failed(&part, &url) {
                return placeholder(&why);
            }
            match asset_state(&ctx.key, &url) {
                AssetState::Unsupported => placeholder(IMAGE_UNSUPPORTED),
                AssetState::Failed(why) => placeholder(&format!("Image: {why}")),
                AssetState::Loading => {
                    let name = if description.is_empty() { url } else { description };
                    placeholder(&format!("Image: {name}"));
                }
                AssetState::Ready(asset) => {
                    let scale = match c.prop("fit").and_then(Value::as_str) {
                        Some("cover") => ContentScale::Crop,
                        Some("fill") => ContentScale::FillBounds,
                        _ => ContentScale::Fit,
                    };
                    let modifier = match c.prop("variant").and_then(Value::as_str) {
                        Some("icon") => Modifier::new().width(24.0).height(24.0),
                        Some("avatar") => Modifier::new().width(40.0).height(40.0).squircle(20.0),
                        Some("smallFeature") => Modifier::new().width(100.0).height(100.0),
                        Some("largeFeature") => Modifier::new().fill_max_width().max_height(400.0),
                        Some("header") => Modifier::new().fill_max_width().height(200.0),
                        _ => Modifier::new().fill_max_width().max_height(300.0),
                    };
                    let modifier = if description.is_empty() { modifier } else { modifier.label(&description) };
                    { use ::compose_rust::ui::Image; Image!(asset, modifier = modifier, content_scale = scale, on_error = Some(move |failure: cu::ImageFailure| {
                        state.set_part(&part, |p| p.failed = Some((url.clone(), image_failed(failure.code()).to_string())));
                    })) };
                }
            }
        }
        ComponentKind::Icon => {
            let name = label_of("name");
            match icon_role(&name) {
                Some(role) => {
                    { use ::compose_rust::ui::RoleIcon; RoleIcon!(role, color = paint(p.text_2)) };
                }
                None => placeholder(&unknown_icon_label(&name)),
            }
        }
        ComponentKind::Video | ComponentKind::AudioPlayer => {
            let video = c.kind == ComponentKind::Video;
            let name = if video { "Video" } else { "AudioPlayer" };
            let url = label_of("url");
            if !media_url_allowed(&url) {
                return placeholder(&media_refused(name));
            }
            // Kept with its URL, so a surface that gets another one tries again.
            let (state, part) = (ctx.state, part_id(&c.id, base));
            if let Some(why) = state.failed(&part, &url) {
                return placeholder(&why);
            }
            let tried = url.clone();
            let on_error = move |failure: cu::MediaFailure| {
                state.set_part(&part, |p| p.failed = Some((tried.clone(), media_failed(name, failure.code()))));
            };
            if video {
                let poster = label_of("posterUrl");
                let poster = if poster.is_empty() { None } else { crate::app::a2ui_assets::poster_for(&ctx.key, &poster) };
                { use ::compose_rust::ui::VideoPlayer; VideoPlayer!(url, modifier = Modifier::new().fill_max_width(), poster = poster, on_error = Some(on_error)) };
            } else {
                let description = label_of("description");
                let description = if description.is_empty() { url.clone() } else { description };
                { use ::compose_rust::ui::AudioPlayer; AudioPlayer!(url, modifier = Modifier::new().fill_max_width(), description = description.as_str(), on_error = Some(on_error)) };
            }
        }
        ComponentKind::Unknown(name) => placeholder(&unknown_label(name)),
    }
}

/// The name of a Button that has no text label: the first text, or failing that the first icon
/// name, at or under `id`, depth first.
fn button_name(ctx: &Ctx, id: &str, base: Option<&str>, depth: usize) -> Option<String> {
    first_named(ctx, id, base, depth, &ComponentKind::Text, "text")
        .or_else(|| first_named(ctx, id, base, depth, &ComponentKind::Icon, "name"))
}

/// The first non-blank `prop` of a `kind` component at or under `id`, depth first.
fn first_named(
    ctx: &Ctx,
    id: &str,
    base: Option<&str>,
    depth: usize,
    kind: &ComponentKind,
    prop: &str,
) -> Option<String> {
    if depth > MAX_DEPTH {
        return None;
    }
    let c = ctx.eff.component(id)?.clone();
    if &c.kind == kind {
        let found = ctx.text(&c, prop, base);
        return (!found.trim().is_empty()).then_some(found);
    }
    match c.children() {
        Children::Ids(ids) => ids.iter().find_map(|k| first_named(ctx, k, base, depth + 1, kind, prop)),
        _ => None,
    }
}

/// The most a List is allowed to grow inside a turn before it scrolls.
const LIST_MAX_HEIGHT: f32 = 320.0;

fn draw_choice_picker(ctx: &Ctx, c: &Component, base: Option<&str>) {
    let p = ember_theme().palette;
    let label = ctx.text(c, "label", base);
    let exclusive = c.prop("variant").and_then(Value::as_str) == Some("mutuallyExclusive");
    let chips = c.prop("displayStyle").and_then(Value::as_str) == Some("chips");
    let filterable = ctx.flag(c, "filterable", base, false);
    let selected: Vec<String> = match ctx.resolved(c, "value", base) {
        Value::Array(list) => list.iter().map(as_text).collect(),
        Value::Null => Vec::new(),
        one => vec![as_text(&one)],
    };
    let options: Vec<(String, String)> = c
        .prop("options")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|o| {
                    let label = o.get("label").map(|v| as_text(&ctx.eff.resolve(v, base).unwrap_or(Value::Null))).unwrap_or_default();
                    let value = o.get("value").map(as_text).unwrap_or_default();
                    (label, value)
                })
                .collect()
        })
        .unwrap_or_default();
    let (state, part) = (ctx.state, part_id(&c.id, base));
    let filter = state.part(&part).filter;
    let needle = filter.to_lowercase();
    let shown: Vec<(String, String)> =
        options.into_iter().filter(|(l, _)| needle.is_empty() || l.to_lowercase().contains(&needle)).collect();
    let path = bound_path(c, "value", base);
    let failed = ctx.checks(&c.id, base);
    let toggle = {
        let (w, selected) = (ctx.clone(), selected.clone());
        move |value: String, on: bool| {
            let Some(path) = &path else { return };
            let next: Vec<String> = if exclusive {
                if on { vec![value] } else { Vec::new() }
            } else {
                let mut next: Vec<String> = selected.iter().filter(|v| **v != value).cloned().collect();
                if on {
                    next.push(value);
                }
                next
            };
            w.write(path, json!(next));
        }
    };
    if !label.is_empty() {
        Txt(&label, TypeRole::Caption, Some(paint(p.muted)), None, None, None, None);
    }
    if filterable {
        // What was typed before the row scrolled away; the field keeps its own text from there.
        let typed = remember_with_key(part.clone(), || filter.clone());
        EmberField(FieldOptions {
            fill_max_width: true,
            placeholder: "검색".to_string(),
            text: (!typed.is_empty()).then_some(typed),
            on_value_change: Some(Box::new(move |v: String| state.set_part(&part, |p| p.filter = v))),
            ..Default::default()
        });
    }
    if chips {
        { use ::compose_rust::ui::FlowRow; FlowRow!(modifier = Modifier::new().fill_max_width(), horizontal_spacing = SP[1], vertical_spacing = SP[1], {
            for (l, v) in &shown {
                let on = selected.contains(v);
                let (t, v) = (toggle.clone(), v.clone());
                { use ::compose_rust::ui::Chip; Chip!(l.clone(), move || t(v.clone(), !on), selected = on) };
            }
        }) };
    } else {
        { use ::compose_rust::ui::Column; Column!(radio_group = exclusive, spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
            for (l, v) in &shown {
                let on = selected.contains(v);
                let (t, v) = (toggle.clone(), v.clone());
                { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[1], {
                    if exclusive {
                        { use ::compose_rust::ui::RadioButton; RadioButton!(on, move |want: bool| t(v.clone(), want), accessible_name = l.as_str()) };
                    } else {
                        { use ::compose_rust::ui::Checkbox; Checkbox!(on, move |want: bool| t(v.clone(), want), accessible_name = l.as_str()) };
                    }
                    Txt(l, TypeRole::Body, None, None, None, None, None);
                }) };
            }
        }) };
    }
    check_lines(&failed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use compose_rust::protocol::{HostEvent, Mutation, PropertyValue, decode_batch};
    use compose_rust::{EventPayload, Host, PropertyKind, Recomposer};

    fn surface(block: &str) -> Surface {
        let mut store = SurfaceStore::new();
        store.apply_block(block).expect("block");
        store.surfaces()[0].clone()
    }

    fn create(components: &str, data: &str) -> String {
        format!(
            "{{\"version\":\"1.0\",\"createSurface\":{{\"surfaceId\":\"s\",\"components\":{components},\"dataModel\":{data}}}}}"
        )
    }

    thread_local! {
        static SURFACE: RefCell<Option<Surface>> = const { RefCell::new(None) };
        static SENT: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    fn view() {
        let s = SURFACE.with(|s| s.borrow().clone()).expect("surface");
        let on_action: Rc<dyn Fn(String)> = Rc::new(|t| SENT.with(|v| v.borrow_mut().push(t)));
        A2uiSurfaceView("test-sid", &s, on_action, Rc::new(|_| {}));
    }

    #[derive(Default)]
    struct Tree {
        widgets: Vec<String>,
        text: HashMap<u32, String>,
        handlers: Vec<(u32, PropertyKind, u64)>,
        dump: String,
    }

    impl Tree {
        fn take(&mut self, batch: &[Mutation<'_>]) {
            for m in batch {
                self.dump.push_str(&format!("{m:?}\n"));
                match m {
                    Mutation::Create { widget, .. } => self.widgets.push(format!("{widget:?}")),
                    Mutation::SetProp { node_id, property: PropertyKind::Text, value: PropertyValue::String(s) } => {
                        self.text.insert(*node_id, s.to_string());
                    }
                    Mutation::SetProp { node_id, property, value: PropertyValue::Integer(h) }
                        if matches!(
                            property,
                            PropertyKind::OnClick
                                | PropertyKind::OnValueChange
                                | PropertyKind::OnMediaError
                                | PropertyKind::OnImageError
                                | PropertyKind::OnRangeRequested
                        ) =>
                    {
                        self.handlers.push((*node_id, *property, *h as u64));
                    }
                    _ => {}
                }
            }
        }

        fn has_text(&self, t: &str) -> bool {
            self.text.values().any(|v| v == t) || self.dump.contains(&format!("{t:?}"))
        }

        fn handler(&self, kind: PropertyKind, node: Option<u32>) -> (u32, u64) {
            self.handlers
                .iter()
                .rev()
                .find(|(n, k, _)| *k == kind && node.is_none_or(|want| want == *n))
                .map(|(n, _, h)| (*n, *h))
                .unwrap_or_else(|| panic!("no {kind:?} handler"))
        }

        fn node_with_text(&self, t: &str) -> u32 {
            *self.text.iter().find(|(_, v)| *v == t).map(|(n, _)| n).expect("text node")
        }
    }

    fn host_for(block: &str) -> (Host, Tree) {
        SURFACE.with(|s| *s.borrow_mut() = Some(surface(block)));
        SENT.with(|v| v.borrow_mut().clear());
        let mut host = Host::new(|| Box::new(Recomposer::new(view)));
        let mut tree = Tree::default();
        tree.take(&decode_batch(host.rebuild().expect("rebuild")).expect("decode"));
        (host, tree)
    }

    #[test]
    fn fr_l43_a2_each_mapped_component_draws_its_widget() {
        let _guard = crate::app::services::test_guard();
        let components = r#"[
            {"id":"root","component":"Column","children":["t","r","card","div","b","cb","sl","tf","dt","cp","tabs","list","modal"]},
            {"id":"t","component":"Text","text":"안녕"},
            {"id":"r","component":"Row","children":["t2"]},
            {"id":"t2","component":"Text","text":"row","variant":"caption"},
            {"id":"card","component":"Card","child":"t3"},
            {"id":"t3","component":"Text","text":"in card"},
            {"id":"div","component":"Divider"},
            {"id":"b","component":"Button","child":"bt","action":{"event":{"name":"go"}}},
            {"id":"bt","component":"Text","text":"Go"},
            {"id":"cb","component":"CheckBox","label":"ok","value":{"@path":"/ok"}},
            {"id":"sl","component":"Slider","max":10,"value":{"@path":"/n"}},
            {"id":"tf","component":"TextField","label":"name","value":{"@path":"/name"}},
            {"id":"dt","component":"DateTimeInput","value":{"@path":"/when"},"enableDate":true,"enableTime":true},
            {"id":"cp","component":"ChoicePicker","options":[{"label":"A","value":"a"}],"value":{"@path":"/pick"},"displayStyle":"chips"},
            {"id":"tabs","component":"Tabs","tabs":[{"title":"one","child":"t4"}]},
            {"id":"t4","component":"Text","text":"tab body"},
            {"id":"list","component":"List","children":["t5"]},
            {"id":"t5","component":"Text","text":"item"},
            {"id":"modal","component":"Modal","trigger":"t6","content":"t7"},
            {"id":"t6","component":"Text","text":"open"},
            {"id":"t7","component":"Text","text":"modal body"}
        ]"#;
        let data = r#"{"ok":true,"n":3,"name":"Kim","when":"2026-12-04T09:30:00","pick":["a"]}"#;
        let (_host, tree) = host_for(&create(components, data));
        for widget in ["Column", "Row", "Card", "Divider", "Button", "Checkbox", "Slider", "TextField", "DatePicker", "TimePicker", "Chip", "Tabs", "LazyColumn", "Dialog"] {
            assert!(tree.widgets.iter().any(|w| w == widget), "no {widget} in {:?}", tree.widgets);
        }
        assert!(tree.has_text("편집"), "the surface header has 편집");
    }

    #[test]
    fn fr_l43_a2_unmapped_is_a_placeholder_naming_its_type() {
        let _guard = crate::app::services::test_guard();
        let components = r#"[
            {"id":"root","component":"Column","children":["i","x","img"]},
            {"id":"i","component":"Icon","name":"unicorn"},
            {"id":"x","component":"Chart"},
            {"id":"img","component":"Image","url":"data:,no-picture-at-all"}
        ]"#;
        // The bytes are read on a worker when the services run.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while crate::app::a2ui_assets::asset_state("unmapped", "data:,no-picture-at-all") == crate::app::a2ui_assets::AssetState::Loading {
            assert!(std::time::Instant::now() < until, "the picture never settled");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let (_host, tree) = host_for(&create(components, "{}"));
        for want in [
            unknown_icon_label("unicorn"),
            unknown_label("Chart"),
            IMAGE_UNSUPPORTED.to_string(),
        ] {
            assert!(tree.has_text(&want), "no placeholder {want}");
        }
    }

    #[test]
    fn fr_l43_a2_a_picture_that_cannot_be_drawn_says_so_in_its_place() {
        let _guard = crate::app::services::test_guard();
        for (n, code) in [cu::ImageErrorCode::Unreadable, cu::ImageErrorCode::TooLarge, cu::ImageErrorCode::Unsupported].into_iter().enumerate() {
            let url = format!("data:,GIF89a%01%00broken{n}");
            let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while crate::app::a2ui_assets::asset_state("broken", &url) == crate::app::a2ui_assets::AssetState::Loading {
                assert!(std::time::Instant::now() < until, "the picture never settled");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let (mut host, tree) = host_for(&create(&format!(r#"[{{"id":"root","component":"Image","url":"{url}"}}]"#), "{}"));
            assert!(!tree.has_text(image_failed(code)));
            let (node, handler) = tree.handler(PropertyKind::OnImageError, None);
            let (bytes, _) = host.dispatch(HostEvent::new(node, handler, EventPayload::ImageError { code, message: "refused" })).expect("fail");
            let mut after = Tree::default();
            after.take(&decode_batch(bytes).expect("decode"));
            assert!(after.has_text(image_failed(code)), "{}", after.dump);
        }
    }

    #[test]
    fn fr_l43_a2_a_password_and_a_number_field_say_so_to_the_toolkit() {
        let _guard = crate::app::services::test_guard();
        let field = |variant: &str| {
            let components = format!(
                r#"[{{"id":"root","component":"TextField","label":"f","value":"","variant":"{variant}"}}]"#
            );
            let (_host, tree) = host_for(&create(&components, "{}"));
            assert!(tree.widgets.iter().any(|w| w == "TextField"), "{variant}: {:?}", tree.widgets);
            (tree.dump.contains("TextFieldObscured"), tree.dump.contains("TextFieldInputKind"))
        };
        assert_eq!(field("shortText"), (false, false));
        assert_eq!(field("obscured"), (true, false));
        assert_eq!(field("number"), (false, true));
    }

    #[test]
    fn fr_l43_a2_every_catalog_icon_is_drawn() {
        let _guard = crate::app::services::test_guard();
        // The names of the basic catalog's `Icon`.
        let names = [
            "accountCircle", "add", "arrowBack", "arrowForward", "attachFile", "calendarToday",
            "call", "camera", "check", "close", "delete", "download",
            "edit", "event", "error", "fastForward", "favorite", "favoriteOff",
            "folder", "help", "home", "info", "locationOn", "lock",
            "lockOpen", "mail", "menu", "moreVert", "moreHoriz", "notificationsOff",
            "notifications", "pause", "payment", "person", "phone", "photo",
            "play", "print", "refresh", "rewind", "search", "send",
            "settings", "share", "shoppingCart", "skipNext", "skipPrevious", "star",
            "starHalf", "starOff", "stop", "upload", "visibility", "visibilityOff",
            "volumeDown", "volumeMute", "volumeOff", "volumeUp", "warning",
        ];
        let mut roles = std::collections::HashSet::new();
        for name in names {
            let role = icon_role(name).unwrap_or_else(|| panic!("{name} has no icon"));
            assert!(roles.insert(role as u16), "{name} shares another name's icon");
        }
        let (_host, tree) = host_for(&create(r#"[{"id":"root","component":"Icon","name":"star"}]"#, "{}"));
        assert!(tree.widgets.iter().any(|w| w == "Icon"), "{:?}", tree.widgets);
    }

    #[test]
    fn fr_l43_a2_video_and_audio_are_played_by_the_toolkit() {
        let _guard = crate::app::services::test_guard();
        let components = r#"[
            {"id":"root","component":"Column","children":["v","a"]},
            {"id":"v","component":"Video","url":"https://e/v.mp4"},
            {"id":"a","component":"AudioPlayer","url":"https://e/a.mp3","description":"회의 녹음"}
        ]"#;
        let (mut host, tree) = host_for(&create(components, "{}"));
        for want in ["VideoPlayer", "AudioPlayer"] {
            assert!(tree.widgets.iter().any(|w| w == want), "no {want} in {:?}", tree.widgets);
        }
        for want in ["https://e/v.mp4", "https://e/a.mp3", "회의 녹음"] {
            assert!(tree.dump.contains(want), "{want} is not sent: {}", tree.dump);
        }
        // The last player composed is the audio one; a failure is said in its place.
        let (node, handler) = tree.handler(PropertyKind::OnMediaError, None);
        let error = EventPayload::MediaError { code: MediaErrorCode::Network, message: "refused" };
        let (bytes, _) = host.dispatch(HostEvent::new(node, handler, error)).expect("fail");
        let mut after = Tree::default();
        after.take(&decode_batch(bytes).expect("decode"));
        assert!(after.has_text(&media_failed("AudioPlayer", MediaErrorCode::Network)), "{}", after.dump);
    }

    /// The toolkit's player opens `file:` too, and a surface comes from an agent.
    #[test]
    fn fr_l43_a2_a_player_opens_no_local_file() {
        let _guard = crate::app::services::test_guard();
        for url in ["file:///etc/passwd", "FILE:///tmp/a.mp4", "/tmp/a.mp4", "data:video/mp4;base64,AAAA", ""] {
            assert!(!media_url_allowed(url), "{url}");
            for kind in ["Video", "AudioPlayer"] {
                let (_host, tree) = host_for(&create(&format!(r#"[{{"id":"root","component":"{kind}","url":"{url}"}}]"#), "{}"));
                assert!(tree.has_text(&media_refused(kind)), "{kind} {url}");
                assert!(!tree.widgets.iter().any(|w| w == "VideoPlayer" || w == "AudioPlayer"), "{:?}", tree.widgets);
            }
        }
        assert!(media_url_allowed("HTTPS://e/v.mp4") && media_url_allowed("http://e/v.mp4"));
    }

    #[test]
    fn fr_l43_a3_a_text_field_edit_redraws_every_bound_component() {
        let _guard = crate::app::services::test_guard();
        let components = r#"[
            {"id":"root","component":"Column","children":["tf","echo"]},
            {"id":"tf","component":"TextField","label":"name","value":{"@path":"/name"}},
            {"id":"echo","component":"Text","text":{"@path":"/name"},"variant":"caption"}
        ]"#;
        let (mut host, tree) = host_for(&create(components, r#"{"name":"Kim"}"#));
        assert!(tree.has_text("Kim"));
        let (node, handler) = tree.handler(PropertyKind::OnValueChange, None);
        let (bytes, _) = host.dispatch(HostEvent::new(node, handler, EventPayload::TextChanged("Lee"))).expect("type");
        let mut after = Tree::default();
        after.take(&decode_batch(bytes).expect("decode"));
        assert!(after.has_text("Lee"), "the bound Text did not redraw: {}", after.dump);
    }

    #[test]
    fn fr_l43_a3_a_check_box_edit_changes_the_model() {
        let base = surface(&create(
            r#"[{"id":"root","component":"CheckBox","label":"ok","value":{"@path":"/ok"}}]"#,
            r#"{"ok":false}"#,
        ));
        let o = with_override(&base, &[], "/ok", Value::Bool(true));
        assert_eq!(effective_surface(&base, &o).data("/ok"), Some(&Value::Bool(true)));
        assert_eq!(base.components_bound_to("/ok"), vec!["root"]);
    }

    #[test]
    fn fr_l43_a3_a_later_update_data_model_wins_over_the_persons_edit() {
        let mut base = surface(&create(r#"[{"id":"root","component":"Text","text":{"@path":"/name"}}]"#, r#"{"name":"Kim"}"#));
        let o = with_override(&base, &[], "/name", json!("Lee"));
        assert_eq!(effective_surface(&base, &o).data("/name"), Some(&json!("Lee")));
        base.set_data("/name", json!("Park")).unwrap();
        assert_eq!(effective_surface(&base, &o).data("/name"), Some(&json!("Park")), "the agent's update shows");
    }

    #[test]
    fn fr_l43_a3_the_field_is_told_only_about_values_it_did_not_report() {
        assert!(!field_needs_text(None, "Kim"), "the first draw seeds the field through its text");
        assert!(!field_needs_text(Some("Lee"), "Lee"), "the field's own edit does not echo back");
        assert!(field_needs_text(Some("Lee"), "Park"), "a model change reaches the field");
    }

    #[test]
    fn fr_l43_a4_a_button_sends_one_message_with_the_resolved_context() {
        let _guard = crate::app::services::test_guard();
        let components = r#"[
            {"id":"root","component":"Button","child":"bt","action":{"event":{"name":"book","context":{"who":{"@path":"/name"}}}}},
            {"id":"bt","component":"Text","text":"예약"}
        ]"#;
        let (mut host, tree) = host_for(&create(components, r#"{"name":"Kim"}"#));
        let button = tree.node_with_text("예약");
        let (node, handler) = tree
            .handlers
            .iter()
            .find(|(n, k, _)| *k == PropertyKind::OnClick && *n == button)
            .map(|(n, _, h)| (*n, *h))
            .unwrap_or_else(|| tree.handler(PropertyKind::OnClick, None));
        host.dispatch(HostEvent::new(node, handler, EventPayload::Clicked)).expect("click");
        let sent = SENT.with(|v| v.borrow().clone());
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].starts_with("```a2ui-action\n") && sent[0].ends_with("\n```"));
        let body = sent[0].trim_start_matches("```a2ui-action\n").trim_end_matches("\n```");
        let v: Value = serde_json::from_str(body).unwrap();
        assert_eq!(v["action"]["name"], "book");
        assert_eq!(v["action"]["surfaceId"], "s");
        assert_eq!(v["action"]["sourceComponentId"], "root");
        assert_eq!(v["action"]["context"]["who"], "Kim");
    }

    #[test]
    fn fr_l43_a4_a_function_call_opens_a_link_or_says_why_not() {
        let components = r#"[
            {"id":"root","component":"Column","children":["open","bad","other","ran","none"]},
            {"id":"open","component":"Button","child":"t","action":{"functionCall":{"@call":"openUrl","args":{"url":{"@path":"/url"}}}}},
            {"id":"bad","component":"Button","child":"t","action":{"functionCall":{"@call":"openUrl","args":{"url":"file:///etc/passwd"}}}},
            {"id":"other","component":"Button","child":"t","action":{"functionCall":{"@call":"noSuchFunction","args":{}}}},
            {"id":"ran","component":"Button","child":"t","action":{"functionCall":{"@call":"required","args":{"value":"x"}}}},
            {"id":"none","component":"Button","child":"t"},
            {"id":"t","component":"Text","text":"go"}
        ]"#;
        let s = surface(&create(components, r#"{"url":"https://example.com/a"}"#));
        assert_eq!(button_action(&s, "open", None), ButtonAction::OpenUrl("https://example.com/a".to_string()));
        assert!(matches!(button_action(&s, "bad", None), ButtonAction::Note(n) if n.contains("openUrl")));
        assert!(matches!(button_action(&s, "other", None), ButtonAction::Note(n) if n.contains("noSuchFunction")));
        assert_eq!(button_action(&s, "ran", None), ButtonAction::None, "a local call that ran shows nothing");
        assert_eq!(button_action(&s, "none", None), ButtonAction::None);
    }

    #[test]
    fn fr_l43_a4_an_unsupported_function_call_is_labelled_on_screen() {
        let _guard = crate::app::services::test_guard();
        let components = r#"[
            {"id":"root","component":"Button","child":"t","action":{"functionCall":{"@call":"noSuchFunction","args":{}}}},
            {"id":"t","component":"Text","text":"go"}
        ]"#;
        let (_host, tree) = host_for(&create(components, "{}"));
        let line = press_error("unknown client function \"noSuchFunction\"");
        assert!(tree.has_text(&line), "{}", tree.dump);
    }

    #[test]
    fn fr_l43_a4_a_send_data_model_surface_sends_its_model_beside_the_action() {
        let _guard = crate::app::services::test_guard();
        let block = r#"{"version":"1.0","createSurface":{"surfaceId":"s","sendDataModel":true,"dataModel":{"name":"Kim"},"components":[
            {"id":"root","component":"Button","child":"bt","action":{"event":{"name":"book"}}},
            {"id":"bt","component":"Text","text":"예약"}
        ]}}"#;
        let (mut host, tree) = host_for(block);
        let (node, handler) = tree.handler(PropertyKind::OnClick, None);
        host.dispatch(HostEvent::new(node, handler, EventPayload::Clicked)).expect("click");
        let sent = SENT.with(|v| v.borrow().clone());
        assert_eq!(sent.len(), 1, "{sent:?}");
        let body = sent[0].trim_start_matches("```a2ui-action\n").trim_end_matches("\n```");
        let lines: Vec<Value> = body.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 2, "{body}");
        assert_eq!(lines[0]["action"]["name"], "book");
        assert!(lines[0].get(RENDERER_DATA_MODEL_KEY).is_none(), "the action message stays clean");
        assert_eq!(
            lines[1],
            json!({"a2uiRendererDataModel": {"version": "1.0", "surfaces": {"s": {"name": "Kim"}}}})
        );
        let quiet = surface(&create(
            r#"[{"id":"root","component":"Button","child":"t","action":{"event":{"name":"go"}}},{"id":"t","component":"Text","text":"go"}]"#,
            "{}",
        ));
        let ButtonAction::Send(text) = button_action(&quiet, "root", None) else { panic!("send") };
        assert_eq!(text.lines().count(), 3, "no data model without sendDataModel: {text}");
    }

    #[test]
    fn fr_l10_1_a2ui_buttons_are_named_through_the_shared_builders() {
        let _guard = crate::app::services::test_guard();
        // Every surface draws its own 편집 button, so one Button is always there.
        let buttons = |tree: &Tree| tree.widgets.iter().filter(|w| *w == "Button").count();
        // A text child: an AppButton, named by its text.
        let (_host, tree) = host_for(&create(
            r#"[{"id":"root","component":"Button","child":"t","action":{"event":{"name":"go"}}},{"id":"t","component":"Text","text":"보내기"}]"#,
            "{}",
        ));
        assert_eq!(buttons(&tree), 2, "{:?}", tree.widgets);
        assert!(tree.has_text("보내기"), "{}", tree.dump);
        // An icon alone: the icon in a named circle, with no visible text.
        let (_host, tree) = host_for(&create(
            r#"[{"id":"root","component":"Button","child":"i","action":{"event":{"name":"go"}}},{"id":"i","component":"Icon","name":"add"}]"#,
            "{}",
        ));
        assert_eq!(buttons(&tree), 1, "{:?}", tree.widgets);
        assert!(tree.widgets.iter().any(|w| w == "Icon"), "{:?}", tree.widgets);
        assert!(!tree.text.values().any(|t| t.contains("add")), "no visible text: {:?}", tree.text);
        assert!(tree.dump.contains("\"add\""), "named by the icon name: {}", tree.dump);
        // Any other child: a named pill drawing the child, named by the first text under it.
        let (mut host, tree) = host_for(&create(
            r#"[{"id":"root","component":"Button","child":"r","action":{"event":{"name":"book"}}},
                {"id":"r","component":"Row","children":["i","t"]},
                {"id":"i","component":"Icon","name":"calendarToday"},
                {"id":"t","component":"Text","text":"예약"}]"#,
            "{}",
        ));
        assert_eq!(buttons(&tree), 1, "{:?}", tree.widgets);
        assert!(tree.dump.matches("\"예약\"").count() >= 2, "the pill carries the name beside the drawn text: {}", tree.dump);
        let (node, handler) = tree.handler(PropertyKind::OnClick, None);
        host.dispatch(HostEvent::new(node, handler, EventPayload::Clicked)).expect("click");
        assert_eq!(SENT.with(|v| v.borrow().len()), 1);
        let production = include_str!("a2ui_view.rs").split("#[cfg(test)]").next().unwrap();
        assert!(!production.contains(concat!("ui::Button; ", "Button!(")), "a2ui buttons go through AppButton or NamedClickableOn");
    }

    #[test]
    fn fr_l43_a4_a_press_that_opens_a_link_goes_through_one_path() {
        let src = include_str!("a2ui_view.rs");
        assert_eq!(src.matches(&["ember_platform::open::", "url("].concat()).count(), 1);
        assert_eq!(src.matches(&["ButtonAction::OpenUrl(url) => ", "open_url(&url)"].concat()).count(), 1);
    }

    /// The drawn tree without handler ids, which differ between hosts.
    fn shape(block: &str) -> String {
        let (_host, tree) = host_for(block);
        tree.dump.lines().filter(|l| !l.contains("Integer(")).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn fr_l43_a3_boolean_props_are_coerced_the_a2ui_way() {
        let _guard = crate::app::services::test_guard();
        let check = |value: &str| {
            shape(&create(&format!(r#"[{{"id":"root","component":"CheckBox","label":"ok","value":{value}}}]"#), "{}"))
        };
        let on = check("true");
        let off = check("false");
        assert_ne!(on, off);
        assert_eq!(check(r#""TRUE""#), on, "the string \"TRUE\" is true");
        assert_eq!(check("1"), on, "a non-zero number is true");
        assert_eq!(check(r#"{"@call":"required","args":{"value":"x"}}"#), on, "a validation result gives its valid");
        assert_eq!(check(r#""yes""#), off, "any other string is false");
        assert_eq!(check("0"), off);
        let src = include_str!("a2ui_view.rs");
        let draw_code = &src[..src.find("#[cfg(test)]").unwrap()];
        assert!(!draw_code.contains(&[".as_bool", "()"].concat()), "every boolean prop goes through resolve_bool");
        assert!(!draw_code.contains(&["Value::", "as_bool"].concat()), "every boolean prop goes through resolve_bool");
    }

    #[test]
    fn fr_l43_a2_the_chosen_tab_is_marked_and_follows_a_press() {
        let _guard = crate::app::services::test_guard();
        let block = create(
            r#"[{"id":"root","component":"Tabs","tabs":[{"title":"하나","child":"a"},{"title":"둘","child":"b"}]},
                {"id":"a","component":"Text","text":"첫째"},{"id":"b","component":"Text","text":"둘째"}]"#,
            "{}",
        );
        SURFACE.with(|s| *s.borrow_mut() = Some(surface(&block)));
        let mut host = Host::new(|| Box::new(Recomposer::new(view)));
        let mut tree = Tree::default();
        let bytes = host.rebuild().expect("rebuild").to_vec();
        let drawn = decode_batch(&bytes).expect("decode");
        tree.take(&drawn);
        let p = ember_theme().palette;
        // The colours a batch sets, by node.
        let colours = |batch: &[Mutation]| -> HashMap<u32, i64> {
            batch
                .iter()
                .filter_map(|m| match m {
                    Mutation::SetProp { node_id, property: PropertyKind::Color, value: PropertyValue::Integer(bits) } => Some((*node_id, *bits)),
                    _ => None,
                })
                .collect()
        };
        let bits = |c: compose_rust::Color| paint(c).to_bits() as i64;
        let (one, two) = (tree.node_with_text("하나"), tree.node_with_text("둘"));
        let first = colours(&drawn);
        assert_eq!((first.get(&one), first.get(&two)), (Some(&bits(p.ink_text)), Some(&bits(p.text_2))));
        assert!(first.values().any(|c| *c == bits(p.ink)), "the mark has the ink colour: {first:?}");

        // The second tab's own click: the last handler drawn.
        let (node, handler) = tree.handler(PropertyKind::OnClick, None);
        let (bytes, _) = host.dispatch(HostEvent::new(node, handler, EventPayload::Clicked)).expect("click");
        let batch = decode_batch(bytes).expect("decode");
        let after = colours(&batch);
        tree.take(&batch);
        assert_eq!((after.get(&one), after.get(&two)), (Some(&bits(p.text_2)), Some(&bits(p.ink_text))));
        assert!(tree.has_text("둘째"));
    }

    #[test]
    fn fr_l43_a4_actions_go_through_the_conversation_outbox() {
        let src = include_str!("a2ui_view.rs");
        let send = src.split("pub fn send_to_conversation").nth(1).unwrap();
        let send = &send[..send.find("\n}\n").unwrap()];
        assert!(send.contains("outbox.lock().unwrap().push(sid, text)"));
        assert!(send.contains("bump_outbox()") && send.contains("drive_outbox(sid)"));
        assert!(src.contains("Rc::new(move |text: String| send_to_conversation(&sid, text))"));
    }

    fn assistant(seq: i64, text: &str, streaming: bool) -> TranscriptItem {
        TranscriptItem::Assistant { seq, first_seq: seq, text: text.to_string(), streaming }
    }

    #[test]
    fn fr_l43_a6_reopening_rebuilds_the_surfaces_as_last_updated() {
        let first = format!("여기 UI입니다\n```a2ui\n{}\n```", create(r#"[{"id":"root","component":"Text","text":{"@path":"/n"}}]"#, r#"{"n":"1"}"#));
        let second = "```a2ui\n{\"version\":\"1.0\",\"updateDataModel\":{\"surfaceId\":\"s\",\"path\":\"/n\",\"value\":\"2\"}}\n```";
        let items = vec![assistant(1, &first, false), assistant(2, second, false)];
        for _ in 0..2 {
            let turns = A2uiTurns::build("sid", &items);
            assert_eq!(turns.store().get("s").unwrap().data("/n"), Some(&json!("2")));
            assert!(!turns.draws("s", 1, 0), "the earlier block draws a note");
            assert!(turns.draws("s", 2, 0), "the later block draws the surface");
        }
    }

    #[test]
    fn fr_l43_a6_an_applied_edit_sent_by_the_person_is_replayed() {
        let first = format!("```a2ui\n{}\n```", create(r#"[{"id":"root","component":"Text","text":"old"}]"#, "{}"));
        let mut store = A2uiTurns::build("sid", &[assistant(1, &first, false)]).store().clone();
        let edit = r#"{"surfaceId":"s","components":[{"id":"root","component":"Text","text":"new"}],"dataModel":{}}"#;
        let block = store.apply_edit("s", edit).unwrap();
        let items = vec![assistant(1, &first, false), TranscriptItem::User { seq: 2, text: block }];
        let turns = A2uiTurns::build("sid", &items);
        assert_eq!(turns.store().get("s").unwrap().root().unwrap().prop("text"), Some(&json!("new")));
        assert!(turns.draws("s", 2, 0));
    }

    #[test]
    fn fr_l43_a6_a_deleted_surface_is_released_once() {
        let first = format!("```a2ui\n{}\n```", create(r#"[{"id":"root","component":"Text","text":"x"}]"#, "{}"));
        let delete = "```a2ui\n{\"version\":\"1.0\",\"deleteSurface\":{\"surfaceId\":\"s\"}}\n```";
        let items = vec![assistant(1, &first, false), assistant(2, delete, false)];
        let mut released = Vec::new();
        for _ in 0..3 {
            A2uiTurns::build("release-once", &items).release_deleted(&mut |id: &str| released.push(id.to_string()));
        }
        assert_eq!(released, vec![model_key("release-once", "s")], "released once, by its surface key");
    }

    #[test]
    fn fr_l43_a6_a_delete_followed_by_a_create_in_the_same_block_keeps_the_pictures() {
        let first = format!("```a2ui\n{}\n```", create(r#"[{"id":"root","component":"Text","text":"x"}]"#, "{}"));
        let mut store = A2uiTurns::build("sid", &[assistant(1, &first, false)]).store().clone();
        let edit = r#"{"surfaceId":"s","components":[{"id":"root","component":"Text","text":"y"}],"dataModel":{}}"#;
        let recreate = store.apply_edit("s", edit).unwrap();
        let items = vec![assistant(1, &first, false), TranscriptItem::User { seq: 2, text: recreate }];
        let turns = A2uiTurns::build("recreate-keeps", &items);
        assert!(turns.block(2, 0).unwrap().deleted.is_empty());
        let mut released = Vec::new();
        turns.release_deleted(&mut |id: &str| released.push(id.to_string()));
        assert!(released.is_empty(), "{released:?}");
    }

    #[test]
    fn fr_l43_a5_an_applied_edit_shows_at_once_and_gives_way_to_its_message() {
        let first = format!("```a2ui\n{}\n```", create(r#"[{"id":"root","component":"Text","text":"old"}]"#, "{}"));
        let before = A2uiTurns::build("sid", &[assistant(1, &first, false)]);
        let current = before.store().get("s").unwrap().clone();
        let edit = r#"{"surfaceId":"s","components":[{"id":"root","component":"Text","text":"new"}],"dataModel":{}}"#;
        let edited = current.parse_edit(edit).unwrap();
        let block = edited.recreate_block();
        let pending = PendingEdit { body: block_body(&block), surface: edited };
        let shown = shown_surface(&before, &current, Some(&pending));
        assert_eq!(shown.root().unwrap().prop("text"), Some(&json!("new")), "drawn before the message returns");

        let items = vec![assistant(1, &first, false), TranscriptItem::User { seq: 2, text: block }];
        let after = A2uiTurns::build("sid", &items);
        assert!(after.applied(&pending.body));
        let from_transcript = after.store().get("s").unwrap();
        assert_eq!(&shown_surface(&after, from_transcript, Some(&pending)), from_transcript, "not applied twice");
    }

    #[test]
    fn fr_l43_a8_a_pressed_button_is_a_line_with_the_text_it_had() {
        let ui = |text: &str| {
            format!("```a2ui\n{}\n```", create(&format!(
                r#"[{{"id":"root","component":"Button","child":"t","action":{{"event":{{"name":"book","context":{{"who":"kim"}}}}}}}},{{"id":"t","component":"Text","text":"{text}"}}]"#
            ), "{}"))
        };
        let (first, later) = (ui("예약"), ui("취소"));
        let before = A2uiTurns::build("sid", &[assistant(1, &first, false)]);
        let ButtonAction::Send(sent) = button_action(before.store().get("s").unwrap(), "root", None) else { panic!("sends") };
        let items = vec![
            assistant(1, &first, false),
            TranscriptItem::User { seq: 2, text: sent.clone() },
            assistant(3, &later, false),
            assistant(4, &sent, false),
            TranscriptItem::User { seq: 5, text: "```a2ui-action\n{broken\n```".into() },
        ];
        let turns = A2uiTurns::build("sid", &items);
        assert_eq!(turns.action_line(2, 0), Some("버튼을 누름: 예약"), "the text of that moment");
        assert_eq!(turns.action_line(4, 0), None, "an agent pressed nothing");
        assert_eq!(turns.action_line(5, 0), None, "a broken block stays code");
    }

    #[test]
    fn fr_l43_a2_an_open_block_is_not_applied() {
        let open = format!("```a2ui\n{}", create(r#"[{"id":"root","component":"Text","text":"x"}]"#, "{}"));
        let turns = A2uiTurns::build("sid", &[assistant(1, &open, true)]);
        assert!(turns.store().is_empty());
        assert!(turns.block(1, 0).is_none());
    }

    #[test]
    fn fr_l43_a2_a_failed_block_keeps_its_error() {
        let turns = A2uiTurns::build("sid", &[assistant(1, "```a2ui\n{not json\n```", false)]);
        assert!(turns.block(1, 0).unwrap().error.is_some());
    }

    #[test]
    fn fr_l43_a2_date_time_round_trips() {
        assert_eq!(parse_date_time("1970-01-02"), (Some(1), None));
        assert_eq!(parse_date_time("09:30"), (None, Some(570)));
        assert_eq!(parse_date_time("1970-01-02T09:30:00Z"), (Some(1), Some(570)));
        assert_eq!(format_date_time(Some(1), Some(570)), "1970-01-02T09:30:00");
        assert_eq!(format_date_time(Some(1), None), "1970-01-02");
    }

    thread_local! {
        static ITEMS: RefCell<Vec<TranscriptItem>> = const { RefCell::new(Vec::new()) };
        static SESSION: RefCell<Option<MutableState<String>>> = const { RefCell::new(None) };
    }

    /// A transcript as the conversation draws it: the states beside a lazy list of rows.
    fn transcript() {
        let session = remember(|| mutable_state_of("one".to_string()));
        SESSION.with(|s| *s.borrow_mut() = Some(session));
        let sid = session.get();
        let items = ITEMS.with(|i| i.borrow().clone());
        let turns = A2uiTurns::for_view(&sid, &items).remember_states();
        let seqs: Vec<i64> = items
            .iter()
            .filter_map(|item| match item {
                TranscriptItem::Assistant { seq, .. } => Some(*seq),
                _ => None,
            })
            .collect();
        let count = seqs.len();
        { use ::compose_rust::ui::LazyColumn; LazyColumn!(content = |list| {
            list.items_keyed(count, move |i| format!("{sid}/{i}"), move |i| A2uiBlock(&turns, seqs[i], 0, true));
        }) };
    }

    /// The transcript on a host, with the list's range request kept to scroll it.
    struct Scrolled {
        host: Host,
        list: (u32, u64),
        frame: u64,
    }

    impl Scrolled {
        fn open(items: Vec<TranscriptItem>) -> (Self, Tree) {
            ITEMS.with(|i| *i.borrow_mut() = items);
            let mut host = Host::new(|| Box::new(Recomposer::new(transcript)));
            let mut tree = Tree::default();
            tree.take(&decode_batch(host.rebuild().expect("rebuild")).expect("decode"));
            let list = tree.handler(PropertyKind::OnRangeRequested, None);
            let mut screen = Self { host, list, frame: 0 };
            let drawn = screen.show(0, 1);
            (screen, drawn)
        }

        /// What one event draws.
        fn event(&mut self, (node, handler): (u32, u64), payload: EventPayload<'_>) -> Tree {
            let mut tree = Tree::default();
            let (bytes, _) = self.host.dispatch(HostEvent::new(node, handler, payload)).expect("dispatch");
            tree.take(&decode_batch(bytes).expect("decode"));
            tree
        }

        fn show(&mut self, start: u32, count: u32) -> Tree {
            self.event(self.list, EventPayload::RangeRequested { start, count, first_visible: start, focused: None })
        }

        /// Scroll every row out of view and the first one back: what its new nodes get.
        fn away_and_back(&mut self) -> Tree {
            let gone = self.show(0, 0);
            assert!(gone.dump.contains("Remove"), "the row did not leave: {}", gone.dump);
            self.show(0, 1)
        }

        fn frame(&mut self) -> Tree {
            self.frame += 1;
            let mut tree = Tree::default();
            tree.take(&decode_batch(self.host.render_frame(self.frame).expect("frame")).expect("decode"));
            tree
        }

        /// Open another session in the same place.
        fn session(&mut self, sid: &str) -> Tree {
            SESSION.with(|s| s.borrow().expect("session")).set(sid.to_string());
            self.frame()
        }
    }

    fn fenced(components: &str, data: &str) -> String {
        format!("```a2ui\n{}\n```", create(components, data))
    }

    fn typed(screen: &mut Scrolled, drawn: &Tree, text: &str) {
        screen.event(drawn.handler(PropertyKind::OnValueChange, None), EventPayload::TextChanged(text));
    }

    const BOUND: &str = r#"[{"id":"root","component":"TextField","label":"name","value":{"@path":"/name"}}]"#;
    const UNBOUND: &str = r#"[{"id":"root","component":"TextField","label":"name","value":"Kim"}]"#;

    #[test]
    fn fr_l43_a3_a_typed_text_survives_its_row_leaving_the_list() {
        let _guard = crate::app::services::test_guard();
        for components in [BOUND, UNBOUND] {
            let (mut screen, drawn) = Scrolled::open(vec![assistant(1, &fenced(components, r#"{"name":"Kim"}"#), false)]);
            assert!(drawn.has_text("Kim"), "{}", drawn.dump);
            typed(&mut screen, &drawn, "Lee");
            let back = screen.away_and_back();
            assert!(back.has_text("Lee") && !back.has_text("Kim"), "{components}: {}", back.dump);
        }
    }

    #[test]
    fn fr_l43_a3_a_chosen_tab_survives_its_row_leaving_the_list() {
        let _guard = crate::app::services::test_guard();
        let components = r#"[{"id":"root","component":"Tabs","tabs":[{"title":"하나","child":"a"},{"title":"둘","child":"b"}]},
            {"id":"a","component":"Text","text":"첫째"},{"id":"b","component":"Text","text":"둘째"}]"#;
        let (mut screen, drawn) = Scrolled::open(vec![assistant(1, &fenced(components, "{}"), false)]);
        assert!(drawn.has_text("첫째"));
        screen.event(drawn.handler(PropertyKind::OnClick, None), EventPayload::Clicked);
        let back = screen.away_and_back();
        assert!(back.has_text("둘째") && !back.has_text("첫째"), "{}", back.dump);
    }

    #[test]
    fn fr_l43_a3_a_filter_survives_its_row_leaving_the_list() {
        let _guard = crate::app::services::test_guard();
        let components = r#"[{"id":"root","component":"ChoicePicker","filterable":true,"displayStyle":"chips","value":{"@path":"/c"},
            "options":[{"label":"서울","value":"s"},{"label":"부산","value":"b"}]}]"#;
        let (mut screen, drawn) = Scrolled::open(vec![assistant(1, &fenced(components, r#"{"c":[]}"#), false)]);
        assert!(drawn.has_text("서울") && drawn.has_text("부산"));
        typed(&mut screen, &drawn, "서");
        let back = screen.away_and_back();
        assert!(back.has_text("서"), "the search field lost its text: {}", back.dump);
        assert!(back.has_text("서울") && !back.has_text("부산"), "{}", back.dump);
    }

    #[test]
    fn fr_l43_a5_an_open_editor_keeps_its_draft_when_its_row_leaves_the_list() {
        let _guard = crate::app::services::test_guard();
        let components = r#"[{"id":"root","component":"Text","text":"x"}]"#;
        let (mut screen, drawn) = Scrolled::open(vec![assistant(1, &fenced(components, "{}"), false)]);
        let sheet = screen.event(drawn.handler(PropertyKind::OnClick, None), EventPayload::Clicked);
        typed(&mut screen, &sheet, "half an edit");
        let back = screen.away_and_back();
        assert!(back.has_text("half an edit"), "{}", back.dump);
    }

    #[test]
    fn fr_l43_a3_two_sessions_do_not_share_what_was_typed() {
        let _guard = crate::app::services::test_guard();
        for components in [BOUND, UNBOUND] {
            let (mut screen, drawn) = Scrolled::open(vec![assistant(1, &fenced(components, r#"{"name":"Kim"}"#), false)]);
            typed(&mut screen, &drawn, "Lee");
            let other = screen.session("two");
            assert!(other.has_text("Kim") && !other.has_text("Lee"), "{components}: {}", other.dump);
        }
    }

    #[test]
    fn fr_l43_a3_an_update_keeps_the_persons_work_and_a_new_surface_starts_clean() {
        let first = assistant(1, &fenced(BOUND, "{}"), false);
        let update = "```a2ui\n{\"version\":\"1.0\",\"updateDataModel\":{\"surfaceId\":\"s\",\"path\":\"/n\",\"value\":\"2\"}}\n```";
        let key = |items: &[TranscriptItem]| A2uiTurns::build("sid", items).state_key("s");
        let before = key(std::slice::from_ref(&first));
        assert_eq!(key(&[first.clone(), assistant(2, update, false)]), before);
        assert_ne!(key(&[first, assistant(2, &fenced(BOUND, "{}"), false)]), before);
    }
}
