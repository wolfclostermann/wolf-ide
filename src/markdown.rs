//! Markdown as styled terminal lines, `width` cells wide (SPEC §4.1 "Viewer"): what the viewer
//! and the preview of a task draw. Pure.
//!
//! Nothing of the text reaches the terminal unchecked: every string goes through [`clean`] after
//! parsing, so that escape sequences and control characters are dropped also when they were
//! written as character references (`&#27;`).

use pulldown_cmark::{Alignment, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// The narrowest a table column is made before the table is shown row by row instead.
const MIN_COLUMN: usize = 8;
/// Between two columns of a table.
const COLUMN_GAP: &str = " │ ";

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

fn code_style() -> Style {
    Style::new().fg(Color::Yellow)
}

/// `text` without anything a terminal would act on: control characters and the marks that
/// reorder text are dropped, and tabs become four spaces.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\t' => out.push_str("    "),
            '\u{2028}' | '\u{2029}' => out.push(' '),
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// A whole file: its front matter dimmed, then its Markdown.
pub fn render(source: &str, width: usize) -> Vec<Line<'static>> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut renderer = Renderer::new(width);
    let body = match front_matter(source) {
        Some((front, body)) => {
            for line in front.lines() {
                renderer.code_line(line, 0, dim());
            }
            renderer.gap = true;
            body
        }
        None => source,
    };
    renderer.run(body);
    renderer.out
}

/// A file's text after its front matter, without its first `# ` heading, which the preview shows
/// by itself.
pub fn render_body(body: &str, width: usize) -> Vec<Line<'static>> {
    let mut renderer = Renderer::new(width);
    renderer.skip_title = true;
    renderer.run(body);
    renderer.out
}

/// The front matter, its `---` lines included, and what follows; `None` if there is none or it
/// isn't closed.
fn front_matter(source: &str) -> Option<(&str, &str)> {
    let mut lines = source.split_inclusive('\n');
    let first = lines.next()?;
    if first.trim_end() != "---" {
        return None;
    }
    let mut end = first.len();
    for line in lines {
        end += line.len();
        if line.trim_end() == "---" {
            return Some(source.split_at(end));
        }
    }
    None
}

/// One grapheme and how it is drawn.
#[derive(Clone)]
struct Glyph {
    symbol: String,
    style: Style,
    width: usize,
}

fn glyphs(text: &str, style: Style) -> Vec<Glyph> {
    Span::raw(text)
        .styled_graphemes(Style::new())
        .map(|g| Glyph {
            symbol: g.symbol.to_string(),
            style,
            width: Span::raw(g.symbol).width(),
        })
        .collect()
}

fn width_of(glyphs: &[Glyph]) -> usize {
    glyphs.iter().map(|g| g.width).sum()
}

/// Glyphs as spans, one for each run of a style.
fn spans(glyphs: &[Glyph]) -> Vec<Span<'static>> {
    let mut out: Vec<Span<'static>> = Vec::new();
    for glyph in glyphs {
        match out.last_mut() {
            Some(last) if last.style == glyph.style => {
                last.content.to_mut().push_str(&glyph.symbol);
            }
            _ => out.push(Span::styled(glyph.symbol.clone(), glyph.style)),
        }
    }
    out
}

/// Styled text, in pieces; `\n` in a piece is a line break.
type Inline = Vec<(String, Style)>;

/// Word-wrap `text` to `width` cells. A word too long for a line is split, and a wide character
/// may be broken before and after.
fn wrap(text: &Inline, width: usize) -> Vec<Vec<Glyph>> {
    let width = width.max(1);
    let mut all: Vec<Glyph> = Vec::new();
    let mut breaks = Vec::new();
    for (piece, style) in text {
        for (i, part) in piece.split('\n').enumerate() {
            if i > 0 {
                breaks.push(all.len());
            }
            all.extend(glyphs(part, *style));
        }
    }
    let mut lines = Vec::new();
    let mut start = 0;
    for end in breaks.into_iter().chain([all.len()]) {
        wrap_line(&all[start..end], width, &mut lines);
        start = end;
    }
    lines
}

