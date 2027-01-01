use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::style::Color;
use uuid::Uuid;

use super::*;
use crate::app::Mode;
use crate::config::Config;
use crate::input::BareModifiers;
use crate::platform::shell;
use crate::session::Launch;
use crate::tracker::Tracker;
use crate::viewer::{CHECK, Page};

const SCREEN: Rect = Rect::new(0, 0, 140, 20);

/// An app in COMMAND with the sidebar focused on task `Alpha` of project `One`, whose tracker is
/// in a folder of its own. Its rows are `One`, `Alpha`, the heading and this workspace.
struct Fixture {
    app: App,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture::on(SCREEN)
    }

    fn on(screen: Rect) -> Fixture {
        let root = std::env::temp_dir().join(format!("wi-test-read-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("projects/one/tasks/alpha")).unwrap();
        fs::write(
            root.join("projects/one/PROJECT.md"),
            "---\nid: idp\n---\n# One\n\nThe project.\n",
        )
        .unwrap();
        let body: String = (0..40).map(|i| format!("line {i}\n\n")).collect();
        fs::write(
            root.join("projects/one/tasks/alpha/TASK.md"),
            format!("---\nid: ida\n---\n# Alpha\n\n{body}"),
        )
        .unwrap();
        let cwd = std::env::current_dir().unwrap();
        let program = shell::echoing_program().join(" ");
        let app = App::new(
            &cwd,
            screen,
            Launch::new_session(),
            Some(&program),
            Config::default(),
            None,
        )
        .unwrap();
        let mut fixture = Fixture { app, root };
        fixture.load();
        fixture.draw(screen);
        fixture.app.mode = Mode::Command;
        fixture.keys("hgj");
        fixture
    }

    fn load(&mut self) {
        let mut tracker = Tracker::new(&self.root);
        tracker.poll();
        self.app.sidebar.set_projects(tracker.projects().to_vec());
    }

    fn task(&self) -> PathBuf {
        self.root.join("projects/one/tasks/alpha/TASK.md")
    }

    fn draw(&mut self, screen: Rect) -> Terminal<TestBackend> {
        let areas = self.app.areas(screen);
        let now = SystemTime::now();
        self.app.layout_frame(&areas, now);
        let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
        let app = &self.app;
        terminal
            .draw(|f| crate::ui::draw(f, app, &areas, now))
            .unwrap();
        terminal
    }

    fn text(&mut self) -> String {
        let terminal = self.draw(SCREEN);
        let buf = terminal.backend().buffer();
        let lines = (0..buf.area.height).map(|y| {
            let line: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
            line.trim_end().to_string()
        });
        lines.collect::<Vec<_>>().join("\n")
    }

    /// Press a key and let it go: else the next press of it would be a repeat.
    fn key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        for kind in [KeyEventKind::Press, KeyEventKind::Release] {
            let key = KeyEvent::new_with_kind(code, modifiers, kind);
            self.app.handle_event(Event::Key(key));
        }
    }

    fn keys(&mut self, chars: &str) {
        for c in chars.chars() {
            self.key(KeyCode::Char(c), KeyModifiers::NONE);
        }
    }

    fn mouse(&mut self, kind: MouseEventKind, column: u16, row: u16) {
        self.app.handle_event(Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    }

    /// The lines scrolled past.
    fn top(&self) -> usize {
        self.app.viewer().unwrap().visible().1
    }

    fn screen_of_pane(&self) -> String {
        self.app.shown().term().parser().screen().contents()
    }

    /// Type `marker` into the pane and wait for its echo, so that anything sent before it would
    /// be on the screen too.
    fn echo(&mut self, marker: &str) {
        self.keys(marker);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.screen_of_pane().contains(marker) {
            assert!(Instant::now() < deadline, "no echo of {marker}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn finish(self) {
        for h in self.app.close() {
            h.join().unwrap();
        }
        let project = self.root.join("projects/one");
        for dir in ["tasks/alpha", "tasks/beta"] {
            for name in ["TASK.md", "notes.md"] {
                let _ = fs::remove_file(project.join(dir).join(name));
            }
            let _ = fs::remove_dir(project.join(dir));
        }
        let _ = fs::remove_file(project.join("PROJECT.md"));
        for dir in [
            project.join("tasks"),
            project.clone(),
            self.root.join("projects"),
            self.root.clone(),
        ] {
            let _ = fs::remove_dir(dir);
        }
    }
}

#[test]
fn v_reads_the_task_or_project_and_v_or_esc_returns_to_the_sidebar() {
    let mut f = Fixture::new();
    let size = f.app.shown().term().parser().screen().size();
    let selected = f.app.sidebar.selected();
    let before = f.app.frame_key();
    f.keys("v");
    assert_ne!(f.app.frame_key(), before, "redraws");
    assert!(!f.app.sidebar_focused() && f.app.preview().is_none());
    let drawn = f.text();
    assert!(drawn.contains(" TASK.md · Alpha "), "{drawn}");
    assert!(
        drawn.contains("line 0") && !drawn.contains(" orchestrator"),
        "{drawn}"
    );
    assert!(drawn.contains("v/Esc close"), "{drawn}");
    assert_eq!(f.app.shown().term().parser().screen().size(), size);
    // Its border is the yellow one.
    let terminal = f.draw(SCREEN);
    let buf = terminal.backend().buffer();
    let areas = f.app.areas;
    assert_eq!(buf[(areas.main.x, areas.main.y)].fg, Color::Yellow);
    assert_eq!(buf[(areas.sidebar.x, areas.sidebar.y)].fg, Color::DarkGray);

    f.keys("v");
    assert!(f.app.viewer().is_none() && f.app.sidebar_focused());
    assert_eq!(f.app.sidebar.selected(), selected);
    assert!(f.text().contains(" preview "));

    f.keys("kv");
    let drawn = f.text();
    assert!(drawn.contains(" PROJECT.md · One "), "{drawn}");
    assert!(drawn.contains("The project."), "{drawn}");
    f.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(f.app.viewer().is_none());
    assert_eq!(f.app.mode(), Mode::Command, "Esc only closes");
    f.finish();
}

#[test]
fn v_elsewhere_says_what_to_select_and_an_open_task_can_be_read() {
    let mut f = Fixture::new();
    f.keys("Gv");
    assert!(f.app.viewer().is_none());
    assert_eq!(f.app.notice(Instant::now()), Some(NOTHING_TO_READ));
    // From the pane of an agent without a task.
    f.keys("lv");
    assert!(f.app.viewer().is_none());
    assert_eq!(f.app.notice(Instant::now()), Some(NO_TASK_FILE));
    f.app.shown_mut().set_task("ida");
    f.app.refresh_sidebar();
    f.keys("hgj");
    assert!(f.app.preview().is_none(), "open");
    f.keys("v");
    assert!(f.text().contains(" TASK.md · Alpha "));
    f.finish();
}

#[test]
fn several_files_are_listed_first() {
    let mut f = Fixture::new();
    fs::write(f.task().with_file_name("notes.md"), "a note\n").unwrap();
    f.keys("v");
    let drawn = f.text();
    assert!(drawn.contains(" files · Alpha "), "{drawn}");
    assert!(
        drawn.contains("TASK.md") && drawn.contains("notes.md"),
        "{drawn}"
    );
    assert!(drawn.contains("v/Esc cancel"), "{drawn}");
    f.keys("jkj");
    f.key(KeyCode::Up, KeyModifiers::NONE);
    f.key(KeyCode::Down, KeyModifiers::NONE);
    f.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(f.text().contains("a note"));
    f.keys("v");
    assert!(f.app.viewer().is_none() && f.app.sidebar_focused());
    f.keys("v");
    f.key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(f.app.viewer().is_none());
    f.finish();
}

#[test]
fn the_keys_and_the_wheel_scroll() {
    let mut f = Fixture::new();
    f.keys("v");
    f.draw(SCREEN);
    let half = usize::from(f.app.areas.main_inner().height / 2);
    f.keys("jj");
    f.key(KeyCode::Down, KeyModifiers::NONE);
    f.keys("k");
    assert_eq!(f.top(), 2);
    f.key(KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert_eq!(f.top(), 2 + half);
    f.key(KeyCode::Char('u'), KeyModifiers::CONTROL);
    assert_eq!(f.top(), 2);
    f.keys("G");
    assert_eq!(f.app.viewer().unwrap().visible().2, 0);
    f.keys("g");
    assert_eq!(f.top(), 0);
    let x = f.app.areas.main.x + 3;
    f.mouse(MouseEventKind::ScrollDown, x, 3);
    assert_eq!(f.top(), 3);
    f.mouse(MouseEventKind::ScrollUp, x, 3);
    assert_eq!(f.top(), 0);
    // The wheel elsewhere leaves it open.
    f.mouse(MouseEventKind::ScrollDown, 3, 3);
    assert!(f.app.viewer().is_some());
    f.finish();
}

#[test]
fn nothing_reaches_the_pane_that_is_covered() {
    let mut f = Fixture::new();
    for i in 0..100 {
        let line = format!("old {i}\r\n");
        f.app.shown().term().parser().process(line.as_bytes());
    }
    // A program that wants every move and click.
    f.app
        .shown()
        .term()
        .parser()
        .process(b"\x1b[?1003h\x1b[?1006h");
    f.keys("v");
    f.draw(SCREEN);
    f.keys("zzxQfanry0");
    f.key(KeyCode::Enter, KeyModifiers::NONE);
    f.key(KeyCode::Tab, KeyModifiers::NONE);
    f.key(KeyCode::Char('c'), KeyModifiers::CONTROL);
    f.app.handle_event(Event::Paste("pasted".into()));
    let left = MouseButton::Left;
    let x = f.app.areas.main.x + 3;
    for kind in [
        MouseEventKind::Moved,
        MouseEventKind::Down(left),
        MouseEventKind::Drag(left),
        MouseEventKind::Up(left),
        MouseEventKind::Down(MouseButton::Right),
        MouseEventKind::Up(MouseButton::Right),
        // A release without its press.
        MouseEventKind::Up(left),
        MouseEventKind::ScrollUp,
    ] {
        f.mouse(kind, x, 3);
        assert!(!f.app.shown().forwarding(), "{kind:?}");
    }
    assert!(f.app.viewer().is_some(), "still reading");
    assert_eq!(f.app.mode(), Mode::Command);
    assert_eq!(f.app.shown().selection(), None);
    assert!(f.app.take_terminal_output().is_empty());
    f.key(KeyCode::Char('a'), KeyModifiers::CONTROL);
    assert!(f.app.viewer().is_none() && f.app.mode() == Mode::Insert);
    f.echo("after");
    let screen = f.screen_of_pane();
    for text in ["zz", "pasted", "[<", "^A"] {
        assert!(!screen.contains(text), "{text} in {screen}");
    }
    f.finish();
}

#[test]
fn whatever_shows_something_else_closes_it_first() {
    let mut f = Fixture::new();
    let closed = |f: &Fixture, how: &str| assert!(f.app.viewer().is_none(), "{how}");

    f.keys("vi");
    closed(&f, "i");
    assert_eq!(f.app.mode(), Mode::Insert);
    f.key(KeyCode::Char('a'), KeyModifiers::CONTROL);

    f.keys("v");
    f.key(KeyCode::Char('a'), KeyModifiers::CONTROL);
    closed(&f, "Ctrl-a");
    assert_eq!(f.app.mode(), Mode::Insert);
    f.key(KeyCode::Char('a'), KeyModifiers::CONTROL);

    f.keys("v");
    f.app
        .set_bare_modifiers(BareModifiers::Reported, Instant::now());
    for kind in [
        KeyEventKind::Press,
        KeyEventKind::Release,
        KeyEventKind::Press,
        KeyEventKind::Release,
    ] {
        let code = KeyCode::Modifier(ModifierKeyCode::LeftControl);
        let mods = if kind == KeyEventKind::Press {
            KeyModifiers::CONTROL
        } else {
            KeyModifiers::NONE
        };
        let key = KeyEvent::new_with_kind(code, mods, kind);
        f.app.handle_event(Event::Key(key));
    }
    closed(&f, "double tap");
    assert_eq!(f.app.mode(), Mode::Insert);
    f.key(KeyCode::Char('a'), KeyModifiers::CONTROL);

    f.keys("vh");
    closed(&f, "h");
    assert!(f.app.sidebar_focused());
    f.keys("vl");
    closed(&f, "l");
    assert!(!f.app.sidebar_focused());

    f.keys("hgjv9");
    assert!(f.app.viewer().is_some(), "no ninth workspace");
    f.keys("1");
    closed(&f, "the number of the one shown");
    assert!(!f.app.sidebar_focused());

    f.keys("hgjvN");
    closed(&f, "N");
    assert!(f.app.form().is_some());
    f.key(KeyCode::Esc, KeyModifiers::NONE);

    f.keys("v");
    let cwd = std::env::current_dir().unwrap();
    let program = shell::echoing_program().join(" ");
    f.app
        .open(&cwd, Launch::new_session(), Some(&program))
        .unwrap();
    closed(&f, "a new workspace");
    assert!(!f.app.sidebar_focused());

    // A click on the subagent column or the sidebar acts as it would without the viewer.
    f.keys("hgjv");
    f.draw(SCREEN);
    let column = f.app.areas.subagents.x + 2;
    f.mouse(MouseEventKind::Down(MouseButton::Left), column, 3);
    closed(&f, "a click on the column");
    f.keys("v");
    f.draw(SCREEN);
    f.mouse(MouseEventKind::Down(MouseButton::Left), 3, 1);
    closed(&f, "a click on the sidebar");
    assert!(f.app.sidebar_focused());
    assert_eq!(f.app.sidebar.selected(), Some(0));

    f.keys("vq");
    assert!(f.app.should_quit());
    f.finish();
}

#[test]
fn the_file_is_followed_also_when_its_folder_is_renamed() {
    let mut f = Fixture::new();
    f.keys("v");
    f.draw(SCREEN);
    let t = Instant::now();
    fs::write(f.task(), "---\nid: ida\n---\nchanged\n").unwrap();
    let before = f.app.frame_key_at(t);
    f.app.tick_at(t + CHECK);
    assert_ne!(f.app.frame_key_at(t), before, "redraws");
    assert!(f.text().contains("changed"));

    let tasks = f.root.join("projects/one/tasks");
    fs::rename(tasks.join("alpha"), tasks.join("beta")).unwrap();
    f.app.tick_at(t + CHECK * 2);
    assert!(f.text().contains("TASK.md isn't there"));
    // The tracker has seen the rename by now.
    f.load();
    f.app.tick_at(t + CHECK * 3);
    assert!(f.text().contains("changed"));
    let viewer = f.app.viewer().unwrap();
    assert!(matches!(viewer.page(), Page::File(_)));
    assert!(viewer.dir().ends_with("beta"));
    f.finish();
}

/// In a narrow window the sidebar lies over the panes, and makes way for the viewer.
#[test]
fn in_a_narrow_window_the_viewer_is_not_under_the_sidebar() {
    let screen = Rect::new(0, 0, 80, 20);
    let mut f = Fixture::on(screen);
    f.draw(screen);
    f.keys("v");
    f.draw(screen);
    assert!(f.app.areas.sidebar.is_empty());
    assert_eq!(f.app.areas.main.x, 0);
    // The hints fit.
    let terminal = f.draw(screen);
    let buf = terminal.backend().buffer();
    let status: String = (0..80).map(|x| buf[(x, 19)].symbol()).collect();
    assert!(status.contains("q quit"), "{status}");
    f.keys("v");
    let terminal = f.draw(screen);
    let buf = terminal.backend().buffer();
    let status: String = (0..80).map(|x| buf[(x, 19)].symbol()).collect();
    assert!(status.contains("v read"), "{status}");
    f.finish();
}
