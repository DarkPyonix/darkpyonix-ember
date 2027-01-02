//! The editor windows of the shell process (FR-L31) and the state each of them keeps.
//!
//! The shell composes one compose-rust `Window` per [`OpenEditor`], and the window holds the
//! editor's Dioxus tree in a `DioxusView`. Inside that tree (its HTML page and the page's widget
//! trees) `dioxus_compose::current_window()` names the window the tree sits in, so the state an
//! editor keeps beside its signals is kept per window here:
//!
//! - [`register`] records which editor a window holds, so the page finds its target and a close
//!   path finds its editor;
//! - [`PerWindow`] holds a UI-thread value per window, made on first use, and [`release`] drops
//!   every such value of a window once its tree is gone. The editor's modules declare their
//!   window state with it where they used to declare a `thread_local!`.
//!
//! A worker thread is in no window ([`current`] reads 0 there), so a task that works for an
//! editor takes its window before it is spawned.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use crate::app::ui::editor::EditorTarget;

/// One editor the shell keeps a window open for.
#[derive(Clone, PartialEq)]
pub struct OpenEditor {
    /// Unique in the process: the composition keys the editor's window by it.
    pub key: u64,
    pub target: EditorTarget,
    /// Raised each time the user opens the same editor again; the window comes to the front
    /// when it changes.
    pub focus: u64,
    /// Set for a window torn off another one: it shows that editor's session (FR-B5).
    pub auxiliary: Option<Auxiliary>,
}

/// What a torn-off window belongs to.
#[derive(Clone, PartialEq)]
pub struct Auxiliary {
    /// The key of the editor's main window.
    pub main: u64,
    /// The pointer the window opens under and follows, when a drag made it.
    pub drag: Option<compose_rust::windows::DragFromPointer>,
}

static NEXT_KEY: AtomicU64 = AtomicU64::new(1);

impl OpenEditor {
    /// A new editor for `target`, with a key no other editor of this process has.
    pub fn new(target: EditorTarget) -> Self {
        Self { key: NEXT_KEY.fetch_add(1, Ordering::Relaxed), target, focus: 0, auxiliary: None }
    }

    /// A window torn off this editor, or off one of its torn-off windows.
    pub fn torn_off(&self, drag: Option<compose_rust::windows::DragFromPointer>) -> Self {
        Self { auxiliary: Some(Auxiliary { main: self.main_key(), drag }), ..Self::new(self.target.clone()) }
    }

    /// The key of the main window of this editor: its own, unless it was torn off.
    pub fn main_key(&self) -> u64 {
        self.auxiliary.as_ref().map_or(self.key, |a| a.main)
    }

    /// Whether this editor already shows `target`: the same project and folder on the same
    /// computer. Opening it again brings this window forward instead of opening a second one.
    pub fn shows(&self, target: &EditorTarget) -> bool {
        self.auxiliary.is_none()
            && self.target.project == target.project
            && self.target.folder == target.folder
            && self.target.computer == target.computer
    }
}

/// The window the caller is in: the id of the compose-rust `Window` node whose Dioxus tree is
/// running the caller, or 0 outside every window (a worker thread, a test without a renderer,
/// Android's one window).
pub fn current() -> u32 {
    dioxus_compose::current_window().id()
}

/// Which editor each window holds, by window id. Process wide, so a lookup from a worker that
/// carries its window finds it too.
static WINDOWS: Mutex<Vec<(u32, OpenEditor)>> = Mutex::new(Vec::new());

fn windows() -> std::sync::MutexGuard<'static, Vec<(u32, OpenEditor)>> {
    WINDOWS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Records that `window` holds `editor`. The shell calls it as the window's content is first
/// composed, before the editor's tree is built, so the page finds its target.
pub fn register(window: u32, editor: OpenEditor) {
    let mut all = windows();
    all.retain(|(w, _)| *w != window);
    all.push((window, editor));
}

/// Forgets `window` once the shell stops composing it, and drops everything kept for it.
/// Returns the editor it held.
pub fn unregister(window: u32) -> Option<OpenEditor> {
    let gone = {
        let mut all = windows();
        let at = all.iter().position(|(w, _)| *w == window);
        at.map(|at| all.remove(at).1)
    };
    release(window);
    gone
}

/// The editor `window` holds.
pub fn editor_in(window: u32) -> Option<OpenEditor> {
    windows().iter().find(|(w, _)| *w == window).map(|(_, e)| e.clone())
}

/// The window that holds the editor `key`, once the shell composed it.
pub fn window_of(key: u64) -> Option<u32> {
    windows().iter().find(|(_, e)| e.key == key).map(|(w, _)| *w)
}

/// The windows of the editor `window` is one of, itself included, the main one first. A window the
/// shell never composed (a test without a renderer) is alone.
pub fn windows_of_editor(window: u32) -> Vec<u32> {
    let Some(editor) = editor_in(window) else { return vec![window] };
    let main = editor.main_key();
    let mut found: Vec<(bool, u32)> =
        windows().iter().filter(|(_, e)| e.main_key() == main).map(|(w, e)| (e.auxiliary.is_some(), *w)).collect();
    found.sort_unstable();
    found.into_iter().map(|(_, w)| w).collect()
}

