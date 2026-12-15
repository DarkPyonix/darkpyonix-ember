//! Dragging a pane of the session multi view onto another pane (FR-L18.2, #1220; mockup
//! `session.js` `stZone`, `stDrop` and the `pointermove` handler).
//!
//! A drag starts with a press on a pane's header and becomes a drag once the pointer has moved
//! `DRAG_SLOP` dp. While it moves, the pane under the pointer is hit tested: its centre swaps the
//! two panes, an edge band (a quarter of the pane, at least `EDGE_MIN` dp) splits that side and
//! puts the dragged pane there. Releasing applies the drop; Escape or a cancelled pointer ends
//! the drag with nothing changed.
//!
//! Everything here is plain data in the grid's own dp space (the node that hears the pointer
//! measures itself with `observe_size_every_dp`), so the screen only feeds it positions and sizes.

/// How far (dp, horizontal plus vertical) a press travels before it is a drag (mockup: 7 px).
pub const DRAG_SLOP: f32 = 7.0;
/// Panes one row holds at most (mockup toast "한 줄에는 4칸까지 둘 수 있습니다").
pub const MAX_PER_ROW: usize = 4;
/// Rows one tab holds at most when a drop adds a row (mockup toast "3줄까지 둘 수 있습니다").
pub const MAX_ROWS: usize = 3;
/// The narrowest edge band, in dp.
pub const EDGE_MIN: f32 = 48.0;
/// The edge band as a share of the pane's width or height.
pub const EDGE_FRACTION: f32 = 0.25;
/// The drop indicator sits this far inside the half or the whole pane it marks (mockup `+4`).
pub const INDICATOR_INSET: f32 = 4.0;

/// A rectangle in the grid's dp space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// Where on the target pane a drop lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropZone {
    Center,
    Left,
    Right,
    Top,
    Bottom,
}

impl DropZone {
    /// The text on the drop indicator (mockup `ZLBL`).
    pub fn label(self) -> &'static str {
        match self {
            DropZone::Center => "바꾸기",
            DropZone::Left => "왼쪽에 나누기",
            DropZone::Right => "오른쪽에 나누기",
            DropZone::Top => "위에 나누기",
            DropZone::Bottom => "아래에 나누기",
        }
    }

    /// What the notice says after the drop.
    pub fn done_text(self) -> &'static str {
        match self {
            DropZone::Center => "두 칸을 바꿨습니다",
            _ => "칸을 나눠 넣었습니다",
        }
    }
}

/// How tall the rows of the grid are.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RowHeight {
    /// The rows share this height equally (the full-height grid).
    Fill(f32),
    /// Every row is this tall (the scrolling grid of more rows).
    Fixed(f32),
}

/// Each pane's rectangle in a grid `width` wide whose rows and panes are `gap` apart. The panes
/// of a row share its width equally and the rows share the height (`RowHeight::Fill`) or each
/// take a fixed height: the same arithmetic as the weighted rows and columns the screen draws.
pub fn grid_rects(rows: &[Vec<String>], width: f32, row_h: RowHeight, gap: f32) -> Vec<(String, Rect)> {
    let rows: Vec<&Vec<String>> = rows.iter().filter(|r| !r.is_empty()).collect();
    let n = rows.len();
    if n == 0 || width <= 0.0 {
        return Vec::new();
    }
    let h = match row_h {
        RowHeight::Fill(total) => ((total - gap * (n as f32 - 1.0)) / n as f32).max(0.0),
        RowHeight::Fixed(h) => h,
    };
    let mut out = Vec::new();
    for (ri, row) in rows.iter().enumerate() {
        let k = row.len() as f32;
        let w = ((width - gap * (k - 1.0)) / k).max(0.0);
        let y = ri as f32 * (h + gap);
        for (ci, id) in row.iter().enumerate() {
            out.push((id.clone(), Rect { x: ci as f32 * (w + gap), y, w, h }));
        }
    }
    out
}

/// The zone of `r` at a point inside it (mockup `stZone`): the nearest edge whose band holds
/// the point, else the centre.
pub fn drop_zone(r: Rect, x: f32, y: f32) -> DropZone {
    let ex = EDGE_MIN.max(r.w * EDGE_FRACTION);
    let ey = EDGE_MIN.max(r.h * EDGE_FRACTION);
    let candidates = [
        (DropZone::Left, (x - r.x) / ex),
        (DropZone::Right, (r.x + r.w - x) / ex),
        (DropZone::Top, (y - r.y) / ey),
        (DropZone::Bottom, (r.y + r.h - y) / ey),
    ];
    let mut best = candidates[0];
    for c in &candidates[1..] {
        if c.1 < best.1 {
            best = *c;
        }
    }
    if best.1 < 1.0 { best.0 } else { DropZone::Center }
}

