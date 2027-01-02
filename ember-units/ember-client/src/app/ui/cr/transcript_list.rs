//! The rows of a conversation, in the conversation view and in a session pane (NFR-L7, #1642).
//!
//! The rows are in a `LazyColumn`: only those in sight and a few around them are built, so a long
//! conversation costs what a short one does. Three things follow from that:
//!
//! - What a person did in a row (an answer half typed, an unfolded card, an edited A2UI field) is
//!   held by the conversation in [`RowStates`], because a row that scrolls away is gone.
//! - The end of the list is asked for as a place far below the start of the last row
//!   ([`PAST_THE_END`]), so it is reached even when that row is taller than the window.
//! - A row that was never built has an estimated height, so one request may land beside its place.
//!   [`Follow`] asks again when the list reports that the rows came out taller or shorter.

#![allow(non_snake_case)]

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use compose_rust::runtime::{MutableState, disposable_effect, key, mutable_state_of, on_dispose, remember, remember_with_key};
use compose_rust::ui as cu;
use compose_rust::ui::Modifier;

use super::a2ui_view::A2uiTurns;
use super::conversation::{QuestionStates, TranscriptDisplayRow, item_key};
use super::theme::SP;
use crate::app::ui::conversation::{ConversationDisplayItem, group_shell_calls};
use crate::core::transcript::TranscriptItem;

/// How far above the end still counts as "at the end", in dp: about one line of the transcript.
pub const FOLLOW_NEAR_END_DP: f32 = 24.0;

/// The room under the last row, beside what every row has. It is part of the row: an item of its
/// own would be counted by a screen reader.
pub const TAIL_H: f32 = 12.0 + SP[1];

/// How far into the last row the end is asked for, in dp. No row is this tall, and the list stops at
/// its end. In pixels it stays far from the largest `Int`, with which the renderer still adds.
const PAST_THE_END: f32 = 1_000_000.0;

/// The list's name for assistive technology.
pub const TRANSCRIPT_NAME: &str = "대화 내용";

// ---- what a person did in the rows -------------------------------------------------------------

/// What a person did in the rows of one conversation, held outside the rows.
#[derive(Clone)]
pub struct RowStates {
    /// Tool cards and shell groups that are not in their first form, by call id or group key.
    pub expanded: MutableState<HashSet<String>>,
    /// Approvals and questions whose answer is on its way.
    pub answering: MutableState<HashSet<String>>,
    /// The conversation's A2UI surfaces and what the person did to each.
    pub a2ui: A2uiTurns,
    /// The answer typed so far to each question, by question id.
    pub questions: Rc<HashMap<String, QuestionStates>>,
}

impl RowStates {
    /// The states of the conversation `sid`, whose messages are `items`. A composable: a state
    /// lives as long as its question or surface is in the conversation.
    pub fn remember(sid: &str, items: &[TranscriptItem]) -> Self {
        let questions = items
            .iter()
            .filter_map(|i| match i {
                TranscriptItem::Question { question_id, .. } => Some(question_id.clone()),
                _ => None,
            })
            .map(|id| {
                let states = key(format!("{sid}/{id}"), QuestionStates::remember);
                (id, states)
            })
            .collect();
        Self {
            expanded: remember_with_key(format!("{sid}:expanded"), || mutable_state_of(HashSet::new())),
            answering: remember_with_key(format!("{sid}:answering"), || mutable_state_of(HashSet::new())),
            a2ui: A2uiTurns::for_view(sid, items).remember_states(),
            questions: Rc::new(questions),
        }
    }
}

// ---- the rows ----------------------------------------------------------------------------------

/// The rows of a conversation. `revision` counts the changes, so two copies are compared without
/// reading them.
#[derive(Clone, Default)]
pub struct Rows {
    list: Rc<Vec<ConversationDisplayItem>>,
    revision: u64,
}

impl PartialEq for Rows {
    fn eq(&self, other: &Self) -> bool {
        self.revision == other.revision && Rc::ptr_eq(&self.list, &other.list)
    }
}

