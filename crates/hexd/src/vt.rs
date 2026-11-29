//! A terminal emulator per session (alacritty_terminal), so hexd knows what
//! is actually on screen instead of keeping raw output bytes.
//!
//! Attaching gets a snapshot: the scrollback and screen redrawn as plain
//! text with colours, then the cursor, cursor style and the modes the program
//! turned on (bracketed paste, mouse reporting, application keys, ...). A
//! fresh terminal fed the snapshot ends up in the same state, at the current
//! size, however much the program redrew before.
//!
//! The same grid gives searchable text (`lines`).
//!
//! While a program is on the alternate screen, only that screen is in the
//! snapshot: alacritty keeps the normal screen private until it switches back.

use alacritty_terminal::{
    Term,
    event::VoidListener,
    grid::{Dimensions, Grid},
    index::{Column, Line},
    term::{
        Config, TermMode,
        cell::{Cell, Flags},
    },
    vte::ansi::{Color, CursorShape, NamedColor, Processor},
};
use std::fmt::Write;

/// Lines of scrollback kept per session.
pub const HISTORY_LINES: usize = 10_000;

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

pub struct Screen {
    term: Term<VoidListener>,
    parser: Processor,
}

/// One line of text, for search. `wrapped` lines continue on the next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextLine {
    pub text: String,
    pub wrapped: bool,
}

impl Screen {
    pub fn bracketed_paste(&self) -> bool {
        self.term.mode().contains(TermMode::BRACKETED_PASTE)
    }

