//! Drawing everything: the task layout (SPEC §4.2): the sidebar on the left, the shown
//! workspace's panes in the main area and its subagent column on the right, and the bottom
//! status line.

use std::time::{Instant, SystemTime};

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use tui_term::widget::{Cursor, PseudoTerminal};

use crate::app::{App, Content, Mode, Pane, Workspace};
use crate::form_view;
use crate::mouse;
use crate::selection::Selection;
use crate::sidebar::Kind;
use crate::sidebar_view;
use crate::subagent::Column;
use crate::subagent_view;
use crate::term::{Size, Status, Term};
use crate::viewer::{Page, Viewer};
use crate::viewer_view;

/// The fewest columns the panes keep beside the sidebar (SPEC §4.3).
const MIN_PANES_WIDTH: u16 = 80;
/// The narrowest window where the session id is drawn over the end of the COMMAND hints.
const SESSION_WIDTH: u16 = 104;
/// What the main area says while no session is shown, but some are hidden.
const ONLY_HIDDEN: [&str; 2] = [
    "No session is shown, but hidden ones are open, marked ◁ in the sidebar.",
    "⏎ brings the one selected back, or opens a task. X ends one, N makes a new task, q ends them all and quits.",
];
/// What it says while none is open.
const NO_SESSION: [&str; 2] = [
    "No session is open.",
    "⏎ on a task in the sidebar opens it, N makes a new one, q quits.",
];
/// The most of a shell's window title that its pane's title shows.
const TITLE_WIDTH: usize = 30;
/// The most rows a long notice takes.
const NOTICE_ROWS: u16 = 8;

/// The screen regions of the task layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Areas {
    /// The sidebar, border included; empty when it isn't shown. In a narrow window it lies over
    /// the left of the panes.
    pub sidebar: Rect,
    /// The main area: one pane's, border included, or shared by several.
    pub main: Rect,
    /// The subagent column.
    pub subagents: Rect,
    /// The bottom status line.
    pub status: Rect,
}

impl Areas {
    /// The size of a terminal that has the main area to itself.
    pub fn main_term_size(&self) -> Size {
        let inner = self.main_inner();
        Size {
            rows: inner.height,
            cols: inner.width,
        }
    }

    /// The main pane and the subagent column together.
    pub fn panes(&self) -> Rect {
        Rect {
            width: self.subagents.right().saturating_sub(self.main.x),
            ..self.main
        }
    }

    /// The inside of a pane that has the main area to itself.
    pub fn main_inner(&self) -> Rect {
        pane_block().inner(self.main)
    }
}

/// The layout without a sidebar.
#[cfg(test)]
pub fn layout(area: Rect) -> Areas {
    layout_with_sidebar(area, 0, false)
}

/// The layout with a sidebar `width` cells wide. It has its own column while that leaves the
/// panes [`MIN_PANES_WIDTH`]; in a narrower window it is only there `over` them, so that no PTY
/// is resized when it comes and goes.
pub fn layout_with_sidebar(area: Rect, width: u16, over: bool) -> Areas {
    let [body, status] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
    let width = width.min(body.width);
    let beside = body.width - width >= MIN_PANES_WIDTH;
    let sidebar = Rect {
        width: if beside || over { width } else { 0 },
        ..body
    };
    let taken = if beside { width } else { 0 };
    let panes = Rect {
        x: body.x + taken,
        width: body.width - taken,
        ..body
    };
    let [main, subagents] =
        Layout::horizontal([Constraint::Fill(2), Constraint::Fill(1)]).areas(panes);
    Areas {
        sidebar,
        main,
        subagents,
        status,
    }
}

/// Where the sidebar's rows go: inside its border.
pub fn sidebar_inner(sidebar: Rect) -> Rect {
    pane_block().inner(sidebar)
}

fn pane_block() -> Block<'static> {
    Block::bordered()
}

