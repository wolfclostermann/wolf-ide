//! Drawing everything: the task layout (SPEC §4.2) of the
//! workspace shown, with its orchestrator in the main area and its subagent column on the right, and
//! the bottom status line.

use std::time::{Instant, SystemTime};

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use tui_term::widget::{Cursor, PseudoTerminal};

use crate::app::{App, Mode};
use crate::mouse;
use crate::selection::Selection;
use crate::subagent_view;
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
        let inner = self.main_inner();
        Size {
            rows: inner.height,
            cols: inner.width,
        }
    }

    /// The orchestrator's screen: the main pane inside its border.
    pub fn main_inner(&self) -> Rect {
        pane_block().inner(self.main)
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

pub fn draw(frame: &mut Frame, app: &App, areas: &Areas, now: SystemTime) {
    draw_orchestrator(frame, app, areas.main);
    let command = app.mode() == Mode::Command;
    subagent_view::draw(frame, app.shown().column(), areas.subagents, now, command);
    let at = Instant::now();
    draw_status_line(frame, app, areas.status, at);
    if let Some((area, selection)) = app.shown().selection() {
        if app.shown().flashing(at) {
            flash(frame.buffer_mut(), area, &selection);
        } else {
            highlight(frame.buffer_mut(), area, &selection);
        }
    }
}

/// Show the selected cells of `area` in reverse video.
pub fn highlight(buf: &mut Buffer, area: Rect, selection: &Selection) {
    let shown = area.intersection(buf.area);
    for y in shown.top()..shown.bottom() {
        for x in shown.left()..shown.right() {
            let cell = mouse::Cell {
                row: y - area.y,
                col: x - area.x,
            };
            if selection.contains(cell) {
                let c = &mut buf[(x, y)];
                c.modifier.toggle(Modifier::REVERSED);
            }
        }
    }
}

/// Show the copied cells of `area` in the flash style: reverse video on green, so it stands out
/// from the plain selection.
pub fn flash(buf: &mut Buffer, area: Rect, selection: &Selection) {
    highlight(buf, area, selection);
    let shown = area.intersection(buf.area);
    for y in shown.top()..shown.bottom() {
        for x in shown.left()..shown.right() {
            let cell = mouse::Cell {
                row: y - area.y,
                col: x - area.x,
            };
            if selection.contains(cell) {
                buf[(x, y)].set_fg(Color::Green);
            }
        }
    }
}

fn status_span(app: &App) -> Span<'static> {
    let term = app.shown().term();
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
    let term = app.shown().term();
    let mut title = vec![Span::raw(" orchestrator ")];
    if let Some(t) = term.title() {
        title.push(Span::raw("· "));
        title.push(Span::raw(t).italic());
        title.push(Span::raw(" "));
    }
    title.push(Span::raw("· "));
    title.push(status_span(app));
    title.push(Span::raw(" "));

    let parser = term.parser();
    let scrolled = parser.screen().scrollback();
    if scrolled > 0 {
        title.push(Span::raw("· "));
        title.push(format!("scrolled ↑{scrolled}").yellow());
        title.push(Span::raw(" "));
    }

    // One border is coloured: the pane that gets the keys (SPEC §4.4 "Focus colours").
    let border = match app.mode() {
        Mode::Insert => Style::new().fg(Color::Cyan),
        Mode::Command if app.shown().column().focused().is_some() => {
            Style::new().fg(Color::DarkGray)
        }
        Mode::Command => Style::new().fg(Color::Yellow),
    };
    let block = pane_block().title(Line::from(title)).border_style(border);
    // While a selection is dragged the pane holds still; only the title stays live.
    let screen = app.shown().frozen_screen().unwrap_or(parser.screen());
    let mut widget = PseudoTerminal::new(screen).block(block);
    if scrolled > 0 {
        // The cursor belongs to the live screen, not the scrollback being shown.
        let mut cursor = Cursor::default();
        cursor.hide();
        widget = widget.cursor(cursor);
    }
    frame.render_widget(widget, area);
}

fn draw_status_line(frame: &mut Frame, app: &App, area: Rect, now: Instant) {
    let tap = app.double_tap_enabled();
    let (mode, keys) = match app.mode() {
        Mode::Insert => (
            Span::styled(" INSERT ", Style::new().black().on_cyan()),
            if tap {
                "  Ctrl Ctrl / Ctrl-a command"
            } else {
                "  Ctrl-a command"
            },
        ),
        Mode::Command => (
            Span::styled(" COMMAND ", Style::new().black().on_yellow()),
            if tap {
                "  q quit · i/Esc/Ctrl Ctrl insert · hjkl move · ^d/^u g/G scroll · s/S subagent · f full/messages · Ctrl-a send Ctrl-a"
            } else {
                "  q quit · i/Esc insert · hjkl move · ^d/^u g/G scroll · s/S subagent · f full/messages · Ctrl-a send Ctrl-a"
            },
        ),
    };
    let mut left = vec![mode.add_modifier(Modifier::BOLD), Span::raw(keys)];
    if let Some(notice) = app.notice(now) {
        left.push(Span::raw("  "));
        left.push(Span::styled(
            notice.to_string(),
            Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
        ));
    }
    let left = Line::from(left);
    let session = app.shown().launch().session_id.to_string();
    let right = Line::from(format!("session {} ", &session[..8]))
        .dark_gray()
        .right_aligned();
    frame.render_widget(Paragraph::new(left), area);
    frame.render_widget(Paragraph::new(right), area);
}
