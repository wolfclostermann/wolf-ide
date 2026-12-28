//! Drawing the subagent column (SPEC §4.2, §5.2–5.3): full panes stacked, then collapsed rows.
//! The model (which subagents get panes, their items, status) lives in `crate::subagent`; this
//! only turns it into text. A pane shows the *end* of its content, like a live session.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::subagent::{Column, Item, PaneMode, Slot, Status, Subagent, ToolCall};

/// Frames of the running spinner, one per second of wall clock (the column redraws once a
/// second at least).
const SPINNER: [&str; 4] = ["⠋", "⠹", "⠼", "⠧"];
/// A pane is never squeezed below this many rows (border included); rows give way first.
const MIN_PANE_HEIGHT: u16 = 4;
/// Indent of a pane's body under its `● ` bullet.
const BODY_INDENT: usize = 2;

/// `command`: in COMMAND mode, when the focused subagent gets the keys.
pub fn draw(frame: &mut Frame, column: &Column, area: Rect, now: SystemTime, command: bool) {
    let layout = column.layout(now);
    if layout.panes.is_empty() && layout.rows.is_empty() {
        let block = Block::bordered()
            .title(" subagents ")
            .border_style(Style::new().fg(Color::DarkGray));
        let hint = Paragraph::new(Line::styled("no subagents yet", dim())).block(block);
        frame.render_widget(hint, area);
        return;
    }

    let geometry = geometry(&layout, area);
    if geometry.framed {
        // Only rows: frame them like the empty column.
        let block = Block::bordered()
            .title(" subagents ")
            .border_style(Style::new().fg(Color::DarkGray));
        frame.render_widget(block, area);
    }
    for (slot, &pane_area) in layout.panes.iter().zip(&geometry.panes) {
        draw_pane(frame, slot, pane_area, now, command);
    }
    for (slot, &row) in layout.rows.iter().zip(&geometry.rows) {
        frame.render_widget(Paragraph::new(row_line(slot, row.width as usize, now)), row);
    }
}

/// Where a subagent is drawn, for the mouse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    pub id: String,
    /// A full pane (border included), or a one-line collapsed row.
    pub pane: bool,
    pub area: Rect,
}

impl Region {
    /// A pane's content area, inside its border.
    pub fn inner(&self) -> Rect {
        if self.pane {
            Block::bordered().inner(self.area)
        } else {
            self.area
        }
    }
}

/// Every pane and row of the column as [`draw`] lays them out in `area` at `now`.
pub fn regions(column: &Column, area: Rect, now: SystemTime) -> Vec<Region> {
    let layout = column.layout(now);
    let geometry = geometry(&layout, area);
    let panes = layout
        .panes
        .iter()
        .zip(&geometry.panes)
        .map(|(s, &r)| (s, true, r));
    let rows = layout
        .rows
        .iter()
        .zip(&geometry.rows)
        .map(|(s, &r)| (s, false, r));
    panes
        .chain(rows)
        .map(|(slot, pane, area)| Region {
            id: slot.agent.id.clone(),
            pane,
            area,
        })
        .collect()
}

struct Geometry {
    /// One area per pane of the layout, border included.
    panes: Vec<Rect>,
    /// One line per row that fits (rows past the bottom are not shown).
    rows: Vec<Rect>,
    /// Only rows: they sit inside a border round the whole column.
    framed: bool,
}

fn geometry(layout: &crate::subagent::Layout<'_>, area: Rect) -> Geometry {
    let panes = layout.panes.len() as u16;
    let rows = layout.rows.len() as u16;
    // With panes, rows get what is left after each pane's minimum; without, the whole column.
    let rows_h = if panes == 0 {
        rows.min(area.height.saturating_sub(2))
    } else {
        rows.min(area.height.saturating_sub(panes * MIN_PANE_HEIGHT))
    };
    let [panes_area, rows_area] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(rows_h)]).areas(area);
    let rows_area = if panes == 0 {
        Block::bordered().inner(area)
    } else {
        rows_area
    };
    let pane_areas = if panes > 0 {
        let heights = vec![Constraint::Fill(1); layout.panes.len()];
        Layout::vertical(heights).split(panes_area).to_vec()
    } else {
        Vec::new()
    };
    let row_areas = (rows_area.top()..rows_area.bottom())
        .take(layout.rows.len())
        .map(|y| Rect::new(rows_area.x, y, rows_area.width, 1))
        .collect();
    Geometry {
        panes: pane_areas,
        rows: row_areas,
        framed: panes == 0,
    }
}

