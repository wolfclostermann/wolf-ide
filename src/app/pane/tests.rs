//! Several panes in one workspace, with real programs that echo what is typed.

use std::time::{Duration, Instant, SystemTime};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::style::Color;

use super::super::{App, Mode, NOTHING_TO_ZOOM};
use super::*;
use crate::clipboard;
use crate::config::Config;
use crate::platform::shell;
use crate::session::Launch;
use crate::sidebar::tests::project;
use crate::ui;
use crate::viewer::{Owner, Viewer};

pub(in crate::app) const LEFT: MouseButton = MouseButton::Left;
/// The main area gets 80 x 39 of it.
pub(in crate::app) const SCREEN: Rect = Rect::new(0, 0, 120, 40);

/// An app in INSERT with Claude's pane alone, laid out on [`SCREEN`], with these minimums.
pub(in crate::app) fn app(min_width: u16, min_height: u16) -> App {
    let mut config = Config::default();
    config.layout.min_pane_width = min_width;
    config.layout.min_pane_height = min_height;
    // Too wide to go beside the panes, so it is only there, over them, while focused.
    config.layout.sidebar_width = 41;
    config.shell = shell::echoing_program();
    let cwd = std::env::current_dir().unwrap();
    let program = shell::echoing_program().join(" ");
    let launch = Launch::new_session();
    let mut app = App::new(&cwd, SCREEN, launch, Some(&program), config, None).unwrap();
    draw(&mut app, SCREEN);
    app
}

/// Draw a frame as the event loop does.
pub(in crate::app) fn draw(app: &mut App, screen: Rect) -> Terminal<TestBackend> {
    let areas = app.areas(screen);
    let now = SystemTime::now();
    app.layout_frame(&areas, now);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    terminal.draw(|f| ui::draw(f, app, &areas, now)).unwrap();
    terminal
}

pub(in crate::app) fn line(terminal: &Terminal<TestBackend>, y: u16) -> String {
    let buf = terminal.backend().buffer();
    (0..buf.area.width)
        .map(|x| buf[(x, y)].symbol())
        .collect::<String>()
}

/// Open a pane with an echoing program beside the others.
pub(in crate::app) fn shell_pane(app: &mut App, name: &str) -> PaneId {
    let areas = app.areas;
    let cwd = std::env::current_dir().unwrap();
    let spawn = |size| {
        let term = Term::spawn(&cwd, &shell::echoing_program(), &[], size, 1000)?;
        Ok(Content::Term(term))
    };
    app.shown_mut()
        .open_pane(name, &cwd, &areas, spawn)
        .unwrap()
}

/// A pane without a program: a viewer of a file that isn't there, in a folder there is none of.
pub(in crate::app) fn no_program(_: Size) -> anyhow::Result<Content> {
    let dir = std::env::temp_dir().join(format!("wi-test-none-{}", uuid::Uuid::new_v4()));
    let owner = Owner {
        task: true,
        id: None,
        title: "notes".into(),
    };
    let viewer = Viewer::open(owner, dir, "TASK.md", 40, 10, Instant::now());
    Ok(Content::Viewer(Box::new(viewer)))
}

pub(in crate::app) fn claude(app: &App) -> PaneId {
    app.shown().panes()[0].id()
}

pub(in crate::app) fn focused(app: &App) -> PaneId {
    app.shown().focused_pane().id()
}

pub(in crate::app) fn term(app: &App, id: PaneId) -> &Term {
    app.shown().pane(id).unwrap().term().unwrap()
}

pub(in crate::app) fn text(app: &App, id: PaneId) -> String {
    term(app, id).parser().screen().contents()
}

pub(in crate::app) fn feed(app: &App, id: PaneId, bytes: &[u8]) {
    term(app, id).parser().process(bytes);
}

fn scrollback(app: &App, id: PaneId) -> usize {
    term(app, id).parser().screen().scrollback()
}