fn wrap_line(text: &[Glyph], width: usize, lines: &mut Vec<Vec<Glyph>>) {
    let space = |g: &Glyph| g.symbol == " ";
    let mut line: Vec<Glyph> = Vec::new();
    let mut used = 0;
    let mut at = 0;
    while at < text.len() {
        let spaces = text[at..].iter().take_while(|g| space(g)).count();
        let gap = &text[at..at + spaces];
        at += spaces;
        let rest = &text[at..];
        let length = match rest.first() {
            None => break,
            Some(first) if first.width > 1 => 1,
            Some(_) => rest
                .iter()
                .take_while(|g| !space(g) && g.width <= 1)
                .count(),
        };
        let word = &rest[..length];
        at += length;
        let word_width = width_of(word);
        if !line.is_empty() && used + width_of(gap) + word_width > width {
            lines.push(std::mem::take(&mut line));
            used = 0;
        } else if !line.is_empty() {
            used += width_of(gap);
            line.extend_from_slice(gap);
        }
        for glyph in word {
            if used + glyph.width > width && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            used += glyph.width;
            line.push(glyph.clone());
        }
    }
    lines.push(line);
}

/// A block that others are inside.
enum Container {
    Quote,
    /// The number of the next item; `None` for a bulleted list.
    List(Option<u64>),
    Item {
        marker: String,
        /// The marker has yet to be drawn.
        first: bool,
    },
}

#[derive(Default)]
struct Table {
    aligns: Vec<Alignment>,
    head: Vec<Inline>,
    rows: Vec<Vec<Inline>>,
    row: Vec<Inline>,
}

struct Renderer {
    width: usize,
    out: Vec<Line<'static>>,
    /// The text of the block under way.
    inline: Inline,
    /// The styles in force, each on top of the one before.
    styles: Vec<Style>,
    containers: Vec<Container>,
    /// A blank line goes before the next block.
    gap: bool,
    /// The text of the code or HTML block under way, and how it is drawn.
    literal: Option<(String, usize, Style)>,
    /// For each link and image under way, its address and where its text starts in `inline`.
    links: Vec<(String, usize)>,
    table: Option<Table>,
    /// The first `# ` heading is left out.
    skip_title: bool,
    skipping: bool,
}

impl Renderer {
    fn new(width: usize) -> Renderer {
        Renderer {
            width: width.max(1),
            out: Vec::new(),
            inline: Vec::new(),
            styles: Vec::new(),
            containers: Vec::new(),
            gap: false,
            literal: None,
            links: Vec::new(),
            table: None,
            skip_title: false,
            skipping: false,
        }
    }

