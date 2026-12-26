//! The drag of an editor tab: reorder in the strip, or tear off into a window of its own (FR-L31.5,
//! FR-B5). Pure; `editor_workbench` feeds it the pointer and `editor_torn` moves the tab.

/// Distance (in dp) past the tab strip bounds required to trigger a tab detach.
pub const DETACH_THRESHOLD_DP: f64 = 48.0;

/// 2D point in window logical pixels (dp).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// Axis-aligned rectangle in window logical pixels (dp).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl Rect {
    pub const fn new(left: f64, top: f64, right: f64, bottom: f64) -> Self {
        Self { left, top, right, bottom }
    }

    /// Euclidean distance from `p` to the rectangle (0.0 when `p` lies on or inside the rect).
    pub fn distance_to(&self, p: Point) -> f64 {
        let dx = (self.left - p.x).max(0.0).max(p.x - self.right);
        let dy = (self.top - p.y).max(0.0).max(p.y - self.bottom);
        (dx * dx + dy * dy).sqrt()
    }
}

/// Decision produced by [`DetachGesture`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GestureOutcome {
    /// Stay in the same tab strip and reorder toward the given target index.
    Reorder(usize),
    /// Tear the tab out into a new auxiliary window (emitted at most once per gesture).
    Detach,
}

/// One drag of a tab, from the press to the release: reorder in the strip, or tear off.
///
/// The press becomes a drag once the pointer is `DRAG_SLOP` away, so a click never moves a tab.
/// While the pointer stays within `DETACH_THRESHOLD_DP` of the strip, moves evaluate to
/// `Reorder(target_index)`. As soon as it is farther away, the gesture latches and emits `Detach`
/// exactly once; later moves and `finish()` never emit `Detach` again and never go back to
/// `Reorder`.
///
/// The boxes are the ones at the press. The strip does not move the tabs during a drag, so the
/// target does not jump while the mark is drawn.
#[derive(Debug, Clone, PartialEq)]
pub struct DetachGesture {
    origin: Point,
    strip: Rect,
    tabs: Vec<Rect>,
    source: usize,
    current: Point,
    dragging: bool,
    detached: bool,
    finished: bool,
}

impl DetachGesture {
    /// A press at `origin` on the tab `source` of the strip whose tabs have the boxes `tabs`.
    pub fn begin(origin: Point, strip: Rect, tabs: Vec<Rect>, source: usize) -> Self {
        Self { origin, strip, tabs, source, current: origin, dragging: false, detached: false, finished: false }
    }

    /// Where in its own box the tab was pressed.
    pub fn grip(&self) -> Point {
        self.tabs.get(self.source).map_or(Point::new(0.0, 0.0), |r| Point::new(self.origin.x - r.left, self.origin.y - r.top))
    }

    /// The position of the tab that took the press.
    pub fn source(&self) -> usize {
        self.source
    }

    /// Whether this gesture has already latched into `Detach`.
    pub fn is_detached(&self) -> bool {
        self.detached
    }

    /// The pointer moved. Returns `None` before the press is a drag, and after the tear-off.
    pub fn update(&mut self, pointer: Point) -> Option<GestureOutcome> {
        self.current = pointer;
        if self.finished || self.detached {
            return None;
        }
        if !self.dragging {
            let slop = f64::from(crate::app::ui::pane_drag::DRAG_SLOP);
            if (pointer.x - self.origin.x).abs() + (pointer.y - self.origin.y).abs() < slop {
                return None;
            }
            self.dragging = true;
        }
        if self.strip.distance_to(pointer) > DETACH_THRESHOLD_DP {
            self.detached = true;
            return Some(GestureOutcome::Detach);
        }
        Some(GestureOutcome::Reorder(self.target_index()))
    }

    /// The button came up: where the tab goes, unless it was only a click or was torn off.
    pub fn finish(&mut self) -> Option<GestureOutcome> {
        let reorders = self.dragging && !self.detached && !self.finished;
        self.finished = true;
        reorders.then(|| GestureOutcome::Reorder(self.target_index()))
    }