// ---------------------------------------------------------------------------------------------
// Header pieces
// ---------------------------------------------------------------------------------------------

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

fn status_style(status: Status) -> Style {
    Style::new().fg(match status {
        Status::Running => Color::Green,
        Status::Done => Color::Cyan,
        Status::Failed => Color::Red,
    })
}

/// `⠋ running`, `✓ done`, `✗ failed`.
fn status_text(status: Status, now: SystemTime) -> String {
    match status {
        Status::Running => {
            let secs = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
            format!("{} running", SPINNER[secs as usize % SPINNER.len()])
        }
        Status::Done => "✓ done".into(),
        Status::Failed => "✗ failed".into(),
    }
}

/// `0m41`, `1m20`, `1h05`.
pub fn format_elapsed(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}h{:02}", s / 3600, s % 3600 / 60)
    } else {
        format!("{}m{:02}", s / 60, s % 60)
    }
}

/// `type · model · description`, leaving out what is empty.
fn identity(agent: &Subagent) -> String {
    let meta = &agent.meta;
    let type_ = if meta.agent_type.is_empty() {
        "subagent"
    } else {
        &meta.agent_type
    };
    let mut parts = vec![type_];
    if !meta.model.is_empty() {
        parts.push(meta.model_short());
    }
    if !meta.description.is_empty() {
        parts.push(&meta.description);
    }
    parts.join(" · ")
}

fn draw_pane(frame: &mut Frame, slot: &Slot, area: Rect, now: SystemTime, command: bool) {
    let agent = slot.agent;
    let status = agent.status();
    let inner = Block::bordered().inner(area);
    let (lines, below) = shown_lines(agent, inner.width as usize, inner.height as usize);
    let mut right = format!(
        "{} {}",
        status_text(status, now),
        format_elapsed(agent.elapsed(now))
    );
    if agent.mode == PaneMode::MessagesOnly {
        right = format!("msgs · {right}");
    }
    if below > 0 {
        right = format!("↑{below} · {right}");
    }
    let inner_w = area.width.saturating_sub(2) as usize;
    let nest = if slot.depth > 0 { "↳ " } else { "" };
    let number = format!(" {} ", slot.number);
    // The number keeps its place at the start, then the status; the identity gives way. In a
    // pane too narrow for both, the status is what gets cut off.
    let left_w = inner_w.saturating_sub(width(&number) + width(&right) + 2);
    let mut left = fit(&format!("{nest}{}", identity(agent)), left_w);
    if !left.is_empty() {
        left.push(' ');
    }

    let border = if slot.focused && command {
        Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)
    } else {
        dim()
    };
    // The focused one's number is a badge, in the border's colour while it gets the keys.
    let number_style = if slot.focused && command {
        border.add_modifier(Modifier::REVERSED)
    } else if slot.focused {
        Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED)
    } else {
        Style::new().add_modifier(Modifier::BOLD)
    };
    let title = Line::from(vec![
        Span::styled(number, number_style),
        Span::raw(left),
        Span::styled(format!("{right} "), status_style(status)),
    ]);
    let block = Block::bordered().title(title).border_style(border);
    frame.render_widget(block, area);
    if inner.is_empty() {
        return;
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

/// The lines a pane `w` x `h` shows (the tail, or from its scroll position), and how many
/// lines lie below them.
fn shown_lines(agent: &Subagent, w: usize, h: usize) -> (Vec<Line<'static>>, usize) {
    let Some(top) = agent.scroll else {
        return (tail(body_lines(agent, w), h), 0);
    };
    let mut lines = all_lines(agent, w);
    let total = lines.len();
    let top = top.min(total.saturating_sub(h));
    let end = (top + h).min(total);
    lines.truncate(end);
    lines.drain(..top);
    (lines, total - end)
}

/// How many lines a pane `w` cells wide holds in all, to clamp scrolling.
pub fn content_len(agent: &Subagent, w: u16) -> usize {
    all_lines(agent, w as usize).len()
}

/// The text of each line a pane with content area `inner` shows, for selection.
pub fn shown_text(agent: &Subagent, inner: Rect) -> Vec<String> {
    let (lines, _) = shown_lines(agent, inner.width as usize, inner.height as usize);
    lines
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect()
}

/// `▸ number type · model · status · elapsed · description`, indented by nesting depth.
fn row_line(slot: &Slot, w: usize, now: SystemTime) -> Line<'static> {
    let agent = slot.agent;
    let status = agent.status();
    let meta = &agent.meta;
    let type_ = if meta.agent_type.is_empty() {
        "subagent"
    } else {
        &meta.agent_type
    };
    let mut parts = vec![type_.to_owned()];
    if !meta.model.is_empty() {
        parts.push(meta.model_short().to_owned());
    }
    parts.push(status_text(status, now));
    parts.push(format_elapsed(agent.elapsed(now)));
    if !meta.description.is_empty() {
        parts.push(meta.description.clone());
    }
    let lead = format!("{}▸ {} ", "  ".repeat(slot.depth), slot.number);
    let rest = fit(&parts.join(" · "), w.saturating_sub(width(&lead)));
    let text = lead + &rest;
    let mut style = status_style(status);
    if slot.focused {
        style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
    }
    Line::styled(text, style)
}

