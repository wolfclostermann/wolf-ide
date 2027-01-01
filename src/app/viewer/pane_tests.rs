//! Viewer panes (SPEC §4.1 "Viewer panes"): `v` from an open task's session, with real programs that
//! echo what is typed beside them, and the task's files in a tracker folder of their own.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::style::Color;
use uuid::Uuid;

use super::super::closing::tests::{add_agent, notice, open, screen_text, select, until};
use super::super::pane::tests::{
    LEFT, SCREEN, app, assert_sizes, claude, command, draw, finish, focused, line, mouse, press,
    settle, term, text, typed, wait_for,
};
use super::super::{Mode, Pane};
use super::*;
use crate::input::BareModifiers;
use crate::platform::shell;
use crate::tiling::PaneId;
use crate::tracker::Tracker;
use crate::viewer::{CHECK, Page};

/// Room for five panes, three above two.
const WIDE: Rect = Rect::new(0, 0, 200, 40);

/// An app in COMMAND whose session is on task `Alpha`, with a long TASK.md.
struct Fixture {
    app: App,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture::with(app(80, 12))
    }

    /// Panes small enough to be tiled side by side.
    fn tiled() -> Fixture {
        let mut f = Fixture::with(app(20, 8));
        draw(&mut f.app, WIDE);
        f
    }

    fn with(mut app: App) -> Fixture {
        let root = std::env::temp_dir().join(format!("wi-test-pane-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("projects/one/tasks/alpha")).unwrap();
        fs::write(
            root.join("projects/one/PROJECT.md"),
            "---\nid: idp\n---\n# One\n",
        )
        .unwrap();
        let body: String = (0..60).map(|i| format!("line {i}\n\n")).collect();
        let file = root.join("projects/one/tasks/alpha/TASK.md");
        fs::write(file, format!("---\nid: ida\n---\n# Alpha\n\n{body}")).unwrap();
        let mut tracker = Tracker::new(&root);
        tracker.poll();
        app.sidebar.set_projects(tracker.projects().to_vec());
        app.shown_mut().set_task("ida");
        app.refresh_sidebar();
        app.mode = Mode::Command;
        Fixture { app, root }
    }

    fn task(&self) -> PathBuf {
        self.root.join("projects/one/tasks/alpha/TASK.md")
    }

    /// `v` from the focused pane, drawn on [`SCREEN`].
    fn read(&mut self) -> PaneId {
        command(&mut self.app, "v");
        focused(&self.app)
    }

    fn shell(&mut self, screen: Rect) -> PaneId {
        self.app.mode = Mode::Command;
        press(&mut self.app, '!', KeyModifiers::NONE);
        draw(&mut self.app, screen);
        self.app.mode = Mode::Command;
        focused(&self.app)
    }

    fn key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        self.app
            .handle_event(Event::Key(KeyEvent::new(code, modifiers)));
        self.app.held.let_go();
    }

    fn viewer(&self, id: PaneId) -> &Viewer {
        let mut sessions = self.app.sessions();
        let pane = sessions.find_map(|w| w.pane(id)).expect("the pane");
        pane.viewer().expect("a viewer")
    }

    /// The lines scrolled past.
    fn top(&self, id: PaneId) -> usize {
        self.viewer(id).visible().1
    }

    /// The text that the viewer shows, wherever it is.
    fn shows(&self, id: PaneId) -> String {
        let lines = self.viewer(id).visible().0;
        let lines: Vec<String> = lines.iter().map(ToString::to_string).collect();
        lines.join("\n")
    }

    fn screen(&mut self) -> String {
        screen_text(&draw(&mut self.app, SCREEN))
    }

    fn finish(self) {
        finish(self.app);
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

/// Where pane `id` is on `screen`.
fn area(app: &mut App, screen: Rect, id: PaneId) -> Rect {
    let areas = app.areas(screen);
    let tiles = app.shown().tiles(&areas);
    tiles.iter().find(|t| t.id == id).unwrap().area
}

fn colour(terminal: &Terminal<TestBackend>, at: Rect) -> Color {
    terminal.backend().buffer()[(at.x, at.y)].fg
}

fn double_tap(app: &mut App) {
    app.set_bare_modifiers(BareModifiers::Reported, Instant::now());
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
        app.handle_event(Event::Key(KeyEvent::new_with_kind(code, mods, kind)));
    }
}

#[test]
fn v_opens_the_task_file_beside_claude_and_only_once() {
    let mut f = Fixture::new();
    let claude = claude(&f.app);
    settle(&mut f.app, &[claude]);
    let id = f.read();
    assert_ne!(id, claude);
    assert!(f.app.viewer().is_none(), "not over the main area");
    assert_eq!((f.app.mode, f.app.shown().pane_count()), (Mode::Command, 2));
    assert_sizes_of_terms(&f.app);
    let pane = f.app.shown().pane(id).unwrap();
    assert_eq!(pane.folder(), f.app.shown().folder());
    let terminal = draw(&mut f.app, SCREEN);
    let drawn = screen_text(&terminal);
    assert!(drawn.contains("┌ TASK.md · Alpha · ↓"), "{drawn}");
    assert!(
        drawn.contains("line 0") && drawn.contains(" orchestrator"),
        "{drawn}"
    );
    let at = area(&mut f.app, SCREEN, id);
    assert_eq!(colour(&terminal, at), Color::Yellow);

    // From Claude's pane and from a shell it is focused, and opens no second.
    f.app.shown_mut().focus_pane(claude);
    assert_eq!(f.read(), id);
    let shell = f.shell(SCREEN);
    assert_eq!(f.read(), id);
    assert_eq!(f.app.shown().pane_count(), 3);
    // Also from a subagent, which loses the focus.
    f.app.shown_mut().focus_pane(shell);
    add_agent(&mut f.app);
    command(&mut f.app, "sv");
    assert!(!f.app.in_column());
    assert_eq!((focused(&f.app), f.app.shown().pane_count()), (id, 3));

    // It runs nothing, so a warning doesn't count it.
    assert_eq!(f.app.shown().running().beside, 1);
    f.finish();
}

fn assert_sizes_of_terms(app: &App) {
    for tile in app.shown().tiles(&app.areas).iter().filter(|t| t.open) {
        let pane = app.shown().pane(tile.id).unwrap();
        if let Some(term) = pane.term() {
            assert_eq!(term.resized().1.0, tile.inner().height);
        }
    }
}

#[test]
fn from_a_shell_or_a_subagent_it_has_the_folder_of_where_it_was_opened() {
    let mut f = Fixture::new();
    let elsewhere = std::env::current_dir().unwrap().join("src");
    let areas = f.app.areas;
    let spawn = |size| {
        let term = crate::term::Term::spawn(&elsewhere, &shell::echoing_program(), &[], size, 100)?;
        Ok(Content::Term(term))
    };
    f.app
        .shown_mut()
        .open_pane("sh", &elsewhere, &areas, spawn)
        .unwrap();
    let id = f.read();
    assert_eq!(f.app.shown().pane(id).unwrap().folder(), elsewhere);
    // So `!` from it starts there.
    let shell = f.shell(SCREEN);
    assert_eq!(f.app.shown().pane(shell).unwrap().folder(), elsewhere);

    // From a subagent, that of the session.
    f.app.shown_mut().focus_pane(id);
    command(&mut f.app, "x");
    f.app.shown_mut().focus_pane(shell);
    add_agent(&mut f.app);
    command(&mut f.app, "sv");
    let id = focused(&f.app);
    assert!(!f.app.in_column());
    assert_eq!(
        f.app.shown().pane(id).unwrap().folder(),
        f.app.shown().folder()
    );
    f.finish();
}

#[test]
fn without_a_task_or_its_file_in_the_tracker_it_says_so() {
    let mut f = Fixture::new();
    f.app.shown_mut().set_task("gone");
    assert_eq!(f.read(), claude(&f.app));
    assert_eq!(notice(&f.app), TASK_NOT_FOUND);
    let agent = open(&mut f.app);
    command(&mut f.app, "v");
    assert_eq!(notice(&f.app), NO_TASK_FILE);
    assert_eq!(f.app.session(agent).unwrap().pane_count(), 1);
    assert!(f.app.viewer().is_none());
    f.finish();
}

#[test]
fn the_keys_and_the_wheel_scroll_it() {
    let mut f = Fixture::new();
    let claude = claude(&f.app);
    let id = f.read();
    let inner = area(&mut f.app, SCREEN, id);
    let half = usize::from(inner.height - 2) / 2;
    let seq = f.app.frame_key();
    command(&mut f.app, "jj");
    assert_ne!(f.app.frame_key(), seq, "redraws");
    f.key(KeyCode::Down, KeyModifiers::NONE);
    command(&mut f.app, "k");
    assert_eq!(f.top(id), 2);
    f.key(KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(f.top(id), 1);
    f.key(KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert_eq!(f.top(id), 1 + half);
    f.key(KeyCode::Char('u'), KeyModifiers::CONTROL);
    assert_eq!(f.top(id), 1);
    command(&mut f.app, "G");
    assert_eq!(f.viewer(id).visible().2, 0);
    let drawn = f.screen();
    assert!(drawn.contains("TASK.md · Alpha · ↑"), "{drawn}");
    command(&mut f.app, "g");
    assert_eq!(f.top(id), 0);
    assert_eq!(focused(&f.app), id, "none of these moves the focus");

    // The wheel, also without the focus and in INSERT, which it leaves.
    let (x, y) = (inner.x + 3, inner.y + 3);
    mouse(&mut f.app, MouseEventKind::ScrollDown, x, y);
    assert_eq!(f.top(id), 3);
    command(&mut f.app, "ki");
    mouse(&mut f.app, MouseEventKind::ScrollUp, x, y);
    assert_eq!(
        (f.top(id), focused(&f.app), f.app.mode),
        (0, claude, Mode::Insert)
    );

    // A drag selects nothing, as over the main area.
    f.app.mode = Mode::Command;
    mouse(&mut f.app, MouseEventKind::Down(LEFT), x, y);
    mouse(&mut f.app, MouseEventKind::Drag(LEFT), x + 6, y);
    mouse(&mut f.app, MouseEventKind::Up(LEFT), x + 6, y);
    assert_eq!(f.app.shown().selection(), None);
    assert!(f.app.take_terminal_output().is_empty());
    f.finish();
}

#[test]
fn each_closing_key_closes_it_and_the_focus_goes_back() {
    let mut f = Fixture::new();
    let claude = claude(&f.app);
    let shell = f.shell(SCREEN);
    for from in [claude, shell] {
        for key in [
            KeyCode::Char('v'),
            KeyCode::Char('x'),
            KeyCode::Char('X'),
            KeyCode::Esc,
        ] {
            f.app.shown_mut().focus_pane(from);
            f.read();
            assert_eq!(f.app.shown().pane_count(), 3);
            f.key(key, KeyModifiers::NONE);
            assert_eq!(f.app.shown().pane_count(), 2, "{key:?}");
            assert_eq!((focused(&f.app), f.app.mode), (from, Mode::Command));
            assert!(f.app.shown().hidden_panes().is_empty() && !f.app.sidebar_focused());
            draw(&mut f.app, SCREEN);
            assert_sizes(&f.app);
        }
    }
    // Held, `x` doesn't go on to the shell it falls to.
    f.read();
    let t0 = Instant::now();
    for n in 0..30 {
        let key = Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        f.app
            .handle_event_at(key, t0 + Duration::from_millis(n * 50));
    }
    assert_eq!(f.app.shown().pane_count(), 2);
    assert!(f.app.shown().hidden_panes().is_empty());
    f.finish();
}

#[test]
fn several_files_are_listed_in_the_pane() {
    let mut f = Fixture::new();
    fs::write(f.task().with_file_name("notes.md"), "a note\n").unwrap();
    let id = f.read();
    let drawn = f.screen();
    assert!(drawn.contains("┌ files · Alpha ─"), "{drawn}");
    assert!(drawn.contains("TASK.md") && drawn.contains("notes.md"));
    assert!(drawn.contains("⏎ open · j/k move · v/Esc close"), "{drawn}");
    command(&mut f.app, "jkj");
    f.key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(f.shows(id).contains("a note"));
    assert!(f.screen().contains("┌ notes.md · Alpha ─"));
    command(&mut f.app, "v");
    assert_eq!(f.app.shown().pane_count(), 1);
    f.read();
    f.key(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(f.app.shown().pane_count(), 1);
    f.finish();
}

#[test]
fn it_is_left_in_every_direction_of_a_grid() {
    let mut f = Fixture::tiled();
    let claude = claude(&f.app);
    let a = f.shell(WIDE);
    command(&mut f.app, "v");
    let id = focused(&f.app);
    draw(&mut f.app, WIDE);
    let (b, c) = (f.shell(WIDE), f.shell(WIDE));
    let at = |f: &mut Fixture, id| area(&mut f.app, WIDE, id);
    // The viewer is the rightmost of the upper three.
    assert_eq!(at(&mut f, claude).y, at(&mut f, id).y);
    assert!(at(&mut f, a).x < at(&mut f, id).x && at(&mut f, b).y > at(&mut f, id).y);
    let go = |f: &mut Fixture, key: KeyCode| {
        f.app.shown_mut().focus_pane(id);
        f.app.mode = Mode::Command;
        f.app.sidebar_focused = false;
        f.app.shown_mut().focus_main();
        draw(&mut f.app, WIDE);
        f.key(key, KeyModifiers::NONE);
        draw(&mut f.app, WIDE);
    };
    for key in [KeyCode::Char('h'), KeyCode::Left] {
        go(&mut f, key);
        assert_eq!(focused(&f.app), a, "{key:?}");
    }
    // Nothing to the right, nor a subagent: it stays, and `h` still leaves.
    for key in [KeyCode::Char('l'), KeyCode::Right] {
        go(&mut f, key);
        assert_eq!(focused(&f.app), id);
        assert!(!f.app.in_column() && !f.app.sidebar_focused());
    }
    add_agent(&mut f.app);
    for key in [
        KeyCode::Char('l'),
        KeyCode::Right,
        KeyCode::Char('s'),
        KeyCode::Char('S'),
    ] {
        go(&mut f, key);
        assert!(f.app.in_column(), "{key:?}");
        // Back from there.
        command(&mut f.app, "h");
        assert_eq!((f.app.in_column(), focused(&f.app)), (false, id));
    }
    // Alone in the lower row, so with nothing to its left: on to the sidebar, and back.
    for pane in [a, b, c, id] {
        f.app.shown_mut().close_pane(pane);
    }
    draw(&mut f.app, WIDE);
    f.shell(WIDE);
    let id = f.read();
    draw(&mut f.app, Rect::new(0, 0, 120, 40));
    let (top, low) = (
        area(&mut f.app, Rect::new(0, 0, 120, 40), claude),
        area(&mut f.app, Rect::new(0, 0, 120, 40), id),
    );
    assert!(low.y > top.y && low.x == top.x);
    f.key(KeyCode::Char('h'), KeyModifiers::NONE);
    assert!(f.app.sidebar_focused());
    command(&mut f.app, "l");
    assert_eq!((f.app.sidebar_focused(), focused(&f.app)), (false, id));
    // Zoomed, too.
    command(&mut f.app, "z");
    assert!(f.app.shown().zoomed());
    let drawn = f.screen();
    assert!(drawn.contains("TASK.md · Alpha · ↓"), "{drawn}");
    assert!(drawn.contains(" · zoomed "), "{drawn}");
    command(&mut f.app, "h");
    assert!(f.app.sidebar_focused());
    f.app.sidebar_focused = false;
    command(&mut f.app, "z");
    // A click elsewhere.
    f.app.shown_mut().focus_pane(id);
    draw(&mut f.app, SCREEN);
    let there = area(&mut f.app, SCREEN, claude);
    mouse(
        &mut f.app,
        MouseEventKind::Down(LEFT),
        there.x + 2,
        there.y + 2,
    );
    assert_eq!(focused(&f.app), claude);
    f.finish();
}

#[test]
fn with_a_viewer_focused_the_mode_is_never_insert() {
    let mut f = Fixture::new();
    let claude = claude(&f.app);
    settle(&mut f.app, &[claude]);
    let id = f.read();
    let at = area(&mut f.app, SCREEN, id);
    let (x, y) = (at.x + 3, at.y + 3);

    // A click in INSERT, and one in COMMAND from a subagent.
    command(&mut f.app, "ki");
    assert_eq!(f.app.mode, Mode::Insert);
    mouse(&mut f.app, MouseEventKind::Down(LEFT), x, y);
    mouse(&mut f.app, MouseEventKind::Up(LEFT), x, y);
    assert_eq!((focused(&f.app), f.app.mode), (id, Mode::Command));
    add_agent(&mut f.app);
    command(&mut f.app, "s");
    mouse(&mut f.app, MouseEventKind::Down(LEFT), x, y);
    assert!(!f.app.in_column());
    assert_eq!((focused(&f.app), f.app.mode), (id, Mode::Command));

    // `i`, a double tap and Ctrl-a go to Claude's pane, and send it nothing.
    for how in ["i", "tap", "ctrl-a"] {
        f.app.shown_mut().focus_pane(id);
        f.app.mode = Mode::Command;
        match how {
            "i" => f.key(KeyCode::Char('i'), KeyModifiers::NONE),
            "tap" => double_tap(&mut f.app),
            _ => f.key(KeyCode::Char('a'), KeyModifiers::CONTROL),
        }
        assert_eq!(
            (focused(&f.app), f.app.mode),
            (claude, Mode::Insert),
            "{how}"
        );
    }
    typed(&mut f.app, "after");
    wait_for(&mut f.app, claude, "after");
    assert!(!text(&f.app, claude).contains("^A"));

    // Nor does a click on a preview, which goes to the main area.
    f.app.shown_mut().focus_pane(id);
    f.app.mode = Mode::Command;
    // A task that isn't open, whose row follows Alpha's.
    let beta = f.root.join("projects/one/tasks/beta");
    fs::create_dir(&beta).unwrap();
    fs::write(beta.join("TASK.md"), "---\nid: idb\n---\n# Beta\n").unwrap();
    let mut tracker = Tracker::new(&f.root);
    tracker.poll();
    f.app.sidebar.set_projects(tracker.projects().to_vec());
    f.app.refresh_sidebar();
    f.app.focus_sidebar();
    let mut rows = f.app.sidebar.rows().iter();
    let row = rows.position(|r| r.title == "Beta").expect("its row");
    f.app.sidebar.select(row);
    draw(&mut f.app, SCREEN);
    assert!(f.app.preview().is_some());
    let main = f.app.areas.main;
    mouse(&mut f.app, MouseEventKind::Down(LEFT), main.right() - 3, y);
    assert_eq!((focused(&f.app), f.app.mode), (claude, Mode::Insert));
    // A paste with it focused goes nowhere.
    f.app.shown_mut().focus_pane(id);
    f.app.mode = Mode::Command;
    f.app.handle_event(Event::Paste("pasted".into()));
    assert_eq!(notice(&f.app), "Paste ignored in COMMAND mode");
    f.finish();
}

#[test]
fn a_shell_ending_while_typed_into_leaves_command_mode() {
    let mut f = Fixture::new();
    let id = f.read();
    let shell = f.shell(SCREEN);
    settle(&mut f.app, &[shell]);
    f.app.mode = Mode::Insert;
    term(&f.app, shell).write(shell::end_echoing_program());
    until(&mut f.app, "its end", |app| app.shown().pane_count() == 2);
    assert_eq!((focused(&f.app), f.app.mode), (id, Mode::Command));
    // What is still being typed is no command.
    let now = Instant::now();
    for (i, c) in "qvxX!".chars().enumerate() {
        let key = Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        let at = now + Duration::from_millis(i as u64 * 50);
        f.app.handle_event_at(key, at);
    }
    assert!(!f.app.should_quit());
    assert_eq!((focused(&f.app), f.app.shown().pane_count()), (id, 2));
    // After a pause it is.
    let key = Event::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    f.app.handle_event_at(key, now + Duration::from_secs(5));
    assert_eq!(f.top(id), 1);
    f.finish();
}

#[test]
fn the_file_is_followed() {
    let mut f = Fixture::new();
    let id = f.read();
    command(&mut f.app, "G");
    let end = f.top(id);
    let mut t = Instant::now();
    let mut next = |f: &mut Fixture| {
        t += CHECK;
        let before = f.app.frame_key_at(t);
        f.app.tick_at(t);
        let changed = f.app.frame_key_at(t).panes != before.panes;
        draw(&mut f.app, SCREEN);
        changed
    };
    // It shrinks.
    fs::write(f.task(), "one\n\ntwo\n").unwrap();
    assert!(next(&mut f));
    assert!(end > 0 && f.top(id) == 0 && f.shows(id).contains("two"));
    // Not UTF-8.
    fs::write(f.task(), b"bad \xff byte\n").unwrap();
    assert!(next(&mut f));
    assert!(f.shows(id).contains("bad \u{fffd} byte"), "{}", f.shows(id));
    // Gone, with its folder renamed, and found again by its id.
    fs::write(f.task(), "---\nid: ida\n---\nback\n").unwrap();
    assert!(next(&mut f));
    let tasks = f.root.join("projects/one/tasks");
    fs::rename(tasks.join("alpha"), tasks.join("beta")).unwrap();
    assert!(next(&mut f));
    assert!(f.screen().contains("TASK.md isn't there"));
    let mut tracker = Tracker::new(&f.root);
    tracker.poll();
    f.app.sidebar.set_projects(tracker.projects().to_vec());
    assert!(next(&mut f));
    assert!(f.shows(id).contains("back"));
    assert!(f.viewer(id).dir().ends_with("beta"));
    assert!(matches!(f.viewer(id).page(), Page::File(_)));
    f.finish();
}

#[test]
fn one_that_is_not_seen_is_not_read_until_it_is() {
    let mut f = Fixture::new();
    let claude = claude(&f.app);
    let id = f.read();
    let session = f.app.shown().id();
    let mut t = Instant::now();
    let mut n = 0;
    // Change the file, then see that it is read only once it is seen again.
    let mut unseen = |f: &mut Fixture, how: &str, back: &dyn Fn(&mut Fixture)| {
        n += 1;
        let new = format!("version {n}\n");
        fs::write(f.task(), &new).unwrap();
        t += CHECK;
        f.app.tick_at(t);
        assert!(!f.shows(id).contains(new.trim()), "{how}");
        back(f);
        f.app.tick_at(t);
        assert!(f.shows(id).contains(new.trim()), "{how}: {}", f.shows(id));
        draw(&mut f.app, SCREEN);
    };
    // Zoomed away.
    f.app.shown_mut().focus_pane(claude);
    command(&mut f.app, "z");
    unseen(&mut f, "zoomed away", &|f| command(&mut f.app, "z"));
    // Collapsed: too low for two.
    let low = Rect::new(0, 0, 120, 20);
    draw(&mut f.app, low);
    let areas = f.app.areas;
    let tiles = f.app.shown().tiles(&areas);
    assert!(!tiles.iter().find(|t| t.id == id).unwrap().open);
    assert!(screen_text(&draw(&mut f.app, low)).contains("▸ TASK.md · Alpha"));
    unseen(&mut f, "collapsed", &|f| {
        draw(&mut f.app, SCREEN);
    });
    // In the background, and hidden.
    let other = open(&mut f.app);
    unseen(&mut f, "in the background", &|f| {
        f.app.show_session(session);
    });
    f.app.hide_session(session, Instant::now());
    assert_eq!(f.app.shown().id(), other);
    unseen(&mut f, "hidden", &|f| f.app.show_session(session));
    // Under the viewer over the main area.
    select(&mut f.app, session);
    f.app.sidebar.select(1);
    press(&mut f.app, 'v', KeyModifiers::NONE);
    assert!(f.app.viewer().is_some());
    unseen(&mut f, "covered", &|f| {
        f.app.held.let_go();
        press(&mut f.app, 'v', KeyModifiers::NONE);
    });
    assert_eq!(f.app.session(session).unwrap().pane_count(), 2);
    assert!(f.app.session(session).unwrap().pane(claude).is_some());
    f.finish();
}

#[test]
fn a_narrow_pane_keeps_its_border() {
    let mut f = Fixture::tiled();
    let code = "x".repeat(200);
    let wide = "漢字".repeat(60);
    let text = format!(
        "# {wide}\n\n{code}\n\n{wide}\n\n| a | b | c | d | e | f |\n|---|---|---|---|---|---|\n\
         | {code} | {wide} | 3 | 4 | 5 | 6 |\n\n```\n{code}\n\t{wide}\n```\n"
    );
    fs::write(f.task(), text).unwrap();
    command(&mut f.app, "v");
    let id = focused(&f.app);
    for width in [200, 90, 60, 30, 12] {
        let screen = Rect::new(0, 0, width, 30);
        draw(&mut f.app, screen);
        for _ in 0..4 {
            let at = area(&mut f.app, screen, id);
            let terminal = draw(&mut f.app, screen);
            let buf = terminal.backend().buffer();
            for y in at.y + 1..at.bottom() - 1 {
                for x in [at.x, at.right() - 1] {
                    assert_eq!(buf[(x, y)].symbol(), "│", "{width}: {}", line(&terminal, y));
                }
            }
            f.key(KeyCode::Char('d'), KeyModifiers::CONTROL);
        }
        command_at(&mut f.app, screen, "g");
    }
    f.finish();
}

fn command_at(app: &mut App, screen: Rect, keys: &str) {
    for c in keys.chars() {
        press(app, c, KeyModifiers::NONE);
        draw(app, screen);
    }
}

#[test]
fn it_stays_with_its_session() {
    let mut f = Fixture::new();
    let id = f.read();
    command(&mut f.app, "jj");
    let session = f.app.shown().id();
    draw(&mut f.app, Rect::new(0, 0, 150, 50));
    assert_eq!(f.top(id), 2);
    f.app.hide_session(session, Instant::now());
    select(&mut f.app, session);
    f.key(KeyCode::Enter, KeyModifiers::NONE);
    draw(&mut f.app, SCREEN);
    assert_eq!((focused(&f.app), f.top(id)), (id, 2));

    // A Claude started again takes the panes over.
    let other = open(&mut f.app);
    let [old, new] = &mut f.app.workspaces[..] else {
        panic!("two sessions")
    };
    assert_eq!((old.id(), new.id()), (session, other));
    new.adopt_panes(old, false);
    assert!(new.pane(id).is_some_and(|p| p.viewer().is_some()));
    assert_eq!(new.viewer_pane(), Some(id));
    assert_eq!(old.viewer_pane(), None);
    f.finish();
}

/// A task that gets ready must not take the user away from reading.
#[test]
fn a_focused_viewer_pane_counts_as_reading() {
    let mut f = Fixture::new();
    assert!(f.app.may_show());
    f.read();
    assert!(!f.app.may_show());
    command(&mut f.app, "h");
    assert!(f.app.may_show(), "the sidebar has the focus");
    f.finish();
}

#[test]
fn its_hints_fit_in_80_columns() {
    let mut f = Fixture::new();
    f.read();
    let screen = Rect::new(0, 0, 80, 40);
    let status = line(&draw(&mut f.app, screen), 39);
    let expected = " COMMAND   v/Esc close · j/k ^d^u g/G scroll · h/l/Tab leave · i type · q quit";
    assert!(status.starts_with(expected), "{status}");
    command(&mut f.app, "h");
    let status = line(&draw(&mut f.app, screen), 39);
    assert!(status.contains("v read"), "{status}");
    f.finish();
}

/// `Tab` and `Shift-Tab` go round the panes in the order they were opened, also over collapsed ones.
#[test]
fn tab_goes_round_the_panes() {
    let mut f = Fixture::new();
    let claude = claude(&f.app);
    f.key(KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(focused(&f.app), claude, "nothing with one pane");
    let shell = f.shell(SCREEN);
    let id = f.read();
    // Of three, at least one is a row here.
    let low = Rect::new(0, 0, 120, 30);
    draw(&mut f.app, low);
    let areas = f.app.areas;
    assert!(f.app.shown().tiles(&areas).iter().any(|t| !t.open));
    for (key, modifiers, to) in [
        (KeyCode::Tab, KeyModifiers::NONE, claude),
        (KeyCode::Tab, KeyModifiers::NONE, shell),
        (KeyCode::Tab, KeyModifiers::NONE, id),
        (KeyCode::BackTab, KeyModifiers::SHIFT, shell),
        (KeyCode::BackTab, KeyModifiers::NONE, claude),
        (KeyCode::BackTab, KeyModifiers::SHIFT, id),
    ] {
        f.key(key, modifiers);
        draw(&mut f.app, low);
        assert_eq!((focused(&f.app), f.app.mode), (to, Mode::Command));
        let areas = f.app.areas;
        let tiles = f.app.shown().tiles(&areas);
        assert!(tiles.iter().any(|t| t.id == to && t.open), "it opens");
    }

    // Not zoomed away from, nor from the sidebar or a subagent.
    command(&mut f.app, "z");
    f.key(KeyCode::Tab, KeyModifiers::NONE);
    assert!(f.app.shown().zoomed() && focused(&f.app) == id);
    command(&mut f.app, "z");
    add_agent(&mut f.app);
    command(&mut f.app, "s");
    f.key(KeyCode::Tab, KeyModifiers::NONE);
    assert!(f.app.in_column());
    command(&mut f.app, "h");
    f.app.focus_sidebar();
    f.key(KeyCode::Tab, KeyModifiers::NONE);
    assert!(f.app.sidebar_focused() && focused(&f.app) == id);
    f.finish();
}

/// No program is sent it: what is typed after it arrives with nothing in between.
#[test]
fn tab_reaches_no_program() {
    let mut f = Fixture::new();
    let claude = claude(&f.app);
    let shell = f.shell(SCREEN);
    settle(&mut f.app, &[claude, shell]);
    f.app.mode = Mode::Command;
    for _ in 0..2 {
        f.key(KeyCode::Tab, KeyModifiers::NONE);
        f.key(KeyCode::BackTab, KeyModifiers::SHIFT);
    }
    for id in [claude, shell] {
        f.app.shown_mut().focus_pane(id);
        typed(&mut f.app, "marker");
        wait_for(&mut f.app, id, "marker");
        let screen = text(&f.app, id);
        assert!(!screen.contains("[Z") && !screen.contains("\tmarker"));
        assert!(screen.contains(">marker") || cfg!(unix), "{screen}");
    }
    f.finish();
}

/// A held `v` or `Esc` acts once, while `j` goes on repeating.
#[test]
fn a_held_v_or_esc_acts_once() {
    let mut f = Fixture::new();
    let claude = claude(&f.app);
    let id = f.read();
    let t0 = Instant::now();
    let hold = |f: &mut Fixture, code: KeyCode, from: u64| {
        f.app.mode = Mode::Command;
        for n in from..from + 20 {
            let key = Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
            f.app
                .handle_event_at(key, t0 + Duration::from_millis(n * 50));
        }
    };
    hold(&mut f, KeyCode::Char('j'), 0);
    assert_eq!(f.top(id), 20);
    for (n, code) in [KeyCode::Esc, KeyCode::Char('v')].into_iter().enumerate() {
        let from = 100 * (n as u64 + 1);
        if f.app.shown().viewer_pane().is_none() {
            f.read();
        }
        hold(&mut f, code, from);
        assert_eq!(f.app.shown().pane_count(), 1, "{code:?}");
        assert_eq!((focused(&f.app), f.app.mode), (claude, Mode::Command));
        // Nor does it open and close it from Claude's pane.
        f.app.held.let_go();
        hold(&mut f, code, from + 50);
        let panes = if code == KeyCode::Esc { 1 } else { 2 };
        assert_eq!(f.app.shown().pane_count(), panes, "{code:?}");
    }

    // The viewer over the main area, from the sidebar.
    let session = f.app.shown().id();
    select(&mut f.app, session);
    for code in [KeyCode::Char('v'), KeyCode::Esc] {
        f.app.held.let_go();
        hold(&mut f, KeyCode::Char('v'), 300);
        assert!(f.app.viewer().is_some(), "opened once");
        f.app.held.let_go();
        hold(&mut f, code, 400);
        assert!(f.app.viewer().is_none(), "{code:?}");
        assert_eq!((f.app.mode, f.app.sidebar_focused()), (Mode::Command, true));
    }
    f.finish();
}

/// It runs nothing: a warning on ending the session doesn't count it, and it goes with it.
#[test]
fn ending_its_session_takes_it_along() {
    let mut f = Fixture::new();
    f.read();
    let names: Vec<&str> = f.app.shown().panes().iter().map(Pane::name).collect();
    assert_eq!(names, ["orchestrator", "viewer"]);
    let session = f.app.shown().id();
    f.app.shown_mut().focus_orchestrator();
    f.app.mode = Mode::Command;
    let now = Instant::now();
    let end = || Event::Key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE));
    f.app.handle_event_at(end(), now);
    let warning = f.app.notice(now).unwrap();
    assert!(warning.ends_with(", with Claude"), "{warning}");
    f.app.held.let_go();
    f.app.handle_event_at(end(), now + Duration::from_secs(1));
    assert!(f.app.session(session).is_none() && f.app.current().is_none());
    f.finish();
}
