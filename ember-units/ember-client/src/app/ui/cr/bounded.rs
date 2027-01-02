//! What a screen holds as its data grows, for the tests of NFR-L8: a screen whose rows come from
//! data makes only the rows in view, so ten times the data makes no more nodes.

use std::collections::{HashMap, HashSet};

use compose_rust::protocol::{HostEvent, Mutation, PropertyValue, decode_batch};
use compose_rust::{EventPayload, Host, PropertyKind, Recomposer};

/// How many rows a list is asked for: more than any screen of the application shows at once.
const IN_VIEW: u32 = 40;

/// What a screen holds once every list on it has drawn the rows in view.
#[derive(Debug, Clone, Copy)]
pub struct Held {
    pub nodes: usize,
    /// The bytes on this thread's Rust heap, the nodes' own and what their closures keep.
    pub bytes: i64,
}

#[derive(Default)]
struct Nodes {
    alive: HashSet<u32>,
    children: HashMap<u32, Vec<u32>>,
    /// The handler each list asks for rows with, the newest one.
    lists: HashMap<u32, u64>,
    asked: HashMap<u32, u64>,
}

impl Nodes {
    fn take(&mut self, batch: &[Mutation<'_>]) {
        for m in batch {
            match m {
                Mutation::Create { node_id, .. } => {
                    self.alive.insert(*node_id);
                }
                Mutation::Insert { parent_id, node_id, .. } => self.children.entry(*parent_id).or_default().push(*node_id),
                Mutation::Remove { node_id } => self.remove(*node_id),
                Mutation::SetProp { node_id, property: PropertyKind::OnRangeRequested, value: PropertyValue::Integer(h) } => {
                    self.lists.insert(*node_id, *h as u64);
                }
                _ => {}
            }
        }
    }

    /// A node goes with everything under it.
    fn remove(&mut self, node: u32) {
        self.alive.remove(&node);
        self.lists.remove(&node);
        for child in self.children.remove(&node).unwrap_or_default() {
            self.remove(child);
        }
    }

    /// A list that has not been asked for its rows yet.
    fn next_list(&self) -> Option<(u32, u64)> {
        self.lists.iter().map(|(n, h)| (*n, *h)).find(|(n, h)| *h != 0 && self.asked.get(n) != Some(h))
    }
}

/// Draws `screen` as the renderer would: every list is asked for the rows in view, the lists in
/// those rows too.
pub fn held(screen: impl Fn() + Clone + 'static) -> Held {
    let before = super::live_bytes::live();
    let mut host = Host::new(move || Box::new(Recomposer::new(screen.clone())));
    let mut nodes = Nodes::default();
    nodes.take(&decode_batch(host.rebuild().expect("rebuild")).expect("decode"));
    for _ in 0..200 {
        let Some((list, handler)) = nodes.next_list() else {
            let nodes = nodes.alive.len();
            return Held { nodes, bytes: super::live_bytes::live() - before };
        };
        nodes.asked.insert(list, handler);
        let ask = HostEvent::new(list, handler, EventPayload::RangeRequested { start: 0, count: IN_VIEW, first_visible: 0, focused: None });
        let (bytes, _) = host.dispatch(ask).expect("the rows");
        nodes.take(&decode_batch(bytes).expect("decode"));
    }
    panic!("the lists of this screen never come to rest");
}

/// `screen(n)` is a screen of `n` rows of data; its data is made outside the screen's closure, so
/// what is counted is what the screen adds to it. Ten times the rows make no more nodes, and hold
/// at most `bytes_a_row` more for each row that is not drawn (its key, a cut line).
pub fn assert_bounded<S: Fn() + Clone + 'static>(name: &str, rows: usize, bytes_a_row: i64, screen: impl Fn(usize) -> S) {
    assert!(rows > IN_VIEW as usize, "{name}: fewer rows than a screen shows say nothing");
    let (few, many) = (held(screen(rows)), held(screen(rows * 10)));
    assert!(
        many.nodes <= few.nodes + few.nodes / 20 && few.nodes > IN_VIEW as usize,
        "{name}: {rows} rows make {} nodes, {} rows make {}",
        few.nodes,
        rows * 10,
        many.nodes
    );
    let added = many.bytes - few.bytes;
    let allowed = bytes_a_row * (rows * 9) as i64 + few.bytes / 5;
    assert!(added <= allowed, "{name}: {} more rows hold {added} more bytes, {allowed} allowed", rows * 9);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(n: usize, lazy: bool) -> impl Fn() + Clone + 'static {
        move || {
            if lazy {
                { use ::compose_rust::ui::LazyColumn; LazyColumn!(content = move |list| {
                    list.items(n, |i| { use ::compose_rust::ui::Text; Text!(format!("line {i}")) });
                }) };
            } else {
                { use ::compose_rust::ui::Column; Column!({
                    for i in 0..n {
                        { use ::compose_rust::ui::Text; Text!(format!("line {i}")) };
                    }
                }) };
            }
        }
    }

    #[test]
    fn nfr_l8_a_list_of_the_rows_in_view_is_bounded() {
        assert_bounded("lazy", 100, 0, |n| lines(n, true));
    }

    #[test]
    #[should_panic(expected = "nodes")]
    fn nfr_l8_a_column_of_every_row_is_not() {
        assert_bounded("all", 100, i64::MAX / 10_000, |n| lines(n, false));
    }
}