// ---------------------------------------------------------------------------------------------
// Body
// ---------------------------------------------------------------------------------------------

/// The last `height` lines.
fn tail(mut lines: Vec<Line<'static>>, height: usize) -> Vec<Line<'static>> {
    let extra = lines.len().saturating_sub(height);
    lines.drain(..extra);
    lines
}

/// The pane's content as lines of at most `w` cells. Only the end is ever shown, so items are
/// rendered from the newest backwards and stop once a screenful could be needed (`MAX_LINES`).
fn body_lines(agent: &Subagent, w: usize) -> Vec<Line<'static>> {
    /// More than any pane's height; extra lines are cut from the top by [`tail`].
    const MAX_LINES: usize = 400;
    let items: Vec<&Item> = agent.visible_items().collect();
    let mut chunks: Vec<Vec<Line<'static>>> = Vec::new();
    let mut count = 0;
    for item in items.iter().rev() {
        let lines = item_lines(item, w);
        count += lines.len();
        chunks.push(lines);
        if count >= MAX_LINES {
            break;
        }
    }
    chunks.into_iter().rev().flatten().collect()
}

/// All of the pane's content, for a pane scrolled back.
fn all_lines(agent: &Subagent, w: usize) -> Vec<Line<'static>> {
    agent
        .visible_items()
        .flat_map(|item| item_lines(item, w))
        .collect()
}

fn item_lines(item: &Item, w: usize) -> Vec<Line<'static>> {
    match item {
        Item::User(text) => prefixed("❯ ", dim(), text, dim(), w),
        Item::Text(text) => prefixed("● ", Style::new().fg(Color::White), text, Style::new(), w),
        Item::Thinking => vec![Line::styled(
            "✻ Thinking…",
            dim().add_modifier(Modifier::ITALIC),
        )],
        Item::Tool(call) => tool_lines(call, w),
        Item::Interrupted => vec![Line::styled("■ Interrupted", Style::new().fg(Color::Red))],
        Item::ApiError(text) => prefixed(
            "✗ ",
            Style::new().fg(Color::Red),
            &format!("API error: {text}"),
            Style::new().fg(Color::Red),
            w,
        ),
        Item::Compacted => vec![Line::styled("── conversation compacted ──", dim())],
    }
}

/// `bullet` then `text` wrapped, continuation lines indented under the text.
fn prefixed(
    bullet: &str,
    bullet_style: Style,
    text: &str,
    text_style: Style,
    w: usize,
) -> Vec<Line<'static>> {
    let text_w = w.saturating_sub(BODY_INDENT).max(1);
    wrap(text, text_w)
        .into_iter()
        .enumerate()
        .map(|(i, line)| {
            let lead = if i == 0 {
                Span::styled(bullet.to_owned(), bullet_style)
            } else {
                Span::raw(" ".repeat(BODY_INDENT))
            };
            Line::from(vec![lead, Span::styled(line, text_style)])
        })
        .collect()
}

