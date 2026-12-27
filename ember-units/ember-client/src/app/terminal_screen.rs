//! The screen model behind a workbench terminal.
//!
//! Every byte of terminal output is fed to an `alacritty_terminal` emulator, which keeps the
//! visible grid that [`Screen::text`] and [`Screen::cursor`] read. Lines that scroll off the top
//! are harvested out of the emulator's own history and kept as SGR-encoded text (about the size
//! of the text itself) instead of as cell grids, in a ring bounded by [`SCROLLBACK_LINES`] and
//! [`SCROLLBACK_BYTES`].

use std::collections::VecDeque;
use std::io::Write as _;
use std::time::Instant;

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::{Dimensions, GridCell, Row};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape as EmulatorShape, CursorStyle as EmulatorStyle, NamedColor, Processor, StdSyncHandler};

pub const SCROLLBACK_LINES: usize = 10_000;
/// Byte cap on the encoded scrollback, so a session printing very long coloured lines stays
/// bounded. Typical output (≤ 150 bytes per line with colour) keeps all 10,000 lines within it.
pub const SCROLLBACK_BYTES: usize = 3 * 1024 * 1024;
/// History the emulator itself may hold between two harvests (one PTY read); only the newest
/// lines matter if a single read scrolls more than this.
const HARVEST_LIMIT: usize = SCROLLBACK_LINES;
/// A logical line longer than this (e.g. a progress bar without newlines) is cut.
const MAX_LINE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// A shape of the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Bar,
}

/// What a program asked for the cursor (DECSCUSR). What it left out follows the user's settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CursorStyle {
    pub shape: Option<CursorShape>,
    pub blinking: Option<bool>,
}

pub struct Screen {
    term: Term<VoidListener>,
    parser: Processor<StdSyncHandler>,
    /// Complete logical lines that scrolled off the top, SGR-encoded, oldest first.
    scrollback: VecDeque<Box<[u8]>>,
    scrollback_bytes: usize,
    /// The start of a logical line whose rows wrapped and whose remainder is still on screen.
    partial: Vec<u8>,
}

impl Screen {
    pub fn new(cols: u16, rows: u16) -> Self {
        let size = Size { cols: cols.max(2) as usize, rows: rows.max(1) as usize };
        // The emulator does not say whether a program chose the cursor's style or it is the default.
        // No program can ask for a hollow block, so as the default it means nobody chose one.
        let unset = EmulatorStyle { shape: EmulatorShape::HollowBlock, blinking: false };
        let config = Config { scrolling_history: HARVEST_LIMIT, default_cursor_style: unset, ..Config::default() };
        let term = Term::new(config, &size, VoidListener);
        Self { term, parser: Processor::new(), scrollback: VecDeque::new(), scrollback_bytes: 0, partial: Vec::new() }
    }