/// Whether a window is the active one, and what its page does when that or its look changes.
struct Activity {
    active: Cell<bool>,
    changed: RefCell<Option<Rc<dyn Fn()>>>,
}

/// A window is active until the platform says otherwise: it opens in front.
static ACTIVITY: PerWindow<Activity> = PerWindow::new(|| Activity { active: Cell::new(true), changed: RefCell::new(None) });

/// Whether the caller's window is the active one, the one that keys go to.
pub fn is_active() -> bool {
    ACTIVITY.with(|a| a.active.get())
}

/// Whether `window` is the active one.
pub fn is_active_in(window: u32) -> bool {
    ACTIVITY.with_in(window, |a| a.active.get())
}

/// Calls `changed` whenever the caller's window becomes the active one or stops being it, and
/// whenever its look changes ([`look_changed`]).
pub fn on_window_change(changed: impl Fn() + 'static) {
    ACTIVITY.with(|a| *a.changed.borrow_mut() = Some(Rc::new(changed)));
}

/// The window of the editor `key` became the active one or stopped being it.
pub fn set_active(key: u64, active: bool) {
    let Some(window) = window_of(key) else { return };
    let changed = ACTIVITY.with_in(window, |a| {
        if a.active.replace(active) == active { None } else { a.changed.borrow().clone() }
    });
    if let Some(changed) = changed {
        changed();
    }
}

/// The theme `window` shows changed.
pub fn look_changed(window: u32) {
    let changed = ACTIVITY.with_in(window, |a| a.changed.borrow().clone());
    if let Some(changed) = changed {
        changed();
    }
}

/// A value per window, on the thread that asks (the UI thread), declared as a plain `static`
/// where a `thread_local!` used to hold the one value of the process:
///
/// ```text
/// static OPEN: PerWindow<Cell<bool>> = PerWindow::new(|| Cell::new(false));
/// OPEN.with(|open| open.set(true));
/// ```
///
/// [`PerWindow::with`] reads like `LocalKey::with`, for the window the caller is in. Each window
/// gets its own value from `init` the first time it asks, and [`release`] drops it when the
/// window goes. The value is reached through an `Rc`, so a call made while another window's (or
/// the same window's) value is in use does not trip a borrow.
pub struct PerWindow<T: 'static> {
    init: fn() -> T,
}

thread_local! {
    /// Every [`PerWindow`] value on this thread, by (the map's address, window id).
    static VALUES: RefCell<HashMap<(usize, u32), Rc<dyn Any>>> = RefCell::new(HashMap::new());
}

impl<T: 'static> PerWindow<T> {
    pub const fn new(init: fn() -> T) -> Self {
        Self { init }
    }

    /// The map's name in [`VALUES`]: a `static` has one address for the life of the process.
    fn id(&'static self) -> usize {
        self as *const Self as usize
    }

    /// Runs `f` with the value of the window the caller is in ([`current`]).
    pub fn with<R>(&'static self, f: impl FnOnce(&T) -> R) -> R {
        self.with_in(current(), f)
    }

    /// Runs `f` with the value of `window`.
    pub fn with_in<R>(&'static self, window: u32, f: impl FnOnce(&T) -> R) -> R {
        let key = (self.id(), window);
        let found = VALUES.with_borrow(|values| values.get(&key).cloned());
        let value = match found {
            Some(value) => value,
            None => {
                // Made outside the borrow: `init` may read another map.
                let made: Rc<dyn Any> = Rc::new((self.init)());
                VALUES.with_borrow_mut(|values| values.entry(key).or_insert(made).clone())
            }
        };
        let value = value.downcast::<T>().unwrap_or_else(|_| unreachable!("a map holds values of its own type only"));
        f(&value)
    }

    /// Takes the value of `window` out, if it has one.
    pub fn take(&'static self, window: u32) -> Option<Rc<T>> {
        let key = (self.id(), window);
        let value = VALUES.with_borrow_mut(|values| values.remove(&key))?;
        value.downcast::<T>().ok()
    }

    /// Whether `window` has a value.
    pub fn has(&'static self, window: u32) -> bool {
        let key = (self.id(), window);
        VALUES.with_borrow(|values| values.contains_key(&key))
    }
}

impl<U: 'static> PerWindow<RefCell<U>> {
    /// Runs `f` with the current window's value borrowed, as `LocalKey::with_borrow` does.
    pub fn with_borrow<R>(&'static self, f: impl FnOnce(&U) -> R) -> R {
        self.with(|cell| f(&cell.borrow()))
    }

    /// Runs `f` with the current window's value borrowed mutably, as
    /// `LocalKey::with_borrow_mut` does.
    pub fn with_borrow_mut<R>(&'static self, f: impl FnOnce(&mut U) -> R) -> R {
        self.with(|cell| f(&mut cell.borrow_mut()))
    }
}

