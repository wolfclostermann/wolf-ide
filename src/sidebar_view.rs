//! Drawing the sidebar and the preview of the selected task (SPEC §4.3).

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::app::WorkspaceId;
use crate::markdown;
use crate::sidebar::{Kind, Row, Sidebar};
use crate::subagent_view::{fit, wrap};
use crate::term::Status;
use crate::tracker::{Project, Task};

/// The most of a task's text that the preview renders.
const PREVIEW_BYTES: usize = 32 * 1024;

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

/// Draw the sidebar. `focused` says it gets the keys, in COMMAND or (`command` false) once back
/// in it; `shown` is the workspace in the main pane, if any.
pub fn draw(
    frame: &mut Frame,
    sidebar: &Sidebar,
    area: Rect,
    shown: Option<WorkspaceId>,
    focused: bool,
    command: bool,
) {
    if area.is_empty() {
        return;
    }
    // In a narrow window it lies over the panes.
    frame.render_widget(Clear, area);
    let border = if focused && command {
        Style::new().fg(Color::Yellow)
    } else {
        dim()
    };
    let block = Block::bordered().title(" sidebar ").border_style(border);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let width = usize::from(inner.width);
    let rows = sidebar.rows().iter().enumerate().skip(sidebar.top());
    for ((i, row), y) in rows.zip(inner.top()..inner.bottom()) {
        let mut line = row_line(row, shown.is_some() && row.workspace == shown, width);
        if focused && sidebar.selected() == Some(i) {
            let mut style = Style::new().add_modifier(Modifier::REVERSED);
            if command {
                style = style.fg(Color::Yellow);
            }
            let used = line.width();
            line.push_span(" ".repeat(width.saturating_sub(used)));
            for span in &mut line.spans {
                span.style = style;
            }
        }
        frame.render_widget(line, Rect::new(inner.x, y, inner.width, 1));
    }
}

fn row_line(row: &Row, shown: bool, width: usize) -> Line<'static> {
    let status = || {
        if row.opening {
            Span::styled("◌ ", Style::new().fg(Color::Yellow))
        } else {
            match row.status {
                Some(Status::Working) => Span::styled("● ", Style::new().fg(Color::Green)),
                Some(Status::Exited) => Span::styled("× ", Style::new().fg(Color::Red)),
                Some(Status::Idle) | None => Span::styled("○ ", dim()),
            }
        }
    };
    let (lead, style) = match row.kind {
        Kind::Project { folded } => (
            vec![Span::raw(if folded { "▸ " } else { "▾ " })],
            Style::new().add_modifier(Modifier::BOLD),
        ),
        Kind::Task | Kind::Agent => (vec![Span::raw("  "), status()], Style::new()),
        // Further in than the task or agent it belongs to.
        Kind::Pane => (vec![Span::raw("    "), status()], Style::new()),
        Kind::Heading => (Vec::new(), dim().add_modifier(Modifier::BOLD)),
    };
    let mut line = Line::from(lead);
    let mark = match (shown, row.hidden) {
        (true, _) => " ◀",
        (false, true) => " ◁",
        (false, false) => "",
    };
    let room = width.saturating_sub(line.width() + Span::raw(mark).width());
    line.push_span(Span::styled(fit(&row.title, room), style));
    line.push_span(Span::raw(mark));
    line
}

/// Draw the preview of `task` in `area`, over the main pane.
pub fn draw_preview(frame: &mut Frame, project: &Project, task: &Task, area: Rect) {
    frame.render_widget(Clear, area);
    let block = Block::bordered()
        .title(Line::from(" preview "))
        .border_style(dim());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let lines = preview_lines(
        project,
        task,
        usize::from(inner.width),
        usize::from(inner.height),
    );
    frame.render_widget(Paragraph::new(lines), inner);
}

/// The task's title, what its front matter says, then its text: the first `height` lines of it,
/// `width` cells wide.
fn preview_lines(
    project: &Project,
    task: &Task,
    width: usize,
    height: usize,
) -> Vec<Line<'static>> {
    let doc = &task.doc;
    let mut facts = vec![project.doc.title.clone()];
    if let Some(priority) = doc.priority {
        facts.push(format!("priority {priority}"));
    }
    if !doc.repos.is_empty() {
        let names: Vec<_> = doc.repos.iter().map(|r| r.name.as_str()).collect();
        facts.push(format!("repos {}", names.join(", ")));
    }
    if doc.progress.total > 0 {
        facts.push(format!("{}/{} done", doc.progress.done, doc.progress.total));
    }
    let mut lines: Vec<Line> = wrap(&doc.title, width)
        .into_iter()
        .map(|l| Line::from(l.bold()))
        .collect();
    lines.extend(
        wrap(&facts.join(" · "), width)
            .into_iter()
            .map(|l| Line::styled(l, dim())),
    );
    lines.push(Line::default());

    if lines.len() < height {
        lines.extend(markdown::render_body(start_of(&doc.body), width));
    }
    lines.truncate(height);
    lines
}

