//! Drawing the new-task form over the panes (SPEC §4.4 "New-task form").

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::form::text::TextField;
use crate::form::{Field, Form, LIST_ROWS, Named, Scanning, written};
use crate::subagent_view::{fit, wrap};

/// The widest the form gets, border included.
const WIDTH: u16 = 76;
/// The columns left of a field: the focus mark and the label.
const LABEL: usize = 10;
/// The fewest rows the summary takes.
const SUMMARY_ROWS: usize = 3;

pub const KEYS: &str = "Tab/Shift+Tab move · Ctrl-s create · Esc cancel";

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

/// The cells of a field in a form drawn in `area`.
fn field_width(area: Rect) -> usize {
    let inner = usize::from(area.width.min(WIDTH).saturating_sub(2));
    inner.saturating_sub(LABEL + 1).max(1)
}

/// The cells a line of text is wrapped at, leaving one for the cursor.
pub fn text_width(area: Rect) -> usize {
    field_width(area).saturating_sub(1).max(1)
}

/// The form's lines, before any scrolling.
struct Body {
    lines: Vec<Line<'static>>,
    /// The line to keep in view: the cursor's, or the focused one.
    focus: usize,
    /// Where the terminal's cursor goes: line and cell of a field.
    cursor: Option<(usize, usize)>,
    focused: Field,
}

impl Body {
    fn label(&self, field: Field, label: &str) -> Span<'static> {
        if self.focused == field {
            let style = Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD);
            Span::styled(format!("▸{label:<w$}", w = LABEL - 1), style)
        } else {
            Span::styled(format!(" {label:<w$}", w = LABEL - 1), dim())
        }
    }

    fn row(&mut self, label: Span<'static>, content: Vec<Span<'static>>) {
        let mut line = Line::from(label);
        line.spans.extend(content);
        self.lines.push(line);
    }

    /// A line under a field, in its column.
    fn note(&mut self, text: &str, width: usize, style: Style) {
        for part in wrap(text, width) {
            let indent = Span::raw(" ".repeat(LABEL));
            self.row(indent, vec![Span::styled(part, style)]);
        }
    }

    fn single(&mut self, field: Field, label: &str, text: &TextField, width: usize) {
        let label = self.label(field, label);
        let (shown, col) = text.scrolled(width);
        if self.focused == field {
            self.focus = self.lines.len();
            self.cursor = Some((self.focus, col));
        }
        let shown = fit(shown, width);
        self.row(label, vec![Span::raw(shown)]);
    }

    fn summary(&mut self, text: &TextField, width: usize) {
        let (row, col) = text.position(width);
        let start = self.lines.len();
        let mut label = self.label(Field::Summary, "Summary");
        let rows = text.rows(width);
        for i in 0..rows.len().max(SUMMARY_ROWS) {
            let shown = rows.get(i).map_or("", |r| &text.text()[r.clone()]);
            self.row(label, vec![Span::raw(shown.to_string())]);
            label = Span::raw(" ".repeat(LABEL));
        }
        if self.focused == Field::Summary {
            self.focus = start + row;
            self.cursor = Some((self.focus, col));
        }
    }
}

fn repo_list(body: &mut Body, form: &Form, width: usize) {
    let new = form.named() == Named::New;
    let items = form.items();
    let mut label = body.label(Field::Repos, "Repos");
    let mut add = |body: &mut Body, content: Vec<Span<'static>>| {
        let label = std::mem::replace(&mut label, Span::raw(" ".repeat(LABEL)));
        body.row(label, content);
    };
    let row = form.row();
    let first = row
        .saturating_sub(LIST_ROWS / 2)
        .min(items.len().saturating_sub(LIST_ROWS));
    if first > 0 {
        add(body, vec![Span::styled(format!("↑ {first} more"), dim())]);
    }
    for (i, item) in items.iter().enumerate().skip(first).take(LIST_ROWS) {
        let mark = if item.picked { "[x] " } else { "[ ] " };
        let mut content = vec![Span::raw(mark)];
        let name = fit(&item.name, width.saturating_sub(mark.len()));
        let used = mark.len() + Span::raw(name.as_str()).width();
        let current = body.focused == Field::Repos && i == row;
        let style = if current {
            Style::new()
                .fg(Color::Yellow)
                .add_modifier(Modifier::REVERSED)
        } else {
            Style::new()
        };
        content.push(Span::styled(name, style));
        if let Some(path) = &item.path {
            let room = width.saturating_sub(used + 2);
            if room > 4 {
                content.push(Span::raw("  "));
                content.push(Span::styled(fit(path, room), dim()));
            }
        }
        if current {
            body.focus = body.lines.len();
        }
        add(body, content);
    }
    let below = items.len().saturating_sub(first + LIST_ROWS);
    if below > 0 {
        add(body, vec![Span::styled(format!("↓ {below} more"), dim())]);
    }
    let note = match form.named() {
        Named::Nothing => Some("name a project first".to_string()),
        Named::Existing(_) if items.is_empty() => Some("the project has none".to_string()),
        Named::Existing(_) => None,
        Named::New => {
            let root = written(form.root());
            match form.scanning() {
                Scanning::NotStarted => Some(format!("repos under {root} are listed here")),
                Scanning::Running => Some(format!("scanning {root} …")),
                Scanning::Done if items.is_empty() => Some(format!("no git repos under {root}")),
                Scanning::Done => None,
            }
        }
    };
    if let Some(note) = note {
        for part in wrap(&note, width) {
            add(body, vec![Span::styled(part, dim())]);
        }
    }
    if new {
        body.single(Field::Path, "Add path", &form.path, width);
    }
}