impl Rows {
    /// `items` as rows, the same rows as the last time while nothing changed. A composable.
    pub fn remember(sid: &str, items: &[TranscriptItem]) -> Self {
        let last = remember_with_key(format!("{sid}:rows"), || Rc::new(RefCell::new(Rows::default())));
        let grouped = group_shell_calls(items);
        let mut last = last.borrow_mut();
        if *last.list != grouped {
            *last = Rows { list: Rc::new(grouped), revision: last.revision + 1 };
        }
        last.clone()
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// The row that shows the message `seq`: the row that holds it, else the last one before it,
    /// because an event need not have a row of its own.
    pub fn index_of(&self, seq: i64) -> Option<usize> {
        let holds = |row: &ConversationDisplayItem| match row {
            ConversationDisplayItem::Single(i) => item_seq(i) == seq,
            ConversationDisplayItem::ShellGroup(calls) => calls.iter().any(|c| item_seq(c) == seq),
        };
        let first = |row: &ConversationDisplayItem| match row {
            ConversationDisplayItem::Single(i) => item_seq(i),
            ConversationDisplayItem::ShellGroup(calls) => calls.first().map_or(i64::MAX, item_seq),
        };
        self.list.iter().position(holds).or_else(|| self.list.iter().rposition(|r| first(r) <= seq))
    }

    /// The key of the row at `index`: the same row has the same key wherever it is in the list.
    pub fn key(&self, index: usize) -> String {
        self.list.get(index).map(row_key).unwrap_or_default()
    }

    fn position(&self, key: &str) -> Option<usize> {
        self.list.iter().position(|r| row_key(r) == key)
    }
}

fn row_key(row: &ConversationDisplayItem) -> String {
    match row {
        ConversationDisplayItem::Single(item) => item_key(item),
        // The key of its first command, which had the row before the second one came.
        ConversationDisplayItem::ShellGroup(calls) => calls.first().map(item_key).unwrap_or_default(),
    }
}

fn item_seq(item: &TranscriptItem) -> i64 {
    match item {
        TranscriptItem::User { seq, .. }
        | TranscriptItem::Assistant { seq, .. }
        | TranscriptItem::ToolCall { seq, .. }
        | TranscriptItem::Approval { seq, .. }
        | TranscriptItem::Question { seq, .. }
        | TranscriptItem::TurnEnded { seq, .. }
        | TranscriptItem::Error { seq, .. }
        | TranscriptItem::Notice { seq, .. }
        | TranscriptItem::WebScreen { seq, .. } => *seq,
    }
}

// ---- where the list goes -----------------------------------------------------------------------

/// Where the list is, as it last reported: the first row in sight, how far the list is scrolled
/// into it, whether there is more below, and the height of the list (0 before the first report).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Place {
    pub item: usize,
    pub offset: f32,
    pub forward: bool,
    pub viewport: f32,
}

impl Place {
    fn above(&self, other: &Place) -> bool {
        self.item < other.item || (self.item == other.item && self.offset < other.offset)
    }
}

/// What the list is to show.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Aim {
    /// The newest message, also when another arrives.
    #[default]
    End,
    /// The row with this key, at the top of the window.
    Row(String),
    /// What the reader scrolled to.
    Free,
}

/// The row the aim is, when it is a row of the list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub index: usize,
    /// Whether the row is built, so its height is the real one.
    pub built: bool,
}

/// Where [`Follow`] sends the list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Go {
    /// The start of this row, at the top of the window.
    Row(usize),
    /// The end of the last row, at the bottom of the window.
    End,
}

/// Decides when the list has to move (NFR-L3, NFR-L7). It opens at the newest message and stays
/// there as rows arrive or grow. A reader who scrolled up is left alone until they are back at
/// the end.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Follow {
    pub aim: Aim,
    place: Place,
    /// Where the list was when its end was last in sight.
    end: Option<(usize, f32)>,
}

