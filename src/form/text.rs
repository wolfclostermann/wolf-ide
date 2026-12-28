//! A text being typed: ordinary line editing on one line or several, by grapheme, with the
//! wrapping the form draws.

use std::ops::Range;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Style;
use ratatui::text::Span;

/// A grapheme of a line: its bytes and the cells it takes.
struct Grapheme {
    bytes: Range<usize>,
    width: usize,
    space: bool,
}

/// The graphemes of a string without control characters.
fn graphemes(s: &str) -> Vec<Grapheme> {
    let span = Span::raw(s);
    let mut at = 0;
    span.styled_graphemes(Style::default())
        .map(|g| {
            let bytes = at..at + g.symbol.len();
            at = bytes.end;
            Grapheme {
                bytes,
                width: Span::raw(g.symbol).width(),
                space: g.symbol.chars().all(char::is_whitespace),
            }
        })
        .collect()
}

/// The cells `s` takes.
pub fn width(s: &str) -> usize {
    graphemes(s).iter().map(|g| g.width).sum()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextField {
    text: String,
    /// A byte index between graphemes.
    cursor: usize,
    multiline: bool,
}

impl TextField {
    pub fn line() -> TextField {
        TextField::default()
    }

    pub fn lines() -> TextField {
        TextField {
            multiline: true,
            ..TextField::default()
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    #[cfg(test)]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Replace the text, with the cursor at its end.
    pub fn set(&mut self, text: &str) {
        self.text.clear();
        self.cursor = 0;
        self.insert(text);
    }

    /// Type or paste `text` at the cursor. CRLF and CR count as one line break, which a
    /// single-line field takes as a space; tabs become spaces and other control characters go.
    pub fn insert(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let mut clean = String::with_capacity(text.len());
        for c in text.chars() {
            match c {
                '\n' if self.multiline => clean.push('\n'),
                '\n' => clean.push(' '),
                '\t' => clean.push_str("    "),
                c if c.is_control() => {}
                c => clean.push(c),
            }
        }
        self.text.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
        // What was typed may have joined the grapheme after it.
        let line = self.line_at(self.cursor);
        let at = self.cursor - line.start;
        if let Some(g) = graphemes(&self.text[line.clone()])
            .into_iter()
            .find(|g| g.bytes.start < at && at < g.bytes.end)
        {
            self.cursor = line.start + g.bytes.end;
        }
    }

    /// The logical line holding byte `at`, without its break.
    fn line_at(&self, at: usize) -> Range<usize> {
        let start = self.text[..at].rfind('\n').map_or(0, |i| i + 1);
        let end = self.text[at..]
            .find('\n')
            .map_or(self.text.len(), |i| at + i);
        start..end
    }

    /// The position one grapheme before the cursor.
    fn before(&self) -> usize {
        let line = self.line_at(self.cursor);
        if self.cursor == line.start {
            return self.cursor.saturating_sub(1);
        }
        let last = graphemes(&self.text[line.start..self.cursor]).pop();
        line.start + last.map_or(0, |g| g.bytes.start)
    }

    /// The position one grapheme after the cursor.
    fn after(&self) -> usize {
        let line = self.line_at(self.cursor);
        if self.cursor == line.end {
            return (self.cursor + 1).min(self.text.len());
        }
        let first = graphemes(&self.text[self.cursor..line.end])
            .into_iter()
            .next();
        self.cursor + first.map_or(0, |g| g.bytes.end)
    }

    fn word_before(&self) -> usize {
        let head = self.text[..self.cursor].trim_end();
        head.rfind(char::is_whitespace).map_or(0, |i| {
            i + head[i..].chars().next().map_or(1, char::len_utf8)
        })
    }

    fn word_after(&self) -> usize {
        let tail = &self.text[self.cursor..];
        let word = tail.trim_start();
        let start = self.text.len() - word.len();
        start + word.find(char::is_whitespace).unwrap_or(word.len())
    }

    fn delete(&mut self, range: Range<usize>) {
        self.cursor = range.start;
        self.text.replace_range(range, "");
    }

    /// Apply an editing key, returning whether it was one. Up and down are
    /// [`TextField::move_rows`].
    pub fn key(&mut self, key: &KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            // AltGr arrives as Ctrl+Alt: a symbol, or a letter no chord has, is typed.
            KeyCode::Char(c) if (!ctrl && !alt) || (ctrl && alt && !c.is_ascii_alphabetic()) => {
                self.insert(c.encode_utf8(&mut [0; 4]));
            }
            KeyCode::Char(c) if ctrl && !alt => match c.to_ascii_lowercase() {
                'a' => self.cursor = self.line_at(self.cursor).start,
                'e' => self.cursor = self.line_at(self.cursor).end,
                'h' => self.delete(self.before()..self.cursor),
                'w' => self.delete(self.word_before()..self.cursor),
                'u' => self.delete(self.line_at(self.cursor).start..self.cursor),
                'k' => self.delete(self.cursor..self.line_at(self.cursor).end),
                _ => return false,
            },
            KeyCode::Backspace if ctrl || alt => self.delete(self.word_before()..self.cursor),
            KeyCode::Backspace => self.delete(self.before()..self.cursor),
            KeyCode::Delete => self.delete(self.cursor..self.after()),
            KeyCode::Left if ctrl || alt => self.cursor = self.word_before(),
            KeyCode::Right if ctrl || alt => self.cursor = self.word_after(),
            KeyCode::Left => self.cursor = self.before(),
            KeyCode::Right => self.cursor = self.after(),
            KeyCode::Home => self.cursor = self.line_at(self.cursor).start,
            KeyCode::End => self.cursor = self.line_at(self.cursor).end,
            _ => return false,
        }
        true
    }

    /// The text as drawn in `width` cells: the bytes of each row, wrapped after a space where one
    /// is in reach. At least one row.
    pub fn rows(&self, width: usize) -> Vec<Range<usize>> {
        let width = width.max(1);
        let mut rows = Vec::new();
        let mut offset = 0;
        for line in self.text.split('\n') {
            let cells = graphemes(line);
            let mut first = 0;
            let mut used = 0;
            let mut after_space = None;
            for (i, g) in cells.iter().enumerate() {
                if used + g.width > width && i > first {
                    let next = after_space.unwrap_or(i);
                    rows.push(offset + cells[first].bytes.start..offset + cells[next].bytes.start);
                    first = next;
                    used = cells[first..i].iter().map(|g| g.width).sum();
                    after_space = None;
                }
                used += g.width;
                if g.space {
                    after_space = Some(i + 1);
                }
            }
            let start = cells.get(first).map_or(line.len(), |g| g.bytes.start);
            rows.push(offset + start..offset + line.len());
            offset += line.len() + 1;
        }
        rows
    }

    /// The cursor's row and cell in [`TextField::rows`].
    pub fn position(&self, width: usize) -> (usize, usize) {
        let rows = self.rows(width);
        let row = rows
            .iter()
            .rposition(|r| r.start <= self.cursor)
            .unwrap_or(0);
        let col = self::width(&self.text[rows[row].start..self.cursor]);
        (row, col)
    }

    /// Move the cursor `by` rows (negative: up), staying near its cell. False if there is no such
    /// row.
    pub fn move_rows(&mut self, by: isize, width: usize) -> bool {
        let rows = self.rows(width);
        let (row, col) = self.position(width);
        let Some(target) = row.checked_add_signed(by).filter(|&r| r < rows.len()) else {
            return false;
        };
        let range = rows[target].clone();
        // The end of a wrapped row is the start of the next one.
        let wrapped = rows.get(target + 1).is_some_and(|r| r.start == range.end);
        let mut used = 0;
        let mut at = range.start;
        let cells = graphemes(&self.text[range.clone()]);
        let last = cells.len().saturating_sub(usize::from(wrapped));
        for g in &cells[..last] {
            if used + g.width > col {
                break;
            }
            used += g.width;
            at = range.start + g.bytes.end;
        }
        self.cursor = at;
        true
    }

    /// A single line as shown in `width` cells with the cursor in view: the text from where it is
    /// scrolled to, and the cursor's cell in it.
    pub fn scrolled(&self, width: usize) -> (&str, usize) {
        let mut col = self::width(&self.text[..self.cursor]);
        let mut start = 0;
        for g in graphemes(&self.text) {
            if col < width.max(1) {
                break;
            }
            col -= g.width;
            start = g.bytes.end;
        }
        (&self.text[start..], col)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(field: &mut TextField, code: KeyCode, modifiers: KeyModifiers) {
        assert!(field.key(&KeyEvent::new(code, modifiers)), "{code:?}");
    }

    fn plain(field: &mut TextField, code: KeyCode) {
        press(field, code, KeyModifiers::NONE);
    }

    fn ctrl(field: &mut TextField, c: char) {
        press(field, KeyCode::Char(c), KeyModifiers::CONTROL);
    }

    fn marked(field: &TextField) -> String {
        format!(
            "{}|{}",
            &field.text[..field.cursor],
            &field.text[field.cursor..]
        )
    }

    fn typed(text: &str) -> TextField {
        let mut field = TextField::line();
        field.set(text);
        field
    }

    #[test]
    fn typing_moving_and_deleting() {
        let mut f = typed("one two three");
        ctrl(&mut f, 'a');
        press(&mut f, KeyCode::Right, KeyModifiers::CONTROL);
        assert_eq!(marked(&f), "one| two three");
        plain(&mut f, KeyCode::Delete);
        plain(&mut f, KeyCode::Char('-'));
        assert_eq!(marked(&f), "one-|two three");
        plain(&mut f, KeyCode::End);
        ctrl(&mut f, 'w');
        assert_eq!(marked(&f), "one-two |");
        plain(&mut f, KeyCode::Backspace);
        press(&mut f, KeyCode::Left, KeyModifiers::CONTROL);
        ctrl(&mut f, 'k');
        assert_eq!(marked(&f), "|");
        plain(&mut f, KeyCode::Backspace);
        plain(&mut f, KeyCode::Delete);
        plain(&mut f, KeyCode::Left);
        assert_eq!(marked(&f), "|");
        f.set("abc");
        plain(&mut f, KeyCode::Left);
        ctrl(&mut f, 'u');
        assert_eq!(marked(&f), "|c");
    }

    #[test]
    fn altgr_types_and_other_chords_dont() {
        let mut f = TextField::line();
        press(
            &mut f,
            KeyCode::Char('@'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        );
        for (c, mods) in [
            ('x', KeyModifiers::CONTROL),
            ('x', KeyModifiers::ALT),
            ('x', KeyModifiers::CONTROL | KeyModifiers::ALT),
        ] {
            assert!(!f.key(&KeyEvent::new(KeyCode::Char(c), mods)));
        }
        assert_eq!(f.text(), "@");
    }

    #[test]
    fn graphemes_are_one_step_and_wide_ones_two_cells() {
        let mut f = typed("a日e\u{301}👍🏽");
        assert_eq!(f.position(80), (0, 6));
        plain(&mut f, KeyCode::Backspace);
        assert_eq!(f.text(), "a日e\u{301}");
        plain(&mut f, KeyCode::Left);
        assert_eq!(marked(&f), "a日|e\u{301}");
        assert_eq!(f.position(80), (0, 3));
        plain(&mut f, KeyCode::Delete);
        assert_eq!(f.text(), "a日");
        // A combining mark typed before nothing joins what is before it.
        f.insert("\u{301}");
        assert_eq!(f.cursor(), f.text().len());
    }

    #[test]
    fn pasted_line_breaks_become_spaces_on_one_line_and_stay_in_several() {
        let mut one = TextField::line();
        one.insert("a\r\nb\rc\nd\te\x1b\0");
        assert_eq!(one.text(), "a b c d    e");
        let mut several = TextField::lines();
        several.insert("a\r\nb\rc\n\nd");
        assert_eq!(several.text(), "a\nb\nc\n\nd");
    }

    #[test]
    fn rows_wrap_at_spaces_and_the_cursor_moves_between_them() {
        let mut f = TextField::lines();
        f.set("alpha beta gamma\n\n日本語日本語");
        let shown: Vec<&str> = f.rows(8).into_iter().map(|r| &f.text[r]).collect();
        assert_eq!(shown, ["alpha ", "beta ", "gamma", "", "日本語日", "本語"]);
        assert_eq!(f.position(8), (5, 4));
        assert!(f.move_rows(-1, 8));
        assert_eq!(f.position(8), (4, 4));
        assert!(f.move_rows(-2, 8));
        assert_eq!(f.position(8), (2, 4));
        assert!(f.move_rows(-2, 8));
        assert_eq!(marked(&f).split('|').next(), Some("alph"));
        assert!(!f.move_rows(-1, 8));
        ctrl(&mut f, 'e');
        assert_eq!(f.position(80).0, 0);
        assert_eq!(TextField::lines().rows(8), vec![0..0]);
    }

    #[test]
    fn a_long_line_scrolls_to_the_cursor() {
        let mut f = typed("abcdefgh");
        assert_eq!(f.scrolled(5), ("efgh", 4));
        assert_eq!(f.scrolled(20), ("abcdefgh", 8));
        ctrl(&mut f, 'a');
        assert_eq!(f.scrolled(5), ("abcdefgh", 0));
        let wide = typed("日本語日本語");
        let (shown, col) = wide.scrolled(5);
        assert_eq!((shown, col), ("本語", 4));
    }
}