    /// Feed PTY output.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
        // A synchronized update (DECSET 2026) buffers inside the parser until it ends or times
        // out; nothing else drives the timeout here, so end it once it has expired.
        if self.parser.sync_timeout().sync_timeout().is_some_and(|t| t <= Instant::now()) {
            self.parser.stop_sync(&mut self.term);
        }
        self.harvest();
    }

    pub fn size(&self) -> (u16, u16) {
        (self.term.columns() as u16, self.term.screen_lines() as u16)
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let size = Size { cols: cols.max(2) as usize, rows: rows.max(1) as usize };
        self.term.resize(size);
        // Shrinking the screen pushes rows into history.
        self.harvest();
    }

    /// Move the emulator's history into the encoded scrollback ring.
    fn harvest(&mut self) {
        let hist = self.term.grid().history_size();
        if hist == 0 {
            return;
        }
        let cols = self.term.columns();
        for i in (1..=hist).rev() {
            let wrapped;
            {
                let row = &self.term.grid()[Line(-(i as i32))];
                wrapped = row_wraps(row, cols);
                encode_row(row, cols, wrapped, &mut self.partial);
            }
            if !wrapped || self.partial.len() > MAX_LINE_BYTES {
                let line = std::mem::take(&mut self.partial);
                self.push_line(line);
            }
        }
        self.term.grid_mut().clear_history();
    }

    fn push_line(&mut self, line: Vec<u8>) {
        self.scrollback_bytes += line.len();
        self.scrollback.push_back(line.into_boxed_slice());
        while self.scrollback.len() > SCROLLBACK_LINES || self.scrollback_bytes > SCROLLBACK_BYTES {
            match self.scrollback.pop_front() {
                Some(old) => self.scrollback_bytes -= old.len(),
                None => break,
            }
        }
    }

    /// The visible screen as plain text (trailing blanks trimmed), for listings and agents.
    pub fn text(&self) -> String {
        let grid = self.term.grid();
        let cols = grid.columns();
        let mut out = String::new();
        for r in 0..grid.screen_lines() {
            let row = &grid[Line(r as i32)];
            let mut line = String::new();
            for c in 0..cols {
                let cell = &row[Column(c)];
                if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    continue;
                }
                line.push(if cell.c == '\t' { ' ' } else { cell.c });
                if let Some(zw) = cell.zerowidth() {
                    line.extend(zw.iter());
                }
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
        out
    }

    /// Cursor position (row, column), 0-based.
    pub fn cursor(&self) -> (usize, usize) {
        let p = self.term.grid().cursor.point;
        (p.line.0.max(0) as usize, p.column.0)
    }

    /// What the program asked for the cursor, or `None` while it hides it (`ESC[?25l`).
    pub fn cursor_style(&self) -> Option<CursorStyle> {
        if !self.term.mode().contains(TermMode::SHOW_CURSOR) {
            return None;
        }
        let asked = self.term.cursor_style();
        let shape = match asked.shape {
            EmulatorShape::Block => CursorShape::Block,
            EmulatorShape::Underline => CursorShape::Underline,
            EmulatorShape::Beam => CursorShape::Bar,
            EmulatorShape::Hidden => return None,
            // Only the blinking can have been asked for (`ESC[?12h`).
            EmulatorShape::HollowBlock => return Some(CursorStyle { shape: None, blinking: asked.blinking.then_some(true) }),
        };
        Some(CursorStyle { shape: Some(shape), blinking: Some(asked.blinking) })
    }

    /// True while the program asked for bracketed paste (DECSET 2004, `ESC[?2004h`).
    pub fn bracketed_paste(&self) -> bool {
        self.term.mode().contains(TermMode::BRACKETED_PASTE)
    }
}

fn row_wraps(row: &Row<Cell>, cols: usize) -> bool {
    cols > 0 && row[Column(cols - 1)].flags.contains(Flags::WRAPLINE)
}

/// One row's cells as text with SGR changes. Trailing blank cells are dropped unless the row
/// soft-wraps (then every column is written so the client wraps at the same place).
fn encode_row(row: &Row<Cell>, cols: usize, keep_trailing: bool, out: &mut Vec<u8>) {
    let mut end = cols;
    if !keep_trailing {
        while end > 0 && row[Column(end - 1)].is_empty() {
            end -= 1;
        }
    }
    let mut pen = Pen::default();
    for c in 0..end {
        let cell = &row[Column(c)];
        if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        let want = Pen::of(cell);
        if want != pen {
            want.write_sgr(out);
            pen = want;
        }
        push_char(out, if cell.c == '\t' { ' ' } else { cell.c });
        if let Some(zw) = cell.zerowidth() {
            for ch in zw {
                push_char(out, *ch);
            }
        }
    }
    if pen != Pen::default() {
        out.extend_from_slice(b"\x1b[0m");
    }
}

fn push_char(out: &mut Vec<u8>, c: char) {
    let mut buf = [0u8; 4];
    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
}

const STYLE_FLAGS: Flags = Flags::BOLD
    .union(Flags::DIM)
    .union(Flags::ITALIC)
    .union(Flags::ALL_UNDERLINES)
    .union(Flags::INVERSE)
    .union(Flags::HIDDEN)
    .union(Flags::STRIKEOUT);

/// The graphic rendition of a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pen {
    fg: Color,
    bg: Color,
    flags: Flags,
}

impl Default for Pen {
    fn default() -> Self {
        Pen { fg: Color::Named(NamedColor::Foreground), bg: Color::Named(NamedColor::Background), flags: Flags::empty() }
    }
}

impl Pen {
    fn of(cell: &Cell) -> Self {
        Pen { fg: cell.fg, bg: cell.bg, flags: cell.flags & STYLE_FLAGS }
    }