impl Follow {
    /// Where to go now, or `None` to stay. `changed` says that rows arrived or changed since the
    /// last step, and `held` that a dialog opened from a row is open: moving the rows away would
    /// close it.
    pub fn step(&mut self, now: Place, changed: bool, target: Option<Target>, held: bool) -> Option<Go> {
        let before = std::mem::replace(&mut self.place, now);
        if matches!(self.aim, Aim::Row(_)) {
            let Some(row) = target else {
                self.aim = Aim::Free;
                return None;
            };
            let at_top = now.item == row.index && now.offset < 1.0;
            let in_last_page = row.built && !now.forward && now.item <= row.index;
            if now.viewport <= 0.0 || !(at_top || in_last_page) {
                return Some(Go::Row(row.index));
            }
            self.aim = Aim::Free;
        }
        if now.viewport <= 0.0 {
            return (self.aim == Aim::End && changed).then_some(Go::End);
        }
        if !now.forward {
            self.aim = Aim::End;
            self.end = Some((now.item, now.offset));
            return (changed && !held).then_some(Go::End);
        }
        if self.aim == Aim::Free {
            return None;
        }
        // The end was in sight and now there is more below.
        if now.above(&before) {
            let near = self.end.is_some_and(|(i, o)| i == now.item && o - now.offset <= FOLLOW_NEAR_END_DP);
            if !near {
                self.aim = Aim::Free;
                return None;
            }
            return (changed && !held).then_some(Go::End);
        }
        (!held).then_some(Go::End)
    }
}

/// A [`Follow`] with the rows that are built, shared by the list and its rows.
#[derive(Clone)]
struct Follower {
    follow: Rc<RefCell<Follow>>,
    built: Rc<RefCell<HashSet<String>>>,
    revision: Rc<Cell<u64>>,
    /// Counts up when the aimed row is built or a new aim is set, so [`FollowRows`] runs again.
    tick: MutableState<u64>,
}

impl PartialEq for Follower {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.follow, &other.follow)
    }
}

impl Follower {
    fn new() -> Self {
        Self {
            follow: Rc::default(),
            built: Rc::default(),
            revision: Rc::default(),
            tick: mutable_state_of(0),
        }
    }

    fn aim_at(&self, key: String) {
        self.follow.borrow_mut().aim = Aim::Row(key);
        self.tick.update(|n| *n += 1);
    }

    fn row_built(&self, key: &str) {
        self.built.borrow_mut().insert(key.to_string());
        let aimed = matches!(&self.follow.borrow().aim, Aim::Row(k) if k == key);
        if aimed {
            self.tick.update(|n| *n += 1);
        }
    }

    fn row_left(&self, key: &str) {
        self.built.borrow_mut().remove(key);
    }

    fn step(&self, now: Place, rows: &Rows, held: bool) -> Option<Go> {
        let changed = self.revision.replace(rows.revision) != rows.revision;
        let mut follow = self.follow.borrow_mut();
        let target = match &follow.aim {
            Aim::Row(key) => rows.position(key).map(|index| Target { index, built: self.built.borrow().contains(key) }),
            _ => None,
        };
        follow.step(now, changed, target, held)
    }
}

/// Moves the list as [`Follow`] decides. It draws nothing; it is a composable of its own so that
/// reading where the list is runs only this function again while the reader scrolls.
#[compose_rust::runtime::Composable]
fn FollowRows(list: cu::LazyListState, follower: Follower, rows: Rows, held: bool) {
    let _ = follower.tick.get();
    let now = Place {
        item: list.first_visible_item(),
        offset: list.first_visible_item_offset(),
        forward: list.can_scroll_forward(),
        viewport: list.viewport_size(),
    };
    compose_rust::runtime::side_effect(move || {
        match follower.step(now, &rows, held) {
            Some(Go::Row(index)) => list.scroll_to_item(index, 0.0),
            Some(Go::End) if !rows.is_empty() => list.scroll_to_item(rows.len() - 1, PAST_THE_END),
            _ => {}
        }
    });
}

