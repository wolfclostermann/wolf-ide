//! Drawing the viewer over the main pane (SPEC §4.1 "Viewer"). It is the focused pane while it is
//! open, so its border is yellow.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::markdown::clean;
use crate::subagent_view::fit;
use crate::viewer::{Page, Viewer};

pub fn draw(frame: &mut Frame, viewer: &Viewer, area: Rect) {
    frame.render_widget(Clear, area);
    let (lines, above, below) = viewer.visible();
    let what = match viewer.page() {
        Page::List { .. } => "files",
        Page::File(shown) => shown.name(),
    };
    let title = &viewer.owner().title;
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
    // The position stays in sight: the names give way.
    let room = usize::from(area.width).saturating_sub(4 + Line::raw(&position).width());
    let name = fit(&format!("{} · {}", clean(what), clean(title)), room);
    let block = Block::bordered()
        .title(format!(" {name} {position}"))
        .border_style(Style::new().fg(Color::Yellow));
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
