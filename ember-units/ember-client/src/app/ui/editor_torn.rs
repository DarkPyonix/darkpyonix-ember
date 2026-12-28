//! Torn-off windows of the Ember editor: a tab in a window of its own, over the session of the
//! editor it came from (FR-B5 to FR-B7).
//!
//! The shell keeps the list of windows ([`crate::app::open_editors`]); each window's page keeps its own
//! tabs. A tab moves by leaving one list and entering another, so a file is in one window at a time
//! and its document, with the unsaved edits, never leaves the session.

use std::cell::RefCell;
use std::collections::HashMap;

use compose_rust::windows::{DragFromPointer, WindowDragOver, WindowDragOverKind};
use dioxus_compose::html::prelude::dioxus_signals::{ReadableExt, WritableExt};

use crate::app::editor_host::HostCommand;
use crate::app::open_editors;
use crate::app::ui::coexist::shared_ui;
use crate::app::ui::cr::shell::MULTI_WINDOW;
use crate::app::ui::editor::{MovedTab, TabMenuItem};
use crate::app::ui::editor_windows::{insert_index, Point};
use crate::app::ui::editor_workbench::{is_webview_tab, page, shared_in, Shared};

/// Where the first tab of a torn-off window is in its page, in dp: the side gap, the strip's border
/// and padding; the title row, and what the tab's 30 dp leave of the strip's 40.
const FIRST_TAB: Point = Point::new(17.0, 42.0);

/// What a new torn-off window opens with.
pub(crate) struct Handed {
    pub tab: MovedTab,
    /// The caret, 0-based, when the tab was the one on screen.
    pub caret: Option<(u32, u32)>,
}

thread_local! {
    /// Tabs on their way to a window that is not drawn yet, by the window's editor key.
    static HANDED: RefCell<HashMap<u64, Handed>> = RefCell::new(HashMap::new());
}

/// The tab the torn-off window `key` was opened for, once.
pub(crate) fn take_handed(key: u64) -> Option<Handed> {
    HANDED.with_borrow_mut(|handed| handed.remove(&key))
}

fn is_torn_off(window: u32) -> bool {
    open_editors::editor_in(window).is_some_and(|e| e.auxiliary.is_some())
}

/// Whether `path` can leave its window: it is an open document, not the settings or an extension's page,
/// which belong to the main window. The main window keeps its only tab; the only tab of a torn-off
/// window takes the window along when it is dragged, and there is nothing to open for it from the menu.
fn can_tear_off(s: &Shared, path: &str, dragged: bool) -> bool {
    MULTI_WINDOW
        && open_editors::editor_in(s.window).is_some()
        && !is_webview_tab(path)
        && s.uris.borrow().contains_key(path)
        && (s.tabs.peek().paths().len() > 1 || (dragged && is_torn_off(s.window)))
}

/// Opens `path` in a window of its own (FR-B5). `grabbed` is the pointer that drags the tab and where in
/// the tab it is; the window opens under it and follows it. Returns whether the tab left.
pub(crate) fn tear_off(s: &Shared, path: &str, grabbed: Option<(u32, Point)>) -> bool {
    if !can_tear_off(s, path, grabbed.is_some()) {
        return false;
    }
    let Some(editor) = open_editors::editor_in(s.window) else { return false };
    let on_screen = s.tabs.peek().current_path() == Some(path);
    let mut tabs = s.tabs;
    let Some(tab) = tabs.write().take(path) else { return false };
    let (line, col) = *s.position.peek();
    let caret = on_screen.then(|| (line.saturating_sub(1) as u32, col.saturating_sub(1) as u32));
    let drag = grabbed.map(|(pointer_id, grip)| DragFromPointer {
        pointer_id,
        anchor_x: (FIRST_TAB.x + grip.x) as f32,
        anchor_y: (FIRST_TAB.y + grip.y) as f32,
    });
    let key = shared_ui().open_torn_off(&editor, drag);
    HANDED.with_borrow_mut(|handed| handed.insert(key, Handed { tab, caret }));
    s.host.send(HostCommand::Focus(path.to_owned()));
    if s.tabs.peek().paths().is_empty() {
        close_if_torn_off(s.window);
    }
    true
}

/// Moves `path` from `from` to the place `at` in `to`, and closes `from` when it was torn off and that was
/// its last tab.
fn move_tab(from: &Shared, path: &str, to: &Shared, at: usize) -> bool {
    let (mut source, mut target) = (from.tabs, to.tabs);
    let Some(tab) = source.write().take(path) else { return false };
    target.write().put(tab, at);
    to.host.send(HostCommand::Focus(path.to_owned()));
    page::focus_editor(to, path);
    if from.tabs.peek().paths().is_empty() {
        close_if_torn_off(from.window);
    }
    true
}

