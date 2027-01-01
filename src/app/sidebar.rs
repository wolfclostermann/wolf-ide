//! The sidebar's part of [`App`]: what it lists, its focus, and what its keys and mouse do
//! (SPEC §4.3, §4.4).

use std::path::PathBuf;
use std::time::Instant;

use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};

use super::{App, Mode, Workspace};
use crate::form::Choice;
use crate::mouse::WHEEL_LINES;
use crate::sidebar::{Kind, Open, OpenPane, Sidebar};
use crate::term::{Status, Term};
use crate::tracker::watch::{self, Watch};
use crate::tracker::{Project, Task};
use crate::ui;

impl App {
    /// Where everything goes on a screen of `area`, as things are now.
    pub fn areas(&self, area: Rect) -> ui::Areas {
        let over = self.sidebar_focused && self.mode == Mode::Command && self.form().is_none();
        ui::layout_with_sidebar(area, self.config.layout.sidebar_width, over)
    }

    /// Start following the tracker in `dir`, off the UI thread.
    pub fn watch_tracker(&mut self, dir: PathBuf) {
        match Watch::spawn(dir, watch::INTERVAL) {
            Ok(watch) => self.tracker = Some(watch),
            Err(e) => self
                .notices
                .show(format!("Can't read the tracker: {e}"), Instant::now()),
        }
    }

    pub fn sidebar(&self) -> &Sidebar {
        &self.sidebar
    }

    /// Whether the sidebar is the focused pane: the one the COMMAND keys act on.
    pub fn sidebar_focused(&self) -> bool {
        self.sidebar_focused
    }

    /// The task previewed over the main pane: the selected one, while the sidebar is focused in
    /// COMMAND, unless it is open (then its orchestrator is what there is to see) and not hidden. For a
    /// hidden pane it goes by its session's row.
    pub fn preview(&self) -> Option<(&Project, &Task)> {
        if !self.sidebar_focused || self.mode != Mode::Command {
            return None;
        }
        let row = self.sidebar.selected_owner()?;
        if row.workspace.is_some() && !row.hidden {
            return None;
        }
        self.sidebar.selected_task()
    }

    /// Bring the sidebar up to date with the tracker and the workspaces.
    pub(super) fn refresh_sidebar(&mut self) {
        if let Some(projects) = self.tracker.as_ref().and_then(Watch::take) {
            self.sidebar.set_projects(projects);
            if let Some(state) = &mut self.form {
                state
                    .form
                    .set_projects(Choice::all(self.sidebar.projects()));
            }
        }
        let open = |w: &Workspace, hidden| Open {
            id: w.id(),
            name: w.name().to_string(),
            task: w.task().map(str::to_string),
            status: w.term().status(),
            hidden,
            panes: w
                .hidden_panes()
                .iter()
                .map(|p| OpenPane {
                    id: p.id(),
                    name: p.name().to_string(),
                    status: p.term().map_or(Status::Idle, Term::status),
                })
                .collect(),
        };
        let numbered = self.workspaces.iter().map(|w| open(w, false));
        let hidden = self.hidden.iter().map(|w| open(w, true));
        self.sidebar.set_open(numbered.chain(hidden).collect());
        let opening = self.openings.iter().map(|o| o.task.clone()).collect();
        self.sidebar.set_opening(opening);
    }

    /// `h` from the main pane, or a click: the sidebar gets the COMMAND keys.
    pub(super) fn focus_sidebar(&mut self) {
        self.focus_main();
        self.sidebar_focused = true;
        if let Some(shown) = self.current().map(Workspace::id) {
            self.sidebar.select_workspace_if_none(shown);
        }
    }