/// As much of `body` as a preview could need, so that a long file costs no more to draw.
fn start_of(body: &str) -> &str {
    if body.len() <= PREVIEW_BYTES {
        return body;
    }
    let end = body.floor_char_boundary(PREVIEW_BYTES);
    &body[..body[..end].rfind('\n').map_or(end, |at| at + 1)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sidebar::tests::project;
    use crate::sidebar::{Open, OpenPane};
    use crate::tiling::PaneId;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn screen(terminal: &Terminal<TestBackend>) -> Vec<String> {
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                let line: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
                line.trim_end().to_string()
            })
            .collect()
    }

    fn sample() -> Sidebar {
        let pane = |name: &str, status| OpenPane {
            id: PaneId::next(),
            name: name.to_string(),
            status,
        };
        let mut sidebar = Sidebar::default();
        sidebar.set_height(11);
        sidebar.set_projects(vec![
            project(
                "Kroak Time",
                &[("Add the export of every report", "a"), ("Fix sync", "b")],
            ),
            project("wolf-ide", &[("Sidebar", "c")]),
        ]);
        sidebar.set_open(vec![
            Open {
                id: WorkspaceId(0),
                name: "wolf-ide".into(),
                task: None,
                status: Status::Working,
                hidden: false,
                panes: vec![
                    pane("pwsh", Status::Idle),
                    pane("a long name for it", Status::Working),
                ],
            },
            Open {
                id: WorkspaceId(1),
                name: "scratch".into(),
                task: None,
                status: Status::Idle,
                hidden: true,
                panes: vec![pane("zsh 2", Status::Idle)],
            },
            Open {
                id: WorkspaceId(2),
                name: "a name too long for it".into(),
                task: None,
                status: Status::Exited,
                hidden: true,
                panes: Vec::new(),
            },
        ]);
        sidebar
    }

    #[test]
    fn rows_show_folding_status_the_shown_workspace_and_clip_long_titles() {
        let mut sidebar = sample();
        sidebar.select(3);
        sidebar.toggle_fold();
        let mut terminal = Terminal::new(TestBackend::new(24, 13)).unwrap();
        terminal
            .draw(|f| draw(f, &sidebar, f.area(), Some(WorkspaceId(0)), true, true))
            .unwrap();
        assert_eq!(
            screen(&terminal),
            [
                "┌ sidebar ─────────────┐",
                "│▾ Kroak Time          │",
                "│  ○ Add the export of…│",
                "│  ○ Fix sync          │",
                "│▸ wolf-ide            │",
                "│Agents                │",
                "│  ● wolf-ide ◀        │",
                "│    ○ pwsh ◁          │",
                "│    ● a long name f… ◁│",
                "│  ○ scratch ◁         │",
                "│    ○ zsh 2 ◁         │",
                "│  × a name too long… ◁│",
                "└──────────────────────┘",
            ]
        );
        // The selection is reversed across the row, yellow in COMMAND.
        let buf = terminal.backend().buffer();
        for x in [1, 22] {
            assert!(buf[(x, 4)].modifier.contains(Modifier::REVERSED));
            assert_eq!(buf[(x, 4)].fg, Color::Yellow);
        }
        assert_eq!(buf[(0, 0)].fg, Color::Yellow);
    }

    #[test]
    fn a_preview_shows_the_task_and_stops_at_the_bottom() {
        let mut p = project("Kroak", &[("Export", "a")]);
        let task = &mut p.tasks[0];
        task.doc.priority = Some(2);
        task.doc.body = "# Export\n\n\n## Summary\nWrite the reports out.\n\n## Notes\nx\n".into();
        let lines: Vec<String> = preview_lines(&p, &p.tasks[0], 40, 20)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            lines,
            [
                "Export",
                "Kroak · priority 2",
                "",
                "Summary",
                "",
                "Write the reports out.",
                "",
                "Notes",
                "",
                "x",
            ]
        );
        assert_eq!(preview_lines(&p, &p.tasks[0], 40, 4).len(), 4);
    }
}
