//! The transcript of a conversation as a list that composes only the rows in view (FR-L5.1,
//! NFR-L5). The conversation screen and a session pane draw the same one.
//!
//! A row that scrolls out of view leaves the composition and forgets what it remembered. So what a
//! person opened, picked or typed in a row is kept in [`RowMemory`], which lives as long as the
//! conversation is on screen.

use std::collections::{HashMap, HashSet};

use compose_rust::ui as cu;
use compose_rust::ui::Modifier;
use compose_rust::runtime::{MutableState, mutable_state_of, remember_with_key};

use crate::app::ui::conversation::{ConversationDisplayItem, item_key, shell_group_key};
use crate::app::ui::question::{QuestionCallError, QuestionDraft};

use super::a2ui_view::{A2uiMemory, A2uiTurns};
use super::conversation::TranscriptDisplayRow;
use super::session::FOLLOW_NEAR_END_DP;
use super::theme::SP;

/// The free space under the last row, in dp.
const END_SPACE: f32 = 12.0;

/// What a person has done on one question card and has not sent, or has sent and waits for.
#[derive(Clone, Default, PartialEq)]
pub struct QuestionWork {
    pub draft: QuestionDraft,
    pub sent: bool,
    pub failed: Option<QuestionCallError>,
}

/// What the rows of one conversation keep while they are out of view.
#[derive(Clone, Copy, PartialEq)]
pub struct RowMemory {
    /// The cards and groups that are open, by row key.
    pub expanded: MutableState<HashSet<String>>,
    /// The approvals and questions whose answer is on its way.
    pub answering: MutableState<HashSet<String>>,
    /// The question cards' work, by `<session>/<question>`.
    pub questions: MutableState<HashMap<String, QuestionWork>>,
    /// What a person did in the drawn surfaces (FR-L43).
    pub surfaces: A2uiMemory,
}

impl RowMemory {
    /// Call it inside `remember`: the states belong to that call and go with it.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            expanded: mutable_state_of(HashSet::new()),
            answering: mutable_state_of(HashSet::new()),
            questions: mutable_state_of(HashMap::new()),
            surfaces: A2uiMemory::new(),
        }
    }

    pub fn question(&self, key: &str) -> QuestionWork {
        self.questions.get().get(key).cloned().unwrap_or_default()
    }

    pub fn question_untracked(&self, key: &str) -> QuestionWork {
        self.questions.get_untracked().get(key).cloned().unwrap_or_default()
    }

    pub fn update_question(&self, key: &str, change: impl FnOnce(&mut QuestionWork)) {
        self.questions.update(|all| change(all.entry(key.to_string()).or_default()));
    }
}

/// The row's key in the list, so a row keeps its node while the rows around it change.
fn row_key(item: &ConversationDisplayItem) -> String {
    match item {
        ConversationDisplayItem::Single(inner) => item_key(inner),
        ConversationDisplayItem::ShellGroup(calls) => shell_group_key(calls),
    }
}

/// Where a list is, as the renderer last reported it: the first row in view and how far into it
/// the list is scrolled, and whether there is more below.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub row: usize,
    pub offset: f32,
    pub more_below: bool,
}

impl Place {
    fn before(&self, other: &Place) -> bool {
        (self.row, self.offset) < (other.row, other.offset)
    }
}

/// Whether a transcript follows its newest row, the usual chat rule (NFR-L3, #770): it opens at the
/// end, and goes on to new content unless the reader scrolled up. Pure, for tests.
#[derive(Debug, Clone, PartialEq)]
pub struct Follow {
    following: bool,
    /// The place of the last pass.
    seen: Option<Place>,
    /// The last place that was the end of the list.
    end: Option<Place>,
    /// The rows as of the last pass.
    content: Option<(usize, ConversationDisplayItem)>,
}

impl Default for Follow {
    fn default() -> Self {
        Self { following: true, seen: None, end: None, content: None }
    }
}