fn tool_lines(call: &ToolCall, w: usize) -> Vec<Line<'static>> {
    let failed = call.result.as_ref().is_some_and(|r| r.is_error);
    let bullet = match (&call.result, failed) {
        (None, _) => dim(),
        (_, true) => Style::new().fg(Color::Red),
        _ => Style::new().fg(Color::Green),
    };
    let head = if call.target.is_empty() {
        call.name.clone()
    } else {
        format!("{}({})", call.name, call.target)
    };
    let mut lines = vec![Line::from(vec![
        Span::styled("● ", bullet),
        Span::styled(
            fit(&head, w.saturating_sub(BODY_INDENT)),
            Style::new().add_modifier(Modifier::BOLD),
        ),
    ])];
    let indent = " ".repeat(BODY_INDENT);
    let Some(result) = &call.result else {
        lines.push(Line::from(vec![
            Span::raw(format!("{indent}⎿ ")),
            Span::styled("running…", dim()),
        ]));
        return lines;
    };
    let style = if failed {
        Style::new().fg(Color::Red)
    } else {
        dim()
    };
    let summary = if result.summary.is_empty() {
        "(no output)"
    } else {
        &result.summary
    };
    lines.push(Line::styled(fit(&format!("{indent}⎿ {summary}"), w), style));
    // The result body, dim and indented under the summary.
    let body_indent = " ".repeat(BODY_INDENT + 3);
    for line in &result.body {
        let line = line.replace('\t', "    ");
        lines.push(Line::styled(fit(&format!("{body_indent}{line}"), w), dim()));
    }
    if result.body_more > 0 {
        lines.push(Line::styled(
            fit(&format!("{body_indent}… +{} lines", result.body_more), w),
            dim(),
        ));
    }
    lines
}

// ---------------------------------------------------------------------------------------------
// Text helpers
// ---------------------------------------------------------------------------------------------

/// Display width in cells.
fn width(s: &str) -> usize {
    Span::raw(s).width()
}

fn char_width(c: char) -> usize {
    Span::raw(c.to_string()).width()
}

/// Cuts `s` to `w` cells, ending in `…` if anything was dropped. Control characters become spaces.
pub(crate) fn fit(s: &str, w: usize) -> String {
    let s: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if width(&s) <= w {
        return s;
    }
    if w == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = char_width(c);
        if used + cw > w - 1 {
            break;
        }
        out.push(c);
        used += cw;
    }
    out.push('…');
    out
}