    /// `Enter` in the sidebar.
    pub(super) fn activate(&mut self, now: Instant) {
        let Some(row) = self.sidebar.selected_row() else {
            return;
        };
        match (row.kind, row.workspace) {
            (Kind::Project { .. }, _) => self.sidebar.toggle_fold(),
            (Kind::Task, None) => self.open_task(None, now),
            (kind, Some(id)) => {
                let Some(workspace) = self.session(id) else {
                    return;
                };
                if kind == Kind::Task && workspace.term().status() == Status::Exited {
                    // One hidden stays so until its Claude starts.
                    self.open_task(Some(id), now);
                    return;
                }
                self.show_session(id);
            }
            (Kind::Pane, _) => {
                let Some(pane) = row.pane else { return };
                let Some(session) = self.session_hiding(pane) else {
                    return;
                };
                if let Some(workspace) = self.session_mut(session) {
                    workspace.bring_back_pane(pane);
                }
                self.show_session(session);
            }
            _ => {}
        }
    }

    /// Whether the mouse event is the sidebar's (or the preview's) alone; if so it is handled
    /// here. A drag belonging to the pane goes on wherever it is.
    pub(super) fn mouse_in_sidebar(&mut self, ev: &MouseEvent, now: Instant) -> bool {
        use MouseEventKind::{Down, Moved, ScrollDown, ScrollLeft, ScrollRight, ScrollUp};
        let at = Position::new(ev.column, ev.row);
        let areas = self.areas;
        let in_sidebar = areas.sidebar.contains(at);
        let in_preview = !in_sidebar && self.preview().is_some() && areas.main.contains(at);
        if !(in_sidebar || in_preview) || self.current().is_some_and(Workspace::forwarding) {
            return false;
        }
        if !matches!(
            ev.kind,
            Down(_) | Moved | ScrollUp | ScrollDown | ScrollLeft | ScrollRight
        ) {
            return false;
        }
        if matches!(ev.kind, Down(_) | Moved) {
            // The workspace still ends a selection whose release it missed, or drops the old
            // highlight, without the pane underneath seeing anything.
            self.pass_to_workspace(ev, true, now);
        }
        match ev.kind {
            ScrollUp | ScrollDown if in_sidebar => {
                let lines = WHEEL_LINES as isize;
                self.sidebar
                    .scroll(if ev.kind == ScrollUp { -lines } else { lines });
            }
            Down(MouseButton::Left) if in_sidebar => self.click_sidebar(ev),
            // As a click on the main pane: to it, and to INSERT.
            Down(_) if in_preview && self.current().is_some() => {
                self.sidebar_focused = false;
                self.mode = Mode::Insert;
            }
            _ => {}
        }
        true
    }