/// 주 창으로 합치기: the tab goes to the end of the main window's strip (FR-B7).
pub(crate) fn merge_into_main(s: &Shared, path: &str) -> bool {
    let Some(main) = main_of(s) else { return false };
    let at = main.tabs.peek().paths().len();
    if !move_tab(s, path, &main, at) {
        return false;
    }
    shared_ui().raise_editor(main.window);
    true
}

/// The main window of the editor `s` was torn off, `None` for the main window itself.
fn main_of(s: &Shared) -> Option<Shared> {
    if !is_torn_off(s.window) {
        return None;
    }
    s.windows().into_iter().next().filter(|main| main.window != s.window)
}

/// The items this window adds to the menu of the tab `path` (FR-B7). None where the platform has one window.
pub(crate) fn menu_items(s: &Shared, path: &str) -> Vec<(TabMenuItem, bool)> {
    if !MULTI_WINDOW {
        return Vec::new();
    }
    let mut items = vec![(TabMenuItem::NewWindow, can_tear_off(s, path, false))];
    if main_of(s).is_some() {
        items.push((TabMenuItem::MainWindow, true));
    }
    items
}

/// Closes the window when it was torn off; the main window stays, empty.
pub(crate) fn close_if_torn_off(window: u32) {
    if let Some(editor) = open_editors::editor_in(window).filter(|e| e.auxiliary.is_some()) {
        shared_ui().close_editor_key(editor.key);
    }
}

/// A torn-off window closes with tabs in it: the unsaved ones go back to the main window, as Code-OSS
/// does, and the others close. With `all`, every tab goes back. Nothing for a main window.
pub(crate) fn give_back(window: u32, all: bool) {
    let Some(s) = shared_in(window).filter(|_| is_torn_off(window)) else {
        // The window was never drawn, so its tab is still on its way.
        let handed = open_editors::editor_in(window).and_then(|e| Some((take_handed(e.key)?, e.main_key())));
        if let Some((handed, main)) = handed
            && let Some(main) = open_editors::window_of(main).and_then(shared_in)
        {
            let mut tabs = main.tabs;
            let at = tabs.peek().paths().len();
            tabs.write().put(handed.tab, at);
        }
        return;
    };
    let Some(main) = main_of(&s) else { return };
    page::sync_dirty(&s);
    let paths: Vec<String> = s.tabs.peek().paths().into_iter().map(str::to_owned).collect();
    for path in paths {
        let mut tabs = s.tabs;
        let keep = all || tabs.peek().is_dirty(&path);
        // A tab whose close waits on its save cannot move; the main window takes the file itself.
        let moved = tabs.write().take(&path);
        let mut target = main.tabs;
        match (keep, moved) {
            (true, Some(tab)) => {
                let at = target.peek().paths().len();
                target.write().put(tab, at);
            }
            (true, None) => target.write().open(&path),
            (false, _) => {
                s.host.send(HostCommand::Close(path));
            }
        }
    }
}

/// A torn-off window passes over `window` (FR-B6): over the tab strip the place of the drop is marked,
/// and the drop moves the tabs there. A window of another editor is not taken.
pub(crate) fn dragged_over(window: u32, over: WindowDragOver) {
    let Some(target) = shared_in(window) else { return };
    let source = Some(over.window)
        .filter(|w| *w != window && is_torn_off(*w) && open_editors::windows_of_editor(window).contains(w))
        .and_then(shared_in);
    let place = match over.kind {
        WindowDragOverKind::Leave => None,
        _ => source.as_ref().and_then(|_| strip_place(&target, f64::from(over.x), f64::from(over.y))),
    };
    if over.kind != WindowDragOverKind::Drop {
        page::show_drop_mark(&target, place);
        return;
    }
    page::show_drop_mark(&target, None);
    let (Some(source), Some(at)) = (source, place) else { return };
    let paths: Vec<String> = source.tabs.peek().paths().into_iter().map(str::to_owned).collect();
    let mut moved = false;
    for (i, path) in paths.iter().enumerate() {
        moved |= move_tab(&source, path, &target, at + i);
    }
    if moved {
        shared_ui().raise_editor(window);
    }
}

/// The place in the strip of `s` a drop at (`x`, `y`) of its page has. With no tab open there is no strip,
/// and the whole editor area takes the tab.
fn strip_place(s: &Shared, x: f64, y: f64) -> Option<usize> {
    let count = s.tabs.peek().paths().len();
    if count == 0 {
        return Some(0);
    }
    let (strip, tabs) = page::strip_boxes(s.window, count)?;
    (strip.distance_to(Point::new(x, y)) == 0.0).then(|| insert_index(&tabs, x))
}