/// Word-wraps `text` to `w` cells, keeping its line breaks and each line's leading spaces
/// (continuation rows repeat them); over-long words are split.
pub(crate) fn wrap(text: &str, w: usize) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.trim_end().lines() {
        let raw = raw.replace('\t', "    ");
        let body = raw.trim_start_matches(' ');
        if body.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut indent = raw.len() - body.len();
        // An indent that leaves no room for text is dropped rather than looped on.
        if indent + 1 >= w {
            indent = 0;
        }
        let pad = " ".repeat(indent);
        let avail = w.saturating_sub(indent).max(1);
        let mut line = pad.clone();
        let mut used = 0;
        for word in body.split(' ') {
            let ww = width(word);
            let sep = usize::from(used > 0);
            if used > 0 && used + sep + ww > avail {
                out.push(std::mem::replace(&mut line, pad.clone()));
                used = 0;
            }
            if ww > avail {
                // Split the word across lines.
                for c in word.chars() {
                    let cw = char_width(c);
                    if used + cw > avail && used > 0 {
                        out.push(std::mem::replace(&mut line, pad.clone()));
                        used = 0;
                    }
                    line.push(c);
                    used += cw;
                }
                continue;
            }
            if used > 0 {
                line.push(' ');
                used += 1;
            }
            line.push_str(word);
            used += ww;
        }
        out.push(line);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subagent::Config;
    use crate::transcript::{Event, Meta, Record, ToolResult, Update, parse_line};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::UNIX_EPOCH;

    fn t(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_000_000 + secs)
    }

    fn rec(at: u64, event: Event) -> Record {
        Record {
            at: Some(t(at)),
            event,
        }
    }

    fn user(s: &str) -> Event {
        Event::User { text: s.into() }
    }

    fn text(s: &str) -> Event {
        Event::Text { text: s.into() }
    }

    fn call(id: &str, name: &str, target: &str) -> Event {
        Event::ToolCall {
            id: id.into(),
            name: name.into(),
            target: target.into(),
        }
    }

    fn result(id: &str, is_error: bool, summary: &str, body: &[&str], more: usize) -> Event {
        Event::ToolResult {
            id: id.into(),
            result: ToolResult {
                is_error,
                summary: summary.into(),
                body: body.iter().map(|s| s.to_string()).collect(),
                body_more: more,
            },
        }
    }

    fn agent(id: &str, agent_type: &str, desc: &str, depth: u32, finished: bool) -> Update {
        Update::Meta {
            agent_id: id.into(),
            meta: Meta {
                agent_type: agent_type.into(),
                description: desc.into(),
                model: "claude-opus-5-5".into(),
                spawn_depth: depth,
                finished,
                tool_use_id: format!("toolu_{id}"),
                ..Meta::default()
            },
        }
    }

    fn records(id: &str, recs: Vec<Record>) -> Update {
        Update::Records {
            agent_id: id.into(),
            records: recs,
        }
    }

    fn column(updates: Vec<Update>, now: u64) -> Column {
        let mut c = Column::new(Config::default());
        c.apply(updates, t(now));
        c
    }

    /// Renders the column into a `w` x `h` buffer, one string per line (trailing blanks trimmed).
    fn render(column: &Column, w: u16, h: u16, now: u64) -> Vec<String> {
        render_at(column, w, h, t(now))
    }

    fn render_at(column: &Column, w: u16, h: u16, now: SystemTime) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| draw(f, column, f.area(), now, true))
            .unwrap();
        let buf = terminal.backend().buffer();
        (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    fn show(lines: &[String]) -> String {
        lines.join("\n")
    }

    #[test]
    fn empty_column_shows_a_hint() {
        let c = Column::new(Config::default());
        let out = render(&c, 30, 5, 0);
        assert!(out[0].contains("subagents"), "{}", show(&out));
        assert!(out[1].contains("no subagents yet"), "{}", show(&out));
    }

    #[test]
    fn running_pane_with_a_tool_awaiting_its_result() {
        let c = column(
            vec![
                agent("a", "architect", "Design the parser", 1, false),
                records(
                    "a",
                    vec![
                        rec(0, user("Fix the parser.")),
                        rec(1, text("Looking at the code.")),
                        rec(2, Event::Thinking),
                        rec(3, call("r", "Read", "src/parser.rs")),
                        rec(4, result("r", false, "Read 214 lines", &[], 0)),
                        rec(5, call("g", "Bash", "cargo test")),
                    ],
                ),
            ],
            80,
        );
        let out = render(&c, 60, 14, 80);
        println!("{}", show(&out));
        assert!(out[0].starts_with("┌ 1 architect · opus · Design the parser"));
        assert!(out[0].contains("running 1m20"), "{}", show(&out));
        let body = show(&out);
        assert!(body.contains("❯ Fix the parser."));
        assert!(body.contains("● Looking at the code."));
        assert!(body.contains("✻ Thinking…"));
        assert!(body.contains("● Read(src/parser.rs)"));
        assert!(body.contains("  ⎿ Read 214 lines"));
        assert!(body.contains("● Bash(cargo test)"));
        assert!(body.contains("  ⎿ running…"));
    }

    #[test]
    fn done_pane_with_an_error_result_and_clipped_body() {
        let c = column(
            vec![
                agent("a", "builder", "Build it", 1, true),
                records(
                    "a",
                    vec![
                        rec(0, user("Go.")),
                        rec(1, call("b", "Bash", "cargo build")),
                        rec(
                            2,
                            result("b", true, "error[E0425]", &["line one", "line two"], 7),
                        ),
                        rec(41, text("Done, with a failure noted.")),
                    ],
                ),
            ],
            50,
        );
        let out = render(&c, 50, 12, 50);
        println!("{}", show(&out));
        assert!(out[0].contains("✓ done 0m41"), "{}", show(&out));
        let body = show(&out);
        assert!(body.contains("  ⎿ error[E0425]"));
        assert!(body.contains("     line one"));
        assert!(body.contains("     … +7 lines"));
        // The error result is drawn red.
        let mut terminal = Terminal::new(TestBackend::new(50, 12)).unwrap();
        terminal
            .draw(|f| draw(f, &c, f.area(), t(50), true))
            .unwrap();
        let buf = terminal.backend().buffer();
        let y = out.iter().position(|l| l.contains("⎿ error")).unwrap() as u16;
        let x = out[y as usize].find("error").unwrap() as u16;
        assert_eq!(buf[(x, y)].fg, Color::Red);
    }

    #[test]
    fn messages_only_hides_thinking_and_tools() {
        let mut c = column(
            vec![
                agent("a", "builder", "Build it", 1, false),
                records(
                    "a",
                    vec![
                        rec(0, user("Go.")),
                        rec(1, Event::Thinking),
                        rec(2, call("b", "Bash", "cargo build")),
                        rec(3, text("All good.")),
                    ],
                ),
            ],
            10,
        );
        c.focus_next();
        c.toggle_focused_mode();
        let out = render(&c, 50, 10, 10);
        println!("{}", show(&out));
        let body = show(&out);
        assert!(body.contains("msgs · "), "{body}");
        assert!(body.contains("❯ Go."));
        assert!(body.contains("● All good."));
        assert!(!body.contains("Thinking"));
        assert!(!body.contains("Bash"));
        // The focused pane has the highlighted border.
        let mut terminal = Terminal::new(TestBackend::new(50, 10)).unwrap();
        terminal
            .draw(|f| draw(f, &c, f.area(), t(10), true))
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(0, 0)].fg, Color::Yellow);
    }

    #[test]
    fn collapsed_rows_are_indented_by_depth() {
        // Five agents: the three most recent get panes, the older two (one nested) are rows.
        let mut updates = Vec::new();
        for (id, depth, start) in [
            ("a", 1, 0),
            ("b", 2, 1),
            ("c", 1, 100),
            ("d", 1, 101),
            ("e", 1, 102),
        ] {
            updates.push(agent(id, "builder", &format!("task {id}"), depth, false));
            updates.push(records(
                id,
                vec![rec(start, user("go")), rec(start + 1, text("hi"))],
            ));
        }
        let c = column(updates, 110);
        let out = render(&c, 60, 22, 110);
        println!("{}", show(&out));
        let rows: Vec<&String> = out.iter().filter(|l| l.contains('▸')).collect();
        assert_eq!(rows.len(), 2, "{}", show(&out));
        assert!(rows[0].starts_with("▸ 1 builder · opus · "), "{}", rows[0]);
        assert!(rows[0].ends_with("task a"));
        // Its parent isn't known: indented, but numbered as top level.
        assert!(
            rows[1].starts_with("  ▸ 2 builder"),
            "nested row indented: {}",
            rows[1]
        );
        // The rows sit below the panes.
        let last_pane = out.iter().rposition(|l| l.starts_with('└')).unwrap();
        let first_row = out.iter().position(|l| l.contains('▸')).unwrap();
        assert!(last_pane < first_row);
    }

    #[test]
    fn a_number_shows_in_the_title_and_the_row_and_stands_out_when_focused() {
        let mut updates = Vec::new();
        for (id, start) in [("a", 0), ("b", 100), ("c", 101), ("d", 102)] {
            updates.push(agent(id, "builder", &format!("task {id}"), 1, false));
            updates.push(records(id, vec![rec(start, user("go"))]));
        }
        let mut c = column(updates, 110);
        let title = |out: &[String], n: &str| {
            let start = format!("┌ {n} builder · opus · task ");
            out.iter().any(|l| l.starts_with(&start))
        };
        let out = render(&c, 60, 20, 110);
        println!("{}", show(&out));
        assert!(out[19].starts_with("▸ 1 builder"), "{}", show(&out));
        assert!(title(&out, "2") && title(&out, "3") && title(&out, "4"));

        // Focused: the row's subagent moves up under the same number, and another drops.
        c.set_focus(Some("a"));
        let out = render(&c, 60, 20, 110);
        println!("{}", show(&out));
        assert!(title(&out, "1"), "{}", show(&out));
        assert!(out[19].starts_with("▸ 2 builder"), "{}", show(&out));

        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal
            .draw(|f| draw(f, &c, f.area(), t(110), true))
            .unwrap();
        let buf = terminal.backend().buffer();
        // " 1 " at the start of the focused title, reversed in the border's colour.
        for x in 1..4 {
            assert!(buf[(x, 0)].modifier.contains(Modifier::REVERSED), "{x}");
            assert_eq!(buf[(x, 0)].fg, Color::Yellow);
        }
        assert!(!buf[(4, 0)].modifier.contains(Modifier::REVERSED));
        let other = out.iter().position(|l| l.starts_with("┌ 3 ")).unwrap() as u16;
        assert!(!buf[(2, other)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn a_narrow_column_clips_the_description_and_keeps_the_number() {
        let mut updates = Vec::new();
        for (id, start) in [("a", 0), ("b", 100), ("c", 101), ("d", 102)] {
            updates.push(agent(id, "builder", "a long description", 1, false));
            updates.push(records(id, vec![rec(start, user("go"))]));
        }
        let c = column(updates, 110);
        for w in [40, 24, 16, 8, 5] {
            let out = render(&c, w, 20, 110);
            println!("{}", show(&out));
            assert!(out[0].starts_with("┌ 2"), "width {w}: {}", show(&out));
            assert!(out[19].starts_with("▸ 1"), "width {w}: {}", show(&out));
        }
        let out = render(&c, 40, 20, 110);
        assert!(out[0].contains("opus · a… "), "{}", show(&out));
        assert!(out[0].contains("running 0m10"), "{}", show(&out));
    }

    #[test]
    fn long_content_follows_the_tail() {
        let recs: Vec<Record> = (0..30)
            .map(|i| rec(i, text(&format!("message number {i}"))))
            .collect();
        let c = column(
            vec![
                agent("a", "builder", "Chatty", 1, false),
                records("a", recs),
            ],
            40,
        );
        let out = render(&c, 40, 8, 40);
        println!("{}", show(&out));
        let body = show(&out);
        assert!(body.contains("message number 29"));
        assert!(body.contains("message number 24"));
        assert!(!body.contains("message number 23"));
        assert!(!body.contains("message number 0"));
        // The newest line is at the bottom of the pane.
        assert!(out[6].contains("message number 29"), "{body}");
    }

    #[test]
    fn a_scrolled_pane_stays_put_and_says_how_far_back_it_is() {
        let recs: Vec<Record> = (0..30)
            .map(|i| rec(i, text(&format!("message number {i}"))))
            .collect();
        let mut c = column(
            vec![
                agent("a", "builder", "Chatty", 1, false),
                records("a", recs),
            ],
            40,
        );
        // 30 lines in a 6-line content area (8 rows with the border).
        let agent_ref = c.get("a").unwrap();
        assert_eq!(content_len(agent_ref, 38), 30);
        let top = crate::mouse::scroll_top(None, -3, 30, 6);
        assert_eq!(top, Some(21));
        c.set_scroll("a", top);
        let out = render(&c, 40, 8, 40);
        println!("{}", show(&out));
        assert!(out[0].contains("↑3 · "), "{}", show(&out));
        assert!(out[1].contains("message number 21"), "{}", show(&out));
        assert!(out[6].contains("message number 26"), "{}", show(&out));
        // New lines arrive below; the view doesn't move.
        c.apply(
            vec![records("a", vec![rec(41, text("message number 30"))])],
            t(41),
        );
        let out = render(&c, 40, 8, 41);
        assert!(out[1].contains("message number 21"), "{}", show(&out));
        assert!(out[0].contains("↑4 · "), "{}", show(&out));
        // What a selection reads is what is shown.
        let region = &regions(&c, Rect::new(0, 0, 40, 8), t(41))[0];
        let shown = shown_text(c.get("a").unwrap(), region.inner());
        assert_eq!(shown.len(), 6);
        assert_eq!(shown[0], "● message number 21");
        // Back to the tail.
        c.set_scroll("a", None);
        let out = render(&c, 40, 8, 41);
        assert!(!out[0].contains('↑'), "{}", show(&out));
        assert!(out[6].contains("message number 30"), "{}", show(&out));
    }

    #[test]
    fn regions_match_what_is_drawn() {
        let mut updates = Vec::new();
        for (id, start) in [("a", 0), ("b", 100), ("c", 101), ("d", 102)] {
            updates.push(agent(id, "builder", &format!("task {id}"), 1, false));
            updates.push(records(id, vec![rec(start, user("go"))]));
        }
        let c = column(updates, 110);
        let area = Rect::new(10, 2, 40, 20);
        let regions = regions(&c, area, t(110));
        let panes: Vec<&Region> = regions.iter().filter(|r| r.pane).collect();
        let rows: Vec<&Region> = regions.iter().filter(|r| !r.pane).collect();
        assert_eq!(panes.len(), 3);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "a");
        assert_eq!(rows[0].area, Rect::new(10, 21, 40, 1));
        assert_eq!(panes[0].area.y, 2);
        assert_eq!(panes[0].inner(), Block::bordered().inner(panes[0].area));
        let out = render(&c, 50, 22, 110);
        assert!(out[21].contains("▸ 1 builder"), "{}", show(&out));
        // Panes tile the space above the rows.
        assert_eq!(panes[2].area.bottom(), 21);
    }

    #[test]
    fn long_text_wraps_and_targets_are_clipped() {
        let c = column(
            vec![
                agent("a", "builder", "Wrap", 1, false),
                records(
                    "a",
                    vec![
                        rec(0, text("one two three four five six seven eight nine ten")),
                        rec(
                            1,
                            call("r", "Read", "some/very/long/path/that/does/not/fit.rs"),
                        ),
                    ],
                ),
            ],
            5,
        );
        let out = render(&c, 24, 10, 5);
        println!("{}", show(&out));
        assert!(
            out[1].starts_with("│● one two three four "),
            "{}",
            show(&out)
        );
        assert!(out[2].starts_with("│  "), "continuation is indented");
        assert!(show(&out).contains("…"), "target clipped");
        assert!(out.iter().all(|l| width(l) <= 24));
    }

    #[test]
    fn fixture_transcript_renders() {
        let meta = Meta::parse(include_str!("../tests/fixtures/agent-meta.json")).unwrap();
        let recs: Vec<Record> = include_str!("../tests/fixtures/subagent-basic.jsonl")
            .lines()
            .flat_map(parse_line)
            .collect();
        let last = recs.iter().filter_map(|r| r.at).max().unwrap();
        let mut c = Column::new(Config::default());
        c.apply(
            vec![
                Update::Meta {
                    agent_id: "a1".into(),
                    meta,
                },
                Update::Records {
                    agent_id: "a1".into(),
                    records: recs,
                },
            ],
            last,
        );
        let mut terminal = Terminal::new(TestBackend::new(60, 40)).unwrap();
        terminal
            .draw(|f| draw(f, &c, f.area(), last, true))
            .unwrap();
        let buf = terminal.backend().buffer();
        let out: Vec<String> = (0..40)
            .map(|y| (0..60).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect();
        println!("{}", out.join("\n"));
        assert!(out[0].contains("architect · opus · Design the parser"));
        assert!(out.iter().any(|l| l.contains("● Read(")));
    }

    /// `WI_SUBAGENTS_DIR=<...>/subagents cargo test real_session_renders -- --ignored --nocapture`
    #[test]
    #[ignore = "reads a real ~/.claude session folder named by WI_SUBAGENTS_DIR"]
    fn real_session_renders() {
        let dir = std::env::var("WI_SUBAGENTS_DIR").expect("WI_SUBAGENTS_DIR");
        let mut watcher = crate::transcript::SessionWatcher::new(dir);
        let mut c = Column::new(Config::default());
        let now = SystemTime::now();
        assert!(c.sync(&mut watcher, now), "nothing found");
        // Replay as of just after the last activity, so recent agents show as panes.
        let now = c
            .agents()
            .iter()
            .filter_map(|a| a.last_activity)
            .max()
            .map_or(now, |t| t + Duration::from_secs(5));
        let out = render_at(&c, 90, 50, now);
        println!("{}", out.join("\n"));
    }

    #[test]
    fn wrap_keeps_indentation() {
        assert_eq!(
            wrap("fn a() {\n    let x = 1;\n}", 20),
            vec!["fn a() {", "    let x = 1;", "}"]
        );
        // Continuation rows keep the indent.
        assert_eq!(wrap("  aaa bbb ccc", 9), vec!["  aaa bbb", "  ccc"]);
        // An indent wider than the pane is dropped, and nothing loops.
        assert_eq!(wrap("        abcdef", 4), vec!["abcd", "ef"]);
        assert_eq!(wrap("   x", 1), vec!["x"]);
        // A line of only spaces is an empty row.
        assert_eq!(wrap("a\n    \nb", 10), vec!["a", "", "b"]);
    }

    #[test]
    fn elapsed_format() {
        assert_eq!(format_elapsed(Duration::from_secs(41)), "0m41");
        assert_eq!(format_elapsed(Duration::from_secs(80)), "1m20");
        assert_eq!(format_elapsed(Duration::from_secs(3900)), "1h05");
    }

    #[test]
    fn fit_and_wrap_respect_width() {
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit("abc", 4), "abc");
        assert_eq!(fit("abc", 0), "");
        assert_eq!(wrap("aaaaaaa bb", 4), vec!["aaaa", "aaa", "bb"]);
        assert_eq!(wrap("a\n\nb", 4), vec!["a", "", "b"]);
    }
}
