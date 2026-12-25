//! Text selection with the mouse (SPEC §4.4 "Mouse"): a linear range of cells in one pane, from
//! where the drag started to where it is now, and the text it covers on a vt100 screen or in a
//! subagent pane's drawn lines.

use ratatui::text::Span;

use crate::mouse::Cell;

/// A selection in one pane, in cells relative to the pane's content area. Both ends are
/// included; `anchor` is where the drag started, `head` where it is now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Cell,
    pub head: Cell,
}

impl Selection {
    pub fn at(cell: Cell) -> Self {
        Selection {
            anchor: cell,
            head: cell,
        }
    }

    /// Start and end in reading order.
    pub fn ordered(&self) -> (Cell, Cell) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    /// A click that never moved selects nothing.
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    pub fn contains(&self, cell: Cell) -> bool {
        let (start, end) = self.ordered();
        start <= cell && cell <= end
    }
}

/// A copy of what `screen` shows now (scrollback offset included), with no scrollback of its own:
/// what a drag selects from, so output arriving meanwhile can't move the text under it.
pub fn freeze(screen: &vt100::Screen) -> vt100::Parser {
    let (rows, cols) = screen.size();
    let mut frozen = vt100::Parser::new(rows, cols, 0);
    frozen.process(&screen.contents_formatted());
    frozen
}

/// The selected text on `screen` as it is shown (scrollback offset included). Rows that wrapped
/// in the program's output are joined; trailing blanks are dropped.
pub fn screen_text(screen: &vt100::Screen, sel: &Selection) -> String {
    let (start, end) = sel.ordered();
    let (_, cols) = screen.size();
    let end_col = end.col.saturating_add(1).min(cols);
    screen.contents_between(start.row, start.col.min(cols), end.row, end_col)
}

/// The selected text out of `lines`, one per pane row as drawn. Columns count display cells.
pub fn lines_text(lines: &[String], sel: &Selection) -> String {
    let (start, end) = sel.ordered();
    let mut out = Vec::new();
    for row in start.row..=end.row {
        let line = lines.get(usize::from(row)).map_or("", String::as_str);
        let from = if row == start.row { start.col } else { 0 };
        let to = if row == end.row { end.col } else { u16::MAX };
        out.push(
            cells(line, usize::from(from), usize::from(to))
                .trim_end()
                .to_owned(),
        );
    }
    out.join("\n")
}

/// The characters of `line` occupying cells `from..=to` (a wide character counts if it starts
/// there).
fn cells(line: &str, from: usize, to: usize) -> String {
    let mut out = String::new();
    let mut at = 0;
    for c in line.chars() {
        if at > to {
            break;
        }
        if at >= from {
            out.push(c);
        }
        at += Span::raw(c.to_string()).width();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sel(r0: u16, c0: u16, r1: u16, c1: u16) -> Selection {
        Selection {
            anchor: Cell { row: r0, col: c0 },
            head: Cell { row: r1, col: c1 },
        }
    }

    #[test]
    fn ordering_and_containment() {
        let s = sel(3, 5, 1, 2);
        assert_eq!(
            s.ordered(),
            (Cell { row: 1, col: 2 }, Cell { row: 3, col: 5 })
        );
        assert!(s.contains(Cell { row: 2, col: 0 }));
        assert!(s.contains(Cell { row: 1, col: 2 }));
        assert!(!s.contains(Cell { row: 1, col: 1 }));
        assert!(s.contains(Cell { row: 3, col: 5 }));
        assert!(!s.contains(Cell { row: 3, col: 6 }));
        assert!(Selection::at(Cell { row: 1, col: 1 }).is_empty());
    }

    #[test]
    fn text_from_a_vt100_screen() {
        let mut p = vt100::Parser::new(4, 20, 100);
        p.process(b"hello world\r\nsecond line\r\nthird");
        let screen = p.screen();
        assert_eq!(screen_text(screen, &sel(0, 6, 0, 10)), "world");
        assert_eq!(
            screen_text(screen, &sel(2, 2, 0, 6)),
            "world\nsecond line\nthi"
        );
        // Past the end of the text, and backwards.
        assert_eq!(screen_text(screen, &sel(2, 19, 2, 0)), "third");
    }

    #[test]
    fn screen_text_follows_the_scrollback() {
        let mut p = vt100::Parser::new(3, 10, 100);
        for i in 0..10 {
            p.process(format!("line {i}\r\n").as_bytes());
        }
        p.screen_mut().set_scrollback(4);
        assert_eq!(screen_text(p.screen(), &sel(0, 0, 1, 9)), "line 4\nline 5");
    }

    #[test]
    fn a_frozen_screen_keeps_what_was_shown_and_its_wrapping() {
        let mut p = vt100::Parser::new(3, 10, 100);
        p.process(b"one\r\ntwo\r\n\x1b[31mwrapped-line\x1b[m\r\nfour\r\nfive");
        p.screen_mut().set_scrollback(2);
        let frozen = freeze(p.screen());
        let all = sel(0, 0, 2, 9);
        assert_eq!(screen_text(frozen.screen(), &all), "two\nwrapped-line");
        p.screen_mut().set_scrollback(1);
        let frozen = freeze(p.screen());
        assert_eq!(
            screen_text(frozen.screen(), &all),
            "wrapped-line\nfour",
            "a wrapped row stays joined"
        );
        assert_eq!(
            frozen.screen().cell(0, 0).unwrap().fgcolor(),
            vt100::Color::Idx(1)
        );
    }

    #[test]
    fn text_from_drawn_lines() {
        let lines = vec![
            "● first line   ".to_string(),
            "  second".to_string(),
            "  3 宽字".to_string(),
        ];
        assert_eq!(lines_text(&lines, &sel(0, 2, 0, 6)), "first");
        assert_eq!(
            lines_text(&lines, &sel(2, 5, 0, 8)),
            "line\n  second\n  3 宽"
        );
        // Rows past the content are empty.
        assert_eq!(lines_text(&lines, &sel(1, 2, 4, 3)), "second\n  3 宽字\n\n");
    }
}