/// The rectangle the drop indicator covers: the half of the pane a split would give the dragged
/// pane, or the whole pane for a swap, `INDICATOR_INSET` inside it.
pub fn indicator_rect(r: Rect, zone: DropZone) -> Rect {
    let (mut x, mut y, mut w, mut h) = (r.x, r.y, r.w, r.h);
    match zone {
        DropZone::Left => w /= 2.0,
        DropZone::Right => {
            x += w / 2.0;
            w /= 2.0;
        }
        DropZone::Top => h /= 2.0,
        DropZone::Bottom => {
            y += h / 2.0;
            h /= 2.0;
        }
        DropZone::Center => {}
    }
    let i = INDICATOR_INSET;
    Rect { x: x + i, y: y + i, w: (w - 2.0 * i).max(0.0), h: (h - 2.0 * i).max(0.0) }
}

/// The pane and zone under a point, or `None` over the gaps, outside the grid and over the
/// dragged pane itself (dropping a pane on itself does nothing).
pub fn hit(rects: &[(String, Rect)], source: &str, x: f32, y: f32) -> Option<(String, DropZone)> {
    let (id, r) = rects.iter().find(|(_, r)| r.contains(x, y))?;
    if id == source {
        return None;
    }
    Some((id.clone(), drop_zone(*r, x, y)))
}

/// Why a split was refused; the layout stays as it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropRefused {
    RowFull,
    TooManyRows,
}

impl DropRefused {
    pub fn message(self) -> &'static str {
        match self {
            DropRefused::RowFull => "한 줄에는 4칸까지 둘 수 있습니다",
            DropRefused::TooManyRows => "3줄까지 둘 수 있습니다",
        }
    }
}

fn find(rows: &[Vec<String>], id: &str) -> Option<(usize, usize)> {
    rows.iter()
        .enumerate()
        .find_map(|(r, row)| row.iter().position(|x| x == id).map(|c| (r, c)))
}

/// The rows after dropping `source` on `zone` of `target` (mockup `stDrop`). The centre swaps
/// the two panes; a left or right edge takes `source` out of its place and puts it beside
/// `target` in `target`'s row; a top or bottom edge puts it in a new row of its own above or
/// below. A row left empty goes. Dropping on itself, or on a pane that is not in the rows,
/// changes nothing.
pub fn apply_drop(
    rows: &[Vec<String>],
    source: &str,
    target: &str,
    zone: DropZone,
) -> Result<Vec<Vec<String>>, DropRefused> {
    let mut rows: Vec<Vec<String>> = rows.to_vec();
    if source == target || find(&rows, target).is_none() {
        return Ok(rows);
    }
    if zone == DropZone::Center {
        let to = find(&rows, target).expect("checked above");
        if let Some(from) = find(&rows, source) {
            rows[from.0][from.1] = target.to_string();
        }
        rows[to.0][to.1] = source.to_string();
        return Ok(rows);
    }
    if let Some(from) = find(&rows, source) {
        rows[from.0].remove(from.1);
    }
    rows.retain(|r| !r.is_empty());
    let to = find(&rows, target).expect("target is not the source, so it is still there");
    match zone {
        DropZone::Left | DropZone::Right => {
            if rows[to.0].len() >= MAX_PER_ROW {
                return Err(DropRefused::RowFull);
            }
            let at = to.1 + usize::from(zone == DropZone::Right);
            rows[to.0].insert(at, source.to_string());
        }
        DropZone::Top | DropZone::Bottom => {
            if rows.len() >= MAX_ROWS {
                return Err(DropRefused::TooManyRows);
            }
            let at = to.0 + usize::from(zone == DropZone::Bottom);
            rows.insert(at, vec![source.to_string()]);
        }
        DropZone::Center => unreachable!("handled above"),
    }
    Ok(rows)
}

/// One drag in progress, from the press on a pane's header to the release.
#[derive(Debug, Clone, PartialEq)]
pub struct PaneDrag {
    pub source: String,
    start: (f32, f32),
    /// Past `DRAG_SLOP`: the drop indicator shows and a release drops.
    pub active: bool,
    /// The pane and zone under the pointer now.
    pub target: Option<(String, DropZone)>,
}

/// What a release does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneDrop {
    pub source: String,
    pub target: String,
    pub zone: DropZone,
}

impl PaneDrag {
    /// A press on `source`'s header at a point of the grid. Nothing shows yet.
    pub fn press(source: impl Into<String>, x: f32, y: f32) -> PaneDrag {
        PaneDrag { source: source.into(), start: (x, y), active: false, target: None }
    }

    /// The pointer moved to a point of the grid whose panes are `rects`.
    pub fn moved(&mut self, x: f32, y: f32, rects: &[(String, Rect)]) {
        if !self.active {
            if (x - self.start.0).abs() + (y - self.start.1).abs() < DRAG_SLOP {
                return;
            }
            self.active = true;
        }
        self.target = hit(rects, &self.source, x, y);
    }

