//! Drawing everything: the task layout (SPEC §4.2) with the orchestrator in the main area and the
//! subagent column on the right, and the bottom status line.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use tui_term::widget::PseudoTerminal;

use crate::app::{App, Mode};
use crate::term::{Size, Status};

/// The screen regions of the task layout (milestone 1: no sidebar yet).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Areas {
    /// The orchestrator pane, border included.
    pub main: Rect,
    /// The subagent column.
    pub subagents: Rect,
    /// The bottom status line.
    pub status: Rect,
}

impl Areas {
    /// The orchestrator's terminal size: the main pane inside its border.
    pub fn main_term_size(&self) -> Size {
        let inner = pane_block().inner(self.main);
        Size {
            rows: inner.height,
            cols: inner.width,
        }
    }
}

pub fn layout(area: Rect) -> Areas {
    let [body, status] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
    let [main, subagents] =
        Layout::horizontal([Constraint::Fill(2), Constraint::Fill(1)]).areas(body);
    Areas {
        main,
        subagents,
        status,
    }
}

fn pane_block() -> Block<'static> {
    Block::bordered()
}

pub fn draw(frame: &mut Frame, app: &App, areas: &Areas) {
    draw_orchestrator(frame, app, areas.main);
    frame.render_widget(
        pane_block()
            .title(" subagents ")
            .border_style(Style::new().fg(Color::DarkGray)),
        areas.subagents,
    );
    draw_status_line(frame, app, areas.status);
}

fn status_span(app: &App) -> Span<'static> {
    let term = app.term();
    match term.status() {
        Status::Working => "working".green(),
        Status::Idle => "idle".dark_gray(),
        Status::Exited => match term.exit_code() {
            Some(code) => format!("exited ({code})").red(),
            None => "exited".red(),
        },
    }
}

fn draw_orchestrator(frame: &mut Frame, app: &App, area: Rect) {
    let term = app.term();
    let mut title = vec![Span::raw(" orchestrator ")];
    if let Some(t) = term.title() {
        title.push(Span::raw("· "));
        title.push(Span::raw(t).italic());
        title.push(Span::raw(" "));
    }
    title.push(Span::raw("· "));
    title.push(status_span(app));
    title.push(Span::raw(" "));

    let border = match app.mode() {
        Mode::Insert => Style::new().fg(Color::Cyan),
        Mode::Command => Style::new().fg(Color::Yellow),
    };
    let block = pane_block().title(Line::from(title)).border_style(border);
    let parser = term.parser();
    frame.render_widget(PseudoTerminal::new(parser.screen()).block(block), area);
}

fn draw_status_line(frame: &mut Frame, app: &App, area: Rect) {
    let (mode, keys) = match app.mode() {
        Mode::Insert => (
            Span::styled(" INSERT ", Style::new().black().on_cyan()),
            "  Ctrl-a command",
        ),
        Mode::Command => (
            Span::styled(" COMMAND ", Style::new().black().on_yellow()),
            "  q quit · i/Esc insert · Ctrl-a send Ctrl-a",
        ),
    };
    let left = Line::from(vec![mode.add_modifier(Modifier::BOLD), Span::raw(keys)]);
    let session = app.launch().session_id.to_string();
    let right = Line::from(format!("session {} ", &session[..8]))
        .dark_gray()
        .right_aligned();
    frame.render_widget(Paragraph::new(left), area);
    frame.render_widget(Paragraph::new(right), area);
}