impl Follow {
    /// Takes the place and the rows (their number and the last one) of a pass; true when the list
    /// has to go to its end.
    ///
    /// The renderer does not say how far away the end is. New content under the view leaves the
    /// place where it is and only turns `more_below` on; a reader who scrolls up moves the place
    /// back. That is how the two are told apart.
    pub fn pass(&mut self, now: Place, rows: usize, last: Option<&ConversationDisplayItem>) -> bool {
        let Some(last) = last else {
            *self = Self::default();
            return false;
        };
        let new_content = self.content.as_ref().is_none_or(|(n, l)| *n != rows || l != last);
        let grew = match self.seen {
            Some(seen) if now.more_below && !now.before(&seen) => now != seen,
            _ => false,
        };
        if !now.more_below {
            self.following = true;
            self.end = Some(now);
        } else if self.seen.is_some_and(|seen| now.before(&seen)) {
            let near = self.end.is_some_and(|end| end.row == now.row && end.offset - now.offset <= FOLLOW_NEAR_END_DP);
            self.following = self.following && near;
        }
        self.seen = Some(now);
        if new_content {
            self.content = Some((rows, last.clone()));
        }
        self.following && (new_content || grew)
    }
}

/// Applies [`Follow`] to `list`. It draws nothing; it is a composable of its own so that reading
/// the place runs only this function again while the person scrolls. `held`: a row shows a sheet, so
/// the list stays where it is.
#[compose_rust::runtime::Composable]
fn FollowNewest(list: cu::LazyListState, key: String, rows: usize, last: Option<ConversationDisplayItem>, held: bool) {
    if held {
        // What arrives meanwhile is still new when the hold ends.
        return;
    }
    let now = Place {
        row: list.first_visible_item(),
        offset: list.first_visible_item_offset(),
        more_below: list.can_scroll_forward(),
    };
    let follow = remember_with_key(key, || mutable_state_of(Follow::default()));
    compose_rust::runtime::side_effect(move || {
        let mut next = follow.get_untracked();
        if next.pass(now, rows, last.as_ref()) {
            // The row after the last is the space under it; the renderer stops at the end.
            list.scroll_to_item(rows, 0.0);
        }
        follow.set(next);
    });
}