    /// The drop indicator: the rectangle to mark and its zone, while the drag is over a pane.
    pub fn indicator(&self, rects: &[(String, Rect)]) -> Option<(Rect, DropZone)> {
        if !self.active {
            return None;
        }
        let (id, zone) = self.target.as_ref()?;
        let (_, r) = rects.iter().find(|(x, _)| x == id)?;
        Some((indicator_rect(*r, *zone), *zone))
    }

    /// The button came up: the drop to apply, if the drag was over a pane.
    pub fn release(self) -> Option<PaneDrop> {
        if !self.active {
            return None;
        }
        let (target, zone) = self.target?;
        Some(PaneDrop { source: self.source, target, zone })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(v: &[&[&str]]) -> Vec<Vec<String>> {
        v.iter().map(|r| r.iter().map(|s| s.to_string()).collect()).collect()
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn fr_l18_2_grid_rects_split_rows_and_columns_with_the_gap() {
        let r = grid_rects(&rows(&[&["a", "b"], &["c"]]), 808.0, RowHeight::Fill(608.0), 8.0);
        assert_eq!(
            r,
            vec![
                ("a".to_string(), rect(0.0, 0.0, 400.0, 300.0)),
                ("b".to_string(), rect(408.0, 0.0, 400.0, 300.0)),
                ("c".to_string(), rect(0.0, 308.0, 808.0, 300.0)),
            ]
        );
        let fixed = grid_rects(&rows(&[&["a"], &["b"]]), 400.0, RowHeight::Fixed(520.0), 8.0);
        assert_eq!(fixed[1].1, rect(0.0, 528.0, 400.0, 520.0));
        assert!(grid_rects(&[], 400.0, RowHeight::Fill(400.0), 8.0).is_empty());
        assert!(grid_rects(&rows(&[&["a"]]), 0.0, RowHeight::Fill(400.0), 8.0).is_empty(), "not measured yet");
    }

    #[test]
    fn fr_l18_2_zone_is_the_nearest_edge_band_else_the_centre() {
        let r = rect(0.0, 0.0, 400.0, 300.0);
        // Bands: 100 wide (a quarter of 400), 75 high (a quarter of 300).
        assert_eq!(drop_zone(r, 200.0, 150.0), DropZone::Center);
        assert_eq!(drop_zone(r, 20.0, 150.0), DropZone::Left);
        assert_eq!(drop_zone(r, 390.0, 150.0), DropZone::Right);
        assert_eq!(drop_zone(r, 200.0, 10.0), DropZone::Top);
        assert_eq!(drop_zone(r, 200.0, 290.0), DropZone::Bottom);
        assert_eq!(drop_zone(r, 101.0, 150.0), DropZone::Center, "just past the band");
        // A corner goes to the edge the point is relatively nearer.
        assert_eq!(drop_zone(r, 10.0, 60.0), DropZone::Left);
        assert_eq!(drop_zone(r, 90.0, 5.0), DropZone::Top);
    }

    #[test]
    fn fr_l18_2_a_small_pane_keeps_a_48_dp_band() {
        let r = rect(0.0, 0.0, 120.0, 120.0);
        assert_eq!(drop_zone(r, 47.0, 60.0), DropZone::Left);
        assert_eq!(drop_zone(r, 60.0, 60.0), DropZone::Center);
    }

    #[test]
    fn fr_l18_2_indicator_marks_the_half_a_split_gives() {
        let r = rect(100.0, 0.0, 400.0, 300.0);
        assert_eq!(indicator_rect(r, DropZone::Center), rect(104.0, 4.0, 392.0, 292.0));
        assert_eq!(indicator_rect(r, DropZone::Left), rect(104.0, 4.0, 192.0, 292.0));
        assert_eq!(indicator_rect(r, DropZone::Right), rect(304.0, 4.0, 192.0, 292.0));
        assert_eq!(indicator_rect(r, DropZone::Top), rect(104.0, 4.0, 392.0, 142.0));
        assert_eq!(indicator_rect(r, DropZone::Bottom), rect(104.0, 154.0, 392.0, 142.0));
    }

    #[test]
    fn fr_l18_2_hit_skips_the_source_and_the_gaps() {
        let r = grid_rects(&rows(&[&["a", "b"]]), 808.0, RowHeight::Fill(300.0), 8.0);
        assert_eq!(hit(&r, "a", 600.0, 150.0), Some(("b".to_string(), DropZone::Center)));
        assert_eq!(hit(&r, "a", 200.0, 150.0), None, "over itself");
        assert_eq!(hit(&r, "a", 404.0, 150.0), None, "in the gap");
        assert_eq!(hit(&r, "a", 900.0, 150.0), None, "outside the grid");
    }

    #[test]
    fn fr_l18_2_centre_swaps_two_panes() {
        let before = rows(&[&["a", "b"], &["c"]]);
        assert_eq!(apply_drop(&before, "a", "c", DropZone::Center), Ok(rows(&[&["c", "b"], &["a"]])));
    }

    #[test]
    fn fr_l18_2_side_edges_split_the_target_row() {
        let before = rows(&[&["a", "b"], &["c"]]);
        assert_eq!(apply_drop(&before, "c", "a", DropZone::Left), Ok(rows(&[&["c", "a", "b"]])));
        assert_eq!(apply_drop(&before, "c", "a", DropZone::Right), Ok(rows(&[&["a", "c", "b"]])));
        // Within one row the pane moves beside the target.
        assert_eq!(apply_drop(&before, "a", "b", DropZone::Right), Ok(rows(&[&["b", "a"], &["c"]])));
    }

    #[test]
    fn fr_l18_2_top_and_bottom_edges_add_a_row() {
        let before = rows(&[&["a", "b"]]);
        assert_eq!(apply_drop(&before, "b", "a", DropZone::Top), Ok(rows(&[&["b"], &["a"]])));
        assert_eq!(apply_drop(&before, "b", "a", DropZone::Bottom), Ok(rows(&[&["a"], &["b"]])));
    }

    #[test]
    fn fr_l18_2_full_rows_and_too_many_rows_are_refused() {
        let full = rows(&[&["a", "b", "c", "d"], &["e"]]);
        assert_eq!(apply_drop(&full, "e", "a", DropZone::Left), Err(DropRefused::RowFull));
        // Moving within the full row is allowed: it gives up its own place first.
        assert_eq!(
            apply_drop(&full, "d", "a", DropZone::Left),
            Ok(rows(&[&["d", "a", "b", "c"], &["e"]]))
        );
        let three = rows(&[&["a", "b"], &["c"], &["d"]]);
        assert_eq!(apply_drop(&three, "b", "c", DropZone::Bottom), Err(DropRefused::TooManyRows));
        // The source's row emptying makes room.
        assert_eq!(apply_drop(&three, "d", "c", DropZone::Top), Ok(rows(&[&["a", "b"], &["d"], &["c"]])));
        assert_eq!(DropRefused::RowFull.message(), "한 줄에는 4칸까지 둘 수 있습니다");
        assert_eq!(DropRefused::TooManyRows.message(), "3줄까지 둘 수 있습니다");
    }

    #[test]
    fn fr_l18_2_dropping_on_itself_or_a_stranger_changes_nothing() {
        let before = rows(&[&["a", "b"]]);
        assert_eq!(apply_drop(&before, "a", "a", DropZone::Left), Ok(before.clone()));
        assert_eq!(apply_drop(&before, "a", "zz", DropZone::Center), Ok(before.clone()));
    }

    #[test]
    fn fr_l18_2_drag_starts_past_the_slop_and_drops_on_release() {
        let r = grid_rects(&rows(&[&["a", "b"]]), 808.0, RowHeight::Fill(300.0), 8.0);
        let mut d = PaneDrag::press("a", 100.0, 20.0);
        d.moved(103.0, 23.0, &r);
        assert!(!d.active, "6 dp is still a press");
        assert_eq!(d.indicator(&r), None);
        d.moved(600.0, 150.0, &r);
        assert!(d.active);
        assert_eq!(d.indicator(&r), Some((rect(412.0, 4.0, 392.0, 292.0), DropZone::Center)));
        d.moved(420.0, 150.0, &r);
        assert_eq!(d.target, Some(("b".to_string(), DropZone::Left)));
        assert_eq!(
            d.clone().release(),
            Some(PaneDrop { source: "a".into(), target: "b".into(), zone: DropZone::Left })
        );
        // Back over itself: the indicator goes and a release drops nothing.
        d.moved(100.0, 150.0, &r);
        assert_eq!(d.indicator(&r), None);
        assert_eq!(d.release(), None);
    }

    #[test]
    fn fr_l18_2_a_press_that_never_moved_drops_nothing() {
        let d = PaneDrag::press("a", 0.0, 0.0);
        assert_eq!(d.release(), None);
    }

    #[test]
    fn fr_l18_2_labels_follow_the_mockup() {
        assert_eq!(DropZone::Center.label(), "바꾸기");
        assert_eq!(DropZone::Left.label(), "왼쪽에 나누기");
        assert_eq!(DropZone::Bottom.label(), "아래에 나누기");
        assert_eq!(DropZone::Center.done_text(), "두 칸을 바꿨습니다");
        assert_eq!(DropZone::Top.done_text(), "칸을 나눠 넣었습니다");
    }
}