    fn run(&mut self, source: &str) {
        let options =
            Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH;
        for event in Parser::new_ext(source, options) {
            if self.skipping {
                self.skipping = !matches!(event, Event::End(TagEnd::Heading(_)));
                continue;
            }
            match event {
                Event::Start(tag) => self.start(tag),
                Event::End(tag) => self.end(tag),
                Event::Text(text) => match &mut self.literal {
                    Some((literal, ..)) => literal.push_str(&text),
                    None => self.push(&text, self.style()),
                },
                Event::Code(text) | Event::InlineMath(text) | Event::DisplayMath(text) => {
                    self.push(&text, self.style().patch(code_style()));
                }
                Event::Html(text) => match &mut self.literal {
                    Some((literal, ..)) => literal.push_str(&text),
                    None => self.push(&text, dim()),
                },
                Event::InlineHtml(text) | Event::FootnoteReference(text) => {
                    self.push(&text, dim());
                }
                Event::SoftBreak => self.push(" ", self.style()),
                Event::HardBreak => self.inline.push(("\n".into(), Style::new())),
                Event::Rule => {
                    self.flush();
                    self.blank();
                    let (mut line, used) = self.prefix();
                    let rule = "─".repeat(self.width.saturating_sub(used));
                    line.push(Span::styled(rule, dim()));
                    self.out.push(Line::from(line));
                    self.gap = true;
                }
                Event::TaskListMarker(done) => {
                    let mark = if done { "[x] " } else { "[ ] " };
                    if let Some(Container::Item { marker, .. }) = self.containers.last_mut() {
                        if marker == "• " {
                            marker.clear();
                        }
                        marker.push_str(mark);
                    }
                }
            }
        }
        self.flush();
    }

    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or_default()
    }

    /// Add to the styles in force until the matching `styles.pop()`.
    fn add_style(&mut self, style: Style) {
        self.styles.push(self.style().patch(style));
    }

    fn push(&mut self, text: &str, style: Style) {
        // A line break inside raw HTML is just a space here.
        let text = clean(&text.replace('\n', " "));
        self.inline.push((text, style));
    }

    fn start(&mut self, tag: Tag) {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        match tag {
            Tag::Paragraph => self.flush(),
            Tag::Heading { level, .. } => {
                self.flush();
                if self.skip_title && level == HeadingLevel::H1 {
                    self.skip_title = false;
                    self.skipping = true;
                    return;
                }
                self.add_style(match level {
                    HeadingLevel::H1 => bold.add_modifier(Modifier::UNDERLINED),
                    HeadingLevel::H2 => bold.fg(Color::Cyan),
                    _ => bold,
                });
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.blank();
                self.containers.push(Container::Quote);
            }
            Tag::CodeBlock(_) => {
                self.flush();
                self.literal = Some((String::new(), 2, Style::new().fg(Color::Green)));
            }
            Tag::HtmlBlock => {
                self.flush();
                self.literal = Some((String::new(), 0, dim()));
            }
            Tag::List(start) => {
                self.flush();
                // A list inside an item follows its text directly.
                if !matches!(self.containers.last(), Some(Container::Item { .. })) {
                    self.blank();
                }
                self.containers.push(Container::List(start));
            }
            Tag::Item => {
                self.flush();
                let marker = match self.containers.last_mut() {
                    Some(Container::List(Some(number))) => {
                        let marker = format!("{number}. ");
                        *number = number.saturating_add(1);
                        marker
                    }
                    _ => "• ".to_string(),
                };
                self.containers.push(Container::Item {
                    marker,
                    first: true,
                });
            }
            Tag::Table(aligns) => {
                self.flush();
                self.table = Some(Table {
                    aligns,
                    ..Table::default()
                });
            }
            Tag::TableHead | Tag::TableRow | Tag::TableCell => {}
            Tag::Emphasis => self.add_style(Style::new().add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.add_style(bold),
            Tag::Strikethrough => {
                self.add_style(Style::new().add_modifier(Modifier::CROSSED_OUT));
            }
            Tag::Link { dest_url, .. } => {
                self.links.push((clean(&dest_url), self.inline.len()));
                self.add_style(Style::new().add_modifier(Modifier::UNDERLINED));
            }
            Tag::Image { dest_url, .. } => {
                self.push("[image: ", dim());
                self.links.push((clean(&dest_url), self.inline.len()));
                self.add_style(dim());
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush();
                self.gap = true;
            }
            TagEnd::Heading(_) => {
                self.flush();
                self.styles.pop();
                self.gap = true;
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.containers.pop();
                self.gap = true;
            }
            TagEnd::CodeBlock | TagEnd::HtmlBlock => {
                if let Some((text, indent, style)) = self.literal.take() {
                    for line in text.lines() {
                        self.code_line(line, indent, style);
                    }
                    self.gap = true;
                }
            }
            TagEnd::List(_) => {
                self.containers.pop();
                if !matches!(self.containers.last(), Some(Container::Item { .. })) {
                    self.gap = true;
                }
            }
            TagEnd::Item => {
                self.flush();
                // An empty item still has its marker.
                if matches!(
                    self.containers.last(),
                    Some(Container::Item { first: true, .. })
                ) {
                    self.blank();
                    let (line, _) = self.prefix();
                    self.out.push(Line::from(line));
                }
                self.containers.pop();
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.inline);
                if let Some(table) = &mut self.table {
                    table.row.push(cell);
                }
            }
            TagEnd::TableHead => {
                if let Some(table) = &mut self.table {
                    table.head = std::mem::take(&mut table.row);
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    let row = std::mem::take(&mut table.row);
                    table.rows.push(row);
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.draw_table(&table);
                    self.gap = true;
                }
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link => {
                self.styles.pop();
                if let Some((url, from)) = self.links.pop() {
                    let text: String = self.inline[from.min(self.inline.len())..]
                        .iter()
                        .map(|(t, _)| t.as_str())
                        .collect();
                    // `<https://…>` and mail addresses say it already.
                    if !url.is_empty() && url != text && url.strip_prefix("mailto:") != Some(&text)
                    {
                        self.inline.push((format!(" ({url})"), dim()));
                    }
                }
            }
            TagEnd::Image => {
                self.styles.pop();
                if let Some((url, _)) = self.links.pop() {
                    self.push("]", dim());
                    self.inline.push((format!(" ({url})"), dim()));
                }
            }
            _ => {}
        }
    }

    /// What goes before a line, for the blocks it is in, and how wide that is. Where there are
    /// too many to fit in half the width, the outer ones are left out.
    fn prefix(&mut self) -> (Vec<Span<'static>>, usize) {
        let budget = (self.width / 2).max(1);
        let mut parts = Vec::new();
        let mut used = 0;
        for container in self.containers.iter_mut().rev() {
            let (text, style) = match container {
                Container::Quote => ("│ ".to_string(), dim()),
                Container::List(_) => continue,
                Container::Item { marker, first } => {
                    let text = if *first {
                        marker.clone()
                    } else {
                        " ".repeat(Span::raw(marker.as_str()).width())
                    };
                    (text, Style::new())
                }
            };
            let width = Span::raw(text.as_str()).width();
            if used + width > budget {
                break;
            }
            if let Container::Item { first, .. } = container {
                *first = false;
            }
            used += width;
            parts.push(Span::styled(text, style));
        }
        parts.reverse();
        (parts, used)
    }

    /// The blank line owed before a new block, with the bars of the quotes it is in.
    fn blank(&mut self) {
        if std::mem::take(&mut self.gap) && !self.out.is_empty() {
            let quotes = self
                .containers
                .iter()
                .filter(|c| matches!(c, Container::Quote))
                .take(self.width / 4);
            let bars: Vec<Span> = quotes.map(|_| Span::styled("│ ", dim())).collect();
            self.out.push(Line::from(bars));
        }
    }

    /// Wrap and emit the text gathered so far, if there is any.
    fn flush(&mut self) {
        if self.table.is_some() || self.inline.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.inline);
        self.blank();
        let (mut prefix, used) = self.prefix();
        let width = self.width.saturating_sub(used);
        for line in wrap(&text, width) {
            let mut all = prefix;
            all.extend(spans(&line));
            self.out.push(Line::from(all));
            // The marker is for the first line only.
            prefix = self.prefix().0;
        }
    }

    /// A line kept as it is: cut only where it doesn't fit, at a space if it can be, and marked
    /// as going on.
    fn code_line(&mut self, text: &str, indent: usize, style: Style) {
        self.blank();
        let all = glyphs(&clean(text), style);
        let mut rest = &all[..];
        let mut continued = false;
        loop {
            let (mut line, used) = self.prefix();
            let mut room = self.width.saturating_sub(used);
            let indent = indent.min(room / 4);
            if indent > 0 {
                line.push(Span::raw(" ".repeat(indent)));
                room -= indent;
            }
            if continued && room > 4 {
                line.push(Span::styled("↪ ", dim()));
                room -= 2;
            }
            let mut fits = 0;
            let mut taken = 0;
            while fits < rest.len() && taken + rest[fits].width <= room {
                taken += rest[fits].width;
                fits += 1;
            }
            if fits < rest.len() {
                let space = |g: &Glyph| g.symbol == " ";
                let lead = rest.iter().take_while(|g| space(g)).count();
                if let Some(at) = rest[..fits].iter().rposition(space)
                    && at > lead
                {
                    fits = at + 1;
                }
                // Something is always taken, so that this ends.
                fits = fits.max(1);
            }
            line.extend(spans(&rest[..fits]));
            self.out.push(Line::from(line));
            rest = &rest[fits..];
            continued = true;
            if rest.is_empty() {
                break;
            }
        }
    }

    /// In columns, narrowed to fit with their cells wrapped; where even that doesn't fit, each
    /// row as `heading: value` lines.
    fn draw_table(&mut self, table: &Table) {
        let columns = table.head.len();
        if columns == 0 {
            return;
        }
        self.blank();
        let room = self.width.saturating_sub(self.prefix().1);
        let natural: Vec<usize> = (0..columns)
            .map(|i| {
                let cells = std::iter::once(&table.head)
                    .chain(&table.rows)
                    .filter_map(|row| row.get(i));
                cells
                    .map(|cell| width_of(&wrap(cell, usize::MAX).concat()))
                    .max()
                    .unwrap_or(0)
                    .max(1)
            })
            .collect();
        let gaps = 3 * (columns - 1);
        let mut widths: Vec<usize> = natural.iter().map(|&w| w.min(MIN_COLUMN)).collect();
        let mut spare = match room.checked_sub(widths.iter().sum::<usize>() + gaps) {
            Some(spare) => spare,
            None => return self.draw_records(table, room),
        };
        while spare > 0 && widths != natural {
            for (width, &want) in widths.iter_mut().zip(&natural) {
                if spare > 0 && *width < want {
                    *width += 1;
                    spare -= 1;
                }
            }
        }
        self.table_row(&table.head, &widths, &table.aligns, Modifier::BOLD);
        let rule: Vec<String> = widths.iter().map(|&w| "─".repeat(w)).collect();
        let mut line = self.prefix().0;
        line.push(Span::styled(rule.join("─┼─"), dim()));
        self.out.push(Line::from(line));
        for row in &table.rows {
            self.table_row(row, &widths, &table.aligns, Modifier::empty());
        }
    }

    fn table_row(
        &mut self,
        row: &[Inline],
        widths: &[usize],
        aligns: &[Alignment],
        modifier: Modifier,
    ) {
        let cells: Vec<Vec<Vec<Glyph>>> = widths
            .iter()
            .enumerate()
            .map(|(i, &width)| row.get(i).map_or_else(Vec::new, |c| wrap(c, width)))
            .collect();
        let height = cells.iter().map(Vec::len).max().unwrap_or(0).max(1);
        for y in 0..height {
            let mut line = self.prefix().0;
            for (i, (cell, &width)) in cells.iter().zip(widths).enumerate() {
                if i > 0 {
                    line.push(Span::styled(COLUMN_GAP, dim()));
                }
                let glyphs = cell.get(y).map_or(&[][..], Vec::as_slice);
                let pad = width.saturating_sub(width_of(glyphs));
                let before = match aligns.get(i) {
                    Some(Alignment::Right) => pad,
                    Some(Alignment::Center) => pad / 2,
                    _ => 0,
                };
                line.push(Span::raw(" ".repeat(before)));
                line.extend(
                    spans(glyphs)
                        .into_iter()
                        .map(|s| Span::styled(s.content, s.style.add_modifier(modifier))),
                );
                line.push(Span::raw(" ".repeat(pad - before)));
            }
            self.out.push(Line::from(line));
        }
    }

    fn draw_records(&mut self, table: &Table, room: usize) {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        // A table without rows still says what its columns are.
        let rows: Vec<&[Inline]> = match table.rows.is_empty() {
            true => vec![&[]],
            false => table.rows.iter().map(Vec::as_slice).collect(),
        };
        for (i, row) in rows.into_iter().enumerate() {
            if i > 0 {
                self.gap = true;
                self.blank();
            }
            for (column, head) in table.head.iter().enumerate() {
                let mut text: Inline = head
                    .iter()
                    .map(|(t, s)| (t.clone(), s.patch(bold)))
                    .collect();
                text.push((": ".into(), bold));
                text.extend(row.get(column).into_iter().flatten().cloned());
                for glyphs in wrap(&text, room) {
                    let mut line = self.prefix().0;
                    line.extend(spans(&glyphs));
                    self.out.push(Line::from(line));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