pub(in crate::app) fn wait_for(app: &mut App, id: PaneId, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !text(app, id).contains(what) {
        assert!(Instant::now() < deadline, "no {what:?}: {}", text(app, id));
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Type into `id` behind the app's back and wait for the echo, so that its start-up output, which
/// may clear the screen, is in.
pub(in crate::app) fn settle(app: &mut App, ids: &[PaneId]) {
    for &id in ids {
        term(app, id).write(b"ready\r".to_vec());
        wait_for(app, id, "ready");
    }
    std::thread::sleep(Duration::from_millis(200));
}

pub(in crate::app) fn press(app: &mut App, c: char, modifiers: KeyModifiers) {
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char(c), modifiers)));
}

/// Press these in COMMAND, a frame after each. Each is let go, so that the same one again is no repeat.
pub(in crate::app) fn command(app: &mut App, keys: &str) {
    app.mode = Mode::Command;
    for c in keys.chars() {
        press(app, c, KeyModifiers::NONE);
        app.held.let_go();
        draw(app, SCREEN);
    }
}

/// Type in INSERT.
pub(in crate::app) fn typed(app: &mut App, keys: &str) {
    app.mode = Mode::Insert;
    for c in keys.chars() {
        press(app, c, KeyModifiers::NONE);
    }
}

pub(in crate::app) fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
    app.handle_event(Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }));
}

pub(in crate::app) fn finish(app: App) {
    for h in app.close() {
        h.join().unwrap();
    }
}

/// Each open pane's PTY and screen have the size it is drawn at.
pub(in crate::app) fn assert_sizes(app: &App) {
    for tile in app.shown().tiles(&app.areas).iter().filter(|t| t.open) {
        let size = (tile.inner().height, tile.inner().width);
        let term = term(app, tile.id);
        assert_eq!(term.parser().screen().size(), size);
        assert_eq!(term.resized().1, size);
    }
}

#[test]
fn input_reaches_only_the_focused_pane() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    let shell = shell_pane(&mut app, "shell");
    draw(&mut app, SCREEN);
    settle(&mut app, &[claude, shell]);
    assert_eq!(focused(&app), shell, "a new one is focused");

    typed(&mut app, "lower-keys");
    wait_for(&mut app, shell, "lower-keys");
    app.handle_event(Event::Paste("lower-paste".into()));
    wait_for(&mut app, shell, "lower-paste");
    command(&mut app, "k");
    assert_eq!(focused(&app), claude);
    typed(&mut app, "upper-keys");
    app.handle_event(Event::Paste("upper-paste".into()));
    wait_for(&mut app, claude, "upper-paste");
    std::thread::sleep(Duration::from_millis(200));
    assert!(!text(&app, claude).contains("lower"));
    assert!(!text(&app, shell).contains("upper"));

    // Typing ends the scrollback of that pane only.
    for id in [claude, shell] {
        feed(&app, id, "line\r\n".repeat(100).as_bytes());
        term(&app, id).scroll(10);
    }
    typed(&mut app, "x");
    assert_eq!(scrollback(&app, claude), 0);
    assert!(scrollback(&app, shell) >= 10);
    finish(app);
}