pub fn draw(frame: &mut Frame, app: &App, areas: &Areas, now: SystemTime) {
    let command = app.mode() == Mode::Command;
    // Beside the sidebar, where that lies over the pane.
    let left = areas.sidebar.right().max(areas.main.x);
    let area = Rect {
        x: left,
        width: areas.main.right().saturating_sub(left),
        ..areas.main
    };
    if let Some(workspace) = app.current() {
        for tile in workspace.tiles(areas) {
            if let Some(pane) = workspace.pane(tile.id) {
                if tile.open {
                    draw_pane(frame, app, workspace, pane, tile.area);
                } else {
                    let row = row_line(workspace, pane);
                    frame.render_widget(Paragraph::new(row), tile.area);
                }
            }
        }
        subagent_view::draw(frame, workspace.column(), areas.subagents, now, command);
    } else {
        let hidden = app.hidden_count() > 0;
        let text = if hidden { ONLY_HIDDEN } else { NO_SESSION };
        draw_no_session(frame, &text, area);
        // Its frame stays, so that opening a task moves nothing.
        let none = Column::new(Default::default());
        subagent_view::draw(frame, &none, areas.subagents, now, command);
    }
    let preview = app.preview();
    if let Some((project, task)) = preview {
        sidebar_view::draw_preview(frame, project, task, area);
    }
    if let Some(viewer) = app.viewer() {
        // It is the focused pane while it is open.
        let yellow = Style::new().fg(Color::Yellow);
        viewer_view::draw(frame, viewer, areas.main, yellow, None);
    }
    let covered = preview.is_some() || app.viewer().is_some();
    let at = Instant::now();
    if app.form().is_none()
        && let Some(workspace) = app.current()
        && let Some((area, selection)) = workspace.selection()
        // Not over the preview or the viewer, which cover the main pane's cells.
        && !(covered && area.intersects(areas.main))
    {
        if workspace.flashing(at) {
            flash(frame.buffer_mut(), area, &selection);
        } else {
            highlight(frame.buffer_mut(), area, &selection);
        }
    }
    // Last, as it may lie over the panes.
    sidebar_view::draw(
        frame,
        app.sidebar(),
        areas.sidebar,
        app.current().map(Workspace::id),
        app.sidebar_focused(),
        command,
    );
    if let Some(form) = app.form() {
        form_view::draw(frame, form, areas.panes());
    }
    // Over everything, as a long notice takes some of the rows above.
    draw_status_line(frame, app, areas.status, at);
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

fn status_span(term: &Term) -> Span<'static> {
    match term.status() {
        Status::Working => "working".green(),
        Status::Idle => "idle".dark_gray(),
        Status::Exited => match term.exit_code() {
            Some(code) => format!("exited ({code})").red(),
            None => "exited".red(),
        },
    }
}

/// Whether a window title is only the path of the program that the pane is `named` after, as Windows sets
/// it.
fn names_program(title: &str, named: &str) -> bool {
    let path = std::path::Path::new(title);
    let file = path.file_name().map(|s| s.to_string_lossy().to_lowercase());
    let named = named.split(' ').next().unwrap_or_default().to_lowercase();
    path.is_absolute() && file.is_some_and(|f| f == named || f == named + ".exe")
}

/// What starts a pane's title: its name, the folder of a shell, and its program's title and status.
fn title_spans(workspace: &Workspace, pane: &Pane) -> Vec<Span<'static>> {
    let term = match pane.content() {
        Content::Term(term) => term,
        Content::Viewer(viewer) => {
            return vec![Span::raw(format!(" {} ", viewer_view::name(viewer)))];
        }
    };
    let mut title = vec![Span::raw(format!(" {} ", pane.name()))];
    // Its name has the file; whose that is says more than the folder or what the editor calls itself.
    if let Some(editing) = pane.editing() {
        let owner = subagent_view::fit(&editing.owner, TITLE_WIDTH);
        title.push(Span::raw(format!("· {owner} · ")));
        title.push(status_span(term));
        title.push(Span::raw(" "));
        return title;
    }
    let beside = !workspace.is_orchestrator(pane.id());
    if beside {
        let folder = pane.folder();
        let name = folder.file_name().unwrap_or(folder.as_os_str());
        title.push(Span::raw(format!("· {} ", name.to_string_lossy())));
    }
    let said = term
        .title()
        .filter(|t| !beside || !names_program(t, pane.name()));
    // What a shell says is often a path, which would leave no room for the status.
    let said = said.map(|t| {
        if beside {
            subagent_view::fit(&t, TITLE_WIDTH)
        } else {
            t
        }
    });
    if let Some(t) = said {
        title.push(Span::raw("· "));
        title.push(Span::raw(t).italic());
        title.push(Span::raw(" "));
    }
    title.push(Span::raw("· "));
    title.push(status_span(term));
    title.push(Span::raw(" "));
    title
}