    /// A left click in the sidebar focuses it, selects the row and folds or unfolds a project.
    /// It leaves for COMMAND, so that the keys go where the eye is and nothing is typed into a
    /// pane that the preview may cover.
    fn click_sidebar(&mut self, ev: &MouseEvent) {
        let inner = ui::sidebar_inner(self.areas.sidebar);
        self.mode = Mode::Command;
        self.focus_sidebar();
        if !inner.contains(Position::new(ev.column, ev.row)) {
            return;
        }
        let index = self.sidebar.top() + usize::from(ev.row - inner.y);
        let Some(row) = self.sidebar.rows().get(index) else {
            return;
        };
        let project = matches!(row.kind, Kind::Project { .. });
        self.sidebar.select(index);
        if project {
            self.sidebar.toggle_fold();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{Duration, SystemTime};

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use ratatui::style::Color;
    use uuid::Uuid;

    use super::*;
    use crate::config::Config;
    use crate::platform::shell;
    use crate::session::Launch;
    use crate::sidebar::tests::project;

    const WIDE: Rect = Rect::new(0, 0, 140, 30);

    fn app_with(config: Config, screen: Rect) -> App {
        let cwd = std::env::current_dir().unwrap();
        let program = shell::echoing_program().join(" ");
        let mut app = App::new(
            &cwd,
            screen,
            Launch::new_session(),
            Some(&program),
            config,
            None,
        )
        .unwrap();
        draw(&mut app, screen);
        app
    }

    /// An app in COMMAND with two projects listed: rows `one`, `a`, `b`, `two`, `c`, the
    /// heading and this workspace.
    fn app() -> App {
        let mut app = app_with(Config::default(), WIDE);
        app.sidebar.set_projects(vec![
            project("one", &[("a", "ida"), ("b", "idb")]),
            project("two", &[("c", "idc")]),
        ]);
        app.mode = Mode::Command;
        app
    }

    fn finish(app: App) {
        for h in app.close() {
            h.join().unwrap();
        }
    }

    /// Lay out and draw as the event loop does.
    fn draw(app: &mut App, screen: Rect) -> Terminal<TestBackend> {
        let areas = app.areas(screen);
        let now = SystemTime::now();
        app.layout_frame(&areas, now);
        let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
        terminal.draw(|f| ui::draw(f, app, &areas, now)).unwrap();
        terminal
    }

    fn text(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        let lines = (0..buf.area.height).map(|y| {
            let line: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
            line.trim_end().to_string()
        });
        lines.collect::<Vec<_>>().join("\n")
    }

    fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
        app.handle_event(Event::Key(KeyEvent::new(code, modifiers)));
    }

    fn keys(app: &mut App, chars: &str) {
        for c in chars.chars() {
            key(app, KeyCode::Char(c), KeyModifiers::NONE);
        }
    }

    fn enter(app: &mut App) {
        key(app, KeyCode::Enter, KeyModifiers::NONE);
    }

    fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
        app.handle_event(Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    }

    fn click(app: &mut App, column: u16, row: u16) {
        mouse(app, MouseEventKind::Down(MouseButton::Left), column, row);
        mouse(app, MouseEventKind::Up(MouseButton::Left), column, row);
    }

    fn selected(app: &App) -> &str {
        &app.sidebar.selected_row().unwrap().title
    }

    /// The border colours of the sidebar, main pane and subagent column.
    fn borders(app: &mut App) -> (Color, Color, Color) {
        let terminal = draw(app, WIDE);
        let buf = terminal.backend().buffer();
        let areas = app.areas;
        let at = |r: Rect| buf[(r.x, r.y)].fg;
        (at(areas.sidebar), at(areas.main), at(areas.subagents))
    }

    #[test]
    fn h_reaches_the_sidebar_and_only_its_border_is_coloured() {
        let mut app = app();
        let (dim, yellow, cyan) = (Color::DarkGray, Color::Yellow, Color::Cyan);
        assert_eq!(borders(&mut app), (dim, yellow, dim));
        keys(&mut app, "h");
        assert!(app.sidebar_focused());
        assert_eq!(
            selected(&app),
            app.shown().name(),
            "starts on the agent shown"
        );
        assert_eq!(borders(&mut app), (yellow, dim, dim));
        keys(&mut app, "h");
        assert!(app.sidebar_focused(), "nothing further left");
        // In INSERT the main pane gets the typing; the sidebar is focused again afterwards.
        keys(&mut app, "i");
        assert_eq!(borders(&mut app), (dim, cyan, dim));
        key(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert_eq!(borders(&mut app), (yellow, dim, dim));
        keys(&mut app, "l");
        assert!(!app.sidebar_focused());
        assert_eq!(borders(&mut app), (dim, yellow, dim));
        finish(app);
    }

    #[test]
    fn typing_in_insert_goes_to_the_pane_while_the_sidebar_is_focused() {
        let mut app = app();
        keys(&mut app, "hkki");
        let at = app.sidebar.selected();
        keys(&mut app, "jkgG");
        enter(&mut app);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !app
            .shown()
            .term()
            .parser()
            .screen()
            .contents()
            .contains("jkgG")
        {
            assert!(Instant::now() < deadline, "the keys didn't arrive");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.sidebar.selected(), at);
        finish(app);
    }

    #[test]
    fn movement_keys_move_the_selection_and_leave_the_panes_alone() {
        let mut app = app();
        {
            let mut parser = app.shown().term().parser();
            for i in 0..100 {
                parser.process(format!("line {i}\r\n").as_bytes());
            }
        }
        keys(&mut app, "hg");
        assert_eq!(selected(&app), "one");
        keys(&mut app, "jj");
        assert_eq!(selected(&app), "b");
        keys(&mut app, "k");
        assert_eq!(selected(&app), "a");
        keys(&mut app, "G");
        assert_eq!(selected(&app), app.shown().name());
        key(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(selected(&app), "one");
        key(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(selected(&app), app.shown().name());
        assert_eq!(app.shown().term().parser().screen().scrollback(), 0);
        finish(app);
    }

    #[test]
    fn a_selected_task_is_previewed_over_the_main_pane() {
        let mut app = app();
        keys(&mut app, "h");
        assert!(app.preview().is_none(), "an agent has none");
        keys(&mut app, "gj");
        let seq = app.frame_key().sidebar_seq;
        assert_eq!(app.preview().unwrap().1.slug, "a");
        let drawn = text(&draw(&mut app, WIDE));
        assert!(drawn.contains(" preview "), "{drawn}");
        assert!(!drawn.contains(" orchestrator "), "{drawn}");
        keys(&mut app, "j");
        assert_ne!(app.frame_key().sidebar_seq, seq, "redraws");
        keys(&mut app, "i");
        assert!(app.preview().is_none(), "typing shows the pane");
        assert!(text(&draw(&mut app, WIDE)).contains(" orchestrator "));
        finish(app);
    }

    #[test]
    fn enter_folds_a_project_and_shows_what_is_open() {
        let mut app = app();
        keys(&mut app, "hg");
        enter(&mut app);
        assert_eq!(app.sidebar.rows().len(), 5, "folded");
        enter(&mut app);
        assert_eq!(app.sidebar.rows().len(), 7);
        keys(&mut app, "j");
        enter(&mut app);
        // These tasks have no files (`open_task` has the tests with some).
        let notice = app.notice(Instant::now()).unwrap().to_string();
        assert!(notice.contains("has gone or moved"), "{notice}");
        assert_eq!(app.workspaces.len(), 1);
        assert!(app.sidebar_focused());

        // A second workspace, for task `b`.
        let first = app.shown().id();
        let cwd = std::env::current_dir().unwrap();
        let program = shell::echoing_program().join(" ");
        let second = app
            .open(&cwd, Launch::new_session(), Some(&program))
            .unwrap();
        assert!(!app.sidebar_focused(), "what was opened is shown");
        app.shown_mut().set_task("idb");
        app.refresh_sidebar();
        app.show(0);
        keys(&mut app, "hgjj");
        assert_eq!(selected(&app), "b");
        assert!(app.preview().is_none(), "open: no preview");
        enter(&mut app);
        assert_eq!(app.shown().id(), second);
        assert!(!app.sidebar_focused());
        // And back through its entry under Agents.
        keys(&mut app, "hG");
        enter(&mut app);
        assert_eq!(app.shown().id(), first);
        // A number leaves the sidebar too, even for the workspace shown.
        keys(&mut app, "h1");
        assert!(!app.sidebar_focused());
        assert_eq!(app.shown().id(), first);
        finish(app);
    }

    #[test]
    fn a_click_selects_and_the_wheel_scrolls() {
        let mut app = app();
        keys(&mut app, "i");
        draw(&mut app, WIDE);
        // Row 2 of the screen is the second row of the list: task `a`.
        click(&mut app, 5, 2);
        assert_eq!(app.mode(), Mode::Command);
        assert!(app.sidebar_focused());
        assert_eq!(selected(&app), "a");
        assert_eq!(app.notice(Instant::now()), None, "nothing was opened");
        click(&mut app, 5, 1);
        assert_eq!(selected(&app), "one");
        assert_eq!(app.sidebar.rows().len(), 5, "a click folds");
        click(&mut app, 5, 1);
        assert_eq!(app.sidebar.rows().len(), 7);
        // The border and the space below select nothing.
        click(&mut app, 0, 3);
        click(&mut app, 5, 20);
        assert_eq!(selected(&app), "one");

        let small = Rect::new(0, 0, 140, 7);
        draw(&mut app, small);
        mouse(&mut app, MouseEventKind::ScrollDown, 5, 2);
        assert_eq!(app.sidebar.top(), 3);
        assert_eq!(selected(&app), "one");
        click(&mut app, 5, 1);
        assert_eq!(selected(&app), "two", "rows are counted from the top one");
        finish(app);
    }

    #[test]
    fn clicks_elsewhere_leave_the_sidebar_and_the_preview_takes_its_own() {
        let mut app = app();
        {
            let mut parser = app.shown().term().parser();
            for i in 0..100 {
                parser.process(format!("line {i}\r\n").as_bytes());
            }
        }
        keys(&mut app, "hgj");
        draw(&mut app, WIDE);
        // Over the preview the pane underneath can't be scrolled or selected in.
        mouse(&mut app, MouseEventKind::ScrollUp, 40, 5);
        assert_eq!(app.shown().term().parser().screen().scrollback(), 0);
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 40, 5);
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 50, 5);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 50, 5);
        assert_eq!(app.shown().selection(), None);
        assert!(app.take_terminal_output().is_empty(), "nothing copied");
        assert_eq!(app.mode(), Mode::Insert, "as a click on the main pane");
        assert!(!app.sidebar_focused());

        // With an agent selected the main pane shows, and a click there goes to it.
        key(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
        keys(&mut app, "hG");
        draw(&mut app, WIDE);
        click(&mut app, 40, 5);
        assert_eq!(app.mode(), Mode::Insert);
        assert!(!app.sidebar_focused());
        finish(app);
    }

    #[test]
    fn a_drag_begun_in_the_pane_is_finished_over_the_sidebar() {
        let mut app = app();
        app.shown()
            .term()
            .parser()
            .process(b"\x1b[2J\x1b[Habcdefghij\r\n");
        keys(&mut app, "i");
        draw(&mut app, WIDE);
        let left = MouseButton::Left;
        mouse(&mut app, MouseEventKind::Down(left), 28, 1);
        mouse(&mut app, MouseEventKind::Drag(left), 5, 1);
        mouse(&mut app, MouseEventKind::Up(left), 5, 1);
        assert!(!app.take_terminal_output().is_empty(), "copied");
        assert!(!app.sidebar_focused());

        // A program with the mouse gets the release, also over the sidebar.
        app.shown()
            .term()
            .parser()
            .process(b"\x1b[?1002h\x1b[?1006h");
        mouse(&mut app, MouseEventKind::Down(left), 28, 1);
        assert!(app.shown().forwarding());
        mouse(&mut app, MouseEventKind::Drag(left), 5, 2);
        mouse(&mut app, MouseEventKind::Up(left), 5, 2);
        assert!(!app.shown().forwarding());
        assert!(!app.sidebar_focused());
        finish(app);
    }

    #[test]
    fn a_click_or_s_moves_the_focus_to_a_subagent() {
        let mut app = app();
        let line = r#"{"type":"user","message":{"role":"user","content":"go"}}"#;
        app.shown_mut().change_column(|c| {
            c.apply(
                vec![crate::transcript::Update::Records {
                    agent_id: "a".into(),
                    records: crate::transcript::parse_line(line),
                }],
                SystemTime::now(),
            );
        });
        for by_click in [true, false] {
            keys(&mut app, "h");
            if !app.sidebar_focused() {
                keys(&mut app, "h");
            }
            draw(&mut app, WIDE);
            assert_eq!(app.shown().column().focused(), None);
            if by_click {
                let pane = app.areas.subagents;
                click(&mut app, pane.x + 2, pane.y + 1);
            } else {
                keys(&mut app, "s");
            }
            assert_eq!(app.shown().column().focused(), Some("a"));
            assert!(!app.sidebar_focused());
        }
        finish(app);
    }

    #[test]
    fn a_narrow_window_shows_the_sidebar_over_the_panes_only_while_focused() {
        let screen = Rect::new(0, 0, 90, 30);
        let mut app = app_with(Config::default(), screen);
        app.sidebar
            .set_projects(vec![project("one", &[("a", "ida")])]);
        let size = |app: &App| app.shown().term().parser().screen().size();
        let full = size(&app);
        assert_eq!(app.areas.main.x, 0);
        assert!(!text(&draw(&mut app, screen)).contains(" sidebar "));

        app.mode = Mode::Command;
        keys(&mut app, "hgj");
        let drawn = text(&draw(&mut app, screen));
        assert!(
            drawn.contains(" sidebar ") && drawn.contains(" preview "),
            "{drawn}"
        );
        assert_eq!(app.areas.main.x, 0);
        assert_eq!(size(&app), full, "the PTY keeps its size");
        click(&mut app, 3, 1);
        assert_eq!(
            selected(&app),
            "one",
            "over the main pane, the click is its own"
        );
        assert_eq!(app.shown().selection(), None);

        keys(&mut app, "l");
        assert!(!text(&draw(&mut app, screen)).contains(" sidebar "));
        finish(app);
    }

    #[test]
    fn a_configured_width_and_scrollback_are_used() {
        let mut config = Config::default();
        config.layout.sidebar_width = 30;
        config.scrollback = 5;
        config.subagents.max_panes = 1;
        let app = app_with(config, WIDE);
        assert_eq!(app.areas.sidebar.width, 30);
        assert_eq!(app.areas.main.x, 30);
        assert_eq!(app.shown().column().config().max_panes, 1);
        {
            let mut parser = app.shown().term().parser();
            for i in 0..100 {
                parser.process(format!("line {i}\r\n").as_bytes());
            }
        }
        app.shown().term().scroll(100);
        assert_eq!(app.shown().term().parser().screen().scrollback(), 5);
        finish(app);
    }

    #[test]
    fn config_warnings_are_shown_after_what_is_there() {
        let mut app = app_with(Config::default(), WIDE);
        let now = Instant::now();
        app.show_warnings(vec![], now);
        assert_eq!(app.notice(now), None);
        app.notices.show("already", now);
        app.show_warnings(vec!["first".into(), "second".into()], now);
        for (i, text) in ["already", "first", "second"].into_iter().enumerate() {
            let at = now + i as u32 * crate::notice::LIFETIME;
            assert_eq!(app.notice(at), Some(text));
        }
        finish(app);
    }

    #[test]
    fn tracker_changes_reach_the_sidebar_and_redraw_only_then() {
        let root = std::env::temp_dir().join(format!("wi-test-sidebar-{}", Uuid::new_v4()));
        let task = root.join("projects/one/tasks/a");
        fs::create_dir_all(&task).unwrap();
        fs::write(task.join("TASK.md"), "---\nid: ida\n---\n# First\n").unwrap();
        let mut app = app_with(Config::default(), WIDE);
        app.watch_tracker(root.clone());
        let wait = |app: &mut App, title: &str| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !app.sidebar.rows().iter().any(|r| r.title == title) {
                assert!(Instant::now() < deadline, "no {title}");
                std::thread::sleep(Duration::from_millis(20));
                app.tick();
            }
        };
        wait(&mut app, "First");
        app.mode = Mode::Command;
        keys(&mut app, "hgj");
        let seq = app.sidebar.seq();
        app.tick();
        assert_eq!(app.sidebar.seq(), seq);
        fs::write(task.join("TASK.md"), "---\nid: ida\n---\n# Renamed\n").unwrap();
        wait(&mut app, "Renamed");
        assert_eq!(selected(&app), "Renamed");
        assert!(app.sidebar.seq() > seq);
        finish(app);
        let _ = fs::remove_dir_all(&root);
    }
}