/// The rows of a conversation, opened at the newest. `pane`: in a session pane.
pub fn TranscriptList(
    session: &str,
    agent: &str,
    items: Vec<ConversationDisplayItem>,
    memory: RowMemory,
    computer: Option<String>,
    pane: bool,
    a2ui: A2uiTurns,
) {
    let list = cu::remember_lazy_list_state();
    FollowNewest(list.clone(), session.to_string(), items.len(), items.last().cloned(), memory.surfaces.sheet_open());
    let (sid, agent) = (session.to_string(), agent.to_string());
    let items = std::rc::Rc::new(items);
    let keys = items.clone();
    { use ::compose_rust::ui::LazyColumn; LazyColumn!(state = list, modifier = Modifier::new().fill_max_width().fill_max_height(), content = move |rows| {
        rows.items_keyed(items.len(), move |i| row_key(&keys[i]), move |i| {
            let (sid, agent, items, computer, a2ui) = (sid.clone(), agent.clone(), items.clone(), computer.clone(), a2ui.clone());
            let top = if i == 0 { SP[1] } else { 0.0 };
            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width().padding_each(SP[1], top, SP[1], SP[1]), content = move || {
                TranscriptDisplayRow(&sid, &agent, &items[i], &memory, computer.as_deref(), pane, &a2ui);
            }) };
        });
        rows.item(|| { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(END_SPACE + SP[1])) });
    }) };
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::core::transcript::{QuestionState, TranscriptItem};
    use crate::core::wire::Question;
    use compose_rust::protocol::{HostEvent, Mutation, PropertyValue, decode_batch};
    use compose_rust::runtime::remember;
    use compose_rust::{EventPayload, Host, PropertyKind, Recomposer};

    fn handler_of(m: &Mutation<'_>, wanted: PropertyKind) -> Option<(u32, u64)> {
        match m {
            Mutation::SetProp { node_id, property, value: PropertyValue::Integer(h) } if *property == wanted => Some((*node_id, *h as u64)),
            _ => None,
        }
    }

    /// The list a batch makes: its node and the handler the renderer asks for rows with.
    pub fn range_handler(m: &Mutation<'_>) -> Option<(u32, u64)> {
        handler_of(m, PropertyKind::OnRangeRequested)
    }

    fn user(seq: i64, text: &str) -> ConversationDisplayItem {
        ConversationDisplayItem::Single(TranscriptItem::User { seq, text: text.into() })
    }

    fn at(row: usize, offset: f32, more_below: bool) -> Place {
        Place { row, offset, more_below }
    }

    const UNKNOWN: Place = Place { row: 0, offset: 0.0, more_below: false };

    #[test]
    fn nfr_l3_the_transcript_opens_at_the_end_and_stays_there() {
        let last = user(9, "끝");
        let mut f = Follow::default();
        assert!(!f.pass(UNKNOWN, 0, None), "no rows, nothing to show");
        assert!(f.pass(UNKNOWN, 9, Some(&last)), "opens at the end");
        assert!(!f.pass(UNKNOWN, 9, Some(&last)), "asks once");
        // The renderer shows the top first, then the end.
        assert!(f.pass(at(0, 0.0, true), 9, Some(&last)));
        assert!(!f.pass(at(6, 30.0, false), 9, Some(&last)));
        // A new row, and a last row that grows under the view while it streams.
        assert!(f.pass(at(6, 30.0, false), 10, Some(&user(10, "새 글"))));
        assert!(!f.pass(at(7, 12.0, false), 10, Some(&user(10, "새 글"))));
        assert!(f.pass(at(7, 12.0, true), 10, Some(&user(10, "새 글"))), "content grew under the view");
    }

    #[test]
    fn nfr_l3_a_reader_who_scrolled_up_is_left_alone_until_the_end() {
        let (last, next, third) = (user(9, "끝"), user(10, "새 글"), user(11, "또"));
        let mut f = Follow::default();
        f.pass(UNKNOWN, 9, Some(&last));
        f.pass(at(6, 30.0, false), 9, Some(&last));
        assert!(!f.pass(at(3, 5.0, true), 9, Some(&last)), "the reader scrolled up");
        assert!(!f.pass(at(3, 5.0, true), 10, Some(&next)), "a new row does not pull them down");
        assert!(!f.pass(at(5, 0.0, true), 10, Some(&next)), "nor does scrolling down part of the way");
        assert!(!f.pass(at(7, 12.0, false), 10, Some(&next)));
        assert!(f.pass(at(7, 12.0, false), 11, Some(&third)), "back at the end, it follows again");
    }

    #[test]
    fn nfr_l3_about_a_line_above_the_end_is_still_the_end() {
        let (last, next) = (user(9, "끝"), user(10, "새 글"));
        for (up, follows) in [(FOLLOW_NEAR_END_DP, true), (FOLLOW_NEAR_END_DP + 1.0, false)] {
            let mut f = Follow::default();
            f.pass(UNKNOWN, 9, Some(&last));
            f.pass(at(6, 30.0, false), 9, Some(&last));
            assert!(!f.pass(at(6, 30.0 - up, true), 9, Some(&last)), "a small scroll is not fought");
            assert_eq!(f.pass(at(6, 30.0 - up, true), 10, Some(&next)), follows, "{up}");
        }
    }

    const ROWS: usize = 300;

    fn three_hundred_rows() {
        let memory = remember(RowMemory::new);
        let items = (0..ROWS).map(|i| user(i as i64, &format!("질문 {i}"))).collect();
        TranscriptList("s", "claude-code", items, memory, None, true, A2uiTurns::default());
    }

    fn shown(batch: &[Mutation<'_>]) -> Vec<String> {
        batch
            .iter()
            .filter_map(|m| match m {
                Mutation::SetProp { value: PropertyValue::String(s), .. } => Some(s.to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn nfr_l5_a_long_transcript_composes_only_the_rows_asked_for() {
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| Box::new(Recomposer::new(three_hundred_rows)));
        let first = host.rebuild().expect("rebuild").to_vec();
        let first = decode_batch(&first).expect("decode");
        assert!(shown(&first).is_empty(), "no row before the renderer asks: {:?}", shown(&first));
        let end = first.iter().find_map(|m| match m {
            Mutation::ScrollTo { item, .. } => Some(*item),
            _ => None,
        });
        assert_eq!(end, Some(ROWS as u32), "it opens at the space under the last row");

        let (list, handler) = first.iter().find_map(range_handler).expect("the list");
        let mut ask = |start: u32, count: u32| {
            let event = HostEvent::new(list, handler, EventPayload::RangeRequested { start, count });
            let (bytes, _) = host.dispatch(event).expect("the rows");
            shown(&decode_batch(bytes).expect("decode"))
        };
        let texts = ask(290, 11);
        assert!(texts.iter().any(|t| t == "질문 299") && texts.iter().any(|t| t == "질문 290"), "{texts:?}");
        assert!(!texts.iter().any(|t| t == "질문 0" || t == "질문 289"), "{texts:?}");
        let texts = ask(0, 11);
        assert!(texts.iter().any(|t| t == "질문 0") && !texts.iter().any(|t| t == "질문 11"), "{texts:?}");
    }

    fn one_question() {
        let memory = remember(RowMemory::new);
        let ask = Question {
            id: "q".into(),
            header: None,
            text: "어느 쪽입니까?".into(),
            options: Vec::new(),
            multi_select: false,
            secret: false,
            allow_other: true,
        };
        let mut items = vec![ConversationDisplayItem::Single(TranscriptItem::Question {
            seq: 1,
            question_id: "ask-1".into(),
            questions: vec![ask],
            state: QuestionState::Pending,
        })];
        items.extend((2..40).map(|i| user(i, "글")));
        TranscriptList("s", "claude-code", items, memory, None, true, A2uiTurns::default());
    }

    #[test]
    fn fr_l5_1_an_answer_being_typed_survives_its_row_leaving_the_view() {
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| Box::new(Recomposer::new(one_question)));
        let first = host.rebuild().expect("rebuild").to_vec();
        let (list, handler) = decode_batch(&first).expect("decode").iter().find_map(range_handler).expect("the list");
        let range = |start, count| HostEvent::new(list, handler, EventPayload::RangeRequested { start, count });

        let rows = host.dispatch(range(0, 5)).expect("the card").0.to_vec();
        let (field, typed) =
            decode_batch(&rows).expect("decode").iter().find_map(|m| handler_of(m, PropertyKind::OnValueChange)).expect("the field");
        host.dispatch(HostEvent::new(field, typed, EventPayload::TextChanged("왼쪽입니다"))).expect("type");
        host.dispatch(range(20, 5)).expect("scrolled away");
        let back = host.dispatch(range(0, 5)).expect("scrolled back").0.to_vec();
        let texts = shown(&decode_batch(&back).expect("decode"));
        assert!(texts.iter().any(|t| t == "왼쪽입니다"), "the field starts with what was typed: {texts:?}");
    }

    #[test]
    fn nfr_l3_what_arrived_while_the_list_was_held_is_followed_after() {
        // A held pass is not made at all, so the next one sees the new row.
        let mut f = Follow::default();
        f.pass(UNKNOWN, 9, Some(&user(9, "끝")));
        f.pass(at(6, 30.0, false), 9, Some(&user(9, "끝")));
        assert!(f.pass(at(6, 30.0, true), 12, Some(&user(12, "새 글"))));
    }

    #[test]
    fn nfr_l5_ten_times_the_turns_hold_no_more_nodes() {
        let _guard = crate::app::services::test_guard();
        super::super::bounded::assert_bounded("transcript", ROWS, 1024, |n| {
            let items: std::rc::Rc<Vec<_>> = std::rc::Rc::new((0..n).map(|i| user(i as i64, &format!("질문 {i}"))).collect());
            move || {
                let memory = remember(RowMemory::new);
                TranscriptList("s", "claude-code", (*items).clone(), memory, None, true, A2uiTurns::default());
            }
        });
    }
}