/// A collapsed pane.
fn row_line(workspace: &Workspace, pane: &Pane) -> Line<'static> {
    let mut line = vec![Span::raw("▸")];
    line.extend(title_spans(workspace, pane));
    Line::from(line).dark_gray()
}

/// The main area while no session is shown, saying `text`.
fn draw_no_session(frame: &mut Frame, text: &[&str], area: Rect) {
    let block = pane_block().border_style(Style::new().fg(Color::DarkGray));
    let width = usize::from(block.inner(area).width);
    let lines: Vec<Line> = text
        .iter()
        .flat_map(|text| subagent_view::wrap(text, width))
        .map(|line| Line::raw(line).dark_gray())
        .collect();
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn draw_pane(frame: &mut Frame, app: &App, workspace: &Workspace, pane: &Pane, area: Rect) {
    let focused = workspace.focused_pane().id() == pane.id();
    let mut title = title_spans(workspace, pane);
    let mut note = |text: String| {
        title.push(Span::raw("· "));
        title.push(text.yellow());
        title.push(Span::raw(" "));
    };
    let scrolled = pane.term().map_or(0, |t| t.parser().screen().scrollback());
    if scrolled > 0 {
        note(format!("scrolled ↑{scrolled}"));
    }
    if workspace.zoomed() {
        note("zoomed".to_string());
    }

    // One border is coloured: the pane that gets the keys (SPEC §4.4 "Focus colours").
    let border = match app.mode() {
        _ if !focused => Style::new().fg(Color::DarkGray),
        Mode::Insert => Style::new().fg(Color::Cyan),
        Mode::Command if app.sidebar_focused() || workspace.column().focused().is_some() => {
            Style::new().fg(Color::DarkGray)
        }
        Mode::Command => Style::new().fg(Color::Yellow),
    };
    let block = pane_block().title(Line::from(title)).border_style(border);
    match pane.content() {
        Content::Term(term) => {
            let parser = term.parser();
            // While a selection is dragged the pane holds still; only the title stays live.
            let screen = pane.frozen_screen().unwrap_or(parser.screen());
            let mut widget = PseudoTerminal::new(screen).block(block);
            // The cursor belongs to the live screen, not the scrollback being shown, and says where
            // typing goes.
            if scrolled > 0 || !focused {
                let mut cursor = Cursor::default();
                cursor.hide();
                widget = widget.cursor(cursor);
            }
            frame.render_widget(widget, area);
        }
        Content::Viewer(viewer) => {
            let zoomed = workspace.zoomed().then_some("zoomed");
            viewer_view::draw(frame, viewer, area, border, zoomed);
        }
    }
}

/// The keys that matter in COMMAND, most important first: a narrow window cuts the end.
fn command_hints(app: &App) -> String {
    let insert = if app.double_tap_enabled() {
        "i/Ctrl Ctrl insert"
    } else {
        "i insert"
    };
    let on_pane = app.sidebar_focused()
        && app
            .sidebar()
            .selected_row()
            .is_some_and(|r| r.kind == Kind::Pane);
    // Its own keys, which are all that fits in 80 columns.
    let on_viewer = app
        .current()
        .filter(|w| !app.sidebar_focused() && w.column().focused().is_none() && w.viewer_focused());
    if let Some(viewer) = on_viewer.and_then(|w| w.focused_pane().viewer()) {
        let keys = match viewer.page() {
            Page::File(_) => "v/Esc close · j/k ^d^u g/G scroll · h/l/Tab leave · i type",
            Page::List { .. } => "⏎ open · j/k move · v/Esc close · h/l/Tab leave · i type",
        };
        return format!("  {keys} · q quit · e edit · z zoom · ! shell · N new");
    }
    // In the sidebar `e` edits the file of a task or project, if there is a session to do it in.
    let row = app
        .sidebar()
        .selected_row()
        .filter(|_| app.sidebar_focused());
    let editable = row.is_some_and(|r| {
        let of_task = app.sidebar().selected_task().is_some();
        let of_project = matches!(r.kind, Kind::Project { .. });
        (of_task || of_project) && (r.workspace.is_some() || app.current().is_some())
    });
    let edit = editable.then_some("e edit");
    let join = |keys: Vec<&str>| format!("  {}", keys.join(" · "));
    // `first`, then `e edit` where it applies, then the `rest`: after what 80 columns showed without it.
    let with_edit = |first: &[&str], rest: &[&str]| {
        let keys = first.iter().copied().chain(edit);
        join(keys.chain(rest.iter().copied()).collect())
    };
    match app.current() {
        _ if on_pane => with_edit(
            &[
                "q quit",
                "⏎ bring back",
                "X close",
                "! shell",
                "N new",
                "v read",
                "j/k move",
            ],
            &["^d/^u g/G jump"],
        ),
        // What matters still fits in 80 columns.
        None => {
            let end = if app.hidden_count() > 0 {
                "q quit · X end"
            } else {
                "q quit"
            };
            with_edit(
                &[end, "N new task", "⏎ open/fold", "v read", "j/k move"],
                &["^d/^u g/G jump"],
            )
        }
        // After `! shell`, which it would push out of 80 columns.
        Some(_) if app.sidebar_focused() => with_edit(
            &[
                "q quit",
                "x hide",
                "X end",
                "N new",
                "⏎ open/fold",
                "v read",
                "i insert",
                "! shell",
            ],
            &["hjkl move", "^d/^u g/G jump"],
        ),
        Some(workspace) => {
            let start: &[&str] = match workspace.pane_count() {
                1 => &[
                    "x hide",
                    "X end",
                    "N new",
                    "! shell",
                    insert,
                    // Together, as all of this is to fit in 80 columns.
                    "hjkl ^d^u move",
                ],
                _ if workspace.orchestrator_focused() => &[
                    "x hide",
                    "! shell",
                    insert,
                    "hjkl",
                    "z zoom",
                    "^d/^u scroll",
                    "X end",
                    "N new",
                ],
                _ if workspace.focused_pane().can_hide() => &[
                    "x hide",
                    "X close",
                    insert,
                    "hjkl",
                    "z zoom",
                    "^d/^u scroll",
                    "! shell",
                    "N new",
                ],
                _ => &[
                    "x close",
                    "! shell",
                    insert,
                    "hjkl",
                    "z zoom",
                    "^d/^u scroll",
                    "N new",
                ],
            };
            // Not among the first, where it would push others out of 80 columns.
            let tab = (workspace.pane_count() > 1).then_some("Tab next pane");
            // Where there is a task whose file it would be.
            let edit = workspace.task().map(|_| "e edit");
            let rest = [
                "g/G top/latest",
                "s/S subagent",
                "f full/messages",
                "Ctrl-a send Ctrl-a",
            ];
            let all = start.iter().copied().chain(tab).chain(edit).chain(rest);
            let all: Vec<&str> = all.collect();
            format!("  q quit · {}", all.join(" · "))
        }
    }
}

fn draw_status_line(frame: &mut Frame, app: &App, area: Rect, now: Instant) {
    let tap = app.double_tap_enabled();
    let (mode, keys) = match app.mode() {
        Mode::Insert => (
            Span::styled(" INSERT ", Style::new().black().on_cyan()),
            if tap {
                "  Ctrl Ctrl / Ctrl-a command".to_string()
            } else {
                "  Ctrl-a command".to_string()
            },
        ),
        Mode::Command => (
            Span::styled(" COMMAND ", Style::new().black().on_yellow()),
            command_hints(app),
        ),
    };
    let keys = match app.viewer().map(Viewer::page) {
        Some(Page::File(_)) => {
            "  v/Esc close · j/k line · ^d/^u half page · g/G top/bottom · q quit · e edit"
        }
        Some(Page::List { .. }) => "  ⏎ open · j/k move · v/Esc cancel · q quit · e edit",
        None => &keys,
    };
    let (mode, keys) = if app.form().is_some() {
        (
            Span::styled(" NEW TASK ", Style::new().black().on_yellow()),
            "  Tab next · Shift+Tab back · Ctrl-s create · Esc cancel",
        )
    } else {
        (mode, keys)
    };
    let mode = mode.add_modifier(Modifier::BOLD);
    // A notice takes the place of the hints and the session id: after them it would be cut off.
    if let Some(notice) = app.notice(now) {
        draw_notice(frame, notice, app.notices_waiting(now), mode, area);
        return;
    }
    let mut left = Line::from(vec![mode]);
    // For as long as it takes, which a notice wouldn't last.
    if let Some(opening) = app.opening_text() {
        left.push_span(format!("  {opening} ·").yellow());
    }
    left.push_span(keys.to_string());
    frame.render_widget(Paragraph::new(left), area);
    // In a narrow window the hints need the room more (SPEC §4.4).
    if let Some(workspace) = app.current()
        && (app.mode() == Mode::Insert || area.width >= SESSION_WIDTH)
    {
        let session = workspace.launch().session_id.to_string();
        let right = Line::from(format!("session {} ", &session[..8]))
            .dark_gray()
            .right_aligned();
        frame.render_widget(Paragraph::new(right), area);
    }
}

/// A notice on the status line, `area`. One too long for it is wrapped, and takes the rows above
/// too, over the panes: the end of a reason is often what matters.
fn draw_notice(frame: &mut Frame, notice: &str, waiting: usize, mode: Span, area: Rect) {
    let mut text = notice.to_string();
    if waiting > 0 {
        text.push_str(&format!(" (+{waiting} more)"));
    }
    let left = mode.width() as u16 + 2;
    let width = area.width.saturating_sub(left);
    let lines = subagent_view::wrap(&text, usize::from(width));
    let rows = (lines.len() as u16).clamp(1, NOTICE_ROWS.min(area.bottom().max(1)));
    let over = Rect {
        y: area.bottom().saturating_sub(rows),
        height: rows,
        ..area
    };
    frame.render_widget(Clear, over);
    frame.render_widget(mode, area);
    let style = Style::new().fg(Color::Green).add_modifier(Modifier::BOLD);
    let lines: Vec<Line> = lines.into_iter().map(|l| Line::styled(l, style)).collect();
    let text = Rect {
        x: area.x + left.min(area.width),
        width,
        ..over
    };
    frame.render_widget(Paragraph::new(lines), text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_notice_is_shown_whole_over_the_rows_above() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut terminal = Terminal::new(TestBackend::new(30, 5)).unwrap();
        let mut draw = |notice: &str, waiting| -> Vec<String> {
            terminal
                .draw(|f| {
                    f.render_widget(Paragraph::new(vec![Line::raw("x".repeat(30)); 5]), f.area());
                    draw_notice(
                        f,
                        notice,
                        waiting,
                        " INSERT ".into(),
                        Rect::new(0, 4, 30, 1),
                    );
                })
                .unwrap();
            let buf = terminal.backend().buffer();
            let row = |y| (0..30).map(|x| buf[(x, y)].symbol()).collect::<String>();
            (0..5).map(|y| row(y).trim_end().to_string()).collect()
        };
        let x = "x".repeat(30);
        assert_eq!(draw("Copied", 0), [&x, &x, &x, &x, " INSERT   Copied"]);
        assert_eq!(
            draw("web: its main checkout doesn't exist", 2),
            [
                &x,
                &x,
                "          web: its main",
                "          checkout doesn't",
                " INSERT   exist (+2 more)"
            ]
        );
        // Longer than the screen: as much as fits.
        assert!(draw(&"word ".repeat(50), 0)[0].contains("word"));
    }

    #[test]
    fn a_window_title_that_is_only_the_program_is_known() {
        let path = |file: &str| std::env::temp_dir().join(file).display().to_string();
        assert!(names_program(&path("CMD.exe"), "cmd 2"));
        for title in [
            &path("cmd.exe - ping"),
            &path("other.exe"),
            "cmd",
            "cmd.exe",
        ] {
            assert!(!names_program(title, "cmd"), "{title}");
        }
    }

    /// The sidebar has its own column while the panes keep 80 (SPEC §4.3); else it is only ever
    /// drawn over them.
    #[test]
    fn the_sidebar_gives_way_in_a_narrow_window() {
        let at = |width, over| layout_with_sidebar(Rect::new(0, 0, width, 30), 24, over);
        let wide = at(104, false);
        assert_eq!(wide.sidebar, Rect::new(0, 0, 24, 29));
        assert_eq!((wide.main.x, wide.subagents.right()), (24, 104));
        assert_eq!(at(104, true), wide);

        let narrow = at(103, false);
        assert!(narrow.sidebar.is_empty());
        assert_eq!(narrow, layout(Rect::new(0, 0, 103, 30)));
        let over = at(103, true);
        assert_eq!(over.sidebar, Rect::new(0, 0, 24, 29));
        assert_eq!((over.main, over.subagents), (narrow.main, narrow.subagents));

        // Narrower than the sidebar itself.
        assert_eq!(at(10, true).sidebar.width, 10);
        assert_eq!(at(0, true).sidebar.width, 0);
    }
}