#[test]
fn a_pane_is_resized_once_per_change_and_only_when_drawn() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    let resizes = |app: &App, id| term(app, id).resized().0;
    let shell = shell_pane(&mut app, "shell");
    // 39 rows: 20 and 19, less the borders.
    assert_eq!(term(&app, shell).resized(), (0, (17, 78)), "from the start");
    for _ in 0..3 {
        draw(&mut app, SCREEN);
        assert_sizes(&app);
    }
    assert_eq!((resizes(&app, claude), resizes(&app, shell)), (1, 0));

    // Three don't fit: Claude's, focused longest ago, collapses and keeps its size.
    let third = shell_pane(&mut app, "third");
    draw(&mut app, SCREEN);
    assert_sizes(&app);
    let kept = term(&app, claude).resized();
    assert_eq!(kept, (1, (18, 78)));
    assert_eq!(resizes(&app, third), 0, "also beside a row");

    // Zoomed away, and with the window changing meanwhile.
    let before = term(&app, shell).resized();
    command(&mut app, "z");
    assert_sizes(&app);
    assert_eq!(term(&app, third).resized(), (1, (37, 78)));
    for height in [50, 45, 50] {
        draw(&mut app, Rect::new(0, 0, 120, height));
    }
    assert_eq!(term(&app, shell).resized(), before);
    assert_eq!(term(&app, claude).resized(), kept);
    assert_eq!(resizes(&app, third), 4);

    // Back as it was: once more for the one that changed.
    command(&mut app, "z");
    assert_sizes(&app);
    assert_eq!(term(&app, shell).resized(), before);
    assert_eq!(resizes(&app, third), 5);

    // Opened again it is fitted, once.
    command(&mut app, "jk");
    assert_sizes(&app);
    assert_eq!(term(&app, claude).resized(), (2, (17, 78)));
    finish(app);
}

#[test]
fn the_mouse_acts_on_the_pane_under_it() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    let shell = shell_pane(&mut app, "shell");
    draw(&mut app, SCREEN);
    settle(&mut app, &[claude, shell]);
    for id in [claude, shell] {
        feed(&app, id, "line\r\n".repeat(100).as_bytes());
    }
    // The wheel scrolls without focusing.
    app.mode = Mode::Command;
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 5);
    assert_eq!((scrollback(&app, claude), scrollback(&app, shell)), (3, 0));
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 25);
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 25);
    assert_eq!((scrollback(&app, claude), scrollback(&app, shell)), (3, 6));
    assert_eq!((focused(&app), app.mode), (shell, Mode::Command));
    // The scrolling keys go to the focused one.
    press(&mut app, 'G', KeyModifiers::NONE);
    assert_eq!((scrollback(&app, claude), scrollback(&app, shell)), (3, 0));

    // A click focuses it, and goes to INSERT.
    mouse(&mut app, MouseEventKind::Down(LEFT), 5, 5);
    mouse(&mut app, MouseEventKind::Up(LEFT), 5, 5);
    assert_eq!((focused(&app), app.mode), (claude, Mode::Insert));

    // One on a collapsed row opens it.
    let third = shell_pane(&mut app, "third");
    draw(&mut app, SCREEN);
    assert!(!app.shown().tiles(&app.areas)[2].open);
    assert_eq!(app.shown().tiles(&app.areas)[2].id, shell);
    app.mode = Mode::Command;
    mouse(&mut app, MouseEventKind::Down(LEFT), 5, 38);
    mouse(&mut app, MouseEventKind::Up(LEFT), 5, 38);
    assert_eq!((focused(&app), app.mode), (shell, Mode::Insert));
    draw(&mut app, SCREEN);
    assert_sizes(&app);
    let tiles = app.shown().tiles(&app.areas);
    let open = tiles.iter().filter(|t| t.open).map(|t| t.id);
    assert_eq!(open.collect::<Vec<_>>(), [shell, third]);
    finish(app);
}