    /// `CSI 0 ; … m`: always from a reset, so the result does not depend on the previous pen.
    fn write_sgr(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(b"\x1b[0");
        let f = self.flags;
        for (flag, code) in [
            (Flags::BOLD, "1"),
            (Flags::DIM, "2"),
            (Flags::ITALIC, "3"),
            (Flags::INVERSE, "7"),
            (Flags::HIDDEN, "8"),
            (Flags::STRIKEOUT, "9"),
        ] {
            if f.contains(flag) {
                out.push(b';');
                out.extend_from_slice(code.as_bytes());
            }
        }
        if f.contains(Flags::DOUBLE_UNDERLINE) {
            out.extend_from_slice(b";21");
        } else if f.contains(Flags::UNDERCURL) {
            out.extend_from_slice(b";4:3");
        } else if f.contains(Flags::DOTTED_UNDERLINE) {
            out.extend_from_slice(b";4:4");
        } else if f.contains(Flags::DASHED_UNDERLINE) {
            out.extend_from_slice(b";4:5");
        } else if f.contains(Flags::UNDERLINE) {
            out.extend_from_slice(b";4");
        }
        write_color(out, self.fg, true);
        write_color(out, self.bg, false);
        out.push(b'm');
    }
}

fn write_color(out: &mut Vec<u8>, color: Color, fg: bool) {
    match color {
        Color::Named(n) => {
            let idx = n as usize;
            let base = match idx {
                0..=7 => Some((if fg { 30 } else { 40 }) + idx),
                8..=15 => Some((if fg { 90 } else { 100 }) + idx - 8),
                _ => {
                    let dim0 = NamedColor::DimBlack as usize;
                    let dim7 = NamedColor::DimWhite as usize;
                    (dim0..=dim7).contains(&idx).then(|| (if fg { 30 } else { 40 }) + idx - dim0)
                }
            };
            // Foreground/Background/Cursor and friends are the defaults: nothing to write.
            if let Some(code) = base {
                let _ = write!(out, ";{code}");
            }
        }
        Color::Indexed(i) => {
            let _ = write!(out, ";{};5;{i}", if fg { 38 } else { 48 });
        }
        Color::Spec(rgb) => {
            let _ = write!(out, ";{};2;{};{};{}", if fg { 38 } else { 48 }, rgb.r, rgb.g, rgb.b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_screen_and_cursor() {
        let mut a = Screen::new(40, 6);
        a.feed(b"$ echo hi\r\nhi\r\n$ partial");
        assert_eq!(a.cursor(), (2, 9));
        assert!(a.text().starts_with("$ echo hi\nhi\n$ partial\n"));
    }

    #[test]
    fn fr_l31_21_the_cursor_is_hidden_and_shaped_as_the_program_asks() {
        let mut a = Screen::new(20, 5);
        let unset = Some(CursorStyle::default());
        let asked = |shape, blinking| Some(CursorStyle { shape: Some(shape), blinking: Some(blinking) });
        assert_eq!(a.cursor_style(), unset);
        for (bytes, style) in [
            (&b"\x1b[?25l"[..], None),
            (b"\x1b[?25h", unset),
            (b"\x1b[4 q", asked(CursorShape::Underline, false)),
            (b"\x1b[3 q", asked(CursorShape::Underline, true)),
            (b"\x1b[6 q", asked(CursorShape::Bar, false)),
            (b"\x1b[5 q", asked(CursorShape::Bar, true)),
            (b"\x1b[2 q", asked(CursorShape::Block, false)),
            (b"\x1b[1 q", asked(CursorShape::Block, true)),
            (b"\x1b[0 q", unset),
            (b"\x1b[?12h", Some(CursorStyle { shape: None, blinking: Some(true) })),
        ] {
            a.feed(bytes);
            assert_eq!(a.cursor_style(), style, "{bytes:?}");
        }
    }

    #[test]
    fn bracketed_paste_follows_the_program() {
        let mut a = Screen::new(20, 5);
        assert!(!a.bracketed_paste());
        a.feed(b"\x1b[?2004h");
        assert!(a.bracketed_paste());
        a.feed(b"\x1b[?2004l");
        assert!(!a.bracketed_paste());
    }

    #[test]
    fn shrinking_the_screen_moves_rows_into_scrollback() {
        let mut a = Screen::new(20, 6);
        a.feed(b"1\r\n2\r\n3\r\n4\r\n5\r\n6");
        a.resize(20, 3);
        assert_eq!(a.size(), (20, 3));
        assert_eq!(a.scrollback.len(), 3);
        assert!(a.text().starts_with("4\n5\n6\n"));
    }
}
