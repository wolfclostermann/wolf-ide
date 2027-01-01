//! Drawing a viewer (SPEC §4.1 "Viewer"), over the main pane or as a pane of its own.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::markdown::clean;
use crate::subagent_view::fit;
use crate::viewer::{Page, Viewer};

/// What its title starts with: the file, or `files` for the list, and whose it is.
pub fn name(viewer: &Viewer) -> String {
    let what = match viewer.page() {
        Page::List { .. } => "files",
        Page::File(shown) => shown.name(),
    };
    format!("{} · {}", clean(what), clean(&viewer.owner().title))
}

/// Draw `viewer` in `area` inside a border of the style `border`, with `note` at the end of its title.
pub fn draw(frame: &mut Frame, viewer: &Viewer, area: Rect, border: Style, note: Option<&str>) {
    frame.render_widget(Clear, area);
    let (lines, above, below) = viewer.visible();
    let mut position = String::new();
    if above > 0 {
        position.push_str(&format!(" ↑{above}"));
    }
    if below > 0 {
        position.push_str(&format!(" ↓{below}"));
    }
    if !position.is_empty() {
        position = format!("·{position} ");
    }
    let note = note.map_or(String::new(), |note| format!("· {note} "));
    // The position stays in sight: the names give way.
    let taken = Line::raw(&position).width() + Line::raw(&note).width();
    let room = usize::from(area.width).saturating_sub(4 + taken);
    let name = fit(&name(viewer), room);
    let title = Line::from(vec![
        Span::raw(format!(" {name} {position}")),
        Span::styled(note, Style::new().fg(Color::Yellow)),
    ]);
    let block = Block::bordered().title(title).border_style(border);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    match viewer.page() {
        Page::File(_) => frame.render_widget(Paragraph::new(lines.to_vec()), inner),
        Page::List { names, selected } => {
            let height = usize::from(inner.height);
            let top = (selected + 1).saturating_sub(height);
            let width = usize::from(inner.width);
            let rows = names.iter().enumerate().skip(top).take(height);
            let rows: Vec<Line> = rows
                .map(|(i, name)| {
                    let name = fit(&clean(name), width);
                    if i == *selected {
                        let style = Style::new()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::REVERSED);
                        Line::styled(format!("{name:width$}"), style)
                    } else {
                        Line::raw(name)
                    }
                })
                .collect();
            frame.render_widget(Paragraph::new(rows), inner);
        }
    }
}
