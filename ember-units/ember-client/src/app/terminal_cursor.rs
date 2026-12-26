//! Where the editor's terminal panel draws the cursor and the text being composed (FR-L31.21).
//!
//! The screen counts in cells and the panel draws a row as text, so the row that has the cursor is
//! cut at the cursor's cell: the text before it, the cell itself, and the text after it. Drawing the
//! pieces side by side keeps the cursor at the text it belongs to also where a character of a
//! fallback font (Korean) is not exactly two cells wide.
//!
//! Pure, so it is tested without a window.

use unicode_width::UnicodeWidthChar;

use crate::app::terminal_stream::{CursorShape, TerminalState};

/// The cursor's row in pieces, left to right.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CursorRow {
    /// The text before the cursor, without the blanks at its end.
    pub before: String,
    /// The blank cells between `before` and the cursor. They are a width and not text: a text's
    /// measured width leaves out the spaces it ends with.
    pub gap: usize,
    /// The character under the cursor (empty on a blank cell), or the text being composed.
    pub at: String,
    /// The cells `at` covers, at least one.
    pub cells: usize,
    /// The text after them.
    pub after: String,
}

/// Cuts `line` at the cell `column`. Composed text takes the place of the character under the
/// cursor and covers the cells after it, as xterm.js lays its composition view over them.
pub fn cursor_row(line: &str, column: usize, composed: &str) -> CursorRow {
    let width = |c: char| c.width().unwrap_or(0);
    let mut row = CursorRow { at: composed.to_owned(), cells: composed.chars().map(width).sum(), ..Default::default() };
    let mut under = 0;
    let mut cell = 0;
    for c in line.chars() {
        let start = cell;
        cell += width(c);
        // A combining mark has no cell of its own: it goes with the character before it.
        let start = if width(c) == 0 { start.saturating_sub(1) } else { start };
        if start < column {
            row.before.push(c);
        } else if composed.is_empty() && (start == column || start < column + under) {
            under = under.max(width(c));
            row.at.push(c);
        } else if composed.is_empty() || start >= column + row.cells {
            row.after.push(c);
        } else {
            // Covered. The half of a wide character that is not stays blank.
            row.after.extend(std::iter::repeat_n(' ', cell.saturating_sub(column + row.cells)));
        }
    }
    let text = row.before.trim_end_matches(' ').len();
    row.gap = row.before.len() - text + column.saturating_sub(cell);
    row.before.truncate(text);
    if row.at == " " {
        row.at.clear();
    }
    row.cells = row.cells.max(under).max(1);
    row
}

/// A state of the panel for a capture (`EMBER_EDITOR_TERMINAL`, FR-L37): a sample screen with no
/// terminal behind it.
pub struct Sample {
    pub state: TerminalState,
    pub focused: bool,
    pub composed: &'static str,
    /// The text whose multi-line question is up.
    pub question: Option<&'static str>,
}

/// The sample of `EMBER_EDITOR_TERMINAL=cursor|unfocused|composing|paste`.
pub fn sample(value: Option<&str>) -> Option<Sample> {
    let (focused, composed, question) = match value?.trim() {
        "cursor" => (true, "", None),
        "unfocused" => (false, "", None),
        "composing" => (true, "글", None),
        "paste" => (false, "", Some("cargo build\ncargo test")),
        _ => return None,
    };
    let lines = ["$ cargo test -p ember-client", "test result: ok. 12 passed; 0 failed", "$ echo 한"].map(str::to_owned);
    let state = TerminalState { cursor: (2, 9), cursor_shape: Some(CursorShape::Block), lines: lines.to_vec(), ..Default::default() };
    Some(Sample { state, focused, composed, question })
}

/// The sample this start asks for; `None` in every build that is not for captures.
pub fn capture_sample() -> Option<Sample> {
    sample(crate::app::capture::env("EMBER_EDITOR_TERMINAL").as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(before: &str, gap: usize, at: &str, cells: usize, after: &str) -> CursorRow {
        CursorRow { before: before.into(), gap, at: at.into(), cells, after: after.into() }
    }

    #[test]
    fn fr_l31_21_a_row_is_cut_at_the_cursor() {
        assert_eq!(cursor_row("abc", 1, ""), row("a", 0, "b", 1, "c"));
        assert_eq!(cursor_row("abc", 0, ""), row("", 0, "a", 1, "bc"));
        assert_eq!(cursor_row("a b", 1, ""), row("a", 0, "", 1, "b"));
        assert_eq!(cursor_row("", 0, ""), row("", 0, "", 1, ""));
    }

    #[test]
    fn fr_l31_21_blanks_before_the_cursor_are_cells() {
        // The screen's lines come without the blanks at their end: `$ ` arrives as `$`.
        assert_eq!(cursor_row("$", 2, ""), row("$", 1, "", 1, ""));
        assert_eq!(cursor_row("$ x", 2, ""), row("$", 1, "x", 1, ""));
        assert_eq!(cursor_row("", 3, ""), row("", 3, "", 1, ""));
    }

    #[test]
    fn fr_l31_21_a_wide_character_is_two_cells() {
        assert_eq!(cursor_row("한글!", 2, ""), row("한", 0, "글", 2, "!"));
        assert_eq!(cursor_row("한글", 4, ""), row("한글", 0, "", 1, ""));
        // A mark that combines stays with its character.
        assert_eq!(cursor_row("e\u{301}x", 0, ""), row("", 0, "e\u{301}", 1, "x"));
        assert_eq!(cursor_row("e\u{301}x", 1, ""), row("e\u{301}", 0, "x", 1, ""));
    }

    #[test]
    fn fr_l31_21_composed_text_covers_the_cells_at_the_cursor() {
        assert_eq!(cursor_row("$", 2, "하"), row("$", 1, "하", 2, ""));
        assert_eq!(cursor_row("abcd", 1, "하"), row("a", 0, "하", 2, "d"));
        // Half of 글 is covered; its other half stays blank, so what follows keeps its place.
        assert_eq!(cursor_row("a글c", 1, "x"), row("a", 0, "x", 1, " c"));
    }

    #[test]
    fn fr_l37_the_terminal_captures_are_the_named_states() {
        for value in ["cursor", "unfocused", "composing", "paste"] {
            assert!(sample(Some(value)).is_some(), "{value}");
        }
        assert!(sample(Some("other")).is_none() && sample(None).is_none());
    }
}