/// Drops every [`PerWindow`] value `window` has on this thread. Called when the window's
/// editor tree goes.
pub fn release(window: u32) {
    let gone: Vec<Rc<dyn Any>> = VALUES
        .try_with(|values| {
            let mut values = values.borrow_mut();
            let keys: Vec<(usize, u32)> = values.keys().filter(|(_, w)| *w == window).copied().collect();
            keys.into_iter().filter_map(|key| values.remove(&key)).collect()
        })
        .unwrap_or_default();
    // Dropped after the borrow ends: a value's drop may reach another map.
    drop(gone);
}

#[cfg(test)]
mod tests {
    use super::*;

    static COUNT: PerWindow<Cell<u32>> = PerWindow::new(|| Cell::new(0));
    static NAMES: PerWindow<RefCell<Vec<String>>> = PerWindow::new(|| RefCell::new(Vec::new()));

    fn target(project: &str, folder: &str, computer: &str) -> EditorTarget {
        EditorTarget { project: project.into(), folder: folder.into(), computer: computer.into(), ..Default::default() }
    }

    #[test]
    fn fr_l31_per_window_values_are_kept_apart() {
        COUNT.with_in(9_001, |c| c.set(3));
        COUNT.with_in(9_002, |c| c.set(5));
        NAMES.with_in(9_001, |n| n.borrow_mut().push("a".into()));
        assert_eq!(COUNT.with_in(9_001, Cell::get), 3);
        assert_eq!(COUNT.with_in(9_002, Cell::get), 5);
        assert!(NAMES.with_in(9_002, |n| n.borrow().is_empty()));
        // A value in use does not keep another call from reaching the map.
        COUNT.with_in(9_001, |outer| {
            COUNT.with_in(9_002, |inner| inner.set(outer.get() + inner.get()));
        });
        assert_eq!(COUNT.with_in(9_002, Cell::get), 8);
    }

    #[test]
    fn fr_l31_releasing_a_window_drops_its_values_only() {
        COUNT.with_in(9_101, |c| c.set(1));
        COUNT.with_in(9_102, |c| c.set(2));
        NAMES.with_in(9_101, |n| n.borrow_mut().push("gone".into()));
        release(9_101);
        assert!(!COUNT.has(9_101));
        assert!(!NAMES.has(9_101));
        assert_eq!(COUNT.with_in(9_102, Cell::get), 2);
        // A window asking again starts over.
        assert_eq!(COUNT.with_in(9_101, Cell::get), 0);
    }

    #[test]
    fn fr_l31_outside_every_window_the_caller_is_in_window_zero() {
        assert_eq!(current(), 0);
        COUNT.with(|c| c.set(7));
        assert_eq!(COUNT.with_in(0, Cell::get), 7);
        assert_eq!(COUNT.take(0).map(|c| c.get()), Some(7));
        assert!(!COUNT.has(0));
    }

    #[test]
    fn fr_l31_a_window_is_registered_with_its_editor_and_forgotten_with_its_state() {
        let editor = OpenEditor::new(target("ember", "/w", "node-a"));
        let key = editor.key;
        register(9_201, editor);
        COUNT.with_in(9_201, |c| c.set(4));
        assert_eq!(window_of(key), Some(9_201));
        assert!(editor_in(9_201).is_some_and(|e| e.target.project == "ember"));
        let gone = unregister(9_201).expect("registered");
        assert_eq!(gone.key, key);
        assert_eq!(window_of(key), None);
        assert!(!COUNT.has(9_201), "unregistering releases the window's state");
    }

    #[test]
    fn fr_l31_21_a_window_says_when_it_stops_being_the_active_one() {
        let editor = OpenEditor::new(target("ember", "/w", "node-a"));
        let key = editor.key;
        register(9_301, editor);
        let heard = Rc::new(Cell::new(0));
        let count = heard.clone();
        ACTIVITY.with_in(9_301, |a| {
            assert!(a.active.get(), "a window opens in front");
            *a.changed.borrow_mut() = Some(Rc::new(move || count.set(count.get() + 1)));
        });
        for (active, times) in [(true, 0), (false, 1), (false, 1), (true, 2)] {
            set_active(key, active);
            assert_eq!(ACTIVITY.with_in(9_301, |a| a.active.get()), active);
            assert_eq!(heard.get(), times, "heard once per change");
        }
        unregister(9_301);
        set_active(key, false);
        assert!(!ACTIVITY.has(9_301), "a closed window is not kept");
    }

    #[test]
    fn fr_l31_an_editor_shows_one_project_folder_and_computer() {
        let a = OpenEditor::new(target("ember", "/w", "node-a"));
        let b = OpenEditor::new(target("ember", "/w", "node-a"));
        assert_ne!(a.key, b.key, "keys are unique in the process");
        assert!(a.shows(&target("ember", "/w", "node-a")));
        assert!(!a.shows(&target("ember", "/w", "node-b")));
        assert!(!a.shows(&target("ember", "/x", "node-a")));
        assert!(!a.shows(&target("other", "/w", "node-a")));
    }
}