    pub fn new(cols: u16, rows: u16) -> Self {
        let config = Config {
            scrolling_history: HISTORY_LINES,
            ..Config::default()
        };
        let size = Size {
            cols: usize::from(cols.max(2)),
            rows: usize::from(rows.max(1)),
        };
        Self {
            term: Term::new(config, &size, VoidListener),
            parser: Processor::new(),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.term.resize(Size {
            cols: usize::from(cols.max(2)),
            rows: usize::from(rows.max(1)),
        });
    }

    /// Bytes that redraw this terminal's state on a freshly reset terminal.
    pub fn snapshot(&self) -> Vec<u8> {
        let mode = *self.term.mode();
        let grid = self.term.grid();
        let mut out = String::new();
        if mode.contains(TermMode::ALT_SCREEN) {
            out.push_str("\x1b[?1049h");
        }

        let mut pen = Pen::default();
        let top = -(grid.history_size() as i32);
        let bottom = grid.screen_lines() as i32 - 1;
        for line in top..=bottom {
            let wrapped = write_row(&mut out, grid, Line(line), &mut pen);
            if line < bottom && !wrapped {
                pen.reset(&mut out);
                out.push_str("\r\n");
            }
        }
        pen.reset(&mut out);

        // Cursor: position, then the pen the program left set.
        let cursor = grid.cursor.point;
        let _ = write!(out, "\x1b[{};{}H", cursor.line.0 + 1, cursor.column.0 + 1);
        let template = &grid.cursor.template;
        out.push_str(&sgr(template.fg, template.bg, template.flags));

        let style = self.term.cursor_style();
        let shape = match style.shape {
            CursorShape::Underline => 4,
            CursorShape::Beam => 6,
            _ => 2,
        } - u8::from(style.blinking);
        let _ = write!(out, "\x1b[{shape} q");

        out.push_str(&modes(mode));
        out.into_bytes()
    }

    /// Every line of scrollback and screen as plain text, oldest first.
    pub fn lines(&self) -> Vec<TextLine> {
        let grid = self.term.grid();
        let top = -(grid.history_size() as i32);
        let bottom = grid.screen_lines() as i32 - 1;
        (top..=bottom).map(|line| self.row(line)).collect()
    }

    fn row(&self, line: i32) -> TextLine {
        let grid = self.term.grid();
        let row = &grid[Line(line)];
        let mut text = String::new();
        for col in 0..grid.columns() {
            let cell = &row[Column(col)];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            text.push(cell.c);
            text.extend(cell.zerowidth().into_iter().flatten());
        }
        let wrapped = row[Column(grid.columns() - 1)]
            .flags
            .contains(Flags::WRAPLINE);
        if !wrapped {
            text.truncate(text.trim_end().len());
        }
        TextLine { text, wrapped }
    }
}

impl Screen {
    /// The last `n` rows with text on the screen (not scrollback), ending at
    /// the lowest one that isn't blank, as logical lines.
    pub fn bottom(&self, n: usize) -> Vec<String> {
        let screen = self.term.grid().screen_lines() as i32;
        let oldest = -(self.term.grid().history_size() as i32);
        let rows = (0..screen)
            .rev()
            .find(|&l| !self.row(l).text.trim().is_empty())
            .map_or(0, |l| l + 1);
        let mut top = (rows - n as i32).max(0);
        // Start at the beginning of a line that wraps into the first row.
        while top > oldest && self.row(top - 1).wrapped {
            top -= 1;
        }
        let mut out = logical((top..rows).map(|line| self.row(line)).collect());
        while out.last().is_some_and(|l| l.trim().is_empty()) {
            out.pop();
        }
        out
    }
}

/// Lines as they were written: rows that wrap are joined to the next.
pub fn logical(lines: Vec<TextLine>) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for line in lines {
        current.push_str(&line.text);
        if !line.wrapped {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Case-insensitive matches of `query` in `lines`, newest first: (lines ago,
/// text cut to about `width` characters around the match, match position).
pub fn find(lines: &[String], query: &str, limit: usize, width: usize) -> Vec<(u32, String, u32)> {
    let needle: Vec<char> = query.to_lowercase().chars().collect();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for (ago, line) in lines.iter().rev().enumerate() {
        if hits.len() >= limit {
            break;
        }
        let hay: Vec<char> = line.chars().collect();
        let lower: Vec<char> = line.to_lowercase().chars().collect();
        // Lowercasing can change length for a few scripts; skip those lines.
        if lower.len() != hay.len() || lower.len() < needle.len() {
            continue;
        }
        let Some(at) = lower
            .windows(needle.len())
            .position(|w| w == needle.as_slice())
        else {
            continue;
        };
        let start = at.saturating_sub(width / 3);
        let end = (start + width).min(hay.len());
        let text: String = hay[start..end].iter().collect();
        hits.push((ago as u32, text.trim_end().to_owned(), (at - start) as u32));
    }
    hits
}

/// Write one row; returns whether it wraps onto the next.
fn write_row(out: &mut String, grid: &Grid<Cell>, line: Line, pen: &mut Pen) -> bool {
    let row = &grid[line];
    let cols = grid.columns();
    let wrapped = row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
    // Blank cells at the end of an unwrapped row needn't be drawn.
    let end = if wrapped {
        cols
    } else {
        (0..cols)
            .rev()
            .find(|&c| !is_blank(&row[Column(c)]))
            .map_or(0, |c| c + 1)
    };
    for col in 0..end {
        let cell = &row[Column(col)];
        if cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        pen.set(out, cell);
        out.push(cell.c);
        out.extend(cell.zerowidth().into_iter().flatten());
    }
    wrapped
}

fn is_blank(cell: &Cell) -> bool {
    cell.c == ' '
        && cell.bg == Color::Named(NamedColor::Background)
        && !cell
            .flags
            .intersects(Flags::INVERSE | Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
        && cell.hyperlink().is_none()
}

/// The attributes last written, so we only emit changes.
#[derive(Default)]
struct Pen {
    style: Option<(Color, Color, Flags)>,
    link: Option<(String, String)>,
}

/// Flags that change how text looks (not layout bookkeeping like WRAPLINE).
const LOOK: Flags = Flags::BOLD
    .union(Flags::DIM)
    .union(Flags::ITALIC)
    .union(Flags::ALL_UNDERLINES)
    .union(Flags::INVERSE)
    .union(Flags::HIDDEN)
    .union(Flags::STRIKEOUT);

impl Pen {
    fn set(&mut self, out: &mut String, cell: &Cell) {
        let style = (cell.fg, cell.bg, cell.flags & LOOK);
        if self.style != Some(style) {
            out.push_str(&sgr(style.0, style.1, style.2));
            self.style = Some(style);
        }
        let link = cell
            .hyperlink()
            .map(|h| (h.id().to_owned(), h.uri().to_owned()));
        if self.link != link {
            match &link {
                Some((id, uri)) => {
                    let _ = write!(out, "\x1b]8;id={id};{uri}\x1b\\");
                }
                None => out.push_str("\x1b]8;;\x1b\\"),
            }
            self.link = link;
        }
    }

    fn reset(&mut self, out: &mut String) {
        if self.link.take().is_some() {
            out.push_str("\x1b]8;;\x1b\\");
        }
        if self.style.take().is_some() {
            out.push_str("\x1b[0m");
        }
    }
}

/// SGR for a cell's colours and attributes, starting from a reset.
fn sgr(fg: Color, bg: Color, flags: Flags) -> String {
    let mut codes = vec!["0".to_owned()];
    for (flag, code) in [
        (Flags::BOLD, "1"),
        (Flags::DIM, "2"),
        (Flags::ITALIC, "3"),
        (Flags::INVERSE, "7"),
        (Flags::HIDDEN, "8"),
        (Flags::STRIKEOUT, "9"),
    ] {
        if flags.contains(flag) {
            codes.push(code.into());
        }
    }
    if flags.contains(Flags::DOUBLE_UNDERLINE) {
        codes.push("4:2".into());
    } else if flags.contains(Flags::UNDERCURL) {
        codes.push("4:3".into());
    } else if flags.contains(Flags::DOTTED_UNDERLINE) {
        codes.push("4:4".into());
    } else if flags.contains(Flags::DASHED_UNDERLINE) {
        codes.push("4:5".into());
    } else if flags.contains(Flags::UNDERLINE) {
        codes.push("4".into());
    }
    codes.extend(color(fg, 30));
    codes.extend(color(bg, 40));
    format!("\x1b[{}m", codes.join(";"))
}

/// The SGR code for a colour; `base` is 30 for foreground, 40 for background.
fn color(c: Color, base: u8) -> Option<String> {
    Some(match c {
        Color::Spec(rgb) => format!("{};2;{};{};{}", base + 8, rgb.r, rgb.g, rgb.b),
        Color::Indexed(i) => format!("{};5;{i}", base + 8),
        Color::Named(named) => {
            let n = named as usize;
            match n {
                0..=7 => (usize::from(base) + n).to_string(),
                8..=15 => (usize::from(base) + 60 + n - 8).to_string(),
                _ => {
                    // Dim variants map to their base colour (DIM is a flag).
                    let dim = named as usize;
                    let first = NamedColor::DimBlack as usize;
                    if (first..first + 8).contains(&dim) {
                        (usize::from(base) + dim - first).to_string()
                    } else {
                        return None; // default foreground / background
                    }
                }
            }
        }
    })
}

/// Escape sequences that turn on the modes in `mode` (from a reset terminal).
fn modes(mode: TermMode) -> String {
    let mut out = String::new();
    let private = [
        (TermMode::APP_CURSOR, 1),
        (TermMode::ORIGIN, 6),
        (TermMode::MOUSE_REPORT_CLICK, 1000),
        (TermMode::MOUSE_DRAG, 1002),
        (TermMode::MOUSE_MOTION, 1003),
        (TermMode::FOCUS_IN_OUT, 1004),
        (TermMode::UTF8_MOUSE, 1005),
        (TermMode::SGR_MOUSE, 1006),
        (TermMode::ALTERNATE_SCROLL, 1007),
        (TermMode::BRACKETED_PASTE, 2004),
    ];
    for (flag, n) in private {
        if mode.contains(flag) {
            let _ = write!(out, "\x1b[?{n}h");
        }
    }
    if !mode.contains(TermMode::SHOW_CURSOR) {
        out.push_str("\x1b[?25l");
    }
    if !mode.contains(TermMode::LINE_WRAP) {
        out.push_str("\x1b[?7l");
    }
    if mode.contains(TermMode::APP_KEYPAD) {
        out.push_str("\x1b=");
    }
    if mode.contains(TermMode::INSERT) {
        out.push_str("\x1b[4h");
    }
    if mode.contains(TermMode::LINE_FEED_NEW_LINE) {
        out.push_str("\x1b[20h");
    }
    // Kitty keyboard protocol flags, pushed as one set.
    let kitty = [
        (TermMode::DISAMBIGUATE_ESC_CODES, 1),
        (TermMode::REPORT_EVENT_TYPES, 2),
        (TermMode::REPORT_ALTERNATE_KEYS, 4),
        (TermMode::REPORT_ALL_KEYS_AS_ESC, 8),
        (TermMode::REPORT_ASSOCIATED_TEXT, 16),
    ]
    .iter()
    .filter(|(flag, _)| mode.contains(*flag))
    .map(|(_, bit)| bit)
    .sum::<u8>();
    if kitty > 0 {
        let _ = write!(out, "\x1b[>{kitty}u");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(cols: u16, rows: u16, input: &str) -> Screen {
        let mut s = Screen::new(cols, rows);
        s.feed(input.as_bytes());
        s
    }

    /// Replaying a snapshot into a fresh terminal reproduces the original.
    fn round_trip(s: &Screen, cols: u16, rows: u16) -> Screen {
        let mut copy = Screen::new(cols, rows);
        copy.feed(&s.snapshot());
        copy
    }

    fn texts(s: &Screen) -> Vec<String> {
        s.lines().into_iter().map(|l| l.text).collect()
    }

    #[test]
    fn keeps_what_is_on_screen_not_what_was_drawn() {
        // A program that redraws one line many times (like a spinner).
        let mut input = String::from("$ build\r\n");
        for i in 0..500 {
            input.push_str(&format!("\r\x1b[Kprogress {i}%"));
        }
        let s = screen(40, 5, &input);
        assert_eq!(texts(&s)[..2], ["$ build", "progress 499%"]);
        // The snapshot is the final picture, not 500 redraws.
        assert!(s.snapshot().len() < 300, "{}", s.snapshot().len());
        assert_eq!(texts(&round_trip(&s, 40, 5)), texts(&s));
    }

    #[test]
    fn scrollback_colours_and_wrapping_survive() {
        let mut input = String::new();
        for i in 0..30 {
            input.push_str(&format!("\x1b[1;31mline {i}\x1b[0m plain\r\n"));
        }
        input.push_str(&"x".repeat(25)); // wraps at 10 columns
        let s = screen(10, 4, &input);
        let copy = round_trip(&s, 10, 4);
        assert_eq!(texts(&copy), texts(&s));
        assert!(s.lines().iter().any(|l| l.wrapped));
        // Colour of the first cell of the oldest visible history line.
        let cell = |sc: &Screen| {
            let g = sc.term.grid();
            g[Line(-(g.history_size() as i32))][Column(0)].clone()
        };
        assert_eq!(cell(&copy).fg, cell(&s).fg);
        assert!(cell(&copy).flags.contains(Flags::BOLD));
    }

    #[test]
    fn restores_cursor_and_modes() {
        let s = screen(
            20,
            5,
            "\x1b[?2004h\x1b[?1000h\x1b[?1006h\x1b[?25l\x1b[3;7Hx\x1b[5 q",
        );
        let copy = round_trip(&s, 20, 5);
        assert_eq!(copy.term.grid().cursor.point, s.term.grid().cursor.point);
        for flag in [
            TermMode::BRACKETED_PASTE,
            TermMode::MOUSE_REPORT_CLICK,
            TermMode::SGR_MOUSE,
        ] {
            assert!(copy.term.mode().contains(flag), "{flag:?}");
        }
        assert!(!copy.term.mode().contains(TermMode::SHOW_CURSOR));
        assert_eq!(copy.term.cursor_style(), s.term.cursor_style());
    }

    #[test]
    fn alternate_screen_comes_back_on_it() {
        let s = screen(20, 4, "shell prompt\r\n\x1b[?1049h\x1b[Hfullscreen app");
        let copy = round_trip(&s, 20, 4);
        assert!(copy.term.mode().contains(TermMode::ALT_SCREEN));
        assert_eq!(texts(&copy)[0], "fullscreen app");
    }

    #[test]
    fn search_joins_wrapped_rows_and_finds_newest_first() {
        let s = screen(10, 4, "first error here\r\nok\r\nERROR again\r\n");
        let lines = logical(s.lines());
        assert!(lines.contains(&"first error here".to_owned()));
        let hits = find(&lines, "error", 10, 60);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].1, "ERROR again");
        assert_eq!(hits[0].2, 0);
        assert_eq!(hits[1], (hits[1].0, "first error here".to_owned(), 6));
        assert!(hits[0].0 < hits[1].0);
        assert_eq!(find(&lines, "error", 1, 60).len(), 1);
        assert!(find(&lines, "", 10, 60).is_empty());
    }

    #[test]
    fn bottom_rows_skip_scrollback_and_join_wraps() {
        // 12 columns, 4 rows: the limit line wraps, older lines scroll off.
        let s = screen(
            12,
            4,
            "old 1\r\nold 2\r\nold 3\r\nYou've hit your limit\r\n> \r\n",
        );
        assert_eq!(s.bottom(2), ["You've hit your limit", ">"]);
        assert_eq!(s.bottom(1), [">"]);
        // Text at the top of an empty screen still counts.
        let top = screen(20, 10, "You've hit it\r\n> ");
        assert_eq!(top.bottom(3), ["You've hit it", ">"]);
    }

    #[test]
    fn wide_characters_and_resize() {
        let mut s = screen(10, 3, "日本語のテキスト");
        assert_eq!(texts(&round_trip(&s, 10, 3)), texts(&s));
        s.resize(40, 3);
        assert_eq!(texts(&s)[0], "日本語のテキスト");
    }
}

/// `HEX_VT_PROBE=<captured output> cargo test -p hexd --bin hexd vt_probe -- --ignored --nocapture`
/// prints the screen after the raw bytes and after their snapshot.
#[cfg(test)]
#[test]
#[ignore]
fn vt_probe() {
    let raw = std::fs::read(std::env::var("HEX_VT_PROBE").expect("set HEX_VT_PROBE")).unwrap();
    let mut direct = Screen::new(100, 30);
    direct.feed(&raw);
    let mut copy = Screen::new(100, 30);
    copy.feed(&direct.snapshot());
    let a: Vec<String> = direct.lines().into_iter().map(|l| l.text).collect();
    let b: Vec<String> = copy.lines().into_iter().map(|l| l.text).collect();
    println!("{}", a.join("\n"));
    println!(
        "--- raw {} bytes, snapshot {} bytes, alt {}, same {}",
        raw.len(),
        direct.snapshot().len(),
        direct.term.mode().contains(TermMode::ALT_SCREEN),
        a == b
    );
    assert_eq!(a, b);
    assert_eq!(
        copy.term.grid().cursor.point,
        direct.term.grid().cursor.point
    );
    assert_eq!(
        *copy.term.mode() & !TermMode::VI,
        *direct.term.mode() & !TermMode::VI
    );
}
