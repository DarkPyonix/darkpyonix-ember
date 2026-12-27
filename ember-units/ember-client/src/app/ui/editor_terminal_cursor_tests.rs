//! What the editor's terminal panel draws at the cursor (FR-L31.21).

use std::cell::RefCell;

use dioxus_compose::html::prelude::*;
use dioxus_compose::html::{HtmlDom, NodeId};

use super::page::{panel_view, screen_rows};
use crate::app::terminal_cursor::{CursorSettings, Inactive};
use crate::app::terminal_stream::{CursorShape, CursorStyle, TerminalState};

thread_local! {
    static SHOWN: RefCell<(TerminalState, bool, &'static str)> = RefCell::new(Default::default());
    static SETTINGS: std::cell::Cell<CursorSettings> = std::cell::Cell::new(CursorSettings::default());
}

fn app() -> Element {
    SHOWN.with(|shown| {
        let (state, focused, composed) = &*shown.borrow();
        screen_rows(&panel_view(state, *focused, &SETTINGS.get()), composed)
    })
}

fn class(dom: &HtmlDom, node: NodeId) -> String {
    let attrs = dom.document().get_node(node).and_then(|n| n.attrs());
    attrs.and_then(|a| a.iter().find(|a| &*a.name.local == "class").map(|a| a.value.to_string())).unwrap_or_default()
}

/// The rows from top to bottom: each row's text, and the class and text of its cursor or composed text.
fn draw(state: &TerminalState, focused: bool, composed: &'static str) -> Vec<(String, Option<(String, String)>)> {
    SHOWN.with(|shown| *shown.borrow_mut() = (state.clone(), focused, composed));
    let mut dom = HtmlDom::new(app);
    dom.render();
    let doc = dom.document();
    let mut rows = Vec::new();
    let mut left = vec![doc.root_element().id];
    while let Some(id) = left.pop() {
        let node = doc.get_node(id).expect("a connected node");
        if class(&dom, id).split(' ').any(|c| c == "tl") {
            let marked = node.children.iter().find(|&&child| class(&dom, child).starts_with("ed-t"));
            let mark = marked.map(|&child| (class(&dom, child), doc.get_node(child).unwrap().text_content()));
            rows.push((node.text_content(), mark));
            continue;
        }
        left.extend(node.children.iter().rev());
    }
    rows
}

fn state(lines: &[&str], cursor: (usize, usize), shape: Option<CursorShape>) -> TerminalState {
    TerminalState { lines: lines.iter().map(|l| l.to_string()).collect(), cursor, cursor_style: shape.map(|shape| CursorStyle { shape: Some(shape), blinking: None }), ..Default::default() }
}

fn mark(class: &str, text: &str) -> Option<(String, String)> {
    Some((class.into(), text.into()))
}

#[test]
fn fr_l31_21_the_cursor_is_filled_with_the_focus_and_an_outline_without() {
    let screen = state(&["one", "two"], (1, 1), Some(CursorShape::Block));
    assert_eq!(draw(&screen, true, ""), [("one".into(), None), ("two".into(), mark("ed-tcur block", "w"))]);
    assert_eq!(draw(&screen, false, "")[1].1, mark("ed-tcur", "w"));
}

#[test]
fn fr_l31_21_a_program_shapes_the_focused_cursor_and_hides_it() {
    for (shape, class) in [(CursorShape::Underline, "ed-tcur underline"), (CursorShape::Bar, "ed-tcur bar")] {
        assert_eq!(draw(&state(&["ab"], (0, 0), Some(shape)), true, "")[0].1, mark(class, "a"));
        assert_eq!(draw(&state(&["ab"], (0, 0), Some(shape)), false, "")[0].1, mark("ed-tcur", "a"));
    }
    assert_eq!(draw(&state(&["ab"], (0, 0), None), true, ""), [("ab".into(), None)]);
}

#[test]
fn fr_l31_21_the_settings_shape_the_cursor_a_program_left_alone() {
    let screen = TerminalState { cursor_style: Some(CursorStyle::default()), ..state(&["ab"], (0, 0), None) };
    let settings = CursorSettings { style: CursorShape::Bar, inactive: Inactive::Hidden, width: 3, blinking: true };
    SETTINGS.set(settings);
    assert_eq!(draw(&screen, true, "")[0].1, mark("ed-tcur bar blink", "a"));
    assert_eq!(draw(&screen, false, ""), [("ab".into(), None)], "no cursor without the keyboard");
    SETTINGS.set(CursorSettings { inactive: Inactive::Shape(CursorShape::Underline), ..settings });
    assert_eq!(draw(&screen, false, "")[0].1, mark("ed-tcur underline", "a"), "it does not blink");
}

#[test]
fn fr_l31_21_the_cursor_is_drawn_on_a_blank_row_below_the_text() {
    let rows = draw(&state(&["one"], (2, 0), Some(CursorShape::Block)), true, "");
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2], (String::new(), mark("ed-tcur block", "")));
}

#[test]
fn fr_l31_21_the_composed_text_is_underlined_at_the_cursor() {
    let screen = state(&["$ echo"], (0, 7), Some(CursorShape::Block));
    assert_eq!(draw(&screen, true, "하"), [("$ echo하".into(), mark("ed-tcomp", "하"))]);
    let css = include_str!("../../../assets/editor/page.css");
    assert!(css.contains(".ed-tcomp{text-decoration-line:underline}"));
}