    /// The position the tab would have: after every other tab whose middle the pointer passed.
    fn target_index(&self) -> usize {
        let mut others = self.tabs.clone();
        if self.source < others.len() {
            others.remove(self.source);
        }
        insert_index(&others, self.current.x)
    }
}

/// The place a drop at `x` has among `tabs`: after every tab whose middle it passed.
pub fn insert_index(tabs: &[Rect], x: f64) -> usize {
    tabs.iter().filter(|r| (r.left + r.right) / 2.0 < x).count()
}

/// Where the strip draws the mark of a drop: before the tab at this position, or after the last
/// one when it is the tab count. `None` when the tab would stay where it is.
pub fn drop_mark(source: usize, target: usize) -> Option<usize> {
    match target.cmp(&source) {
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Less => Some(target),
        // The tab leaves its own place first, so the place after it is one further on.
        std::cmp::Ordering::Greater => Some(target + 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three tabs of different widths in a strip 300 dp wide: middles at 20, 100 and 190.
    fn strip() -> (Rect, Vec<Rect>) {
        let tab = |left: f64, right: f64| Rect::new(left, 32.0, right, 62.0);
        (Rect::new(0.0, 30.0, 300.0, 65.0), vec![tab(0.0, 40.0), tab(44.0, 156.0), tab(160.0, 220.0)])
    }

    #[test]
    fn fr_l31_5_the_drop_place_follows_the_middles_of_the_tabs() {
        let (bounds, tabs) = strip();
        let mut g = DetachGesture::begin(Point::new(10.0, 45.0), bounds, tabs, 0);
        assert_eq!(g.update(Point::new(99.0, 45.0)), Some(GestureOutcome::Reorder(0)));
        assert_eq!(g.update(Point::new(101.0, 45.0)), Some(GestureOutcome::Reorder(1)));
        assert_eq!(g.update(Point::new(299.0, 45.0)), Some(GestureOutcome::Reorder(2)));
        assert_eq!(g.finish(), Some(GestureOutcome::Reorder(2)));
        assert_eq!(g.finish(), None, "a drag ends once");
    }

    #[test]
    fn fr_l31_5_a_press_that_hardly_moves_is_a_click() {
        let (bounds, tabs) = strip();
        let mut g = DetachGesture::begin(Point::new(38.0, 45.0), bounds, tabs, 0);
        assert_eq!(g.update(Point::new(42.0, 47.0)), None);
        assert_eq!(g.finish(), None);
    }

    #[test]
    fn fr_l31_5_the_mark_is_between_the_tabs_the_drop_lands_between() {
        assert_eq!(drop_mark(1, 1), None);
        assert_eq!(drop_mark(1, 0), Some(0));
        assert_eq!(drop_mark(0, 1), Some(2));
        assert_eq!(drop_mark(0, 2), Some(3), "after the last of three tabs");
    }

    #[test]
    fn fr_b5_a_drag_past_48_dp_tears_off_once_and_never_reorders() {
        let (bounds, tabs) = strip();
        let mut g = DetachGesture::begin(Point::new(100.0, 45.0), bounds, tabs, 1);
        // The strip ends at 65: 113 is exactly 48 away.
        assert_eq!(g.update(Point::new(100.0, 113.0)), Some(GestureOutcome::Reorder(1)));
        assert!(!g.is_detached());
        assert_eq!(g.update(Point::new(100.0, 113.1)), Some(GestureOutcome::Detach));
        assert!(g.is_detached());
        assert_eq!(g.update(Point::new(100.0, 45.0)), None, "back in the strip");
        assert_eq!(g.finish(), None);
    }

    #[test]
    fn fr_b5_the_distance_from_a_corner_of_the_strip_is_straight() {
        let (bounds, tabs) = strip();
        let mut g = DetachGesture::begin(Point::new(200.0, 45.0), bounds, tabs, 2);
        // 30 right and 36 down of the corner is 46.9 away, 30 and 40 is 50.
        assert!(matches!(g.update(Point::new(330.0, 101.0)), Some(GestureOutcome::Reorder(_))));
        assert_eq!(g.update(Point::new(330.0, 105.0)), Some(GestureOutcome::Detach));
    }
}