#[test]
fn a_drag_across_panes_copies_from_the_one_it_began_in() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    let shell = shell_pane(&mut app, "shell");
    draw(&mut app, SCREEN);
    settle(&mut app, &[claude, shell]);
    feed(&app, claude, b"\x1b[2J\x1b[18;1Hupper text");
    feed(&app, shell, b"\x1b[2J\x1b[Hlower text");
    // Row 18 is the last of the upper pane, row 21 the first of the lower.
    mouse(&mut app, MouseEventKind::Down(LEFT), 1, 18);
    mouse(&mut app, MouseEventKind::Drag(LEFT), 5, 25);
    assert!(app.shown().pane(claude).unwrap().frozen_screen().is_some());
    assert!(app.shown().pane(shell).unwrap().frozen_screen().is_none());
    // The one dragged in holds still, the other is live.
    feed(&app, claude, b"\x1b[2J\x1b[18;1HXXXXXXXXXX");
    feed(&app, shell, b"\x1b[2J\x1b[Hstill live");
    let drawn = draw(&mut app, SCREEN);
    assert!(line(&drawn, 18).contains("upper text"));
    assert!(line(&drawn, 21).contains("still live"));
    mouse(&mut app, MouseEventKind::Up(LEFT), 5, 25);
    assert_eq!(app.take_terminal_output(), clipboard::osc52("upper"));
    assert!(app.shown().flashing(Instant::now()));
    assert!(app.shown().pane(claude).unwrap().frozen_screen().is_none());

    // The highlight stays while another pane is typed into, not when its own is.
    app.shown_mut().focus_pane(shell);
    typed(&mut app, "x");
    let (area, _) = app.shown().selection().expect("still selected");
    assert_eq!(area, app.shown().tiles(&app.areas)[0].inner());
    app.shown_mut().focus_pane(claude);
    typed(&mut app, "x");
    assert_eq!(app.shown().selection(), None);
    finish(app);
}

/// The pane a drag is in collapses or is zoomed away: the drag ends, and what is left of it reaches
/// none of the others.
#[test]
fn a_drag_ends_with_its_pane_gone_from_the_screen() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    let shell = shell_pane(&mut app, "shell");
    draw(&mut app, SCREEN);
    settle(&mut app, &[claude, shell]);
    let wants_mouse = b"\x1b[?1002h\x1b[?1006h";
    for selecting in [true, false] {
        if !selecting {
            feed(&app, claude, wants_mouse);
        }
        mouse(&mut app, MouseEventKind::Down(LEFT), 3, 3);
        mouse(&mut app, MouseEventKind::Drag(LEFT), 9, 3);
        assert_eq!(app.shown().selection().is_some(), selecting);
        assert_eq!(app.shown().forwarding(), !selecting);
        app.shown_mut().focus_pane(shell);
        command(&mut app, "z");
        assert_eq!(app.shown().selection(), None);
        assert!(!app.shown().forwarding());
        assert!(app.shown().pane(claude).unwrap().frozen_screen().is_none());
        mouse(&mut app, MouseEventKind::Drag(LEFT), 12, 9);
        mouse(&mut app, MouseEventKind::Up(LEFT), 12, 9);
        assert_eq!(app.shown().selection(), None);
        assert!(app.take_terminal_output().is_empty(), "nothing copied");
        // The next press counts.
        mouse(&mut app, MouseEventKind::Down(LEFT), 3, 3);
        assert!(app.shown().selection().is_some());
        mouse(&mut app, MouseEventKind::Up(LEFT), 3, 3);
        command(&mut app, "z");
    }
    finish(app);
}

#[test]
fn collapsed_and_background_panes_keep_reading_without_redrawing() {
    let mut app = app(80, 30);
    let claude = claude(&app);
    let shell = shell_pane(&mut app, "shell");
    draw(&mut app, SCREEN);
    settle(&mut app, &[claude, shell]);
    let tiles = app.shown().tiles(&app.areas);
    assert_eq!((tiles[1].id, tiles[1].open), (claude, false));
    let drawn = draw(&mut app, SCREEN);
    let row = line(&drawn, 38);
    assert!(row.starts_with("▸ orchestrator · "), "{row}");
    assert!(line(&drawn, 0).contains(" shell · "));

    // Its status may change meanwhile, which does redraw, so only the output count is compared.
    let seq = term(&app, claude).output_seq();
    term(&app, claude).write(b"collapsed\r".to_vec());
    wait_for(&mut app, claude, "collapsed");
    assert!(term(&app, claude).output_seq() > seq);
    let key = app.frame_key();
    let of = |id| key.panes.iter().find(|p| p.id == id).unwrap();
    assert_eq!(of(claude).output_seq, 0);
    assert_eq!(of(shell).output_seq, term(&app, shell).output_seq());

    command(&mut app, "j");
    assert_eq!(focused(&app), claude);
    let key = app.frame_key();
    assert_eq!(key.panes[0].output_seq, term(&app, claude).output_seq());
    // Its console may be repainting for the new size.
    wait_for(&mut app, claude, "collapsed");

    // Zoomed away: nothing of it is in the key.
    command(&mut app, "z");
    assert_eq!(app.frame_key().panes.len(), 1);
    term(&app, shell).write(b"zoomed\r".to_vec());
    wait_for(&mut app, shell, "zoomed");
    finish(app);
}