/// The rows of the conversation `session`. It opens at the newest message, or at the message
/// `jump` when the conversation holds it; `on_jumped` runs once the list is on its way there.
#[allow(clippy::too_many_arguments)]
pub fn TranscriptRows(
    session: &str,
    agent: &str,
    rows: &Rows,
    states: &RowStates,
    computer: Option<&str>,
    pane: bool,
    jump: Option<i64>,
    on_jumped: impl Fn() + 'static,
) {
    // Another conversation is another list: its place and its aim are not this one's.
    key(session.to_string(), || {
        let list = cu::remember_lazy_list_state();
        let follower = remember(Follower::new);
        if let Some(index) = jump.and_then(|seq| rows.index_of(seq)) {
            let (follower, row) = (follower.clone(), rows.key(index));
            compose_rust::runtime::side_effect(move || {
                follower.aim_at(row);
                on_jumped();
            });
        }
        FollowRows(list.clone(), follower.clone(), rows.clone(), states.a2ui.dialog_open());

        let (sid, agent) = (session.to_string(), agent.to_string());
        let (states, computer) = (states.clone(), computer.map(str::to_string));
        let (count, keys, rows) = (rows.len(), rows.clone(), rows.clone());
        let modifier = Modifier::new().fill_max_width().fill_max_height().role(cu::Role::List).label(TRANSCRIPT_NAME);
        { use ::compose_rust::ui::LazyColumn; LazyColumn!(state = list, modifier = modifier, content = move |scope| {
            scope.items_keyed(count, move |i| keys.key(i), move |i| {
                let Some(item) = rows.list.get(i) else { return };
                let row = row_key(item);
                let (here, gone) = (follower.clone(), follower.clone());
                disposable_effect(row.clone(), move || {
                    here.row_built(&row);
                    on_dispose(move || gone.row_left(&row))
                });
                // The list has no spacing of its own: every row brings the room under it.
                let top = if i == 0 { SP[1] } else { 0.0 };
                let under = if i + 1 == count { SP[1] + TAIL_H } else { SP[1] };
                { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().fill_max_width().padding_each(SP[1], top, SP[1], under), {
                    TranscriptDisplayRow(&sid, &agent, item, computer.as_deref(), pane, &states);
                }) };
            });
        }) };
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::transcript::QuestionState;
    use crate::core::wire::Question;
    use compose_rust::protocol::{HostEvent, Mutation, PropertyValue, decode_batch};
    use compose_rust::{EventPayload, Host, PropertyKind, Recomposer};

    fn at(item: usize, offset: f32, forward: bool) -> Place {
        Place { item, offset, forward, viewport: 600.0 }
    }

    /// A list that opened and came to rest at its end.
    fn at_end() -> Follow {
        let mut f = Follow::default();
        assert_eq!(f.step(Place::default(), true, None, false), Some(Go::End), "it asks before the first report");
        assert_eq!(f.step(at(980, 0.0, false), false, None, false), None);
        f
    }

    #[test]
    fn nfr_l7_it_opens_at_the_newest_message_though_the_heights_were_estimates() {
        let mut f = at_end();
        // The rows came out taller than the estimate: the same place, with more below.
        assert_eq!(f.step(at(980, 0.0, true), false, None, false), Some(Go::End));
        assert_eq!(f.step(at(993, 40.0, true), false, None, false), Some(Go::End));
        assert_eq!(f.step(at(995, 12.0, false), false, None, false), None, "the end is in sight");
    }

    #[test]
    fn nfr_l7_it_follows_new_rows_and_a_growing_reply_from_the_end() {
        let mut f = at_end();
        assert_eq!(f.step(at(980, 0.0, false), true, None, false), Some(Go::End), "a new row");
        assert_eq!(f.step(at(980, 0.0, true), false, None, false), Some(Go::End), "the last row grew");
    }

    #[test]
    fn nfr_l7_a_reader_who_scrolled_up_is_left_alone_until_back_at_the_end() {
        let mut f = at_end();
        assert_eq!(f.step(at(700, 5.0, true), false, None, false), None);
        assert_eq!(f.step(at(700, 5.0, true), true, None, false), None, "a new row does not move them");
        assert_eq!(f.step(at(800, 0.0, true), true, None, false), None, "nor on the way down");
        assert_eq!(f.step(at(981, 0.0, false), false, None, false), None, "back at the end");
        assert_eq!(f.step(at(981, 0.0, false), true, None, false), Some(Go::End), "and followed again");
    }

    #[test]
    fn nfr_l7_a_line_above_the_end_still_follows() {
        let mut f = Follow::default();
        f.step(at(980, 100.0, false), false, None, false);
        assert_eq!(f.step(at(980, 100.0 - FOLLOW_NEAR_END_DP, true), false, None, false), None, "not pulled back at once");
        assert_eq!(f.step(at(980, 100.0 - FOLLOW_NEAR_END_DP, true), true, None, false), Some(Go::End));
        let mut f = Follow::default();
        f.step(at(980, 100.0, false), false, None, false);
        f.step(at(980, 99.0 - FOLLOW_NEAR_END_DP, true), false, None, false);
        assert_eq!(f.aim, Aim::Free);
    }

    #[test]
    fn nfr_l7_rows_stay_put_while_a_dialog_opened_from_one_is_open() {
        let mut f = at_end();
        assert_eq!(f.step(at(980, 0.0, false), true, None, true), None);
        assert_eq!(f.step(at(980, 0.0, true), false, None, true), None);
        assert_eq!(f.step(at(980, 0.0, true), false, None, false), Some(Go::End), "followed once it closed");
    }

    #[test]
    fn nfr_l7_a_jump_asks_until_the_row_is_in_sight() {
        let aimed = |index, built| Some(Target { index, built });
        let mut f = Follow { aim: Aim::Row("k".into()), ..Follow::default() };
        assert_eq!(f.step(Place::default(), true, aimed(500, false), false), Some(Go::Row(500)));
        assert_eq!(f.step(at(500, 0.0, true), false, aimed(500, false), false), None);
        assert_eq!(f.aim, Aim::Free, "the reader is at the message, not at the end");

        // A row of the last page: the first request stops at an estimated end.
        let mut f = Follow { aim: Aim::Row("k".into()), ..Follow::default() };
        assert_eq!(f.step(at(975, 0.0, false), false, aimed(996, false), false), Some(Go::Row(996)));
        assert_eq!(f.step(at(975, 0.0, true), false, aimed(996, true), false), Some(Go::Row(996)));
        assert_eq!(f.step(at(994, 8.0, false), false, aimed(996, true), false), None, "in the last page");

        // Built, because the list keeps a few rows around the window, but above it.
        let mut f = Follow { aim: Aim::Row("k".into()), ..Follow::default() };
        assert_eq!(f.step(at(990, 0.0, false), false, aimed(988, true), false), Some(Go::Row(988)));
    }

    // ---- the list itself ---------------------------------------------------------------------

    fn note(seq: i64) -> TranscriptItem {
        TranscriptItem::Notice { seq, text: format!("row {seq}") }
    }

    fn question(seq: i64) -> TranscriptItem {
        TranscriptItem::Question {
            seq,
            question_id: "q1".into(),
            questions: vec![Question {
                id: "a".into(),
                header: None,
                text: "어느 쪽입니까?".into(),
                options: Vec::new(),
                multi_select: false,
                secret: false,
                allow_other: true,
            }],
            state: QuestionState::Pending,
        }
    }

    #[derive(Default)]
    struct Node {
        parent: Option<u32>,
        widget: String,
        props: HashMap<String, String>,
        handlers: HashMap<String, u64>,
        mods: Vec<String>,
    }

    /// A host with the rows of one conversation, and what the renderer would tell it.
    struct Screen {
        host: Host,
        nodes: HashMap<u32, Node>,
        /// The items the list was asked to go to and how far into them, since the last look.
        asked: Vec<(u32, f64)>,
        items: MutableState<Vec<TranscriptItem>>,
        jump: MutableState<Option<i64>>,
    }

    impl Screen {
        fn new(items: Vec<TranscriptItem>, jump: Option<i64>) -> Self {
            let items = mutable_state_of(items);
            let jump = mutable_state_of(jump);
            let host = Host::new(move || {
                Box::new(Recomposer::new(move || {
                    let now = items.get();
                    let states = RowStates::remember("s", &now);
                    let rows = Rows::remember("s", &now);
                    TranscriptRows("s", "claude", &rows, &states, None, false, jump.get(), move || jump.set(None));
                }))
            });
            let mut screen = Self { host, nodes: HashMap::new(), asked: Vec::new(), items, jump };
            screen.rebuild();
            screen
        }

        fn rebuild(&mut self) {
            let bytes = self.host.rebuild().expect("rebuild").to_vec();
            self.apply(&bytes);
        }

        fn apply(&mut self, bytes: &[u8]) {
            for m in decode_batch(bytes).expect("decode") {
                match m {
                    Mutation::Create { node_id, widget } => {
                        self.nodes.insert(node_id, Node { widget: format!("{widget:?}"), ..Default::default() });
                    }
                    Mutation::Insert { parent_id, node_id, .. } => self.nodes.get_mut(&node_id).unwrap().parent = Some(parent_id),
                    Mutation::Remove { node_id } => self.remove(node_id),
                    Mutation::SetModifier { node_id, modifier, .. } => self.nodes.get_mut(&node_id).unwrap().mods.push(format!("{modifier:?}")),
                    Mutation::SetProp { node_id, property, value } => {
                        let n = self.nodes.get_mut(&node_id).unwrap();
                        match value {
                            PropertyValue::Integer(v) => {
                                n.handlers.insert(format!("{property:?}"), v as u64);
                            }
                            PropertyValue::String(v) => {
                                n.props.insert(format!("{property:?}"), v.to_string());
                            }
                            _ => {}
                        }
                    }
                    Mutation::ScrollTo { item, y_px, .. } => self.asked.push((item, y_px)),
                    _ => {}
                }
            }
        }

        fn remove(&mut self, root: u32) {
            let kids: Vec<u32> = self.nodes.iter().filter(|(_, n)| n.parent == Some(root)).map(|(id, _)| *id).collect();
            for kid in kids {
                self.remove(kid);
            }
            self.nodes.remove(&root);
        }

        fn send(&mut self, node: u32, property: PropertyKind, payload: EventPayload<'_>) {
            let handler = self.nodes[&node].handlers[&format!("{property:?}")];
            let bytes = self.host.dispatch(HostEvent::new(node, handler, payload)).expect("dispatch").0.to_vec();
            self.apply(&bytes);
        }

        fn list(&self) -> u32 {
            *self.nodes.iter().find(|(_, n)| n.widget == "LazyColumn").expect("the list").0
        }

        /// The renderer shows `item` at the top and asks for the rows around it.
        fn show(&mut self, item: u32, forward: bool) {
            let list = self.list();
            let start = item.saturating_sub(4);
            self.send(list, PropertyKind::OnRangeRequested, EventPayload::RangeRequested { start, count: 20, first_visible: item, focused: None });
            self.report(item, forward);
        }

        fn report(&mut self, item: u32, forward: bool) {
            let list = self.list();
            self.send(list, PropertyKind::OnScrollChanged, EventPayload::ScrollChanged {
                item,
                settled: true,
                can_scroll_backward: item > 0,
                can_scroll_forward: forward,
                x_px: 0.0,
                y_px: 0.0,
                max_x_px: 0.0,
                max_y_px: -1.0,
                viewport_width_px: 400.0,
                viewport_height_px: 600.0,
            });
        }

        fn texts(&self) -> Vec<&str> {
            self.nodes.values().filter_map(|n| n.props.get("Text")).map(String::as_str).collect()
        }

        fn shows(&self, text: &str) -> bool {
            self.texts().iter().any(|t| t.contains(text))
        }

        fn asked(&mut self) -> Vec<(u32, f64)> {
            std::mem::take(&mut self.asked)
        }
    }

    /// Whether the last request was for a place below the end of `row`, however tall it is.
    fn to_the_end_of(row: u32, asked: &[(u32, f64)]) -> bool {
        asked.last().is_some_and(|(item, y)| *item == row && *y >= 100_000.0)
    }

    #[test]
    fn nfr_l7_a_thousand_messages_build_the_rows_in_sight() {
        let _guard = crate::app::services::test_guard();
        let nodes = |n: i64| {
            let mut s = Screen::new((1..=n).map(note).collect(), None);
            s.show(10, true);
            assert!(s.shows("row 11"), "the window is built: {:?}", s.texts());
            s.nodes.len()
        };
        assert_eq!(nodes(1000), nodes(100), "ten times the messages cost nothing more");
        let mut s = Screen::new((1..=1000).map(note).collect(), None);
        s.show(10, true);
        assert_eq!(s.texts().iter().filter(|t| t.contains("row ")).count(), 20);
        assert_eq!(s.nodes[&s.list()].handlers["ItemCount"], 1000, "one item per message and no other");
    }

    #[test]
    fn nfr_l7_the_list_opens_at_the_end_and_follows_a_new_message() {
        let _guard = crate::app::services::test_guard();
        let mut s = Screen::new((1..=1000).map(note).collect(), None);
        assert!(to_the_end_of(999, &s.asked()), "the end of the last row");
        s.show(985, false);
        assert!(s.shows("row 1000"));
        s.asked();
        s.items.update(|items| items.push(note(1001)));
        s.rebuild();
        assert!(to_the_end_of(1000, &s.asked()));
        // Scrolled up: the next message moves nothing.
        s.show(400, true);
        s.asked();
        s.items.update(|items| items.push(note(1002)));
        s.rebuild();
        assert!(s.asked().is_empty(), "the reader stays at row 401");
        assert!(s.shows("row 401"));
    }

    #[test]
    fn fr_s4_a_search_result_opens_the_conversation_at_its_message() {
        let _guard = crate::app::services::test_guard();
        let mut s = Screen::new((1..=1000).map(note).collect(), Some(300));
        assert_eq!(s.asked().last(), Some(&(299, 0.0)), "message 300 is the row 299");
        assert_eq!(s.jump.get_untracked(), None, "one jump for one press");
        s.show(299, true);
        assert!(s.shows("row 300"));
        s.asked();
        s.items.update(|items| items.push(note(1001)));
        s.rebuild();
        assert!(s.asked().is_empty(), "a new message does not take the reader away");
    }

    #[test]
    fn nfr_l7_a_half_typed_answer_is_there_when_its_row_comes_back() {
        let _guard = crate::app::services::test_guard();
        let mut items: Vec<_> = (1..=100).map(note).collect();
        items[49] = question(50);
        let mut s = Screen::new(items, None);
        s.show(45, true);
        let field = *s.nodes.iter().find(|(_, n)| n.widget == "TextField").expect("the answer field").0;
        s.send(field, PropertyKind::OnValueChange, EventPayload::TextChanged("왼쪽"));
        s.show(0, true);
        assert!(!s.nodes.values().any(|n| n.widget == "TextField"), "the row is gone");
        s.show(45, true);
        let field = s.nodes.values().find(|n| n.widget == "TextField").expect("the answer field");
        assert!(field.props.values().any(|v| v == "왼쪽"), "{:?}", field.props);
    }

    #[test]
    fn nfr_l7_the_list_says_that_it_is_one_and_what_it_holds() {
        let _guard = crate::app::services::test_guard();
        let s = Screen::new((1..=1000).map(note).collect(), None);
        let list = &s.nodes[&s.list()];
        assert_eq!(list.props.get("AccessibleName").map(String::as_str), Some(TRANSCRIPT_NAME));
        assert!(list.mods.iter().any(|m| m.starts_with("Semantics") && m.contains("role: List,")), "{:?}", list.mods);
    }

    fn reply(seq: i64, streaming: bool) -> TranscriptItem {
        TranscriptItem::Assistant { seq, first_seq: 50, text: "긴 답".into(), streaming }
    }

    fn command(seq: i64) -> TranscriptItem {
        TranscriptItem::ToolCall {
            seq,
            call_id: format!("c{seq}"),
            name: "Bash".into(),
            input: serde_json::json!({ "command": "ls" }),
            result: None,
        }
    }

    /// The rows the reader is among stay the same nodes, and the list is not sent anywhere.
    fn stays(first: TranscriptItem, then: Vec<TranscriptItem>) {
        let mut items: Vec<_> = (1..50).map(note).collect();
        items.push(first);
        let mut s = Screen::new(items, None);
        s.show(49, false);
        // Scrolled up into the last row.
        s.show(49, true);
        s.report(47, true);
        s.asked();
        let built = |s: &Screen| {
            let list = s.list();
            s.nodes.iter().filter(|(_, n)| n.parent == Some(list)).map(|(id, _)| *id).collect::<HashSet<_>>()
        };
        let before = built(&s);
        assert!(!before.is_empty());
        s.items.update(|items| {
            items.truncate(49);
            items.extend(then);
        });
        s.rebuild();
        assert!(before.is_subset(&built(&s)), "no row was built anew");
        assert!(s.asked().is_empty(), "the reader stays");
    }

    #[test]
    fn nfr_l7_a_row_stays_when_its_reply_ends() {
        let _guard = crate::app::services::test_guard();
        stays(reply(50, true), vec![reply(80, false)]);
        let rows = Rows { list: Rc::new(group_shell_calls(&[note(1), reply(80, false)])), revision: 1 };
        assert_eq!(rows.index_of(80), Some(1), "a search result names the final message");
        assert_eq!(rows.key(1), "50");
    }

    #[test]
    fn nfr_l7_a_row_stays_when_a_second_command_folds_it() {
        let _guard = crate::app::services::test_guard();
        stays(command(50), vec![command(50), command(51)]);
        let rows = |n: i64| Rows { list: Rc::new(group_shell_calls(&(50..50 + n).map(command).collect::<Vec<_>>())), revision: 1 };
        assert_eq!((rows(1).len(), rows(3).len()), (1, 1));
        assert_eq!(rows(1).key(0), rows(3).key(0));
    }

    /// The toolkit keeps a list's place by its rows' keys, so a row's key does not change when
    /// older rows come before it.
    #[test]
    fn nfr_l7_a_row_keeps_its_key_when_older_rows_come_before_it() {
        let rows = |from: i64| Rows { list: Rc::new(group_shell_calls(&(from..=200).map(note).collect::<Vec<_>>())), revision: 1 };
        let (late, whole) = (rows(101), rows(1));
        let (a, b) = (late.index_of(150).unwrap(), whole.index_of(150).unwrap());
        assert_eq!((a, b), (49, 149));
        assert_eq!(late.key(a), whole.key(b));
        let keys: HashSet<String> = (0..whole.len()).map(|i| whole.key(i)).collect();
        assert_eq!(keys.len(), whole.len(), "no two rows share a key");
    }

    #[test]
    fn fr_s4_a_message_without_a_row_of_its_own_is_the_row_before_it() {
        let rows = Rows { list: Rc::new(group_shell_calls(&[note(1), note(5), note(9)])), revision: 1 };
        assert_eq!(rows.index_of(5), Some(1));
        assert_eq!(rows.index_of(7), Some(1));
        assert_eq!(rows.index_of(0), None);
    }

    #[test]
    fn nfr_l8_ten_times_the_turns_hold_no_more_nodes() {
        let _guard = crate::app::services::test_guard();
        super::super::bounded::assert_bounded("transcript", 300, 1024, |n| {
            let items: Rc<Vec<TranscriptItem>> =
                Rc::new((0..n as i64).map(|seq| TranscriptItem::User { seq, text: format!("질문 {seq}") }).collect());
            move || {
                let (states, rows) = (RowStates::remember("s", &items), Rows::remember("s", &items));
                TranscriptRows("s", "claude-code", &rows, &states, None, true, None, || {});
            }
        });
    }
}