fn body(form: &Form, width: usize) -> Body {
    let mut body = Body {
        lines: Vec::new(),
        focus: 0,
        cursor: None,
        focused: form.focus(),
    };
    let text_width = width.saturating_sub(1).max(1);

    body.single(Field::Project, "Project", &form.project, width);
    let note = match form.named() {
        _ if form.project_locked() => "created; only the task is left".to_string(),
        Named::Nothing => "↑↓ picks an existing one, a new name creates one".to_string(),
        Named::Existing(p) => format!("existing project ({}) · ↑↓ others", p.slug),
        Named::New => "new project: choose its repos below".to_string(),
    };
    body.note(&note, width, dim());
    body.lines.push(Line::default());

    body.single(Field::Name, "Name", &form.name, width);
    if form.task_name_taken() {
        let note = "a task has this name already; this one gets its own folder";
        body.note(note, width, Style::new().fg(Color::Yellow));
    }
    body.lines.push(Line::default());

    body.summary(&form.summary, text_width);
    body.lines.push(Line::default());

    repo_list(&mut body, form, width);
    body.lines.push(Line::default());

    let button = if form.saving() {
        Span::raw("Saving…").yellow()
    } else if form.focus() == Field::Create {
        body.focus = body.lines.len();
        Span::raw("[ Create ]").yellow().reversed()
    } else {
        Span::raw("[ Create ]")
    };
    body.row(Span::raw(" ".repeat(LABEL)), vec![button]);
    body
}

/// What the focused field's keys do.
fn field_hint(focus: Field) -> &'static str {
    match focus {
        Field::Project => "↑↓ existing projects · Enter next",
        Field::Name => "Enter next",
        Field::Summary => "Enter new line",
        Field::Repos => "Space picks · ↑↓ move · Enter next",
        Field::Path => "Enter adds the repo at this path",
        Field::Create => "Enter creates the task",
    }
}

/// The lines kept below the fields: what went wrong or is asked, then the keys.
fn footer(form: &Form, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let message = if form.confirming_close() {
        Some(("Esc again to discard what you typed", Color::Yellow))
    } else {
        form.error().map(|e| (e, Color::Red))
    };
    if let Some((message, color)) = message {
        let style = Style::new().fg(color).add_modifier(Modifier::BOLD);
        let parts = wrap(message, width).into_iter().take(4);
        lines.extend(parts.map(|p| Line::styled(format!(" {p}"), style)));
    }
    for hint in [field_hint(form.focus()), KEYS] {
        lines.push(Line::styled(format!(" {hint}"), dim()));
    }
    lines
}

/// Draw the form in `area`, the panes' space.
pub fn draw(frame: &mut Frame, form: &Form, area: Rect) {
    if area.is_empty() {
        return;
    }
    let width = area.width.min(WIDTH);
    let field = field_width(area);
    let body = body(form, field);
    let footer = footer(form, usize::from(width.saturating_sub(4)).max(1));
    let wanted = body.lines.len() + footer.len() + 2;
    let height = u16::try_from(wanted).map_or(area.height, |h| h.min(area.height));
    let place = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height).min(2),
        width,
        height,
    };
    frame.render_widget(Clear, place);
    let block = Block::bordered()
        .title(" new task ")
        .border_style(Style::new().fg(Color::Yellow));
    let inner = block.inner(place);
    frame.render_widget(block, place);
    if inner.is_empty() {
        return;
    }

    // The footer gives way before the last line of the fields does.
    let rows = usize::from(inner.height);
    let footer_rows = footer.len().min(rows - 1);
    let body_rows = rows - footer_rows;
    // One line more than the focused one where there is one: its note.
    let through = (body.focus + 2).min(body.lines.len());
    let top = through
        .saturating_sub(body_rows)
        .min(body.focus)
        .min(body.lines.len().saturating_sub(body_rows));
    let shown: Vec<Line> = body.lines.into_iter().skip(top).take(body_rows).collect();
    let body_area = Rect {
        height: body_rows as u16,
        ..inner
    };
    frame.render_widget(Paragraph::new(shown), body_area);
    let footer_area = Rect {
        y: body_area.bottom(),
        height: footer_rows as u16,
        ..inner
    };
    frame.render_widget(Paragraph::new(footer), footer_area);

    if let Some((line, col)) = body.cursor
        && !form.saving()
        && (top..top + body_rows).contains(&line)
    {
        let x = usize::from(inner.x) + LABEL + col;
        if x < usize::from(inner.right()) {
            let y = inner.y + (line - top) as u16;
            frame.set_cursor_position(Position::new(x as u16, y));
        }
    }
}