#[test]
fn hjkl_go_by_direction_and_on_to_the_sidebar_and_the_column() {
    let mut app = app(30, 12);
    let a = claude(&app);
    let [b, c, d] = ["b", "c", "d"].map(|name| shell_pane(&mut app, name));
    draw(&mut app, SCREEN);
    // a b
    // c d
    for (key, to) in [('h', c), ('k', a), ('l', b), ('j', d), ('j', d), ('k', b)] {
        command(&mut app, &key.to_string());
        assert_eq!(focused(&app), to, "{key}");
    }
    // Nothing in the column yet.
    command(&mut app, "l");
    assert_eq!((focused(&app), app.sidebar_focused()), (b, false));
    app.shown_mut().change_column(|c| {
        let line = r#"{"type":"user","message":{"role":"user","content":"go"}}"#;
        let records = crate::transcript::parse_line(line);
        let agent_id = "agent".to_string();
        let update = crate::transcript::Update::Records { agent_id, records };
        c.apply(vec![update], SystemTime::now());
    });
    command(&mut app, "l");
    assert_eq!(app.shown().column().focused(), Some("agent"));
    command(&mut app, "j");
    assert_eq!(focused(&app), b, "j stays in the column");
    command(&mut app, "h");
    assert_eq!(app.shown().column().focused(), None);
    assert_eq!(focused(&app), b, "back to the one focused last");

    command(&mut app, "jhh");
    assert_eq!((focused(&app), app.sidebar_focused()), (c, true));
    command(&mut app, "l");
    assert_eq!((focused(&app), app.sidebar_focused()), (c, false));
    // Zoomed, the sidebar and the column are its neighbours, and nothing is below.
    command(&mut app, "zjk");
    assert_eq!((focused(&app), app.shown().zoomed()), (c, true));
    command(&mut app, "l");
    assert_eq!(app.shown().column().focused(), Some("agent"));
    command(&mut app, "hh");
    assert!(app.sidebar_focused() && app.shown().zoomed());
    finish(app);
}

/// Only Claude is known to scroll with these keys; elsewhere they could do anything.
#[test]
fn scroll_keys_go_to_a_full_screen_claude_and_to_no_other_program() {
    let mut app = app(20, 5);
    let shell = shell_pane(&mut app, "shell");
    let claude = claude(&app);
    draw(&mut app, SCREEN);
    settle(&mut app, &[claude, shell]);
    for id in [claude, shell] {
        // The cursor stays where the program believes it is.
        let (row, col) = term(&app, id).parser().screen().cursor_position();
        let full_screen = format!("\x1b[?1049h\x1b[{};{}H", row + 1, col + 1);
        feed(&app, id, full_screen.as_bytes());
        term(&app, id).write(b"draft".to_vec());
        wait_for(&mut app, id, "draft");
    }
    let before = text(&app, shell);

    app.mode = Mode::Command;
    press(&mut app, 'u', KeyModifiers::CONTROL);
    press(&mut app, 'd', KeyModifiers::CONTROL);
    press(&mut app, 'G', KeyModifiers::SHIFT);
    press(&mut app, 'g', KeyModifiers::NONE);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(text(&app, shell), before);

    // Ctrl-Home clears the line in cmd.exe; cat's terminal echoes it.
    app.shown_mut().focus_pane(claude);
    press(&mut app, 'g', KeyModifiers::NONE);
    let deadline = Instant::now() + Duration::from_secs(10);
    let arrived = |text: String| match cfg!(windows) {
        true => !text.contains("draft"),
        false => text.contains("^[[1;5H"),
    };
    while !arrived(text(&app, claude)) {
        assert!(Instant::now() < deadline, "{}", text(&app, claude));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(app.mode, Mode::Command);
    assert_eq!(text(&app, shell), before);
    finish(app);
}

#[test]
fn only_the_focused_pane_stands_out() {
    let mut app = app(30, 12);
    let b = shell_pane(&mut app, "b");
    // The border colours of the two panes.
    let look = |app: &mut App| {
        let drawn = draw(app, SCREEN);
        let buf = drawn.backend().buffer();
        [buf[(0, 0)].fg, buf[(79, 0)].fg]
    };
    let dim = Color::DarkGray;
    assert_eq!(look(&mut app), [dim, Color::Cyan]);
    app.mode = Mode::Command;
    assert_eq!(look(&mut app), [dim, Color::Yellow]);
    command(&mut app, "h");
    assert_eq!(look(&mut app), [Color::Yellow, dim]);
    app.mode = Mode::Insert;
    assert_eq!(look(&mut app), [Color::Cyan, dim]);
    command(&mut app, "h");
    // Now the sidebar lies over the first.
    assert_eq!(look(&mut app), [Color::Yellow, dim]);
    app.mode = Mode::Insert;
    app.sidebar_focused = false;
    app.shown_mut().focus_pane(b);
    let seq = app.shown().view_seq();
    command(&mut app, "z");
    assert!(app.shown().view_seq() > seq, "redraws");
    let drawn = draw(&mut app, SCREEN);
    assert!(line(&drawn, 0).contains("· zoomed "), "{}", line(&drawn, 0));
    finish(app);
}

#[test]
fn only_panes_on_the_screen_write_to_the_clipboard() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    let shell = shell_pane(&mut app, "shell");
    draw(&mut app, SCREEN);
    let copy = |app: &App, id| feed(app, id, b"\x1b]52;c;aGk=\x07");
    for id in [claude, shell] {
        copy(&app, id);
        app.tick();
        assert_eq!(app.take_terminal_output(), clipboard::osc52("hi"));
    }
    // Zoomed away, and once more when it is back.
    command(&mut app, "z");
    copy(&app, claude);
    app.tick();
    command(&mut app, "z");
    app.tick();
    assert!(app.take_terminal_output().is_empty());
    // Collapsed.
    shell_pane(&mut app, "third");
    draw(&mut app, SCREEN);
    copy(&app, claude);
    copy(&app, shell);
    app.tick();
    assert_eq!(app.take_terminal_output(), clipboard::osc52("hi"), "one");
    finish(app);
}

/// The preview and the form lie over all of the panes.
#[test]
fn nothing_reaches_the_panes_under_the_preview_or_the_form() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    let shell = shell_pane(&mut app, "shell");
    draw(&mut app, SCREEN);
    settle(&mut app, &[claude, shell]);
    for id in [claude, shell] {
        feed(&app, id, "line\r\n".repeat(100).as_bytes());
    }
    app.sidebar
        .set_projects(vec![project("one", &[("alpha", "ida")])]);
    command(&mut app, "hgj");
    assert!(app.preview().is_some());
    let untouched = |app: &App| {
        assert_eq!((scrollback(app, claude), scrollback(app, shell)), (0, 0));
        assert_eq!(app.shown().selection(), None);
        assert_eq!(focused(app), shell);
    };
    for row in [5, 25] {
        mouse(&mut app, MouseEventKind::ScrollUp, 60, row);
        untouched(&app);
    }
    // To the pane focused last, wherever the click was.
    mouse(&mut app, MouseEventKind::Down(LEFT), 60, 5);
    assert_eq!((app.mode, app.sidebar_focused()), (Mode::Insert, false));
    untouched(&app);

    command(&mut app, "N");
    assert!(app.form().is_some());
    for row in [5, 25] {
        mouse(&mut app, MouseEventKind::ScrollUp, 60, row);
        mouse(&mut app, MouseEventKind::Down(LEFT), 60, row);
        untouched(&app);
    }
    finish(app);
}

/// A pane doesn't need a program (a viewer has none).
#[test]
fn a_pane_without_a_program_takes_the_focus_and_no_input() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    let areas = app.areas;
    let text = app
        .shown_mut()
        .open_pane("notes", "".as_ref(), &areas, no_program)
        .unwrap();
    let drawn = draw(&mut app, SCREEN);
    assert!(
        line(&drawn, 20).contains("┌ TASK.md · notes ─"),
        "{}",
        line(&drawn, 20)
    );
    assert!(line(&drawn, 21).contains("TASK.md isn't there"));
    settle(&mut app, &[claude]);
    typed(&mut app, "nowhere");
    app.handle_event(Event::Paste("nowhere".into()));
    mouse(&mut app, MouseEventKind::ScrollUp, 5, 25);
    mouse(&mut app, MouseEventKind::Down(LEFT), 5, 25);
    mouse(&mut app, MouseEventKind::Drag(LEFT), 9, 25);
    mouse(&mut app, MouseEventKind::Up(LEFT), 9, 25);
    assert_eq!((focused(&app), app.shown().selection()), (text, None));
    app.tick();
    assert_eq!(app.frame_key().panes[1].status, None);
    std::thread::sleep(Duration::from_millis(200));
    assert!(!self::text(&app, claude).contains("nowhere"));
    // It fails to open: nothing changes.
    let seq = app.shown().view_seq();
    let failed = app
        .shown_mut()
        .open_pane("bad", "".as_ref(), &areas, |_| anyhow::bail!("no"));
    assert!(failed.is_err());
    assert_eq!((app.shown().pane_count(), app.shown().view_seq()), (2, seq));
    finish(app);
}

#[test]
fn z_with_a_single_pane_only_says_so() {
    let mut app = app(80, 12);
    app.mode = Mode::Command;
    let (seq, resized) = (app.shown().view_seq(), app.shown().term().resized());
    command(&mut app, "z");
    assert_eq!(app.notice(Instant::now()), Some(NOTHING_TO_ZOOM));
    assert_eq!(app.shown().view_seq(), seq);
    assert_eq!(app.shown().term().resized(), resized);
    // Typed in INSERT.
    let claude = claude(&app);
    typed(&mut app, "zzz");
    wait_for(&mut app, claude, "zzz");
    finish(app);
}

/// With several panes `z` is among the hints that fit in 80 columns.
#[test]
fn the_hints_have_zoom_once_there_are_several_panes() {
    use crate::input::BareModifiers;
    let mut app = app(80, 12);
    app.set_bare_modifiers(BareModifiers::NotReported("test"), Instant::now());
    app.notices = crate::notice::Notices::default();
    app.mode = Mode::Command;
    let narrow = Rect::new(0, 0, 80, 24);
    let alone = line(&draw(&mut app, narrow), 23);
    assert!(
        !alone.contains("zoom") && alone.contains("! shell"),
        "{alone}"
    );
    let shell = shell_pane(&mut app, "shell");
    // What `x` does depends on the pane.
    let claude = claude(&app);
    for (pane, keys) in [(shell, "x hide · X close"), (claude, "x hide · ! shell")] {
        app.shown_mut().focus_pane(pane);
        let hints = format!(" COMMAND   q quit · {keys} · i insert · hjkl · z zoom · ^d/^u scroll");
        let status = line(&draw(&mut app, narrow), 23);
        assert!(status.starts_with(&hints), "{status}");
    }
    finish(app);
}
